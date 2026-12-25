//! 저장소 훅 감지와 저장은 UI 스레드에서 파일·프로세스 잠금을 기다리지 않는다.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::Context;
use krill_proto::orchestration::{RepoHookSummary, WorktreeStore, inspect_repo_hooks};

use super::Sidebar;
use super::async_state::wait_timer_or_wake;
use super::external::FileStamp;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HookFilesStamp {
    repo_config: Option<FileStamp>,
    orca_yaml: Option<FileStamp>,
    package_json: Option<FileStamp>,
    pnpm_lock: Option<FileStamp>,
    yarn_lock: Option<FileStamp>,
    bun_lockb: Option<FileStamp>,
    bun_lock: Option<FileStamp>,
    store: Option<FileStamp>,
}

impl HookFilesStamp {
    fn of(repo: &Path, state_dir: &Path) -> Self {
        let repo_key = krill_proto::orchestration::worktree_key(repo);
        let root = Path::new(&repo_key);
        Self {
            repo_config: FileStamp::of(&krill_proto::user_dirs::repo_config(root)),
            orca_yaml: FileStamp::of(&root.join("orca.yaml")),
            package_json: FileStamp::of(&root.join("package.json")),
            pnpm_lock: FileStamp::of(&root.join("pnpm-lock.yaml")),
            yarn_lock: FileStamp::of(&root.join("yarn.lock")),
            bun_lockb: FileStamp::of(&root.join("bun.lockb")),
            bun_lock: FileStamp::of(&root.join("bun.lock")),
            store: FileStamp::of(&state_dir.join(krill_proto::orchestration::COMMENTS_FILE)),
        }
    }
}

#[derive(Default)]
pub(super) struct SetupPrompt {
    pub(super) summary: Option<RepoHookSummary>,
    task: Option<gpui::Task<()>>,
    wake: Option<tokio::sync::watch::Sender<u64>>,
    saving: bool,
    generation: u64,
}

impl SetupPrompt {
    pub(super) fn notify_wake(&self) {
        if let Some(tx) = &self.wake {
            tx.send_modify(|n| *n = n.wrapping_add(1));
        }
    }
}

fn inspect_repo_hooks_cached(
    repo: &Path,
    state_dir: &Path,
    cache: &mut HashMap<PathBuf, (HookFilesStamp, RepoHookSummary)>,
) -> RepoHookSummary {
    let stamp = HookFilesStamp::of(repo, state_dir);
    if let Some((cached_stamp, summary)) = cache.get(repo)
        && *cached_stamp == stamp
    {
        return summary.clone();
    }
    let summary = inspect_repo_hooks(repo, Some(state_dir));
    cache.insert(repo.to_path_buf(), (stamp, summary.clone()));
    summary
}

impl Sidebar {
    pub(super) fn setup_prompt_dir(&self, cx: &gpui::App) -> Option<PathBuf> {
        self.state_dir()
            .map(std::path::Path::to_path_buf)
            .or_else(|| crate::settings::state_dir(cx))
    }

    pub(super) fn ensure_setup_prompt_polling(&mut self, cx: &mut Context<Self>) {
        if self.setup_prompt.task.is_some() {
            if !self.snapshot.trees.is_empty() {
                self.setup_prompt.notify_wake();
            }
            return;
        }
        if self.setup_prompt.saving || self.snapshot.trees.is_empty() {
            return;
        }
        let Some(dir) = self.setup_prompt_dir(cx) else {
            return;
        };
        let (wake_tx, mut wake_rx) = tokio::sync::watch::channel(0u64);
        self.setup_prompt.wake = Some(wake_tx);
        self.setup_prompt.task = Some(cx.spawn(async move |this, cx| {
            let bg = cx.background_executor().clone();
            let mut cache: HashMap<PathBuf, (HookFilesStamp, RepoHookSummary)> = HashMap::new();
            loop {
                let _ = wake_rx.borrow_and_update();
                let Ok(poll_state) = this.read_with(cx, |s, _| {
                    (s.is_visible() && s.is_active() && !s.snapshot.trees.is_empty()).then(|| {
                        (
                            s.snapshot.trees.keys().cloned().collect::<Vec<_>>(),
                            (s.setup_prompt.generation, s.disk.generation),
                        )
                    })
                }) else {
                    return;
                };
                let Some((repos, generation)) = poll_state else {
                    // Hidden, inactive, or no repos: park with zero UI wakeups or bg.spawn until state changes.
                    if wake_rx.changed().await.is_err() {
                        return;
                    }
                    continue;
                };
                let state_dir = dir.clone();
                let (repos, summary, next_cache) = bg
                    .spawn(async move {
                        cache.retain(|repo, _| repos.contains(repo));
                        let summary = repos
                            .iter()
                            .map(|repo| inspect_repo_hooks_cached(repo, &state_dir, &mut cache))
                            .find(RepoHookSummary::should_show_setup_prompt);
                        (repos, summary, cache)
                    })
                    .await;
                cache = next_cache;
                if this
                    .update(cx, |s, cx| {
                        // 스캔 중 저장소 목록이 바뀌었으면 이전 카드가 다시 나타나지 않는다.
                        if generation == (s.setup_prompt.generation, s.disk.generation)
                            && !s.setup_prompt.saving
                            && s.is_visible()
                            && s.snapshot.trees.keys().eq(repos.iter())
                            && s.setup_prompt.summary != summary
                        {
                            s.setup_prompt.summary = summary;
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    return;
                }
                if !wait_timer_or_wake(bg.timer(Duration::from_secs(2)), &mut wake_rx).await {
                    return;
                }
            }
        }));
    }

    pub(super) fn save_setup_prompt(
        &mut self,
        dir: PathBuf,
        key: String,
        script: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.setup_prompt.saving {
            return;
        }
        // 진행 중인 감지 결과가 저장 완료 뒤 이전 카드를 되살리지 않게 취소한다.
        self.setup_prompt.generation = self.setup_prompt.generation.wrapping_add(1);
        self.setup_prompt.task = None;
        self.setup_prompt.wake = None;
        self.setup_prompt.saving = true;
        self.enqueue_disk_write_with_completion(
            move || {
                WorktreeStore::mutate(&dir, |store| {
                    if let Some(script) = script {
                        store.set_setup_script(&key, &script)?;
                    } else {
                        store.set_setup_prompt_dismissed(&key, true);
                    }
                    Ok(())
                })
            },
            |s, result, _| {
                s.setup_prompt.saving = false;
                match result {
                    Ok(()) => s.setup_prompt.summary = None,
                    Err(error) => s.notice = Some(error.to_string()),
                }
            },
            cx,
        );
    }
}
