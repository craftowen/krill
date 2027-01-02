//! Lightweight ko/en catalog (MK-094). Every key requires both translations.
//! Only settings owns the active language; views resolve keys when rendering.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{
    OnceLock, RwLock,
    atomic::{AtomicBool, AtomicU8, Ordering},
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    Ko,
    En,
}

#[derive(Debug)]
pub struct Locale(Language);
impl gpui::Global for Locale {}

static ACTIVE: AtomicU8 = AtomicU8::new(0);
static HAS_LANGUAGE_PACK: AtomicBool = AtomicBool::new(false);

const MAX_INTERNED_TRANSLATION_BYTES: usize = 512 * 1024;

#[derive(Debug, Default)]
struct LanguagePackState {
    active_meta: Option<(String, String, String)>,
    active_overrides: HashMap<String, &'static str>,
    interned_pool: HashMap<String, &'static str>,
    interned_bytes: usize,
}

static LANGUAGE_PACK: OnceLock<RwLock<LanguagePackState>> = OnceLock::new();

fn language_pack_state() -> &'static RwLock<LanguagePackState> {
    LANGUAGE_PACK.get_or_init(|| RwLock::new(LanguagePackState::default()))
}

/// Applies or clears a community plugin language pack overlay (`Message.id -> text`).
/// Uses a bounded, content-deduplicated intern pool so repeated reloads allocate zero extra memory.
pub fn set_plugin_language_pack(
    pack: Option<&krill_proto::plugins::rpc::ResolvedPluginLanguagePack>,
) {
    let Ok(mut state) = language_pack_state().write() else {
        return;
    };
    state.active_overrides.clear();
    let Some(pack) = pack else {
        state.active_meta = None;
        HAS_LANGUAGE_PACK.store(false, Ordering::Release);
        return;
    };
    state.active_meta = Some((
        pack.plugin_key.clone(),
        pack.locale.clone(),
        pack.display_name.clone(),
    ));
    for (id, text) in &pack.strings {
        if id.is_empty() || text.is_empty() {
            continue;
        }
        let static_str: &'static str = if let Some(&existing) = state.interned_pool.get(text) {
            existing
        } else {
            let next = state.interned_bytes.saturating_add(text.len());
            if next > MAX_INTERNED_TRANSLATION_BYTES {
                continue;
            }
            let leaked: &'static str = Box::leak(text.clone().into_boxed_str());
            state.interned_bytes = next;
            state.interned_pool.insert(text.clone(), leaked);
            leaked
        };
        state.active_overrides.insert(id.clone(), static_str);
    }
    HAS_LANGUAGE_PACK.store(!state.active_overrides.is_empty(), Ordering::Release);
}

/// Returns `(plugin_key, locale, display_name)` for the currently active plugin language pack.
#[must_use]
pub fn active_plugin_language_pack() -> Option<(String, String, String)> {
    language_pack_state()
        .read()
        .ok()
        .and_then(|s| s.active_meta.clone())
}

fn lookup_plugin_translation(id: &str) -> Option<&'static str> {
    if !HAS_LANGUAGE_PACK.load(Ordering::Acquire) {
        return None;
    }
    language_pack_state()
        .read()
        .ok()
        .and_then(|s| s.active_overrides.get(id).copied())
}

pub fn language() -> Language {
    if ACTIVE.load(Ordering::Relaxed) == 0 {
        Language::Ko
    } else {
        Language::En
    }
}

/// Called on the UI thread before refreshing windows and native menus.
pub fn set_language(language: Language, cx: &mut gpui::App) {
    ACTIVE.store(u8::from(language == Language::En), Ordering::Relaxed);
    if cx
        .try_global::<Locale>()
        .is_none_or(|old| old.0 != language)
    {
        cx.set_global(Locale(language));
    }
    gpui_component::set_locale(match language {
        Language::Ko => "ko",
        Language::En => "en",
    });
}

/// Refresh an `InputState` placeholder only when it differs from `expected` (such as after a
/// runtime `ko <-> en` switch), avoiding unnecessary notifications on normal renders.
pub fn sync_input_placeholder(
    input: &gpui::Entity<gpui_component::input::InputState>,
    expected: impl Into<gpui::SharedString>,
    window: &mut gpui::Window,
    cx: &mut gpui::App,
) {
    let expected: gpui::SharedString = expected.into();
    if input.read(cx).presentation().placeholder() != &expected {
        input.update(cx, |state, cx| state.set_placeholder(expected, window, cx));
    }
}

/// Refresh a `TextareaState` placeholder only when it differs from `expected`.
pub fn sync_textarea_placeholder(
    input: &gpui::Entity<gpui_component::input::TextareaState>,
    expected: impl Into<gpui::SharedString>,
    window: &mut gpui::Window,
    cx: &mut gpui::App,
) {
    let expected: gpui::SharedString = expected.into();
    if input.read(cx).presentation().placeholder() != &expected {
        input.update(cx, |state, cx| state.set_placeholder(expected, window, cx));
    }
}

/// Nonlocalized Windows system title prefix, used for parsing rather than UI copy.
pub const WINDOWS_ADMIN_TITLE_KO: &str = "관리자";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Message {
    pub id: &'static str,
    ko: &'static str,
    en: &'static str,
}

impl Message {
    pub fn in_language(self, language: Language) -> &'static str {
        match language {
            Language::Ko => self.ko,
            Language::En => self.en,
        }
    }

    pub fn get(self) -> &'static str {
        if let Some(translated) = lookup_plugin_translation(self.id) {
            return translated;
        }
        self.in_language(language())
    }

    /// "Mac"·"Finder"·"Dock"처럼 macOS 이름이 박힌 문구. macOS 밖에서는 `other`(카탈로그 `other_os`)를 쓴다(OWE-834).
    #[must_use]
    pub const fn mac_or(self, other: Self) -> Self {
        if cfg!(target_os = "macos") {
            self
        } else {
            other
        }
    }

    /// Named substitutions permit translators to reorder fields. Replacement values are
    /// inserted once, so braces in paths, errors, or terminal text stay literal.
    pub fn format(self, args: &[(&str, &str)]) -> String {
        self.format_in(language(), args)
    }

    /// Same as [`Self::format`], in an explicit `language`.
    pub fn format_in(self, language: Language, args: &[(&str, &str)]) -> String {
        let template = self.in_language(language);
        let mut result = String::new();
        let mut rest = template;
        while let Some((prefix, field)) = rest.split_once('{') {
            result.push_str(prefix);
            let Some((name, tail)) = field.split_once('}') else {
                result.push('{');
                result.push_str(field);
                return result;
            };
            if let Some((_, value)) = args.iter().find(|(key, _)| *key == name) {
                result.push_str(value);
            } else {
                result.push('{');
                result.push_str(name);
                result.push('}');
            }
            rest = tail;
        }
        result.push_str(rest);
        result
    }
}

// Keep catalog results static and allocation-free on every platform. Windows/Linux hints
// follow keys::windows_keys, including Shift/Alt needed to preserve terminal controls.
macro_rules! platform_text {
    ($mac:literal, $other:literal) => {
        if cfg!(target_os = "macos") {
            $mac
        } else {
            $other
        }
    };
}

macro_rules! catalog {
    ($($group:ident { $($key:ident $( [$id:literal] )? => ($ko:expr, $en:expr $(,)?)),* $(,)? })*) => {
        pub mod catalog {
            $(pub mod $group {
                $(pub const $key: super::super::Message = super::super::Message {
                    id: catalog!(@id $group, $key $(, $id)?), ko: $ko, en: $en,
                };)*
            })*
        }
        pub const ALL: &[Message] = &[$($(catalog::$group::$key),*),*];
    };
    (@id $group:ident, $key:ident, $id:literal) => { $id };
    (@id $group:ident, $key:ident) => { concat!(stringify!($group), ".", stringify!($key)) };
}

catalog! {
    chat_preview {
        USER => ("채팅 화면을 더 읽기 쉽게 정리해 주세요.\nKeep my terminal session running while we review the conversation.", "Make the chat easier to read.\nKeep my terminal session running while we review the conversation."),
        REASONING => ("먼저 메시지의 위계를 살펴보고, 대화와 도구 실행 내역을 구분하겠습니다.\nLong diagnostic details remain available when expanded.", "I will review the message hierarchy and separate conversation from tool activity.\nLong diagnostic details remain available when expanded."),
        TOOL_RESULT => ("Read complete. Message history and terminal remain attached.\n한글과 English가 섞인 긴 도구 출력도 펼쳐서 확인할 수 있습니다.", "Read complete. Message history and terminal remain attached.\nLong tool output can be expanded for review."),
        ASSISTANT => ("대화 내용은 넓게 읽고, 도구 실행 과정은 필요한 때 펼칠 수 있도록 정리했습니다.\n\n```rust\nfn main() {\n    println!(\"Hello, Krill!\");\n}\n```\n\nYou can copy this message or the code separately.", "Conversation stays readable while tool activity expands on demand.\n\n```rust\nfn main() {\n    println!(\"Hello, Krill!\");\n}\n```\n\nYou can copy this message or the code separately."),
        REVIEW => ("화면 검토", "Review layout"),
        QUESTION => ("어떤 동작을 먼저 확인할까요?", "Which behavior should we review first?"),
    }
    artifacts {
        TITLE => ("아티팩트", "Artifacts"),
        DESCRIPTION => ("문서와 시각 자료는 기본으로 Krill 아티팩트로 만들어집니다. 발행한 링크를 여기서 확인하세요.", "Documents and visual deliverables use Krill artifacts by default. Find published links here."),
        CLOSE => ("닫기", "Close"),
        SEARCH => ("아티팩트 검색…", "Search artifacts…"),
        REFRESH => ("새로고침", "Refresh"),
        LOADING => ("아티팩트를 불러오는 중…", "Loading artifacts…"),
        EMPTY => ("아직 발행한 아티팩트가 없습니다. 에이전트에게 문서나 시각 자료를 만들어 달라고 요청하세요.", "No published artifacts yet. Ask an agent to create a document or visual deliverable."),
        NO_MATCHES => ("검색 결과가 없습니다.", "No matching artifacts."),
        MORE => ("더 불러오기", "Load more"),
        COPY => ("링크 복사", "Copy link"),
        OPEN => ("열기", "Open"),
        TAB => ("아티팩트", "Artifacts"),
        COPY_LINK => ("링크 복사", "Copy link"),
        DELETE => ("삭제", "Delete"),
        EXPIRES => ("만료 {date}", "Expires {date}"),
        COPIED => ("링크를 복사했습니다: {url}", "Copied link: {url}"),
        DELETED => ("{name} 링크를 지웠습니다. 더 이상 공개 링크로 열 수 없습니다.", "Deleted {name}. It can no longer be opened from its public link."),
        ERROR => ("아티팩트 작업 실패: {error}", "Artifact action failed: {error}"),
        DISABLED => ("이 기기에서 공개 공유가 꺼져 있습니다. 설정 > 아티팩트에서 켜세요.", "Public sharing is off on this device. Turn it on in Settings > Artifacts."),
        SHARE_BUTTON => ("공유", "Share"),
        SHARE_TOOLTIP => ("아티팩트로 공유: 공개 링크를 만들거나 기존 링크의 내용을 갱신합니다", "Share as artifact: create a public link or update the existing one"),
        SHARING => ("공유 중…", "Sharing…"),
        SHARED => ("공개 링크를 만들고 복사했습니다: {url}", "Created and copied the public link: {url}"),
        UPDATED => ("공개 링크 내용을 갱신하고 복사했습니다: {url}", "Updated and copied the public link: {url}"),
        SHARE_REMOTE_UNSUPPORTED => ("원격 호스트의 파일은 아직 공유할 수 없습니다. 이 기기의 파일만 공유합니다.", "Files on a remote host can't be shared yet. Only files on this device can be shared."),
        COL_NAME => ("이름", "Name"),
        COL_TYPE => ("유형", "Type"),
        COL_SIZE => ("크기", "Size"),
        COL_UPDATED => ("업데이트", "Updated"),
        COL_EXPIRES => ("만료", "Expires"),
        COL_ACTIONS => ("작업", "Actions"),
        RETRY => ("다시 시도", "Retry"),
        EMPTY_HEADING => ("공유한 아티팩트가 없습니다", "No shared artifacts"),
        EMPTY_DESC => ("HTML 또는 Markdown 파일을 열고 아티팩트로 공유를 선택하거나 에이전트에게 공유를 요청하세요.", "Open an HTML or Markdown file and select Share as artifact, or ask your agent to share it."),
        MORE_HEADING => ("더 많은 아티팩트가 있습니다", "More artifacts are available"),
        MORE_DESC => ("표시할 아티팩트가 아직 없습니다. 다음 페이지를 불러오세요.", "No artifacts are loaded yet. Load the next page to continue browsing."),
        PUBLISHING_OFF_HEADING => ("공개 공유가 꺼져 있습니다", "Publishing is turned off"),
        PUBLISHING_OFF_DESC => ("공개 아티팩트 링크를 새로 만들거나 갱신하려면 공개 공유를 켜세요.", "Enable public sharing to create or update public artifact links."),
        ENABLE_SHARING => ("공개 공유 켜기", "Enable public sharing"),
        SHARING_ON => ("공개 공유 켜짐", "Public sharing on"),
        SHARING_OFF => ("공개 공유 꺼짐", "Public sharing off"),
        OPEN_IN_BROWSER => ("브라우저에서 열기", "Open in browser"),
        PREVIEW_TITLE => ("아티팩트 미리보기", "Artifact preview"),
        PREVIEW_SUBTITLE => ("호스팅된 공개 링크 및 로컬 원본 파일 요약입니다.", "Hosted public link and local source summary."),
        LOCAL_SOURCE => ("로컬 원본", "Local source"),
        SLUG_LABEL => ("슬러그", "Slug"),
        RETENTION_TITLE => ("공유 기한", "Sharing period"),
        RETENTION_DEFAULT => ("새 링크 기본 기한", "Default period for new links"),
        RETENTION_HINT => ("선택한 날부터 기한을 다시 계산합니다. 내용 수정 시에도 이 기간을 유지합니다.", "The period starts when selected and renews on content updates."),
        RETENTION_DEFAULT_HINT => ("기존 링크의 기한은 바뀌지 않습니다. 파일당 최대 10 MiB.", "Existing links keep their period. Up to 10 MiB per file."),
        RETENTION_7 => ("7일", "7d"),
        RETENTION_30 => ("30일", "30d"),
        RETENTION_90 => ("90일", "90d"),
        RETENTION_365 => ("1년", "1yr"),
        RETENTION_DAYS => ("{days}일", "{days} days"),
        RETENTION_NEVER => ("무기한", "Never"),
        PUBLIC_SHARING => ("공개 공유", "Public sharing"),
        BACK_TO_LIST => ("목록으로", "Back to list"),
        OPEN_LOCAL => ("로컬 파일 열기", "Open local file"),
        PREVIEW_RENDERED => ("미리보기", "Preview"),
        PREVIEW_SOURCE => ("원본", "Source"),
        PREVIEW_LOADING => ("내용을 불러오는 중…", "Loading content…"),
    }
    automations {
        TITLE => ("자동화", "Automations"),
        CLOSE => ("닫기", "Close"),
        SEARCH => ("자동화 검색…", "Search automations…"),
        SEARCH_RUNS => ("실행 기록 검색…", "Search runs…"),
        FILTERS => ("필터", "Filters"),
        CLEAR_FILTERS => ("필터 초기화", "Clear filters"),
        FILTER_STATUS => ("상태", "Status"),
        FILTER_LAST_RUN => ("마지막 실행", "Last run"),
        FILTER_AGENT => ("에이전트", "Agent"),
        FILTER_ALL => ("전체", "All"),
        STATUS_ENABLED => ("활성", "Enabled"),
        STATUS_PAUSED => ("일시정지", "Paused"),
        LAST_RUN_FAILED => ("실패", "Failed"),
        LAST_RUN_SUCCEEDED => ("성공", "Succeeded"),
        LAST_RUN_NEVER => ("실행 기록 없음", "Never ran"),
        RUNS_BTN => ("실행 기록", "Runs"),
        NEW_AUTOMATION => ("+ 새 자동화", "+ New Automation"),
        REFRESH => ("새로고침", "Refresh"),
        COL_NAME => ("이름", "Name"),
        COL_SCHEDULE => ("스케줄", "Schedule"),
        COL_PROJECT => ("프로젝트", "Project"),
        COL_NEXT_RUN => ("다음 실행", "Next run"),
        COL_LAST_RUN => ("마지막 실행", "Last run"),
        COL_STATUS => ("상태", "Status"),
        COL_AGENT => ("에이전트", "Agent"),
        COL_ACTIONS => ("작업", "Actions"),
        NEXT_RUN_PAUSED => ("일시정지됨", "Paused"),
        LAST_RUN_NONE => ("없음", "Never"),
        ACT_RUN_NOW => ("즉시 실행", "Run Now"),
        ACT_EDIT => ("편집", "Edit"),
        ACT_PAUSE => ("일시정지", "Pause"),
        ACT_RESUME => ("재개", "Resume"),
        ACT_DELETE => ("삭제", "Delete"),
        EMPTY_TITLE => ("아직 등록된 자동화가 없습니다", "No automations yet"),
        EMPTY_DESC => ("정해진 스케줄에 따라 에이전트 프롬프트를 자동 실행합니다. 새 자동화를 만들거나 아래 템플릿으로 시작하세요.", "Run agent prompts automatically on a schedule. Create a new automation or start from a template below."),
        NO_MATCHES => ("조건과 일치하는 자동화가 없습니다.", "No automations match your filters."),
        TEMPLATES_HEADING => ("템플릿으로 시작", "Start from a template"),
        TPL_AUDIT_CATEGORY => ("저장소 상태", "Repo health"),
        TPL_AUDIT_NAME => ("평일 저장소 점검", "Weekday repo audit"),
        TPL_AUDIT_SUMMARY => ("평일 아침마다 브랜치 위생 상태, 실패 위험, 유지보수 항목을 점검합니다.", "Check branch hygiene, failing patterns, and maintenance drift every weekday morning."),
        TPL_RELEASE_CATEGORY => ("릴리스 준비", "Release prep"),
        TPL_RELEASE_NAME => ("릴리스 준비 점검", "Release readiness"),
        TPL_RELEASE_SUMMARY => ("최근 머지된 변경 사항, 릴리스 차단 요인, 미검증 영역을 요약합니다.", "Summarize merged changes, release blockers, and untested areas before cutting a build."),
        TPL_REVIEW_CATEGORY => ("정기 리뷰", "Recurring review"),
        TPL_REVIEW_NAME => ("일일 변경 사항 리뷰", "Daily change review"),
        TPL_REVIEW_SUMMARY => ("최근 커밋과 열린 작업을 스캔해 회귀 위험이나 누락된 후속 조치를 찾습니다.", "Scan recent commits and active work for regressions, risky diffs, or missing follow-ups."),
        TPL_QUEUE_CATEGORY => ("유지보수", "Maintenance"),
        TPL_QUEUE_NAME => ("매시간 큐 점검", "Hourly queue check"),
        TPL_QUEUE_SUMMARY => ("중요한 워크플로 큐를 주기적으로 확인하고 조치가 필요할 때만 보고합니다.", "Keep an eye on an important workflow queue and report only when action is needed."),
        TAB_OVERVIEW => ("개요", "Overview"),
        TAB_RUNS => ("실행 기록", "Runs"),
        META_SCHEDULE => ("스케줄", "Schedule"),
        META_NEXT_RUN => ("다음 실행", "Next run"),
        META_RUN_LOCATION => ("실행 위치", "Run location"),
        META_PRECHECK => ("사전 조건 (Precheck)", "Precheck"),
        META_AGENT => ("에이전트", "Agent"),
        META_COMMAND => ("명령어", "Command"),
        META_LAST_RUN => ("마지막 실행", "Last run"),
        LOCATION_ISOLATE => ("실행마다 새 격리 워크트리", "New workspace each run"),
        LOCATION_REUSE => ("기존 폴더 재사용", "Reuse existing folder"),
        PRECHECK_NONE => ("없음", "None"),
        PROMPT_HEADING => ("프롬프트", "Prompt"),
        SHOW_MORE => ("더 보기", "Show more"),
        SHOW_LESS => ("접기", "Show less"),
        RUN_HISTORY_HEADING => ("실행 기록", "Run history"),
        RUN_HISTORY_SUMMARY => ("총 {total}회 · 완료 {completed}회", "{total} runs · {completed} completed"),
        COL_WORKSPACE => ("작업 폴더", "Workspace"),
        COL_TRIGGERED => ("실행 시각", "Triggered"),
        COL_AUTOMATION => ("자동화", "Automation"),
        SUMMARY_SUCCESS_24H => ("성공 · 24시간", "Successful · 24h"),
        SUMMARY_FAILED_24H => ("실패 · 24시간", "Failed · 24h"),
        SUMMARY_SUCCESS_7D => ("성공 · 7일", "Successful · 7d"),
        SUMMARY_FAILED_7D => ("실패 · 7일", "Failed · 7d"),
        FILTER_ALL_STATUSES => ("모든 상태", "All statuses"),
        FILTER_SUCCESSFUL => ("성공", "Successful"),
        FILTER_IN_PROGRESS => ("실행 중", "In progress"),
        FILTER_SKIPPED => ("건너뜀", "Skipped"),
        RUN_DETAILS_BREADCRUMB => ("실행 상세", "Run details"),
        RERUN_BTN => ("다시 실행", "Rerun"),
        MODAL_CREATE_TITLE => ("자동화 만들기", "Create automation"),
        MODAL_EDIT_TITLE => ("자동화 편집", "Edit automation"),
        USE_TEMPLATE => ("템플릿 사용", "Use template"),
        NAME_PLACEHOLDER => ("예: weekday-repo-audit", "e.g. weekday-repo-audit"),
        PROMPT_HINT => ("스킬, 파일 경로 및 /goal 같은 내장 명령을 지원합니다.", "Supports skills, file paths, and built-in commands like /goal."),
        CADENCE_HOURLY => ("매시간", "Hourly"),
        CADENCE_DAILY => ("매일", "Daily"),
        CADENCE_WEEKDAYS => ("평일", "Weekdays"),
        CADENCE_WEEKLY => ("매주", "Weekly"),
        CADENCE_CUSTOM => ("사용자 지정 Cron", "Custom cron"),
        FOOTER_AUTO_NOTE => ("저장하면 일시정지할 때까지 스케줄에 따라 자동 실행됩니다.", "Once saved, runs automatically on schedule until paused."),
        CREATE_BTN => ("만들기", "Create"),
        SAVE_CHANGES_BTN => ("변경사항 저장", "Save Changes"),
        BADGE_ONCE => ("1회", "Once"),
        BADGE_EVENT_ONLY => ("이벤트", "Event"),
        META_TRIGGERS => ("이벤트 트리거", "Event triggers"),
        NEXT_RUN_ON_EVENT => ("이벤트 대기", "On event"),
        NEXT_RUN_ONCE_DEADLINE => ("마감 · {time}", "By {time}"),
        TRIGGERS_NONE => ("없음", "None"),
        ERR_SCHEDULE_ID_EXISTS => ("이미 존재하는 자동화 ID입니다", "schedule ID already exists"),
        ERR_SCHEDULE_NOT_FOUND => ("자동화가 더 이상 존재하지 않습니다", "schedule no longer exists"),
    }
    bots {
        TITLE => ("봇", "Bots"),
        NB_TITLE => ("새 봇", "New bot"),
        NB_SUBTITLE => ("이름과 메모리, 자동화를 갖춘 AI 팀원입니다. 한 컴퓨터의 폴더 하나에서 지냅니다.", "Your AI teammate, with a name, memory and automations. It lives in a folder on one computer."),
        NB_FROM_TEMPLATE => ("{template} 템플릿에서 시작", "From the {template} template"),
        NB_PICTURE => ("사진", "Picture"),
        NB_PREV_PICTURE => ("이전 사진", "Previous picture"),
        NB_NEXT_PICTURE => ("다음 사진", "Next picture"),
        NB_MASCOT_N => ("마스코트 {n}/{total}", "Mascot {n} of {total}"),
        NB_YOUR_IMAGE => ("내 이미지", "Your image"),
        NB_BACKGROUND => ("배경색", "Background color"),
        NB_UPLOAD => ("업로드", "Upload"),
        NB_UPLOAD_REST => (", 끌어 놓기, 붙여넣기로 이미지 넣기", ", drop, or paste an image"),
        NB_IMG_TOO_BIG => ("이미지가 10MB를 넘습니다.", "That image is over 10 MB."),
        NB_IMG_UNREADABLE => ("이 이미지를 읽을 수 없습니다. PNG나 JPEG로 해 보세요.", "Krill can't read that image. Try PNG or JPEG."),
        NB_IMG_TOO_SMALL => ("너무 작습니다. 128px 이상인 이미지를 쓰세요.", "Too small. Use an image at least 128 px."),
        NB_NAME_PLACEHOLDER => ("봇 이름", "Name your bot"),
        NB_PURPOSE_PLACEHOLDER => ("하는 일 (선택)", "Describe its job (optional)"),
        NB_DEFAULT_NAME => ("새 봇", "New bot"),
        NB_RUNS_LINE => ("{host}에서 {agent} 에이전트로 실행", "Runs on {host} with {agent}"),
        NB_CHANGE => ("변경", "Change"),
        NB_NO_AGENTS => ("이 컴퓨터에 쓸 수 있는 채팅 에이전트가 없습니다.", "No chat agents available on this computer."),
        NB_VAL_ADD_NAME => ("이름을 입력하세요", "Add a name"),
        NB_VAL_TOO_LONG => ("너무 깁니다 · {count}/{max}", "Too long · {count}/{max}"),
        NB_VAL_OFFLINE => ("오프라인", "Offline"),
        NB_VAL_UPDATE_KRILL => ("Krill 업데이트 필요", "Update Krill"),
        NB_VAL_BOTS_UNAVAILABLE => ("봇을 사용할 수 없음", "Bots unavailable"),
        NB_VAL_NO_AGENTS_SHORT => ("에이전트 없음", "No agents"),
        NB_VAL_NO_AGENTS_AVAILABLE => ("쓸 수 있는 에이전트가 없습니다", "No agents available"),
        NB_VAL_AGENT_UNAVAILABLE => ("선택한 에이전트를 이 컴퓨터에서 쓸 수 없습니다", "Selected agent is not available on this computer"),
        NB_VAL_PICTURE_LOADING => ("이미지를 불러오는 중…", "Picture loading…"),
        NB_COMPUTER => ("컴퓨터", "Computer"),
        NB_COMPUTER_HINT => ("봇이 실행되는 곳입니다.", "Where the bot runs."),
        NB_HOST_NO_BOTS => ("{host}의 Krill은 봇을 지원하지 않습니다", "Krill on {host} can’t run bots yet"),
        NB_HOST_NO_BOTS_VERSION => ("{host}의 Krill {version}은 봇을 지원하지 않습니다", "Krill {version} on {host} can’t run bots yet"),
        NB_HOST_UNREACHABLE => ("{host}에 연결할 수 없습니다", "Can’t reach {host}"),
        NB_HOST_UPDATE_ACTION => ("업데이트", "Update"),
        NB_AGENT => ("에이전트", "Agent"),
        NB_START_FROM_TEMPLATE => ("템플릿에서 시작", "Start from a template"),
        NB_CREATE => ("봇 만들기", "Create bot"),
        NB_CREATE_SHORT => ("만들기", "Create"),
        NB_CREATING_SHORT => ("만드는 중…", "Creating…"),
        NB_NAME_LABEL => ("이름", "Name"),
        NB_PURPOSE_LABEL => ("정체성", "Identity"),
        NB_IDENTITY_PLACEHOLDER => ("이 봇이 누구이고 무엇을 하는지", "Who it is and what it does"),
        NB_IDENTITY_HELP => ("입력한 설명을 바탕으로 생성 직후 봇이 SOUL.md를 함께 정리합니다.", "Your bot uses this to draft and refine its SOUL.md right after creation."),
        NB_CHANGE_PICTURE => ("사진 바꾸기", "Change picture"),
        NB_IMG_SAVED => ("사진이 업데이트됨", "Picture updated"),
        NB_IMG_UNDO => ("되돌리기", "Undo"),
        NB_IMG_DROP => ("놓아서 이미지 적용", "Drop to use"),
        NB_IMG_DROP_LINE => ("놓으면 이 이미지를 씁니다", "Drop to use this image"),
        NB_UPLOAD_PASTE_OR_DROP => ("직접 업로드, 붙여넣기 또는 끌어 놓기", "or upload, paste or drop your own"),
        NB_PASTE_HINT => (platform_text!("⌘V로 이미지 붙여넣기", "Ctrl+V로 이미지 붙여넣기"), platform_text!("Paste an image with ⌘V", "Paste an image with Ctrl+V")),
        COLOR_CUSTOM => ("사용자 지정 색", "Custom color"),
        COLOR_HEX_PLACEHOLDER => ("#rrggbb", "#rrggbb"),
        COLOR_APPLY => ("적용", "Apply"),
        AVATAR_GEN_FACE => ("사진 만들기", "Generate a picture"),
        AVATAR_GEN_PLACEHOLDER => ("봇의 모습을 설명하세요…", "Describe your bot's look…"),
        AVATAR_GEN_DESCRIBE => ("사진 설명", "Picture description"),
        AVATAR_GEN_GENERATE => ("만들기", "Generate"),
        AVATAR_GEN_GENERATING => ("만드는 중…", "Generating…"),
        AVATAR_GEN_CANCEL => ("취소", "Cancel"),
        AVATAR_GEN_CANCEL_RUNNING => ("만들기 취소", "Cancel generating"),
        AVATAR_GEN_EDIT => ("설명 수정", "Edit description"),
        AVATAR_GEN_WITH_AGENT => ("{agent}(으)로 만들기", "Generate with {agent}"),
        AVATAR_GEN_ERR_REAL_PERSON => ("아바타에는 실존 인물을 그릴 수 없습니다. 캐릭터를 설명해 주세요.", "Avatars can't show real people. Describe a character instead."),
        AVATAR_GEN_ERR_SIGNED_OUT => ("{agent}에 로그인되어 있지 않습니다. 로그인한 뒤 다시 시도하세요.", "{agent} isn't signed in. Sign in to it, then try again."),
        AVATAR_GEN_ERR_USAGE_LIMIT => ("{agent} 사용 한도에 도달했습니다. 나중에 다시 시도하세요.", "{agent} hit its usage limit. Try again later."),
        AVATAR_GEN_ERR_NO_IMAGE => ("{agent}에서 이미지를 만들지 못했습니다. 설명을 다르게 적어 보세요.", "{agent} didn't make an image. Try rewording your description."),
        AVATAR_GEN_ERR_TIMED_OUT => ("{agent} 응답 시간이 초과됐습니다. 다시 시도하세요.", "{agent} took too long. Try again."),
        AVATAR_GEN_ERR_UNAVAILABLE => ("이미지를 만들 수 있는 설치된 에이전트가 없습니다.", "No installed agent can make images."),
        AVATAR_GEN_ERR_FAILED => ("{agent}에서 이미지를 만들지 못했습니다. 다시 시도하세요.", "{agent} couldn't make an image. Try again."),
        NB_WATCHES => ("살피는 대상", "Watches"),
        NB_DOES => ("하는 일", "Does"),
        NB_REPORTS => ("보고 방식", "Reports"),
        NB_TAKES_OVER => ("이어받는 작업 공간", "Takes over"),
        NB_AGENTS_KEEP_RUNNING => ("기존 에이전트는 계속 실행됩니다.", "Their agents keep running."),
        NB_TEMPLATE_SHORT => ("템플릿", "Template"),
        NB_FOLDER_PREVIEW => ("폴더: {path}", "Folder: {path}"),
        NB_USING_CHAT_DEFAULT => ("채팅 기본값을 사용 중입니다. 백그라운드 실행은 에이전트 설정을 따릅니다.", "Using your chat default. Background runs use your Agents setting."),
        NB_USE_CHAT_DEFAULTS => ("채팅 기본값 사용", "Use chat defaults"),
        NB_PERMISSION => ("권한", "Permission"),
        NB_PERMISSION_ASK => ("실행 전 확인", "Ask"),
        NB_PERMISSION_FULL => ("전체 접근", "Full access"),
        NB_PERMISSION_SAME_AS_CHATS => ("채팅 설정과 같게", "Same as chats"),
        NB_EFFORT => ("추론 강도", "Reasoning effort"),
        NB_PROJECT => ("연결된 프로젝트", "Linked project"),
        NB_PROJECT_NONE => ("없음 (자체 폴더)", "None (own folder)"),
        NB_PROJECT_HELP => ("선택 사항입니다. 연결하지 않으면 프로젝트 없이 자체 폴더로 동작합니다.", "Optional. Without one, the bot runs in its own folder."),
        NB_HOST_GROUP_THIS => ("이 컴퓨터", "This computer"),
        NB_HOST_GROUP_SERVERS => ("원격 서버", "Remote servers"),
        NB_HOST_RECONNECT => ("다시 연결", "Reconnect"),
        NB_HOST_RECONNECTING => ("연결 중…", "Reconnecting…"),
        NB_ADD_REMOTE => ("원격 호스트 연결…", "Connect remote host…"),
        NB_NO_HOSTS_MATCH => ("일치하는 컴퓨터가 없습니다", "No computers match"),
        NB_TPL_PART_APPS_ONE => ("앱 1개", "1 app"),
        NB_TPL_PART_APPS_MANY => ("앱 {n}개", "{n} apps"),
        NB_TPL_PART_SKILLS_ONE => ("스킬 1개", "1 skill"),
        NB_TPL_PART_SKILLS_MANY => ("스킬 {n}개", "{n} skills"),
        NB_TPL_PART_SKILLS_PARTIAL => ("스킬 {on}/{total}", "{on} of {total} skills"),
        NB_TPL_PART_ROUTINES_ONE => ("일정 1개", "1 schedule"),
        NB_TPL_PART_ROUTINES_MANY => ("일정 {n}개", "{n} schedules"),
        NB_TPL_PART_EVENTS_ONE => ("자동화 1개", "1 automation"),
        NB_TPL_PART_EVENTS_MANY => ("자동화 {n}개", "{n} automations"),
        NB_TPL_STARTS_OFF => ("꺼진 상태로 시작", "Starts off"),
        NB_TPL_MANUAL_SETUP => ("직접 설정 필요", "Needs setup by you"),
        NB_TPL_PICKS_IN_CHAT => ("첫 대화에서 선택", "Picks in its first chat"),
        NB_TPL_NO_PACKAGES_HOST => ("{host}에서는 템플릿 설명(SOUL)만 적용됩니다.", "On {host}, only the template instructions apply."),
        NB_COMES_WITH => ("함께 들어 있는 것", "Comes with"),
        NB_COMES_WITH_TIP => ("일정은 꺼진 채로 시작합니다. 자동화와 커넥터는 저장소나 채널을 고른 뒤 첫 대화에서 설정합니다.", "Schedules start turned off. Automations and connectors are set up in its first chat, once you pick the repo or channel."),
        NB_ADD_SKILL => ("{skill} 스킬 추가", "Add the {skill} skill"),
        NB_OFF => ("꺼짐", "Off"),
        NB_FIRST_CHAT => ("첫 대화", "First chat"),
        NB_NOT_CONNECTED => ("연결 안 됨", "Not connected"),
        NB_CREATED_NOT_OPENED => ("{name}을(를) 만들었지만 아직 열지 못했습니다.", "{name} was created but could not open yet."),
        SB_COLLAPSE => ("봇 접기", "Collapse Bots"),
        SB_EXPAND => ("봇 펼치기", "Expand Bots"),
        SB_SEARCH => ("봇 검색", "Search bots"),
        SB_CLEAR_SEARCH => ("검색 지우기", "Clear search"),
        SB_NO_MATCHES => ("일치하는 봇이 없습니다", "No matches"),
        SB_NEW_MENU => ("새 봇 또는 그룹", "New bot or group"),
        SB_NEW_BOT => ("새 봇", "New bot"),
        SB_BROWSE_TEMPLATES => ("템플릿 둘러보기", "Browse templates"),
        SB_IMPORT => ("다른 앱에서 가져오기…", "Import from another app…"),
        SB_NEW_GROUP => ("새 그룹", "New group"),
        SB_NEW_FOLDER => ("새 폴더", "New folder"),
        SB_FOLDER_NAME_PLACEHOLDER => ("폴더 이름", "Folder name"),
        SB_CREATE_FOLDER_TITLE => ("새 폴더 만들기", "Create folder"),
        SB_CREATE_FOLDER_BTN => ("만들기", "Create"),
        SB_RENAME_FOLDER => ("폴더 이름 변경", "Rename folder"),
        SB_DELETE_FOLDER => ("폴더 삭제", "Delete folder"),
        SB_DELETE_FOLDER_TITLE => ("{name} 폴더를 삭제할까요?", "Delete {name}?"),
        SB_DELETE_FOLDER_BODY => ("폴더만 삭제되며 안의 봇과 그룹은 그대로 보존됩니다.", "Only the folder is removed. All bots and groups inside remain intact."),
        SB_DELETE_FOLDER_BTN => ("삭제", "Delete"),
        SB_MOVE_TO_FOLDER => ("폴더로 이동", "Move to folder"),
        SB_REMOVE_FROM_FOLDER => ("폴더에서 빼기", "Remove from folder"),
        SB_NO_FOLDERS => ("폴더 없음", "No folders"),
        SB_FOLDER_FOLD => ("{name} 폴더 접기", "Fold {name} folder"),
        SB_FOLDER_UNFOLD => ("{name} 폴더 펼치기", "Unfold {name} folder"),
        SB_FOLDER_EMPTY => ("빈 폴더", "Empty folder"),
        SB_EMPTY_TITLE => ("AI 팀원을 만나 보세요", "Meet your AI teammate"),
        SB_EMPTY_BODY => ("어디서든 물어보세요. 에이전트 여러 개를 돌리고 배운 것을 기억합니다.", "Ask from anywhere. It runs a fleet of agents and remembers what it learns."),
        SB_CREATE_A_BOT => ("봇 만들기", "Create a bot"),
        SB_TEMPLATES => ("템플릿", "Templates"),
        SB_NEEDS_YOU_ONE => ("{n}건 확인 필요", "{n} needs you"),
        SB_NEEDS_YOU_MANY => ("{n}건 확인 필요", "{n} need you"),
        SB_WORKING => ("{n}개 진행 중", "{n} working"),
        SB_HOME_CHAT => ("홈 채팅", "Home Chat"),
        SB_FOLD => ("{name} 접기", "Fold {name}"),
        SB_UNFOLD => ("{name} 펼치기", "Unfold {name}"),
        SB_BOT_SETTINGS => ("봇 설정…", "Bot settings…"),
        SB_PAUSE => ("봇 일시정지", "Pause bot"),
        SB_RESUME => ("봇 재개", "Resume bot"),
        SB_COPY_PATH => ("경로 복사", "Copy Path"),
        SB_DELETE => ("봇 삭제", "Delete bot"),
        SB_DELETE_TITLE => ("{name}을(를) 삭제할까요?", "Delete {name}?"),
        SB_DELETE_BODY => ("폴더는 {path}에 남고, SOUL과 메모리도 그대로 보존됩니다.", "Its folder stays at {path}, with its soul and memory."),
        SB_RENAME => ("이름 변경", "Rename"),
        SB_HIDE_BOT_WORKSPACES => ("봇 워크스페이스 숨기기", "Hide bot workspaces"),
        SB_OPEN => ("열기", "Open"),
        SB_RESTART_SESSION => ("세션 재시작", "Restart session"),
        SB_RENAME_CHAT => ("채팅 이름 변경", "Rename chat"),
        SB_REGENERATE_CHAT_TITLE => ("제목 다시 생성", "Regenerate title"),
        SB_CHAT_TITLE_PLACEHOLDER => ("채팅 제목", "Chat title"),
        SB_DELETE_CHAT => ("채팅 삭제", "Delete chat"),
        SB_MARK_READ => ("읽음으로 표시", "Mark Read"),
        SB_MARK_UNREAD => ("읽지 않음으로 표시", "Mark Unread"),
        SB_COLLAPSE_ALL => ("봇 모두 접기", "Collapse all bots"),
        SB_EXPAND_ALL => ("봇 모두 펼치기", "Expand all bots"),
        SB_PAUSED_MATCHES => ("일시정지한 봇 {n}개 일치", "Paused matches: {n}"),
        SB_SHOW => ("보기", "Show"),
        SB_REPLYING => ("답변 중", "Replying"),
        SB_REPLYING_IN => ("{place}에서 답변 중", "Replying in {place}"),
        SB_WAITING_FOR_YOU => ("답을 기다리는 중", "Waiting for you"),
        SB_WAITING_COUNT => ("{n}개 대기", "{n} waiting"),
        SB_RUNNING_COUNT => ("{n}개 실행 중", "{n} running"),
        SB_SHOW_MORE => ("{n}개 더 보기", "Show {n} more"),
        SB_SHOW_FEWER => ("적게 보기", "Show fewer"),
        SB_KIND_SIDE => ("사이드 채팅", "Side chat"),
        SB_KIND_THREAD => ("외부 스레드", "Thread"),
        SB_FROM_CLOSED_CHAT => ("닫힌 채팅에서", "from closed chat"),
        SB_OPEN_HOME => ("{name}의 홈 열기", "Open {name}’s Home"),
        SB_NEEDS_HEADING_ONE => ("1건에 대응이 필요합니다", "1 thing needs you"),
        SB_NEEDS_HEADING_MANY => ("{n}건에 대응이 필요합니다", "{n} things need you"),
        SB_REVIEW => ("검토", "Review"),
        SB_ASKS_QUESTION => ("답변을 기다리는 중", "Waiting for your answer"),
        SB_WANTS_APPROVAL => ("승인을 요청하는 중", "Wants your approval"),
        SB_ASKED_ACCESS => ("접근 권한을 요청했습니다", "Asked for access"),
        SB_YOUR_CHAT => ("{name} 채팅", "Your chat with {name}"),
        SB_MORE_ASKS => ("요청 {n}건 더 있음", "+{n} more"),
        SB_ITEMS_FLAGGED => ("사용자님을 위해 표시한 항목 {n}개", "Items it flagged for you: {n}"),
        SB_LIMIT_CONTINUES => ("{time}에 계속", "Continues at {time}"),
        SB_LIMIT_HIT => ("한도 도달 · {time}에 초기화", "Hit limit · resets {time}"),
        SB_LIMIT_HIT_NO_TIME => ("한도 도달", "Hit limit"),
        SB_LIMIT_CONTINUES_TIP => ("{time}에 자동으로 계속", "Continues automatically at {time}"),
        SB_LIMIT_HIT_TIP => ("{agent} 사용 한도 도달 · {time}에 초기화", "{agent} hit its usage limit · resets {time}"),
        SBO_TITLE => ("봇 옵션", "Bot options"),
        SBO_TITLE_ACTIVE => ("봇 옵션 (필터 {n}개 켜짐)", "Bot options (filters active: {n})"),
        SBO_SHOW_SECTION => ("표시", "Show"),
        SBO_BOTS => ("봇", "Bots"),
        SBO_ALL_BOTS => ("전체 봇", "All bots"),
        SBO_BOTS_SELECTED_COUNT => ("{n}개 선택", "{n} selected"),
        SBO_SELECT_ALL => ("전체 선택", "Select all"),
        SBO_CLEAR_SELECTION => ("선택 해제", "Clear"),
        SBO_SORT_BY => ("정렬", "Sort by"),
        SBO_SORT_MANUAL => ("수동", "Manual"),
        SBO_SORT_MANUAL_DESC => ("저장된 순서로 표시합니다. 새 봇은 맨 위에 옵니다.", "Shown in saved order. New bots go on top."),
        SBO_SORT_SMART => ("에이전트 활동", "Agent Activity"),
        SBO_SORT_SMART_DESC => ("확인이 필요한 봇, 그다음 최근 활동 순입니다.", "Bots that need you, then most recent activity."),
        SBO_SORT_RECENT => ("최근", "Recent"),
        SBO_SORT_NAME => ("이름", "Name"),
        SBO_FILTERS => ("필터", "Filters"),
        SBO_HIDE_PAUSED => ("일시정지한 봇 숨기기", "Hide paused bots"),
        SBO_HIDE_SLEEPING => ("잠든 워커 숨기기", "Hide sleeping workers"),
        SBO_ALL_HIDDEN => ("모든 봇이 일시정지되어 숨겨졌습니다.", "All bots are paused and hidden."),
        SBO_FILTER_EMPTY => ("필터 조건에 맞는 봇이 없습니다.", "No bots match the current filter."),
        SBO_SHOW_ALL_BOTS => ("전체 보기", "Show all"),
        BP_TABS => ("봇 패널", "Bot panel"),
        BP_HOME => ("홈", "Home"),
        BP_CONNECTORS => ("커넥터", "Connectors"),
        BP_CHATS => ("채팅", "Chats"),
        BP_FILES => ("파일", "Files"),
        BP_IDLE => ("대기 중", "Idle"),
        BP_SHARE_BOT => ("봇 공유…", "Share bot…"),
        BP_REPLYING => ("답하는 중…", "Replying…"),
        BP_WAITING => ("답을 기다리는 중", "Waiting for you"),
        BP_SAY_HI => ("{name}에게 인사해 보세요", "Say hi to {name}"),
        BP_FOLD => ("{name} 접기", "Fold {name}"),
        BP_UNFOLD => ("{name} 펼치기", "Unfold {name}"),
        BP_RUNNING_COUNT => ("{n}개 실행 중", "{n} running"),
        BP_MORE => ("더 보기", "More"),
        BP_SETTINGS_TITLE => ("봇 설정", "Bot settings"),
        SV_SETTINGS => ("설정", "Settings"),
        SV_BACK_SETTINGS => ("설정으로 돌아가기", "Back to Settings"),
        SV_AGENT_GROUP => ("에이전트", "Agent"),
        SV_AGENT_MODEL => ("에이전트와 모델", "Agent and model"),
        SV_DEFAULT_MODEL => ("기본 모델", "Default model"),
        SV_PERMISSIONS => ("권한", "Permissions"),
        SV_COMPUTER => ("컴퓨터", "Computer"),
        SV_ACTIVE => ("활성", "Active"),
        SV_ACTIVE_DESC => ("메시지에 답하고 자동화를 실행합니다", "Answers messages and runs automations"),
        SV_PROJECT_GROUP => ("프로젝트", "Project"),
        SV_LINKED_PROJECT => ("연결된 프로젝트", "Linked project"),
        SV_LINKED_PROJECT_DESC => ("선택 사항입니다. 연결하지 않으면 프로젝트 없이 자체 폴더로 동작합니다.", "Optional. Without one, the bot runs in its own folder."),
        SV_SCHEDULE => ("일정", "Schedule"),
        SV_LOOK_AROUND => ("둘러보기", "Look around"),
        SV_MEMORY_UPKEEP => ("메모리 관리", "Memory upkeep"),
        SV_SCHEDULES => ("예약 작업", "Scheduled tasks"),
        SV_EVERY_MINUTES => ("{n}분마다", "Every {n} minutes"),
        SV_EVERY_HOURS => ("{n}시간마다", "Every {n} hours"),
        SV_EVERY_DAYS => ("{n}일마다", "Every {n} days"),
        SV_WEEKDAYS => ("평일만", "Weekdays only"),
        SV_OFF => ("꺼짐", "Off"),
        SV_SOUL_MEMORY => ("소울과 메모리", "Soul and memory"),
        SV_SOUL => ("소울", "Soul"),
        SV_MEMORY => ("메모리", "Memory"),
        SV_ACCESS => ("접근", "Access"),
        SV_CONNECTORS => ("커넥터", "Connectors"),
        SV_WHO_CAN_ASK => ("물어볼 수 있는 사람", "Who can ask"),
        SV_ONLY_YOU => ("나만", "Only you"),
        SV_PEOPLE => ("{n}명", "{n} people"),
        SV_TOOLS => ("도구", "Tools"),
        SV_SKILLS => ("스킬", "Skills"),
        SV_NONE => ("없음", "None"),
        SV_COUNT => ("{n}개", "{n} total"),
        SV_SHARING => ("공유", "Sharing"),
        SV_SHARING_DESC => ("내보내기와 가져오기", "Export and import"),
        SV_SHARE => ("공유", "Share"),
        SV_NOTIFICATIONS => ("알림", "Notifications"),
        SV_NOTIFY_PERMISSION => ("승인 필요", "Needs permission"),
        SV_NOTIFY_PERMISSION_DESC => ("봇이나 워커가 승인을 기다릴 때", "When the bot or a worker needs your approval."),
        SV_NOTIFY_COMPLETE => ("작업 완료", "Task complete"),
        SV_NOTIFY_COMPLETE_DESC => ("스레드, 자동화, 워커가 끝났을 때", "When a thread, automation or worker finishes."),
        SV_NOTIFY_FAILED => ("끝내지 못함", "Could not finish"),
        SV_NOTIFY_FAILED_DESC => ("실행이 실패하거나 중단됐을 때", "When a run fails or stops."),
        SV_AGENT_DESC => ("봇 대화와 자동화에 씁니다. 에이전트나 모델, 추론 강도를 바꿔도 기존 대화 기록은 그대로 유지됩니다.", "Used for bot conversations and automations. Changing the agent, model, or effort keeps your existing chat history in place."),
        BOT_QUEUE_FOLLOW_UPS => ("봇 작업 중 추가 메시지 대기열에 넣기", "Queue follow-ups while a bot works"),
        BOT_QUEUE_FOLLOW_UPS_DESC => ("봇이 작업을 마칠 때까지 기다렸다가 보냅니다. 끄면 다음 단계에서 바로 반영합니다.", "Wait until the bot finishes. When off, it reads follow-ups at its next step."),
        SV_PERMISSIONS_FOOT => ("새 세션의 시작 권한입니다. 그 밖의 일은 세션에서 묻습니다.", "The starting permission for new sessions. Anything beyond it asks in the session."),
        SV_ORCHESTRATE_BOTS => ("총괄 봇", "Orchestrator bot"),
        SV_ORCHESTRATE_BOTS_DESC => ("다른 봇에게 작업을 위임하고 대화를 조회할 수 있게 합니다.", "Allow delegating tasks to other bots and reading their chats."),
        SV_ORCHESTRATE_BOTS_FOOT => ("총괄 봇으로 지정하면 채팅창에서 @로 다른 봇을 멘션하고 위임 작업을 보낼 수 있습니다.", "When enabled, this bot can mention other bots with @ in chat and delegate tasks to them."),
        SV_THIS_COMPUTER => ("이 컴퓨터", "This computer"),
        SV_PAIRED_SERVER => ("페어링된 서버 · 이 봇의 채팅, 도구, 자동화를 실행합니다", "Paired server · runs this bot’s chats, tools and automations"),
        SV_FOLDER => ("폴더", "Folder"),
        SV_COPY_PATH => ("경로 복사", "Copy path"),
        SV_PATH_COPIED => ("경로를 복사했습니다", "Path copied"),
        SV_COMPUTER_FOOT => ("커넥터, 도구, 파일은 이 컴퓨터에 있습니다.", "Its connectors, tools and files live on this computer."),
        SV_COMPUTER_HOST_FOOT => ("커넥터, 도구, 파일은 {host}에 있습니다.", "Its connectors, tools and files live on {host}."),
        SV_LOOK_SHORT_4H => ("4시간", "4h"),
        SV_LOOK_SHORT_2H => ("2시간", "2h"),
        SV_LOOK_SHORT_TWICE => ("하루 두 번", "Twice a day"),
        SV_LOOK_SHORT_MORNINGS => ("매일 아침", "Mornings"),
        SV_LOOK_EVERY_4H => ("4시간마다, 오전 8시부터 오후 8시까지", "Every 4 hours, 8 AM to 8 PM"),
        SV_LOOK_EVERY_2H => ("2시간마다, 오전 8시부터 오후 8시까지", "Every 2 hours, 8 AM to 8 PM"),
        SV_LOOK_EVERY_TWICE => ("하루 두 번, 오전 8시와 오후 1시", "Twice a day, 8 AM and 1 PM"),
        SV_LOOK_EVERY_MORNINGS => ("매일 아침 8시", "Each morning at 8 AM"),
        SV_LOOK_ON_DESC => ("연결된 앱과 프로젝트를 읽고 다음 할 일을 제안합니다. 읽기만 하며 글을 올리거나 파일을 바꾸지 않습니다.", "Reads connected apps and projects to suggest next steps. Read-only; it can’t post or change files."),
        SV_HOW_OFTEN => ("얼마나 자주", "How often"),
        SV_LOOK_FOCUS => ("찾을 것", "Look for"),
        SV_LOOK_FOCUS_PLACEHOLDER => ("나를 기다리는 PR, #eng 질문, 이번 주 마감 이슈", "PRs waiting on me, questions in #eng, issues due this week"),
        SV_LOOK_FOCUS_DESC => ("선택 사항입니다. 비워 두면 나를 기다리는 모든 것을 찾습니다.", "Optional. Leave empty to look for anything waiting on you."),
        SV_LAST_LOOKED => ("마지막 둘러보기", "Last looked"),
        SV_LOOK_NOT_YET => ("아직 없습니다. 첫 둘러보기는 다음 예정 시각에 옵니다.", "Not yet. The first look comes at the next set time."),
        SV_LOOK_SUGGESTIONS => ("제안 {n}개", "Suggestions: {n}"),
        SV_WHILE_RUNNING => ("이 컴퓨터에서 Krill이 실행 중이어야 합니다.", "Krill must be running on this computer."),
        SV_LOOK_NOW => ("지금 둘러보기", "Look now"),
        SV_LOOKING => ("둘러보는 중…", "Looking…"),
        SV_TIDY_SHORT_NIGHT => ("매일 밤", "Nightly"),
        SV_TIDY_SHORT_WEEK => ("주간", "Weekly"),
        SV_TIDY_EVERY_NIGHT => ("매일 새벽 3시 이후", "Each night after 3 AM"),
        SV_TIDY_EVERY_WEEK => ("일주일에 한 번, 새벽 3시 이후", "Once a week, after 3 AM"),
        SV_TIDY_NIGHT_LINE => ("매일 새벽 3시 이후, 또는 이 컴퓨터가 깨어난 후", "Each night after 3 AM, or once this computer is awake"),
        SV_TIDY_WEEK_LINE => ("일주일에 한 번 새벽 3시 이후, 또는 이 컴퓨터가 깨어난 후", "Once a week after 3 AM, or once this computer is awake"),
        SV_LAST_TIDIED_WHEN => ("마지막 정리 {when}", "last tidied {when}"),
        SV_TIDY_TURNED_OFF => ("정리가 10번 연속 실패해 꺼졌습니다.", "Turned off after 10 tidy-ups in a row failed."),
        SV_TIDY_ON_DESC => ("반복된 줄을 합치고 오래된 줄을 memory/archive 파일로 옮깁니다. 메모리 파일만 바꾸며 글을 올리거나 프로젝트를 건드리지 않습니다.", "Merges repeats and moves old lines to a memory/archive file. Changes memory files only; it can’t post or touch projects."),
        SV_TIDY_EVERY_DESC => ("그 시간에 이 컴퓨터가 잠자기 상태이면 깨어난 후 실행됩니다.", "If this computer is asleep then, it runs once it is awake."),
        SV_LAST_TIDIED => ("마지막 정리", "Last tidied"),
        SV_TIDY_CHANGES => ("변경 {n}개", "Changes: {n}"),
        SV_TIDY_REVIEW => ("검토", "Review"),
        SV_TIDY_NEVER => ("아직 없습니다. 첫 정리는 다음 새벽 3시 이후에 옵니다.", "Not yet. The first comes after the next 3 AM."),
        SV_TIDY_NOW => ("지금 정리", "Tidy now"),
        SV_TIDYING => ("정리하는 중…", "Tidying…"),
        SV_TIDY_REVIEW_TITLE_NIGHT => ("어젯밤 정리", "Last night’s tidy-up"),
        SV_TIDY_REVIEW_TITLE => ("마지막 정리", "Last tidy-up"),
        SV_TIDY_TIDIED => ("정리함", "Tidied"),
        SV_TIDY_MERGED => ("반복된 줄 {n}개를 합쳤습니다", "Merged repeated lines: {n}"),
        SV_TIDY_MOVED => ("오래된 줄 {n}개를 memory/{file}로 옮겼습니다", "Moved old lines to memory/{file}: {n}"),
        SV_TIDY_UNDONE => ("되돌렸습니다: MEMORY.md가 이 정리 전으로 돌아갔습니다.", "Undone: MEMORY.md is back as it was before this tidy-up."),
        SV_TIDY_UNDO_NOTE => ("되돌리기는 MEMORY.md를 이 정리 전으로 한 번에 돌립니다. 아카이브에 옮긴 사본은 남습니다.", "Undo puts MEMORY.md back as it was before this tidy-up, all at once. The copies in the archive stay."),
        SV_TIDY_UNDO_ALL => ("정리 되돌리기", "Undo tidy-up"),
        SV_TIDY_OPEN_HISTORY => ("기록 열기", "Open history"),
        SV_TIDY_DONE => ("완료", "Done"),
        SV_ITEMS => ("항목", "Items"),
        SV_STALE_SHORT => ("오래됨 기준", "Stale after"),
        SV_STALE_TITLE => ("항목을 오래됨으로 표시하는 기간", "Mark items stale after"),
        SV_STALE_DAYS => ("{days}일", "{days} days"),
        SV_STALE_NEVER => ("안 함", "Never"),
        SV_MEMORY_FILES => ("파일 {n}개", "Files: {n}"),
        SV_YOU_AND_OTHERS => ("나 외 {n}명", "You and {n} more"),
        SV_REQUESTS => ("요청 {n}개", "Requests: {n}"),
        SV_SAVING => ("저장하는 중…", "Saving…"),
        SV_UNSAVED => ("저장 안 됨", "Unsaved"),
        SV_SAVED => ("저장됨", "Saved"),
        SV_SAVE => ("저장", "Save"),
        SV_EDIT => ("편집", "Edit"),
        SV_FORGET => ("잊기", "Forget"),
        SV_REMOVE => ("제거", "Remove"),
        SV_SOUL_READ => ("읽기", "Read"),
        SV_SOUL_EDIT => ("편집", "Edit"),
        SV_SOUL_STATS => ("{lines}줄 · {words}단어", "Lines: {lines} · Words: {words}"),
        SV_SOUL_HINT => ("두 번 클릭해 편집", "Double-click to edit"),
        SV_MEMORY_FACTS => ("아는 것", "What it knows"),
        SV_MEMORY_HISTORY => ("기록", "History"),
        SV_MEMORY_ADD_PLACEHOLDER => ("새로 기억할 것…", "Remember something new…"),
        SV_MEMORY_FILE => ("MEMORY.md", "MEMORY.md"),
        SV_MEMORY_LINES => ("{n} / {cap}줄", "{n} / {cap} lines"),
        SV_MEMORY_EMPTY => ("저장된 사실이 아직 없습니다.", "No facts saved yet."),
        SV_MEMORY_SOURCE => ("{source}에서", "From {source}"),
        SV_TODAY => ("오늘", "Today"),
        SV_SHORT_DATE => ("{mon} {d}일", "{mon} {d}"),
        SV_MONTHS => ("1월,2월,3월,4월,5월,6월,7월,8월,9월,10월,11월,12월", "Jan,Feb,Mar,Apr,May,Jun,Jul,Aug,Sep,Oct,Nov,Dec"),
        SV_YESTERDAY => ("어제", "Yesterday"),
        SV_HIST_EMPTY => ("아직 변경이 없습니다.", "No changes yet."),
        SV_HIST_UNDO => ("되돌리기", "Undo"),
        SV_HIST_TIDIED => ("{n}줄을 정리했습니다", "Tidied lines: {n}"),
        SV_HIST_ADDED => ("추가: {fact}", "Added: {fact}"),
        SV_HIST_EDITED => ("편집: {fact}", "Edited: {fact}"),
        SV_HIST_FORGOT => ("잊음: {fact}", "Forgot: {fact}"),
        SV_HIST_ADDED_MANY => ("{n}줄을 추가했습니다", "Added {n} lines"),
        SV_HIST_FORGOT_MANY => ("{n}줄을 잊었습니다", "Forgot {n} lines"),
        SV_HIST_CHANGED_MANY => ("{n}줄을 바꿨습니다", "Changed {n} lines"),
        SV_HIST_BY_TIDY => ("정리 · 되돌리면 이 정리의 MEMORY.md 변경이 모두 돌아갑니다", "Tidy-up · Undo puts back all of its MEMORY.md changes"),
        SV_HIST_BY_UNDO => ("되돌리기", "Undo"),
        SV_HIST_BY_OWNER => ("나, 설정에서", "You, in Settings"),
        SV_HIST_BY_CHAT => ("채팅", "A chat"),
        SV_HIST_SECRET => ("{author} · 시크릿이 있어 되돌릴 수 없습니다", "{author} · Can’t be undone: it held a secret"),
        SV_TOPIC_FILES => ("주제 파일", "Topic files"),
        SV_TOPIC_FILE => ("memory/{topic}.md", "memory/{topic}.md"),
        SV_TOOLS_ADD => ("도구 추가", "Add a tool"),
        SV_WHO_HEADING => ("{name}에게 물어볼 수 있는 사람", "Who can ask {name}"),
        SV_WHO_SUMMARY_ONLY => ("나만 {name}에게 물어볼 수 있습니다.", "Only you can ask {name}."),
        SV_WHO_SUMMARY_ONE => ("나와 {person}이(가) {name}에게 물어볼 수 있습니다.", "You and {person} can ask {name}."),
        SV_WHO_SUMMARY_SOME => ("나, {people}, {last}이(가) {name}에게 물어볼 수 있습니다.", "You, {people} and {last} can ask {name}."),
        SV_WHO_SUMMARY_MANY => ("나 외 {n}명이 {name}에게 물어볼 수 있습니다.", "You and {n} other people can ask {name}."),
        SV_WHO_CONTROL_NONE => ("추가한 사람은 {name}을(를) 통해 이 컴퓨터에서 나를 대신해 명령을 실행하고, 파일을 열거나 바꾸고, 연결된 내 계정을 쓸 수 있습니다.", "Anyone you add can use {name} to work on this computer as you: run commands, open and change files, and use your connected accounts."),
        SV_WHO_CONTROL_MANY => ("이들은 {name}을(를) 통해 이 컴퓨터에서 나를 대신해 명령을 실행하고, 파일을 열거나 바꾸고, 연결된 내 계정을 쓸 수 있습니다.", "They can use {name} to work on this computer as you: run commands, open and change files, and use your connected accounts."),
        SV_WHO_YOU => ("나", "You"),
        SV_WHO_OWNER => ("소유자", "Owner"),
        SV_WHO_ADVICE => ("공유하기 전에", "Before you share"),
        SV_WHO_FIX_ONLY_ME => ("{name}을(를) 나만 쓰기", "Keep {name} to yourself"),
        SV_WHO_FIX_ONLY_ME_DETAIL => ("여기에 추가한 사람을 지웁니다.", "Removes the people you added here."),
        SV_WHO_FIX_ONLY_ME_ACTION => ("나만 남기기", "Keep only me"),
        SV_WHO_FIX_ASK => ("새 대화를 승인 요청으로 시작", "Start new conversations in Ask for approval"),
        SV_WHO_FIX_ASK_DETAIL => ("{name}이(가) 더 많은 작업 전에 묻습니다. 요청한 사람이 승인할 수 있습니다. 이미 열린 대화는 권한을 유지합니다.", "{name} asks before more of its work. Whoever asked can still approve. Conversations already open keep their permission."),
        SV_WHO_FIX_ASK_ACTION => ("전환", "Switch"),
        SV_TOPIC_BYTES => ("{n}바이트", "{n} B"),
        SV_NO_CONNECTORS => ("아직 커넥터가 없습니다", "No connectors yet"),
        SV_NO_CONNECTORS_DESC => ("Slack, Telegram, Discord 등을 연결하면 사람들이 {name}에게 물어볼 수 있습니다.", "Connect Slack, Telegram, Discord and more so people can ask {name}."),
        SV_SKILLS_DESC => ("이 봇을 만들 때 고른 스킬입니다. 봇 폴더의 skills에 있습니다.", "The skills picked when this bot was made. They live in its folder’s skills."),
        SV_SHARE_FILE => ("파일로 공유", "Share as a file"),
        SV_SHARE_FILE_DESC => ("파일을 받은 누구나 사본을 만들 수 있습니다.", "Anyone with the file can make a copy."),
        SV_SHARE_BOT => ("봇 공유…", "Share bot…"),
        SV_IMPORT_FILE => ("파일에서 봇 가져오기…", "Import a bot from a file…"),
        SV_LOOK_EVERY_DESC => ("한 번 둘러볼 때마다 짧은 채팅처럼 {agent} 플랜을 사용합니다.", "Each look uses your {agent} plan, like a short chat."),
        SV_SKILLS_OWN => ("{name}의 자체 스킬", "{name}’s own skills"),
        SV_SKILLS_NONE_DESC => ("아직 이 봇에 추가된 스킬이 없습니다. 봇 폴더의 skills 디렉터리에 스킬을 두면 다음 채팅부터 불러옵니다.", "No skills in this bot yet. Add skills to its folder’s skills directory and they load in the next chat."),
        SV_SHARING_OFF => ("꺼짐", "Off"),
        SV_RENAME_HINT => ("이름 편집", "Rename bot"),
        SV_CHANGE_PICTURE => ("사진 변경", "Change picture"),
        SV_OPEN_CHAT_WITH_BOT => ("{bot} 대화 열기", "Open chat with {bot}"),
        TPL_COMES_WITH_INFO => ("템플릿으로 봇을 만들 때 함께 포함되는 스킬, 일정, 이벤트, 커넥터입니다.", "Skills, schedules, events and connectors included when you create a bot from this template."),
        BP_SEARCH_CHATS => ("채팅 검색", "Search chats"),
        BP_NEW_CHAT => ("새 채팅", "New chat"),
        BP_NO_CHATS => ("아직 채팅이 없습니다.", "No chats yet."),
        BP_NO_CHAT_MATCH => ("맞는 채팅이 없습니다.", "No chats match."),
        BP_DELETE => ("봇 삭제…", "Delete bot…"),
        TPL_TITLE => ("봇 템플릿", "Bot templates"),
        TPL_NEEDS_SETUP => ("설정 필요", "Needs setup"),
        TPL_BLANK => ("빈 봇", "Blank bot"),
        TPL_CLOSE => ("닫기", "Close"),
        TPL_SEARCH => ("템플릿 검색", "Search templates"),
        TPL_USE => ("사용", "Use"),
        TPL_USE_NAMED => ("{name} 사용", "Use {name}"),
        TPL_USE_TEMPLATE => ("템플릿 사용…", "Use template…"),
        TPL_IN_ITS_CHAT => ("{name}의 채팅", "{name} in its chat"),
        TPL_FIRST => ("처음 하는 일", "What it does first"),
        TPL_NO_MATCH => ("“{query}”에 맞는 템플릿이 없습니다", "No templates match “{query}”"),
        TPL_NO_MATCH_HINT => ("빈 봇을 만들고 첫 대화에서 무엇을 할지 알려 주세요.", "Start a blank bot and tell it what it’s for in its first chat."),
        TPL_BLANK_FOR => ("“{query}”용 빈 봇", "Blank bot for “{query}”"),
        TPL_BY_KRILL => ("{category} · Krill 기본 템플릿", "{category} · by Krill"),
        SUBTITLE => ("자율 에이전트, 인박스, 메모리, 커넥터, MCP 도구를 한곳에서 관리합니다.", "Manage autonomous bots, inbox items, memory, connectors, and MCP tools."),
        CLOSE => ("닫기", "Close"),
        REFRESH => ("새로고침", "Refresh"),
        LOADING => ("봇 정보를 불러오는 중…", "Loading bots…"),
        RETRY => ("다시 시도", "Retry"),
        UNSUPPORTED_TITLE => ("이 컴퓨터의 Krill은 봇을 지원하지 않습니다", "Krill on this computer does not support bots"),
        UNSUPPORTED_DESC => ("{host}의 Krill {version}은 봇 기능이 들어가기 전 버전입니다. 그 컴퓨터의 Krill을 업데이트하면 쓸 수 있습니다.", "{host} runs Krill {version}, which predates bots. Update Krill on that computer to use them."),
        UNSUPPORTED_DESC_NO_VERSION => ("{host}의 Krill은 봇 기능이 들어가기 전 버전입니다. 그 컴퓨터의 Krill을 업데이트하면 쓸 수 있습니다.", "{host} runs a Krill version that predates bots. Update Krill on that computer to use them."),
        UNSUPPORTED_OPEN_UPDATE => ("원격 설정에서 업데이트", "Update in Remote settings"),
        SAVE => ("저장", "Save"),
        SAVED => ("저장했습니다.", "Saved."),
        CANCEL => ("취소", "Cancel"),
        BACK => ("뒤로", "Back"),
        SEARCH_PLACEHOLDER => ("봇 또는 템플릿 검색…", "Search bots or templates…"),
        DAEMON_UNAVAILABLE => ("봇 서비스를 사용하려면 Krill 데몬이 실행 중이어야 합니다.", "Krill daemon must be running to manage bots."),
        CHAT_RESUME_FAILED => ("봇 채팅을 재개하지 못했습니다.", "Could not resume the bot chat."),
        NEW_BOT => ("+ 새 봇", "+ New Bot"),
        IMPORT => ("가져오기", "Import"),
        NO_BOTS_TITLE => ("아직 만든 봇이 없습니다", "No bots yet"),
        NO_BOTS_DESC => ("24개 기본 템플릿으로 바로 시작하거나 커스텀 봇을 만들고, 기존 Orca·OpenClaw·Hermes·OpenBot 봇을 가져올 수 있습니다.", "Start from 24 built-in templates, build a custom bot, or import bots from Orca, OpenClaw, Hermes, or OpenBot."),
        CREATE_FIRST_BOT => ("첫 봇 만들기", "Create your first bot"),
        NEEDS_YOU_BADGE => ("확인 {n}", "{n} needs you"),
        PENDING_ACCESS_BADGE => ("승인 대기 {n}", "{n} access"),
        PAUSED_BADGE => ("일시정지", "Paused"),
        ACTIVE_BADGE => ("활성", "Active"),
        OPEN_CHAT => ("채팅 열기", "Open Chat"),
        OPENING_CHAT => ("여는 중…", "Opening…"),
        EXPORT_ZIP => ("내보내기 (.zip)", "Export .zip"),
        DELETE_BOT => ("삭제", "Delete"),
        DELETE_BOT_CONFIRM => ("다시 눌러 삭제", "Click again to delete"),
        PAUSE_BOT => ("일시정지", "Pause"),
        RESUME_BOT => ("재개", "Resume"),
        TAB_ITEMS => ("항목 인박스", "Items Inbox"),
        TAB_SOUL_MEMORY => ("소울 · 메모리", "Soul & Memory"),
        TAB_CONNECTORS => ("커넥터 · 접근", "Connectors & Access"),
        TAB_TOOLS_SHARING => ("도구 · 공유", "Tools & Sharing"),
        CREATE_DESC => ("이름과 기억, 자동화를 가진 AI 동료입니다. 정한 폴더에서 일합니다.", "Your AI teammate, with a name, memory and automations. It works in the folder you pick."),
        MODEL_DEFAULT => ("기본값", "Default"),
        MODELS_LOADING => ("모델 목록을 불러오는 중…", "Loading models…"),
        TEMPLATES_HEADING => ("기본 템플릿 ({n})", "Built-in templates ({n})"),
        CAT_ALL => ("전체", "All"),
        CAT_CODING => ("코딩", "Coding"),
        CAT_RELEASES => ("릴리스", "Releases"),
        CAT_SUPPORT => ("지원", "Support"),
        CAT_PLANNING => ("기획", "Planning"),
        CAT_OPS => ("운영", "Ops"),
        CAT_PERSONAL => ("개인", "Personal"),
        USE_TEMPLATE => ("선택", "Select"),
        FIELD_NAME => ("봇 이름", "Bot name"),
        FIELD_NAME_PLACEHOLDER => ("봇 이름을 정하세요", "Name your bot"),
        FIELD_DESCRIPTION => ("설명", "Description"),
        FIELD_DESCRIPTION_PLACEHOLDER => ("하는 일을 적으세요 (선택)", "Describe its job (optional)"),
        FIELD_EMOJI => ("이모지", "Emoji"),
        FIELD_EMOJI_PLACEHOLDER => ("예: 🤖", "e.g. 🤖"),
        FIELD_MODEL => ("모델", "Model"),
        FIELD_MODEL_PLACEHOLDER => ("모델 ID, 예: claude-opus-5-5", "Model id, e.g. claude-opus-5-5"),
        FIELD_WORKSPACE => ("작업 폴더", "Workspace folder"),
        FIELD_WORKSPACE_PLACEHOLDER => ("비워 두면 봇 전용 폴더를 씁니다", "Blank uses the bot's own folder"),
        CHOOSE_FOLDER => ("폴더 선택", "Choose folder"),
        CREATING => ("만드는 중…", "Creating…"),
        ERR_EMPTY_NAME => ("봇 이름을 입력하세요.", "Enter a bot name."),
        FILTER_ALL => ("전체", "All"),
        FILTER_NEEDS_YOU => ("확인 필요", "Needs You"),
        FILTER_WORKING => ("진행 중", "Working"),
        FILTER_WAITING => ("대기 중", "Waiting"),
        FILTER_PLANNED => ("예정", "Planned"),
        FILTER_DONE => ("완료", "Done"),
        FILTER_CANCELED => ("취소됨", "Canceled"),
        NEW_ITEM_TITLE_PLACEHOLDER => ("새 작업이나 결정 사항 제목…", "New item title…"),
        NEW_ITEM_DESC_PLACEHOLDER => ("세부 맥락이나 완료 조건 (선택)…", "Details or done-means (optional)…"),
        ADD_ITEM_BTN => ("항목 추가", "Add Item"),
        ITEMS_EMPTY => ("표시할 항목이 없습니다.", "No items to show."),
        HM_STATUS_PLANNED => ("예정", "Planned"),
        HM_STATUS_WORKING => ("진행 중", "In progress"),
        HM_STATUS_WAITING => ("대기 중", "Waiting"),
        HM_STATUS_NEEDS_YOU => ("확인 필요", "Needs you"),
        HM_STATUS_DONE => ("완료", "Done"),
        HM_STATUS_CANCELED => ("취소됨", "Canceled"),
        HM_GROUP_SNOOZED => ("미룸", "Snoozed"),
        HM_GROUP_STALE => ("오래됨", "Stale"),
        HM_GROUP_CLOSED => ("닫힘", "Closed"),
        HM_SHOW_MORE => ("{n}개 더 보기", "Show {n} more"),
        HM_EMPTY_TITLE => ("아직 항목이 없습니다", "No items yet"),
        HM_EMPTY_BODY => ("{bot}이(가) 일을 맡으면 무엇을 하고 있는지, 무엇이 필요한지와 함께 여기에 나타납니다.", "When {bot} takes on something for you, it shows up here with what it is doing and what it needs from you."),
        HM_ALL_CLEAR => ("확인할 항목이 없습니다", "Nothing needs you"),
        HM_NOTHING_NEEDS_YOU => ("확인할 항목이 없습니다.", "Nothing needs you."),
        HM_NOTHING_WORKING => ("진행 중인 항목이 없습니다.", "Nothing is in progress."),
        HM_NOTHING_WAITING => ("대기 중인 항목이 없습니다.", "Nothing is waiting."),
        HM_CLEAR_FILTERS => ("필터 지우기", "Clear filters"),
        HM_FILTER_LABEL => ("항목 필터", "Filter items"),
        HM_FILTER_NEEDS_YOU => ("확인 필요만", "Needs you only"),
        HM_FILTER_WORKING => ("진행 중만", "In progress only"),
        HM_FILTER_WAITING => ("대기 중만", "Waiting only"),
        HM_REMOVE_FILTER => ("{name} 필터 지우기", "Remove filter {name}"),
        HM_DONE => ("완료", "Done"),
        HM_SNOOZE => ("미루기", "Snooze"),
        HM_MORE => ("더 보기", "More"),
        HM_CANCEL_ITEM => ("취소", "Cancel"),
        HM_CANCELED_ITEM => ("취소됨", "Canceled"),
        HM_WAITING_ITEM => ("대기 중…", "Waiting…"),
        HM_SNOOZE_LATER => ("오늘 나중에", "Later today"),
        HM_SNOOZE_IN_HOURS => ("{n}시간 뒤", "In {n} hours"),
        HM_SNOOZE_TOMORROW => ("내일", "Tomorrow"),
        HM_SNOOZE_MONDAY => ("월요일", "Monday"),
        HM_SNOOZED_UNTIL => ("{when}까지 미룸", "Snoozed until {when}"),
        HM_UNSNOOZE => ("미루기 해제", "Unsnooze"),
        HM_ROW_UNTIL => ("{when}까지", "until {when}"),
        HM_ITEM_SUB => ("항목 {n}", "Item {n}"),
        HM_ACTIVITY => ("활동", "Activity"),
        HM_DONE_MEANS => ("완료 조건", "Done means"),
        HM_NO_COMMENTS => ("아직 댓글이 없습니다.", "No comments yet."),
        HM_TYPE_ANSWER => ("직접 답하기", "Type your answer"),
        HM_RECOMMENDED => ("추천", "Recommended"),
        HM_COMMENT => ("댓글", "Comment"),
        HM_DONE_NOTE => ("완료:", "Done:"),
        HM_CANCELED_NOTE => ("취소:", "Canceled:"),
        HM_SHOW_MORE_TEXT => ("더 보기", "Show more"),
        HM_SHOW_LESS => ("접기", "Show less"),
        HM_YOU => ("나", "You"),
        HM_ACT_MADE => ("이 항목을 추가함", "added this item"),
        HM_ACT_EDITED => ("내용을 수정함", "edited this"),
        HM_ACT_LINKED => ("링크를 연결함", "linked"),
        HM_ACT_CLOSED => ("완료로 표시함", "marked this done"),
        HM_ACT_CANCELED => ("취소함", "canceled this"),
        HM_ACT_MOVED => ("상태를 바꿈:", "moved this to"),
        HM_ACT_SNOOZED => ("{when}까지 미룸", "snoozed this until {when}"),
        HM_ACT_SNOOZED_BARE => ("미룸", "snoozed this"),
        HM_ACT_UNSNOOZED => ("미루기를 해제함", "unsnoozed this"),
        HM_AUTOMATIONS => ("자동화", "Automations"),
        HM_TIDY_MEMORY => ("메모리 정리", "Tidy memory"),
        HM_SUGGESTIONS => ("제안", "Suggestions"),
        HM_PAUSED => ("일시정지됨", "Paused"),
        HM_AUTOMATIONS_EMPTY => ("{name}에게 채팅으로 일정에 맞춰, 또는 어떤 일이 생겼을 때 실행할 일을 부탁하세요.", "Ask {name} in chat to run something on a schedule or when something happens."),
        STATUS_PLANNED => ("예정", "Planned"),
        STATUS_WORKING => ("진행 중", "Working"),
        STATUS_WAITING => ("대기 중", "Waiting"),
        STATUS_NEEDS_YOU => ("확인 필요", "Needs You"),
        STATUS_DONE => ("완료", "Done"),
        STATUS_CANCELED => ("취소됨", "Canceled"),
        ACT_MARK_DONE => ("완료", "Done"),
        ACT_MARK_WORKING => ("진행 중", "Working"),
        ACT_MARK_NEEDS_YOU => ("확인 필요", "Needs You"),
        ACT_CANCEL_ITEM => ("취소", "Cancel"),
        ACT_SNOOZE_1H => ("1시간 미루기", "Snooze 1h"),
        ACT_SNOOZE_24H => ("24시간 미루기", "Snooze 24h"),
        ACT_UNSNOOZE => ("미루기 해제", "Unsnooze"),
        SNOOZED_BADGE => ("미룸", "Snoozed"),
        DONE_MEANS_LABEL => ("완료 기준: {text}", "Done means: {text}"),
        COMMENT_PLACEHOLDER => ("댓글 남기기…", "Add a comment…"),
        ADD_COMMENT_BTN => ("댓글 추가", "Comment"),
        COMMENTS_COUNT => ("활동 {n}건", "Activity: {n}"),
        LINKS_LABEL => ("링크", "Links"),
        LINK_PR => ("PR", "PR"),
        LINK_DISPATCH => ("디스패치", "Dispatch"),
        LINK_URL => ("URL", "URL"),
        LINK_FILE => ("파일", "File"),
        ADD_LINK_BTN => ("링크 추가", "Add Link"),
        LINK_TARGET_PLACEHOLDER => ("링크 대상 (URL, PR 번호, 파일 경로)…", "Link target (URL, PR ref, file path)…"),
        SOUL_SECTION => ("SOUL.md", "SOUL.md"),
        SOUL_DESC => ("봇의 정체성, 작업 방식, 금지 규칙을 정의합니다.", "Defines who this bot is, how it works, and what it must never do."),
        SOUL_PLACEHOLDER => ("SOUL.md 내용을 입력하세요…", "Write SOUL.md instructions…"),
        SAVE_SOUL_BTN => ("SOUL.md 저장", "Save SOUL.md"),
        SOUL_SAVED => ("SOUL.md를 저장했습니다.", "Saved SOUL.md."),
        MEMORY_SECTION => ("MEMORY.md", "MEMORY.md"),
        MEMORY_DESC => ("한 줄에 하나의 사실만 기록합니다. 기존 사실을 삭제하려면 아래 사실 목록에서 '잊기'를 사용하세요.", "One fact per line. To remove an existing fact, use Forget in the fact list below."),
        MEMORY_PLACEHOLDER => ("MEMORY.md 내용…", "MEMORY.md content…"),
        SAVE_MEMORY_BTN => ("MEMORY.md 저장", "Save MEMORY.md"),
        MEMORY_SAVED => ("MEMORY.md를 저장했습니다.", "Saved MEMORY.md."),
        MEMORY_LINE_COUNT => ("{lines} / {cap}줄", "{lines} / {cap} lines"),
        MEMORY_DELETION_VIOLATION => ("기존 메모리 사실 {n}개가 삭제되어 저장이 차단되었습니다. 의도한 삭제라면 아래 목록에서 '잊기'를 누르세요: {facts}", "Blocked silent deletion of {n} existing fact(s) from MEMORY.md. Use Forget below to remove facts explicitly: {facts}"),
        MEMORY_RESTORED_NOTICE => ("삭제된 사실 {n}개가 보호 규칙으로 복원되었습니다.", "Restored {n} protected fact(s) in MEMORY.md."),
        MEMORY_FACTS_HEADING => ("기록된 메모리 사실 ({n})", "Parsed memory facts ({n})"),
        MEMORY_FACTS_EMPTY => ("아직 기록된 사실이 없습니다.", "No memory facts recorded yet."),
        FORGET_BTN => ("잊기", "Forget"),
        FORGET_CONFIRM => ("정말 잊기", "Confirm forget"),
        FORGET_DONE => ("메모리에서 사실을 삭제했습니다.", "Removed fact from memory."),
        TIDY_SECTION => ("메모리 관리", "Memory upkeep"),
        TIDY_DESC => ("중복 사실을 정리하고 줄 수 상한 이내로 정돈합니다.", "Deduplicates facts and compacts MEMORY.md within the line cap."),
        RUN_TIDY_BTN => ("메모리 정리 실행", "Run Memory Tidy-up"),
        TIDY_RUNNING => ("정리 중…", "Tidying…"),
        TIDY_RESULT => ("메모리 정리 완료 (변경 {changes}건): {summary}", "Memory tidy-up complete ({changes} change(s)): {summary}"),
        LOOK_AROUND_SECTION => ("둘러보기", "Look around"),
        LOOK_AROUND_DESC => ("최근 항목과 작업 공간을 살펴 다음으로 챙길 제안을 찾습니다.", "Scans recent items and workspace state for proactive next-step suggestions."),
        RUN_LOOK_AROUND_BTN => ("둘러보기 실행", "Run Look Around"),
        LOOK_AROUND_RUNNING => ("둘러보는 중…", "Scanning…"),
        SUGGESTIONS_HEADING => ("제안 ({n})", "Suggestions ({n})"),
        SUGGESTIONS_EMPTY => ("아직 생성된 제안이 없습니다. '둘러보기 실행'을 눌러 확인하세요.", "No suggestions yet. Click Run Look Around to scan for next steps."),
        SUGGESTION_WHY => ("이유: {text}", "Why: {text}"),
        SUGGESTION_ASK => ("제안: {text}", "Ask: {text}"),
        SUGGESTION_TRACK_BTN => ("항목으로 추가", "Track as Item"),
        CONNECTORS_HEADING => ("외부 커넥터 및 접근 제어", "External Connectors & Access"),
        RELOAD_CONNECTORS_BTN => ("커넥터 다시 불러오기", "Reload Connectors"),
        SYNC_NOW_BTN => ("지금 동기화", "Sync Now"),
        CONNECTOR_RELOADED => ("커넥터를 다시 불러왔습니다.", "Reloaded connectors."),
        SYNC_TRIGGERED => ("동기화를 실행했습니다.", "Sync triggered."),
        HEALTH_DISABLED => ("비활성", "Disabled"),
        HEALTH_DISCONNECTED => ("연결 끊김", "Disconnected"),
        HEALTH_CONNECTING => ("연결 중", "Connecting"),
        HEALTH_CONNECTED => ("연결됨", "Connected"),
        HEALTH_ERROR => ("오류", "Error"),
        ENABLE_LABEL => ("활성화", "Enabled"),
        SAVE_CONNECTOR_BTN => ("커넥터 설정 저장", "Save Connector Settings"),
        CONNECTOR_SAVED => ("커넥터 설정을 저장했습니다.", "Saved connector settings."),
        SECRET_PLACEHOLDER => (
            platform_text!("새 비밀값 입력 (키체인 저장)…", "새 비밀값 입력 (안전 저장소에 보관)…"),
            platform_text!("Enter new secret (stored in Keychain)…", "Enter new secret (stored in credential vault)…"),
        ),
        SAVE_SECRET_BTN => ("시크릿 저장", "Save Secret"),
        CLEAR_SECRET_BTN => ("시크릿 삭제", "Clear Secret"),
        SECRET_SAVED => ("시크릿을 안전하게 저장했습니다.", "Secret saved securely."),
        SECRET_DELETED => ("시크릿을 삭제했습니다.", "Secret removed."),
        SECRET_CONFIGURED => ("설정됨", "Configured"),
        SECRET_NOT_SET => ("미설정", "Not set"),
        ACTS_FOR_LABEL => ("권한 대상", "Acts for"),
        ACTS_FOR_OWNER => ("소유자만", "Owner"),
        ACTS_FOR_ANYONE => ("누구나", "Anyone"),
        ACTS_FOR_MEMBER => ("특정 멤버", "Member"),
        ACTS_FOR_MEMBER_PLACEHOLDER => ("멤버 ID…", "Member ID…"),
        ALLOWED_USERS_LABEL => ("허용 사용자 ID (쉼표 구분)", "Allowed user IDs (comma-separated)"),
        ALLOWED_CHANNELS_LABEL => ("허용 채널 ID (쉼표 구분)", "Allowed channel IDs (comma-separated)"),
        ALLOWED_CHATS_LABEL => ("허용 채팅 ID (쉼표 구분 숫자)", "Allowed chat IDs (comma-separated integers)"),
        ALLOWED_GUILDS_LABEL => ("허용 서버 ID (쉼표 구분)", "Allowed guild IDs (comma-separated)"),
        POLL_INTERVAL_LABEL => ("폴링 주기 (초)", "Poll interval (seconds)"),
        CONN_TELEGRAM => ("Telegram", "Telegram"),
        CONN_TELEGRAM_DESC => ("Telegram Bot API 롱폴링으로 직접 연결합니다.", "Connects directly via Telegram Bot API long-polling."),
        TELEGRAM_TOKEN_LABEL => ("봇 토큰", "Bot token"),
        TELEGRAM_CHATS_PLACEHOLDER => ("예: 123456789, -100987654", "e.g. 123456789, -100987654"),
        TELEGRAM_USERS_PLACEHOLDER => ("예: 123456789", "e.g. 123456789"),
        CONN_SLACK => ("Slack Socket Mode", "Slack Socket Mode"),
        CONN_SLACK_DESC => ("클라우드 서버 없이 로컬 Slack Socket Mode로 직접 연결합니다.", "Connects locally via Slack Socket Mode with zero cloud server."),
        SLACK_APP_TOKEN_LABEL => ("App-Level 토큰 (xapp-…)", "App-Level token (xapp-…)"),
        SLACK_BOT_TOKEN_LABEL => ("Bot 토큰 (xoxb-…)", "Bot token (xoxb-…)"),
        SLACK_MIRROR_LABEL => ("데스크톱 대화 미러링", "Mirror desktop chats"),
        SLACK_COPY_MANIFEST_BTN => ("Slack App Manifest YAML 복사", "Copy Slack App Manifest YAML"),
        SLACK_MANIFEST_COPIED => ("Slack App Manifest YAML을 클립보드에 복사했습니다.", "Copied Slack App Manifest YAML to clipboard."),
        CONN_DISCORD => ("Discord Gateway", "Discord Gateway"),
        CONN_DISCORD_DESC => ("Discord Gateway WebSocket으로 직접 연결합니다.", "Connects directly via Discord Gateway WebSocket."),
        DISCORD_TOKEN_LABEL => ("Discord 봇 토큰", "Discord bot token"),
        DISCORD_GUILDS_PLACEHOLDER => ("예: 123456789012345678", "e.g. 123456789012345678"),
        CONN_GOOGLE => ("Google Workspace (BYO OAuth)", "Google Workspace (BYO OAuth)"),
        CONN_GOOGLE_DESC => ("사용자 자체 Desktop OAuth 클라이언트로 로컬 60초 폴링을 실행합니다.", "Runs 100% locally with your own Desktop OAuth JSON and 60s polling."),
        GOOGLE_OAUTH_JSON_LABEL => ("OAuth 클라이언트 JSON", "OAuth client JSON"),
        GOOGLE_START_OAUTH_BTN => ("Google OAuth 시작", "Start Google OAuth"),
        GOOGLE_OAUTH_OPENED => ("브라우저에서 Google OAuth 인증을 열었습니다.", "Opened Google OAuth consent in your browser."),
        COMPOSIO_OAUTH_OPENED => ("브라우저에서 Composio 인증을 열었습니다.", "Opened Composio authorization in your browser."),
        SESSION_NUMBER => ("세션 #{id}", "Session #{id}"),
        SHORT_AGE_NOW => ("방금", "now"),
        SHORT_AGE_MIN => ("{n}분", "{n}m"),
        SHORT_AGE_HOUR => ("{n}시간", "{n}h"),
        SHORT_AGE_DAY => ("{n}일", "{n}d"),
        GRP_ELAPSED_SEC => ("{s}초", "{s}s"),
        GRP_ELAPSED_MIN_SEC => ("{m}분 {s}초", "{m}m {s}s"),
        GRP_QUESTION_OPEN_HINT => ("에이전트가 자유 답변을 기다리고 있습니다. 채팅을 열어 답장하세요.", "Waiting for a reply. Open the chat to answer."),
        GRP_TARGETS_PAUSED_HINT => ("대상 봇이 일시정지 상태여서 응답하지 않았습니다.", "Target bots are paused, so nobody replied."),
        GOOGLE_SERVICES_LABEL => ("활성화할 Google 서비스", "Google services"),
        GOOGLE_SVC_GMAIL => ("Gmail", "Gmail"),
        GOOGLE_SVC_CALENDAR => ("Calendar", "Calendar"),
        GOOGLE_SVC_DRIVE => ("Drive", "Drive"),
        GOOGLE_SVC_DOCS => ("Docs", "Docs"),
        GOOGLE_SVC_SHEETS => ("Sheets", "Sheets"),
        GOOGLE_SVC_CONTACTS => ("Contacts", "Contacts"),
        CONN_GITHUB => ("GitHub", "GitHub"),
        CONN_GITHUB_DESC => ("PR·이슈·CI 상태를 로컬에서 주기적으로 동기화합니다.", "Polls pull requests, issues, and CI status locally."),
        GITHUB_TOKEN_LABEL => ("GitHub 토큰", "GitHub token"),
        GITHUB_USE_GH_CLI_LABEL => ("gh CLI 인증 사용", "Use gh CLI authentication"),
        GITHUB_REPOS_LABEL => ("대상 저장소 (owner/repo, 쉼표 구분)", "Repositories (owner/repo, comma-separated)"),
        GITHUB_REPOS_PLACEHOLDER => ("예: acme/app, acme/infra", "e.g. acme/app, acme/infra"),
        CONN_LINEAR => ("Linear", "Linear"),
        CONN_LINEAR_DESC => ("Linear GraphQL API로 담당·멘션 이슈를 동기화합니다.", "Polls assigned and mentioned issues via Linear GraphQL API."),
        LINEAR_API_KEY_LABEL => ("Linear API 키", "Linear API key"),
        LINEAR_TEAMS_LABEL => ("팀 키 (쉼표 구분)", "Team keys (comma-separated)"),
        LINEAR_TEAMS_PLACEHOLDER => ("예: ENG, OPS", "e.g. ENG, OPS"),
        CONN_COMPOSIO => ("Composio (BYO)", "Composio (BYO)"),
        CONN_COMPOSIO_DESC => ("사용자 Composio API 키로 24개 큐레이션 앱을 로컬 릴레이에 연결합니다.", "Connects 24 curated apps locally using your own Composio API key."),
        COMPOSIO_API_KEY_LABEL => ("Composio API 키", "Composio API key"),
        COMPOSIO_APPS_LABEL => ("큐레이션 앱 ({selected}/{total})", "Curated apps ({selected}/{total})"),
        ACCESS_REQUESTS_HEADING => ("대기 중인 접근 요청 ({n})", "Pending Access Requests ({n})"),
        ACCESS_REQUESTS_EMPTY => ("승인 대기 중인 외부 접근 요청이 없습니다.", "No pending external access requests."),
        ACCESS_APPROVE_BTN => ("승인", "Approve"),
        ACCESS_DECLINE_BTN => ("거절", "Decline"),
        ACCESS_PENDING => ("대기 중", "Pending"),
        ACCESS_APPROVED => ("승인됨", "Approved"),
        ACCESS_DECLINED => ("거절됨", "Declined"),
        TOOL_RELAY_HEADING => ("BotToolRelay 로컬 릴레이 상태", "BotToolRelay Loopback Status"),
        TOOL_RELAY_DESC => ("자격증명은 루프백 릴레이가 주입하며 에이전트 프로세스에는 원시 시크릿을 노출하지 않습니다.", "Injects credentials locally on loopback so raw secrets never reach the agent."),
        TOOL_RELAY_RUNNING => ("실행 중", "Running"),
        TOOL_RELAY_STOPPED => ("유휴 (지연 시작)", "Idle (lazy)"),
        TOOL_RELAY_TOOLS_COUNT => ("연결된 MCP 서버 {n}개", "{n} connected MCP server(s)"),
        TOOL_RELAY_REFRESH_BTN => ("상태 확인", "Check Status"),
        CURATED_MCP_HEADING => ("큐레이션 MCP 앱 ({enabled}/{total})", "Curated MCP Apps ({enabled}/{total})"),
        CURATED_MCP_DESC => ("13개 공식 MCP 서버를 원클릭으로 켜고 인증 정보를 연결하세요.", "Toggle any of the 13 curated MCP servers and configure credentials."),
        MCP_AUTH_OAUTH => ("OAuth", "OAuth"),
        MCP_AUTH_BEARER => ("토큰 헤더", "Bearer Header"),
        MCP_AUTH_NONE => ("공개", "Public"),
        MCP_DOCS_BTN => ("문서", "Docs"),
        MCP_SECRET_PLACEHOLDER => ("인증 토큰 / API 키 입력…", "Enter auth token / API key…"),
        CUSTOM_MCP_HEADING => ("커스텀 MCP 엔드포인트", "Custom MCP Endpoints"),
        CUSTOM_MCP_NAME_PLACEHOLDER => ("서버 이름 (예: Internal Docs)", "Server name (e.g. Internal Docs)"),
        CUSTOM_MCP_URL_PLACEHOLDER => ("엔드포인트 URL (https://…)", "Endpoint URL (https://…)"),
        CUSTOM_MCP_HEADER_PLACEHOLDER => ("인증 헤더명 (선택, 예: Authorization)", "Auth header name (optional, e.g. Authorization)"),
        CUSTOM_MCP_ADD_BTN => ("엔드포인트 추가", "Add Endpoint"),
        CUSTOM_MCP_REMOVE_BTN => ("제거", "Remove"),
        CUSTOM_MCP_EMPTY => ("추가된 커스텀 MCP 엔드포인트가 없습니다.", "No custom MCP endpoints configured."),
        SHARING_HEADING => ("공유 및 마이그레이션", "Sharing & Migration"),
        SHARING_DESC => ("시크릿이 제거된 .zip 패키지로 봇을 공유하거나 다른 도구에서 가져옵니다.", "Export sanitized .zip packages (without secrets) or import bots from other apps."),
        EXPORT_INCLUDE_MEMORY => ("내보내기에 MEMORY.md 포함", "Include MEMORY.md in export"),
        EXPORT_BOT_BTN => ("봇 내보내기 (.zip)", "Export Bot (.zip)"),
        EXPORT_SUCCESS => ("봇 패키지를 저장했습니다: {path}", "Exported bot package to: {path}"),
        IMPORT_TITLE => ("봇 가져오기", "Import Bots"),
        IMPORT_DESC => (".zip 봇 패키지를 가져오거나 Orca, OpenClaw, Hermes, OpenBot에 저장된 로컬 봇을 검색해 마이그레이션하세요.", "Import a .zip bot package or scan local bots from Orca, OpenClaw, Hermes, and OpenBot."),
        IMPORT_ZIP_BTN => (".zip 파일 선택해 가져오기", "Import from .zip file"),
        IMPORT_ZIP_TOO_LARGE => (".zip 파일이 최대 크기({max} KiB)를 초과합니다.", "Zip archive exceeds the {max} KiB limit."),
        IMPORT_EXTERNAL_TITLE => ("외부 앱에서 가져오기", "Import from External Apps"),
        IMPORT_SOURCE_ALL => ("전체 앱", "All apps"),
        IMPORT_SOURCE_ORCA => ("Orca", "Orca"),
        IMPORT_SOURCE_OPENCLAW => ("OpenClaw", "OpenClaw"),
        IMPORT_SOURCE_HERMES => ("Hermes", "Hermes"),
        IMPORT_SOURCE_OPENBOT => ("OpenBot", "OpenBot"),
        SCAN_EXTERNAL_BTN => ("로컬 봇 스캔", "Scan Local Bots"),
        IMPORT_ALL_BTN => ("발견된 봇 가져오기", "Import Discovered Bots"),
        IMPORT_EMPTY => ("아직 발견된 외부 봇이 없습니다. '로컬 봇 스캔'을 눌러 확인하세요.", "No external bots found yet. Click Scan Local Bots to search."),
        IMPORT_SCAN_FOUND => ("외부 봇 {n}개를 찾았습니다.", "Found {n} external bot(s)."),
        IMPORT_SUCCESS => ("봇 {n}개를 가져왔습니다.", "Imported {n} bot(s)."),
        RUNTIME_CLAUDE => ("Claude Code", "Claude Code"),
        RUNTIME_CODEX => ("Codex", "Codex"),
        RUNTIME_AGY => ("Antigravity", "Antigravity"),
        RUNTIME_OPENCODE => ("OpenCode", "OpenCode"),
        RUNTIME_CURSOR => ("Cursor", "Cursor"),
        RUNTIME_PI => ("Pi", "Pi"),
        RUNTIME_GROK => ("Grok", "Grok"),
        RUNTIME_OMP => ("OMP", "OMP"),
        OPEN_URL_BTN => ("열기", "Open"),
        GROUP_CHATS_HEADING => ("그룹 채팅", "Group Chats"),
        NEW_GROUP_BTN => ("+ 새 그룹", "+ New Group"),
        NO_GROUPS_EMPTY => ("아직 그룹 채팅이 없습니다.", "No group chats yet."),
        TAB_SETTINGS => ("설정", "Settings"),
        OPEN_CHAT_PAUSED_TOOLTIP => ("봇이 일시정지되어 있습니다. 먼저 재개하세요.", "Bot is paused. Resume it first to open a chat."),
        CHATS_HEADING => ("활성 채팅 세션 ({n})", "Chat Sessions ({n})"),
        CHATS_EMPTY => ("진행 중인 채팅 세션이 없습니다. '채팅 열기'로 시작하세요.", "No chat sessions yet. Click Open Chat to start."),
        CHAT_SESSION_LIVE => ("실행 중", "Live"),
        CHAT_SESSION_READY => ("준비됨", "Ready"),
        CHAT_SESSION_STOPPED => ("종료됨", "Stopped"),
        CHAT_SESSION_WORKING => ("진행 중", "Working"),
        CHAT_STAGED_BADGE => ("다음 턴: {target}", "Next turn: {target}"),
        CHAT_FOCUS_BTN => ("열기", "Focus"),
        CHAT_RESET_BTN => ("새 스레드", "Reset Chat"),
        CHAT_STOP_BTN => ("중지", "Stop"),
        CHAT_RESTART_BTN => ("세션 재시작", "Restart session"),
        CHAT_APPLY_RESTART_BTN => ("세션 재시작하여 적용", "Apply & restart session"),
        CHAT_SESSION_RESTARTED => ("변경한 모델·추론 설정으로 세션을 재시작했습니다.", "Session restarted with updated model/effort."),
        CHAT_RETRY_KICKOFF_BTN => ("첫 인사 재시도", "Retry Kickoff"),
        CHAT_RUN_AGAIN_BTN => ("다시 실행", "Run Again"),
        CHAT_TAKEOVER_BTN => ("작업공간 인수", "Take Over"),
        CHAT_TOGGLE_BTN => ("채팅 ({n})", "Chats ({n})"),
        DIRTY_UNSAVED_BADGE => ("미저장 변경", "Unsaved changes"),
        DIRTY_LEAVE_TITLE => ("저장하지 않은 변경이 있습니다", "Unsaved changes"),
        DIRTY_LEAVE_DESC => ("SOUL.md 또는 MEMORY.md 수정 내용을 저장하지 않고 다른 봇으로 이동할까요?", "Discard unsaved SOUL.md or MEMORY.md edits and switch bots?"),
        DIRTY_DISCARD_BTN => ("변경 버리고 이동", "Discard & Switch"),
        SWITCH_BOT_LABEL => ("봇 전환", "Select bot"),
        HOST_SWITCH_LABEL => ("대상 호스트: {host}", "Host: {host}"),
        HOST_LOCAL => ("내 Mac", "My Mac"),
        ERR_INVALID_SLUG => ("슬러그는 소문자·숫자·하이픈·밑줄(최대 48자)만 사용할 수 있습니다.", "Slug must use lowercase letters, numbers, hyphens, or underscores (max 48 chars)."),
        FIELD_EFFORT => ("추론 강도", "Reasoning effort"),
        EFFORT_DEFAULT => ("기본", "Default"),
        EFFORT_LOW => ("낮음", "Low"),
        EFFORT_MEDIUM => ("중간", "Medium"),
        EFFORT_HIGH => ("높음", "High"),
        EFFORT_XHIGH => ("매우 높음", "Extra high"),
        EFFORT_MAX => ("최대", "Max"),
        FIELD_PERMISSION => ("권한 모드", "Permission mode"),
        PERMISSION_MANUAL => ("승인 요청", "Ask for approval"),
        PERMISSION_YOLO => ("전체 접근", "Full access"),
        ERR_UNEXPECTED_DAEMON_RESPONSE => ("데몬에서 예상치 못한 응답을 받았습니다.", "Unexpected response from daemon."),
        ERR_INVALID_OAUTH_URL => ("유효하지 않은 OAuth URL입니다.", "Invalid OAuth URL."),
        ERR_OAUTH_JSON_TOO_LARGE => ("OAuth JSON 파일은 1 MiB 이하만 사용할 수 있습니다.", "OAuth JSON file must be 1 MiB or smaller."),
        ERR_INVALID_POLL_SECS => ("폴링 간격은 1 이상의 초 단위 정수여야 합니다.", "Poll interval must be a positive number of seconds."),
        ERR_INVALID_NUMERIC_IDS => ("숫자 ID를 쉼표로 구분해 입력하세요.", "Enter numeric IDs separated by commas."),
        ERR_WAIT_REASON_INVALID => ("대기 사유는 한 줄, 최대 {max}자까지 입력할 수 있습니다.", "Waiting reason must be a single line up to {max} characters."),
        TOPIC_LOADING => ("주제를 불러오는 중…", "Loading topic…"),
        TOPIC_LOAD_FAILED => ("주제를 불러오지 못했습니다.", "Failed to load topic."),
        GRP_SINGLE_NAME_REQUIRED => ("봇 1개 그룹은 이름을 입력해야 합니다.", "Enter a name for a 1-bot group."),
        OAUTH_STATUS_CONNECTED => ("연결됨", "Connected"),
        OAUTH_STATUS_PENDING => ("인증 대기 중", "Pending"),
        OAUTH_STATUS_EXPIRED => ("만료됨", "Expired"),
        OAUTH_STATUS_ERROR => ("오류", "Error"),
        OAUTH_STATUS_DISCONNECTED => ("연결 안 됨", "Not connected"),
        ACCESS_REQUESTS_PENDING_BANNER => ("대기 중인 접근 요청 {n}건", "Pending access requests: {n}"),
        SETTINGS_IDENTITY_HEADING => ("정체성 · 아바타", "Identity & Avatar"),
        SETTINGS_RUNTIME_HEADING => ("런타임 · 모델 · 작업공간", "Runtime, Model & Workspace"),
        SETTINGS_AVATAR_LABEL => ("아바타 이미지", "Avatar image"),
        SETTINGS_UPLOAD_AVATAR_BTN => ("사진 업로드", "Upload picture"),
        SETTINGS_CLEAR_AVATAR_BTN => ("아바타 제거", "Clear Avatar"),
        SETTINGS_AVATAR_COLOR_LABEL => ("배지 색상", "Accent color"),
        SETTINGS_NOTIFICATIONS_HEADING => ("알림 설정", "Notifications"),
        NOTIFY_NEEDS_PERMISSION => ("승인 요청 시 알림", "Notify when permission is needed"),
        NOTIFY_TASK_COMPLETE => ("작업 완료 시 알림", "Notify on task completion"),
        NOTIFY_COULD_NOT_FINISH => ("실패·중단 시 알림", "Notify when a run could not finish"),
        SETTINGS_SCHEDULES_HEADING => ("반복 크론 스케줄 ({n})", "Recurring Schedules ({n})"),
        SCHEDULE_NAME_PLACEHOLDER => ("스케줄 이름 (예: 아침 브리핑)", "Schedule name (e.g. Morning Digest)"),
        SCHEDULE_CRON_PLACEHOLDER => ("크론 표현식 (예: 0 9 * * 1-5)", "Cron expression (e.g. 0 9 * * 1-5)"),
        SCHEDULE_PROMPT_PLACEHOLDER => ("실행할 프롬프트…", "Prompt to run on schedule…"),
        SCHEDULE_ADD_BTN => ("스케줄 추가", "Add Schedule"),
        SCHEDULE_EMPTY => ("등록된 스케줄이 없습니다.", "No schedules configured yet."),
        SETTINGS_SAVE_BTN => ("설정 저장", "Save Settings"),
        SETTINGS_AVATAR_TOO_LARGE => ("PNG 파일은 512 KiB 이하만 업로드할 수 있습니다.", "PNG avatar must be 512 KiB or smaller."),
        SETTINGS_AVATAR_INVALID_PNG => ("올바른 PNG 이미지 파일이 아닙니다.", "Selected file is not a valid PNG image."),
        ERR_EMPTY_SCHEDULE => ("스케줄 이름·크론·프롬프트를 모두 입력하세요.", "Enter schedule name, cron expression, and prompt."),
        GROUP_NAME_PLACEHOLDER => ("그룹 이름 (예: 릴리스 팀)", "Group name (e.g. Release Crew)"),
        GROUP_DESC_PLACEHOLDER => ("그룹 설명 (선택)…", "Group description (optional)…"),
        GROUP_MEMBERS_LABEL => ("참여 봇 선택", "Select member bots"),
        GROUP_CREATE_BTN => ("그룹 생성", "Create Group"),
        GROUP_UPDATE_BTN => ("그룹 저장", "Save Group"),
        GROUP_DELETE_BTN => ("그룹 삭제", "Delete Group"),
        GROUP_MOVE_UP => ("위로", "Up"),
        GROUP_MOVE_DOWN => ("아래로", "Down"),
        GROUP_THREADS_HEADING => ("스레드", "Threads"),
        GROUP_NEW_THREAD_PLACEHOLDER => ("새 스레드 제목 (선택)…", "New thread title (optional)…"),
        GROUP_NEW_THREAD_BTN => ("+ 새 스레드", "+ New Thread"),
        GROUP_REPLY_MODE_LABEL => ("응답 대상", "Reply mode"),
        GROUP_MODE_MENTIONS => ("@멘션", "@Mentions"),
        GROUP_MODE_ALL => ("모든 봇", "All bots"),
        GROUP_MODE_SELECTED => ("선택됨", "Selected"),
        GROUP_MESSAGE_PLACEHOLDER => ("메시지 입력 (@봇이름으로 멘션, Enter 전송)…", "Send a message (@bot to mention, Enter to send)…"),
        GROUP_SEND_BTN => ("보내기", "Send"),
        GROUP_STOP_BTN => ("실행 중지", "Stop"),
        GROUP_RUNNING_BADGE => ("봇 응답 중…", "Running…"),
        GROUP_MESSAGES_EMPTY => ("대화가 아직 없습니다. 아래에서 메시지를 보내세요.", "No messages yet. Start the conversation below."),
        ERR_GROUP_MEMBERS => ("최소 1개 이상의 봇 멤버를 선택하세요.", "Select at least one member bot."),
        MEMORY_HISTORY_HEADING => ("메모리 변경 이력 ({n})", "Memory History ({n})"),
        MEMORY_HISTORY_EMPTY => ("기록된 메모리 변경 이력이 없습니다.", "No memory change history yet."),
        MEMORY_UNDO_BTN => ("되돌리기", "Undo"),
        MEMORY_UNDONE_BADGE => ("되돌려짐", "Undone"),
        FACT_EDIT_BTN => ("수정", "Edit"),
        FACT_SAVE_BTN => ("적용", "Apply"),
        MEMORY_TIDY_AUTO_LABEL => ("자동 메모리 정리", "Automatic tidy-up"),
        MEMORY_TIDY_INTERVAL_LABEL => ("정리 주기", "Tidy interval"),
        MEMORY_TIDY_UNDO_BTN => ("마지막 정리 되돌리기", "Undo Last Tidy"),
        MEMORY_TIDY_STATUS_FAILS => ("연속 실패 {n}회", "{n} consecutive failure(s)"),
        MEMORY_TOPICS_HEADING => ("주제별 메모리 파일 ({n})", "Memory Topics ({n})"),
        MEMORY_TOPICS_EMPTY => ("주제 파일(memory/<topic>.md)이 아직 없습니다.", "No memory topic files yet."),
        MEMORY_TOPIC_NAME_PLACEHOLDER => ("새 주제 이름 (예: preferences)", "New topic slug (e.g. preferences)"),
        MEMORY_TOPIC_CONTENT_PLACEHOLDER => ("주제 메모리 내용 (markdown)…", "Topic markdown content…"),
        MEMORY_TOPIC_SAVE_BTN => ("주제 저장", "Save Topic"),
        LOOK_AROUND_ENABLED_LABEL => ("주기적 주변 살펴보기", "Scheduled Look Around"),
        LOOK_AROUND_WEEKDAYS_LABEL => ("평일만 실행", "Weekdays only"),
        LOOK_AROUND_FOCUS_PLACEHOLDER => ("집중해서 살필 영역 (선택)…", "Focus area (optional)…"),
        LOOK_AROUND_SAVE_BTN => ("둘러보기 설정 저장", "Save Look Around"),
        SUGGESTION_START_BTN => ("바로 실행", "Start"),
        SUGGESTION_DISMISS_BTN => ("무시", "Dismiss"),
        DECISION_ANSWER_PLACEHOLDER => ("직접 답변 입력…", "Type custom answer…"),
        DECISION_SUBMIT_BTN => ("답변 제출", "Submit Answer"),
        DECISION_RECOMMENDED => ("추천", "Recommended"),
        ITEM_EDIT_BTN => ("수정", "Edit"),
        ITEM_EDIT_TITLE_PLACEHOLDER => ("제목…", "Title…"),
        ITEM_EDIT_DESC_PLACEHOLDER => ("설명…", "Description…"),
        ITEM_EDIT_DONE_PLACEHOLDER => ("완료 기준…", "Done means…"),
        ITEM_CLOSE_NOTE_PLACEHOLDER => ("완료/취소 메모 (선택)…", "Close note (optional)…"),
        ITEM_TIMELINE_SHOW_ALL => ("활동 모두 보기 ({n}건)", "Show all activity ({n})"),
        ITEM_TIMELINE_COLLAPSE => ("최근 4건만 보기", "Collapse timeline"),
        ITEM_MARK_READ_BTN => ("확인 완료 표시", "Mark Opened"),
        ERR_EMPTY_FIELD => ("내용을 입력하세요.", "Enter a non-empty value."),
        TEST_CONNECTOR_BTN => ("연결 테스트", "Test Connection"),
        TEST_CONNECTOR_OK => ("연결 성공: {detail}", "Connected: {detail}"),
        TEST_CONNECTOR_FAIL => ("연결 실패: {detail}", "Test failed: {detail}"),
        LAST_SYNC_LABEL => ("최근 동기화: {ts}", "Last sync: {ts}"),
        CONNECTOR_ACCOUNT_LABEL => ("계정: {name}", "Account: {name}"),
        ACCESS_SCOPE_BOT => ("현재 봇", "This bot"),
        ACCESS_SCOPE_ALL => ("전체 봇", "All bots"),
        PAIRING_CODE_PLACEHOLDER => ("페어링 코드 입력…", "Enter pairing code…"),
        REDEEM_PAIRING_BTN => ("코드 승인", "Redeem Code"),
        GOOGLE_PICK_JSON_BTN => ("OAuth JSON 선택", "Choose OAuth JSON"),
        GOOGLE_CONNECTED_BADGE => ("토큰 연결됨", "Token connected"),
        DEFAULT_TRACKER_LABEL => ("기본 트래커 봇으로 지정", "Default tracker bot"),
        DEFAULT_TRACKER_ACTIVE => ("기본 봇", "Default bot"),
        COMPOSIO_CONNECT_BTN => ("연결", "Connect"),
        COMPOSIO_DISCONNECT_BTN => ("해제", "Disconnect"),
        COMPOSIO_CONNECTIONS_HEADING => ("연결된 앱 계정 ({n})", "Connected accounts ({n})"),
        ROLLBACK_NOTICE => ("설정 저장에 실패해 새 시크릿을 되돌렸습니다: {err}", "Rolled back saved secret after config failure: {err}"),
        MCP_OAUTH_START_BTN => ("브라우저 로그인", "Sign in via Browser"),
        MCP_OAUTH_CHECK_BTN => ("상태 확인", "Check Auth"),
        MCP_OAUTH_CANCEL_BTN => ("취소", "Cancel Auth"),
        MCP_OAUTH_STATUS => ("OAuth 상태: {status}", "OAuth: {status}"),
        CUSTOM_MCP_KIND_HTTP => ("HTTP URL", "HTTP URL"),
        CUSTOM_MCP_KIND_STDIO => ("Stdio 명령", "Stdio command"),
        CUSTOM_MCP_CMD_PLACEHOLDER => ("실행 명령 (예: npx -y @modelcontextprotocol/server-filesystem .)", "Command (e.g. npx -y @mcp/server …)"),
        MCP_TOOL_CONNECTED => ("{n}개 도구", "{n} tool(s)"),
        IMPORT_NAME_OVERRIDE_PLACEHOLDER => ("가져올 봇 이름 덮어쓰기 (선택)", "Name override (optional)"),
        IMPORT_SLUG_OVERRIDE_PLACEHOLDER => ("가져올 슬러그 덮어쓰기 (선택)", "Slug override (optional)"),
        IMPORT_AGENT_OVERRIDE_PLACEHOLDER => ("런타임 덮어쓰기 (선택, 예: claude)", "Runtime override (optional, e.g. claude)"),
        IMPORT_PATH_PLACEHOLDER => ("스캔 폴더 지정 (비워 두면 기본 위치)", "Custom scan folder (optional)"),
        IMPORT_SELECTED_BTN => ("선택한 봇 가져오기 ({n})", "Import Selected ({n})") ,
        IMPORT_TOGGLE_ALL => ("전체 선택/해제", "Toggle All"),
        GRP_NEW_TITLE => ("새 그룹", "New group"),
        GRP_MANAGE_MEMBERS => ("멤버 관리", "Manage members"),
        GRP_MANAGE_MEMBERS_MENU => ("멤버 관리…", "Manage members…"),
        GRP_SHARED_ROOM_DESC => ("그룹 안의 봇들이 한 방을 공유합니다.", "Bots in a group share one room."),
        GRP_NAME_PLACEHOLDER => ("그룹 이름 입력", "Name your group"),
        GRP_NAME_TWO => ("{a} & {b}", "{a} & {b}"),
        GRP_NAME_THREE => ("{a}, {b} & {c}", "{a}, {b} & {c}"),
        GRP_NAME_MANY => ("{a}, {b} 외 {n}명", "{a}, {b} & {n} more"),
        GRP_USE_SUGGESTED_TIP => ("{name} 사용 (Tab)", "Use {name} (Tab)"),
        GRP_MEMBERS_LABEL => ("멤버", "Members"),
        GRP_PICKED_COUNT => ("{n}명 선택됨", "{n} picked"),
        GRP_FILTER_PLACEHOLDER => ("봇 검색…", "Filter bots…"),
        GRP_NO_BOTS_FOUND => ("\"{query}\"에 맞는 봇이 없습니다", "No bots match \"{query}\""),
        GRP_PICK_TWO => ("봇을 2명 이상 선택하세요", "Pick 2 or more bots"),
        GRP_PICK_ONE => ("봇을 1명 이상 선택하세요", "Pick at least 1 bot"),
        GRP_REMOVE_REPLY_WARN => ("{name}을(를) 빼면 기본 응답이 '멘션한 봇만'으로 바뀝니다.", "Removing {name} will switch default replies to Only when mentioned."),
        GRP_DELETE_BTN => ("그룹 삭제", "Delete group"),
        GRP_DELETE_MENU => ("그룹 삭제…", "Delete group…"),
        GRP_DELETE_TITLE => ("{name} 그룹을 삭제할까요?", "Delete {name}?"),
        GRP_DELETE_BODY => ("소속 봇들은 삭제되지 않고 그대로 남습니다.", "Its bots are not deleted."),
        GRP_CREATE_BTN => ("만들기", "Create"),
        GRP_SAVE_BTN => ("저장", "Save"),
        GRP_NEW_THREAD => ("{name}에서 새 스레드", "New thread in {name}"),
        GRP_STARTS_FRESH => ("새로 시작", "starts fresh"),
        GRP_REPLY_PICKER_TITLE => ("내 메시지에 답할 대상", "Who answers your messages"),
        GRP_REPLIES_PREFIX => ("응답", "Replies"),
        GRP_ALL_BOTS => ("모든 봇", "All bots"),
        GRP_ONLY_MENTIONED => ("멘션한 봇만", "Only when mentioned"),
        GRP_N_MENTIONED => ("{n}명 멘션됨", "{n} mentioned"),
        GRP_ALL_AND_N => ("모든 봇 · {n}명", "All bots · {n}"),
        GRP_DEFAULT_LABEL => ("기본값", "Default"),
        GRP_EMPTY_HINT => ("이 그룹과 대화를 시작해 보세요. @이름 또는 @everyone으로 봇을 부를 수 있습니다.", "Start a conversation with this group. Mention bots with @Name or @everyone."),
        GRP_LOAD_EARLIER => ("이전 메시지 불러오기", "Load earlier messages"),
        GRP_LOADING => ("불러오는 중…", "Loading…"),
        GRP_YOU_SENDER => ("나", "You"),
        GRP_EVERYONE_LABEL => ("모두 (@everyone)", "Everyone"),
        GRP_EVERYONE_DESC => ("그룹의 모든 봇 부르기", "Ping every bot in this group"),
        GRP_COMPOSER_HINT => ("메시지를 입력하세요 (@이름 또는 @everyone으로 멘션)…", "Message this group (@Name or @everyone to mention)…"),
        GRP_MEMBER_REMOVED => ("멤버에서 빠짐", "Member removed"),
        GRP_QUEUED => ("대기 중", "Queued"),
        GRP_DELIVERY_UNCONFIRMED => ("전달 미확인", "Delivery unconfirmed"),
        GRP_STARTING => ("시작 중…", "Starting…"),
        GRP_NOT_STARTED => ("시작되지 않음", "Not started"),
        GRP_TURN_EXPAND => ("활동 펼치기", "Show activity"),
        GRP_TURN_COLLAPSE => ("활동 접기", "Hide activity"),
        GRP_TURN_STOP => ("{name} 중지", "Stop {name}"),
        GRP_TURN_REPLY => ("{name}에게 답장", "Reply to {name}"),
        GRP_NEEDS_YOU_TITLE => ("{name} · 확인 필요", "{name} · Needs you"),
        GRP_PEER_SAID_ONE => ("{from}이(가) {to}에게 요청함", "{from} asked {to}"),
        GRP_PEER_SAID_MANY => ("{from}이(가) {n}명에게 요청함", "{from} asked {n} bots"),
        GRP_PANEL_TITLE => ("그룹 항목", "Group items"),
        GRP_PANEL_MEMBERS => ("멤버 {n}", "Members {n}"),
        GRP_PANEL_FILTER_BOT => ("봇", "Bot"),
        GRP_PANEL_FILTER_ALL_BOTS => ("모든 봇", "All bots"),
        GRP_PANEL_FILTER_CHAT => ("대화 범위", "Chat"),
        GRP_PANEL_SCOPE_THIS_GROUP => ("이 그룹", "This group"),
        GRP_PANEL_SCOPE_ALL_WORK => ("소속 봇 전체 작업", "All their work"),
        GRP_PANEL_CLEAR_FILTERS => ("필터 지우기", "Clear filters"),
        GRP_PANEL_NO_ITEMS => ("이 그룹에서 나온 항목이 아직 없습니다.", "No items from this group yet"),
        GRP_PANEL_NO_MATCHES => ("필터와 일치하는 항목이 없습니다.", "No items match your filters"),
        GRP_PANEL_SHOW_ALL_WORK => ("소속 봇 전체 작업 보기", "Show all their work"),
        GRP_THREAD_MAIN => ("기본 방", "Main room"),
        GRP_THREAD_NEW => ("새 스레드", "New thread"),
        GRP_SEND_BTN => ("전송", "Send"),
        GRP_BACK_ITEMS => ("그룹 항목으로", "Back to Group"),
        GRP_SEND_FAILED => ("메시지를 보내지 못했습니다: {err}", "Could not send message: {err}"),
        GRP_NO_MENTIONED_HINT => ("멘션된 봇이 없어 응답이 실행되지 않았습니다.", "No bots matched that mention."),
        // Domain A — Bots sidebar 1:1 parity
        SB_SECTION_TITLE => ("봇", "Bots"),
        SB_HOME_CHAT_EXACT => ("홈 채팅", "Home Chat"),
        ERR_UNEXPECTED_RESPONSE => ("예상치 못한 응답을 받았습니다: {detail}", "Unexpected response: {detail}"),
        SB_RUNS_ON => ("{host}에서 실행 중", "Runs on {host}"),
        SB_UP_NEXT_NEW_ONE => ("새 제안 1개 · 클릭해 보기", "1 new suggestion · click to see"),
        SB_UP_NEXT_NEW_MANY => ("새 제안 {n}개 · 클릭해 보기", "{n} new suggestions · click to see"),
        PERSONALIZE_SOUL => ("{name}의 SOUL.md 맞춤 설정", "Personalize {name}'s SOUL.md"),
        SB_SCROLL_LEFT => ("왼쪽으로 스크롤 · 숨겨진 봇 {n}개", "Scroll left · {n} hidden"),
        SB_SCROLL_RIGHT => ("오른쪽으로 스크롤 · 숨겨진 봇 {n}개", "Scroll right · {n} hidden"),
        SB_CHAT_ACTIONS => ("채팅 작업", "Chat actions"),
        SB_HANDED_OVER => ("인계됨", "handed over"),
        SB_DISCONNECTED => ("연결 끊김", "Disconnected"),
        SB_UNREAD => ("읽지 않음", "Unread"),
        SB_START_FROM_SCRATCH => ("처음부터 시작", "Start from scratch"),
        LOCAL_HOST_NAME => ("이 컴퓨터", "this computer"),
        AVATAR_COLOR_SKY => ("하늘", "Sky"),
        AVATAR_COLOR_WHITE => ("흰색", "White"),
        AVATAR_COLOR_LAVENDER => ("라벤더", "Lavender"),
        AVATAR_COLOR_PINK => ("분홍", "Pink"),
        AVATAR_COLOR_PEACH => ("복숭아", "Peach"),
        AVATAR_COLOR_BUTTER => ("버터", "Butter"),
        AVATAR_COLOR_SAGE => ("세이지", "Sage"),
        AVATAR_COLOR_MINT => ("민트", "Mint"),
        AVATAR_COLOR_SLATE => ("슬레이트", "Slate"),
        AVATAR_COLOR_GRAPHITE => ("흑연", "Graphite"),
        AVATAR_COLOR_INK => ("잉크", "Ink"),
    }
    bot_settings_ux {
        DIRTY_LEAVE_DESC => ("저장하지 않은 봇 설정, SOUL.md, 메모리 수정 내용을 버리고 다른 봇으로 이동할까요?", "Discard unsaved bot settings, SOUL.md and memory edits and switch bots?"),
        WHILE_RUNNING_HOST => ("{host}에서 Krill이 실행 중이어야 합니다.", "Krill must be running on {host}."),
        TIDY_NIGHT_LINE_HOST => ("매일 새벽 3시 이후, 또는 {host} 컴퓨터가 깨어난 후", "Each night after 3 AM, or once {host} is awake"),
        TIDY_WEEK_LINE_HOST => ("일주일에 한 번 새벽 3시 이후, 또는 {host} 컴퓨터가 깨어난 후", "Once a week after 3 AM, or once {host} is awake"),
        TIDY_EVERY_DESC_HOST => ("그 시간에 {host} 컴퓨터가 잠자기 상태이면 깨어난 후 실행됩니다.", "If {host} is asleep then, it runs once it is awake."),
        PAUSED_RUN_TOOLTIP => ("봇이 일시정지되어 있습니다. 먼저 재개하세요.", "Bot is paused. Resume it first to run this."),
        TOPIC_DISCARD_HINT => ("{topic}.md에 저장하지 않은 변경이 있습니다. 한 번 더 누르면 변경을 버립니다.", "{topic}.md has unsaved changes. Click again to discard them."),
        SCHEDULE_REMOVE_CONFIRM => ("다시 눌러 제거", "Click again to remove"),
        INTERVAL_15M => ("15분", "15m"),
        INTERVAL_1H => ("1시간", "1h"),
        INTERVAL_6H => ("6시간", "6h"),
        INTERVAL_24H => ("24시간", "24h"),
    }
    other_os {
        REVEAL => ("파일 탐색기에서 보기", "Show in File Explorer"),
        OPEN_ON_THIS_PC => ("이 PC에서 열기", "Open on This PC"),
        DOWNLOAD_AND_REVEAL => ("내려받아 파일 탐색기에서 보기", "Download and Show in File Explorer"),
        HOST_LOCAL => ("내 컴퓨터", "My computer"),
        THEME_DESC => ("시스템은 OS 설정을 따릅니다.", "System follows the OS setting."),
        NOTIFICATIONS_DESC => ("에이전트 입력 대기·완료 알림을 보냅니다.", "Notify when an agent waits for input or finishes."),
        KEEP_AWAKE_DESC => ("컴퓨터가 유휴 잠자기에 들어가지 않게 합니다.", "Prevent the computer from idle sleep."),
    }
    mobile {
        TAB => ("모바일", "Mobile"),
        TITLE => ("모바일 원격 제어 · QR 페어링", "Mobile remote control · QR pairing"),
        PAIR_SECTION => ("휴대폰 페어링 및 연결 경로", "Pair a phone & connection path"),
        PAIR_DESC => ("앱 설치(APK) 없이 휴대폰 브라우저에서 열립니다. 카메라가 반응하지 않으면 링크를 복사해 휴대폰에서 여세요(1회용, 곧 만료). QR 경로를 바꿔도 연결된 기기와 다른 경로는 유지됩니다. 이전 QR은 새 QR로 바뀝니다.", "It opens in your phone's browser with no app (APK) to install. If the camera doesn't react, copy the link and open it on your phone (single-use, expires soon). Changing the QR path keeps connected devices and the other route active. The previous QR is replaced."),
        NEW_DEVICE => ("새 기기 연결", "Connect new device"),
        QR_NEEDS_LOGIN => ("로그인하면 QR을 발급합니다", "Sign in to generate a QR code"),
        TAILSCALE => ("Tailscale (외부 사설망, VPN)", "Tailscale (private network, VPN)"),
        TAILSCALE_DESC => ("같은 Tailscale 사설망에서 백업 연결용 QR을 엽니다. 로그인된 릴레이 연결도 계속 유지합니다.", "Open the backup QR on the same Tailscale network. The signed-in relay stays available."),
        TUNNEL_DESC => ("릴레이를 우선 사용합니다. Tailscale이 연결되어 있으면 백업 경로도 함께 유지합니다.", "Use the relay first and keep a backup path when Tailscale is available."),
        ACCOUNT_OPTIONAL => ("이 연결은 Google 로그인 없이 사용할 수 있습니다.", "This connection is available without Google sign-in."),
        ACCOUNT_ERROR => ("Google 로그인 상태를 확인하지 못했습니다. 다시 시도하세요.", "Could not confirm Google sign-in. Try again."),
        ACCOUNT_LOGIN => ("Google로 로그인", "Sign in with Google"),
        ACCOUNT_LOGOUT => ("로그아웃", "Sign out"),
        ACCOUNT_REQUIRED => ("릴레이를 사용하려면 Google로 로그인하세요.", "Sign in with Google to use the relay."),
        ACCOUNT_WAITING => ("브라우저에서 기기 승인을 완료하세요.", "Approve this device in your browser."),
        ACCOUNT_LOCAL => ("모바일은 로그인 없이 QR 코드로 연결합니다.", "Connect your phone by QR code without signing in."),
        ACCOUNT_REVOKE_FAILED => ("이 기기에서 로그아웃했습니다. 서버 세션 회수는 확인하지 못했습니다.", "Signed out on this device. Server session revocation could not be confirmed."),
        PREPARING => ("모바일 연결 준비 중…", "Preparing mobile connection…"),
        PREPARING_DESC => ("백그라운드에서 연결하고 있습니다. 다른 연결 방식을 선택하거나 앱을 계속 사용할 수 있습니다.", "Connecting in the background. You can choose another connection mode or keep using the app."),
        AUTO => ("네트워크 자동 선택", "Auto-select network"),
        EXPIRES => ("QR 만료까지", "QR expires in"),
        COPY => ("페어링 링크 복사", "Copy pairing link"),
        COPIED => ("복사됨", "Copied"),
        NEW_QR => ("새 QR 발급", "New QR code"),
        QR_PLACEHOLDER => ("QR 코드가 여기에 표시됩니다", "QR code will appear here"),
        REFRESH => ("기기 새로고침", "Refresh devices"),
        DEVICES_TITLE => ("페어링된 기기, 권한 회수 후 새 QR 필요", "Paired devices, rescan QR after revoking access"),
        DEVICES_EMPTY => ("아직 페어링된 기기가 없습니다. 아래 QR을 스캔하면 여기에 표시됩니다.", "No devices paired yet. Scan the QR code below to connect."),
        REVOKE_ALL => ("전체 기기 해제", "Revoke all devices"),
        REVOKE_ALL_DESC => ("모든 모바일 기기의 접근 권한과 QR을 폐기합니다. 다시 접속하려면 새 QR을 스캔해야 합니다.", "Revoke all mobile access and QR codes. Each device must scan a new QR to reconnect."),
        REVOKE => ("접근 권한 회수", "Revoke access"),
        CANCEL_QR => ("QR 취소", "Cancel QR code"),
        CONNECTED => ("연결됨", "Connected"),
        OFFLINE => ("오프라인", "Offline"),
        PAGE_TITLE => ("휴대폰에서 Krill을 여세요.", "Open Krill on your phone."),
        PAGE_DESC => ("휴대폰 카메라로 QR을 스캔하면 앱 설치(APK) 없이 브라우저에서 Krill 모바일이 열리고 이 컴퓨터와 연결됩니다. 카메라가 반응하지 않으면 링크를 복사해 휴대폰에서 여세요(1회용·곧 만료).", "Scan the QR with your phone camera to open Krill Mobile in the browser, paired to this computer, with no app (APK) to install. If the camera doesn't react, copy the link and open it on your phone (single-use, expires soon)."),
        PAGE_HOME_TITLE => ("홈 화면에 추가하면 앱처럼 쓸 수 있어요", "Add it to your home screen to use it like an app"),
        PAGE_HOME_DESC => ("Krill이 열리면 아래처럼 홈 화면에 추가하세요. 다음부터는 아이콘만 누르면 주소창 없이 전체 화면으로 바로 열립니다.", "Once Krill opens, add it to your home screen. Next time, just tap the icon to open it full screen without the address bar."),
        PAGE_HOME_IOS => ("iPhone · Safari: QR을 한 번 스캔한 뒤 공유(□↑) → ‘홈 화면에 추가’를 누르고 5분 안에 홈 화면 앱을 여세요. 페어링이 자동으로 이어져 QR을 다시 스캔할 필요가 없습니다.", "iPhone · Safari: Scan the QR once, tap Share (□↑) → ‘Add to Home Screen’, and open the Home Screen app within 5 minutes. Pairing transfers automatically without scanning again."),
        PAGE_HOME_ANDROID => ("Android · Chrome: QR을 한 번 스캔한 뒤 설치 알림 또는 오른쪽 위 ⋮ → ‘홈 화면에 추가’를 누르고 5분 안에 홈 화면 앱을 여세요. 페어링이 자동으로 이어져 QR을 다시 스캔할 필요가 없습니다.", "Android · Chrome: Scan the QR once, tap Install or ⋮ at top right → ‘Add to Home screen’, and open the Home Screen app within 5 minutes. Pairing transfers automatically without scanning again."),
        PAGE_TUNNEL => ("릴레이 서버", "Relay server"),
        PAGE_TAILSCALE => ("Tailscale", "Tailscale"),
        PAGE_MANAGE => ("기기 관리", "Manage devices"),
        PAGE_CLOSE => ("닫기", "Close"),
        PAGE_HIDE_SIDEBAR => ("사이드바에서 숨기기", "Hide from sidebar"),
        PAGE_SHOW_SIDEBAR => ("사이드바에 표시", "Show in sidebar"),
        PAGE_HIDE_SIDEBAR_TOOLTIP => ("설정 > 모바일에서 변경할 수 있습니다.", "Configure in Settings > Mobile."),
        PAGE_SHOW_SIDEBAR_TOOLTIP => ("사이드바에 바로가기를 다시 추가합니다.", "Adds the shortcut back to the sidebar."),
        SHOW_MOBILE_BUTTON => ("Krill 모바일 버튼 표시", "Show Krill Mobile button"),
        SHOW_MOBILE_BUTTON_DESC => ("사이드바에 Krill 모바일 바로가기를 표시합니다.", "Show the Krill Mobile shortcut in the sidebar."),
        SHOW_MOBILE_BUTTON_APPEARANCE_DESC => ("사이드바에 Krill 모바일 바로가기를 표시합니다. 숨겨도 명령 팔레트나 설정 > 모바일에서 열 수 있습니다.", "Show the Krill Mobile shortcut in the sidebar. You can still open it from the command palette or Settings > Mobile."),
        PAGE_BRAND => ("Krill", "Krill"),
        PAGE_PHONE_TITLE => ("연결된 휴대폰", "Paired phones"),
        PAGE_PHONE_EMPTY => ("아직 연결된 휴대폰이 없습니다. QR을 스캔하면 여기에 표시됩니다.", "No phones paired yet. They appear here after you scan the QR."),
        PAIRED => ("페어링", "Paired"),
        LAST_ACTIVE => ("마지막 활동", "Last active"),
        MINUTES_AGO => ("분 전", "minutes ago"),
        MINUTES_AGO_ONE => ("1분 전", "1 minute ago"),
        MINUTES_AGO_MANY => ("{n}분 전", "{n} minutes ago"),
        HOURS_AGO => ("시간 전", "hours ago"),
        HOURS_AGO_ONE => ("1시간 전", "1 hour ago"),
        HOURS_AGO_MANY => ("{n}시간 전", "{n} hours ago"),
        DAYS_AGO => ("일 전", "days ago"),
        DAYS_AGO_ONE => ("1일 전", "1 day ago"),
        DAYS_AGO_MANY => ("{n}일 전", "{n} days ago"),
        JUST_NOW => ("방금 전", "Just now"),
        NEVER => ("없음", "Never")
    }
    status {
        PROVIDER_USED_5H => ("5시간 사용", "5h used"),
        PROVIDER_USED_7D => ("7일 사용", "7d used"),
        PROVIDER_USE => ("사용", "Use"),
        PROVIDER_DEFAULT_LOGIN => ("기본 로그인", "Default login"),
        PROVIDER_OPTIONS => ("사용량 초기화", "Usage Reset"),
        PROVIDER_ACCOUNTS_HEADER ["status.provider.accounts_header"] => ("계정 전환", "Switch Account"),
        PROVIDER_OPEN_SETTINGS ["status.provider.open_settings"] => ("계정 설정...", "Account Settings..."),
        PROVIDER_REFRESH_USAGE ["status.provider.refresh_usage"] => ("사용량 새로고침", "Refresh Usage"),
        PROVIDER_RESET_USAGE ["status.provider.reset_usage"] => ("사용량 초기화", "Reset Usage"),
        PROVIDER_RESET_USAGE_NONE ["status.provider.reset_usage_none"] => ("사용량 초기화 (크레딧 없음)", "Reset Usage (no credits)"),
        PROVIDER_RESET_USAGE_INFO ["status.provider.reset_usage_info"] => ("{account}의 5시간·주간 사용량을 초기화합니다. 크레딧 1개를 사용하며 되돌릴 수 없습니다.", "Reset {account}'s 5h/weekly usage. Uses 1 credit and cannot be undone."),
        PROVIDER_RESET_USAGE_CONFIRM ["status.provider.reset_usage_confirm"] => ("초기화 실행", "Reset now"),
        PROVIDER_RESET_USAGE_CANCEL ["status.provider.reset_usage_cancel"] => ("취소", "Cancel"),
        PROVIDER_RESET_USAGE_DONE ["status.provider.reset_usage_done"] => ("사용량을 초기화했습니다 ({n}개 창)", "Usage reset ({n} windows)"),
        PROVIDER_RESET_USAGE_NOTHING ["status.provider.reset_usage_nothing"] => ("초기화할 사용량 창이 없습니다", "No usage windows to reset"),
        PROVIDER_RESET_USAGE_NO_CREDIT ["status.provider.reset_usage_no_credit"] => ("사용 가능한 초기화 크레딧이 없습니다", "No reset credits available"),
        PROVIDER_RESET_USAGE_AUTH_REQUIRED => ("계정 인증이 만료되었거나 실패했습니다. 다시 로그인한 뒤 시도하세요.", "Authentication failed or expired. Sign in again and retry."),
        PROVIDER_RESET_USAGE_RATE_LIMITED => ("사용량 확인 요청이 잠시 제한되었습니다. 잠시 후 다시 시도하세요.", "Usage check is temporarily rate-limited. Wait a moment and try again."),
        PROVIDER_RESET_USAGE_TIMED_OUT => ("사용량 초기화 응답 시간이 초과되었습니다. 크레딧 차감 여부를 사용량 새로고침으로 먼저 확인하세요.", "Usage reset timed out. Refresh usage to check remaining credits before retrying."),
        PROVIDER_RESET_USAGE_NETWORK_FAILED => ("사용량 초기화 서버에 연결하지 못했습니다. 네트워크를 확인한 뒤 다시 시도하세요.", "Could not reach the usage reset server. Check your network and retry."),
        PROVIDER_RESET_USAGE_REJECTED => ("사용량 초기화 요청이 거부되었습니다. 사용량을 새로고침해 크레딧 상태를 확인하세요.", "Usage reset request was rejected. Refresh usage to check your credit status."),
        PROVIDER_RESET_USAGE_ACCOUNT_MISSING => ("선택한 계정을 찾을 수 없습니다.", "Selected account could not be found."),
        PROVIDER_RESET_USAGE_UNSUPPORTED => ("이 계정은 사용량 초기화를 지원하지 않습니다.", "Usage reset is not available for this account."),
        PROVIDER_RESET_USAGE_DENIED => ("사용량 초기화 권한이 없습니다.", "Permission denied for usage reset."),
        PROVIDER_SHOW_IN_STATUS_BAR ["status.provider.show_in_status_bar"] => ("하단바에 표시", "Show in Status Bar"),
        PROVIDER_STATUS_BAR_SECTION ["status.provider.status_bar_section"] => ("하단바 프로바이더 표시", "Status Bar Providers"),
        PROVIDER_TAB_LOCAL => ("{host} ({count})", "{host} ({count})"),
        PROVIDER_TAB_REMOTE => ("원격 기기 ({count})", "Remote ({count})"),
        PROVIDER_REMOTE_HINT => ("원격 호스트의 활성 계정을 확인하고 전환합니다.", "Review and switch the active account on each remote host."),
        PROVIDER_SWITCH_NOW => ("이 계정으로 즉시 전환", "Switch to this account"),
        PROVIDER_ACTIVE_NOW => ("현재 이 계정으로 작업 중", "Currently active account"),
        PROVIDER_USAGE_PLENTY => ("여유", "Plenty"),
        PROVIDER_USAGE_GOOD => ("양호", "Good"),
        PROVIDER_USAGE_WARN => ("주의", "Caution"),
        PROVIDER_USAGE_CRITICAL => ("한도 임박", "Near limit"),
    }
    jump {
        PLACEHOLDER => ("채팅, 터미널, 워크스페이스, 작업, 설정 및 동작 검색...", "Search chats, terminals, workspaces, tasks, settings, and actions..."),
        PLACEHOLDER_COMMANDS => (platform_text!("명령어 검색 (⇧⌘P)", "명령어 검색 (Ctrl+Alt+Shift+P)"), platform_text!("Search commands (⇧⌘P)", "Search commands (Ctrl+Alt+Shift+P)")),
        PLACEHOLDER_FILES => (platform_text!("파일 열기 (⌘P)", "파일 열기 (Ctrl+Shift+P)"), platform_text!("Open file (⌘P)", "Open file (Ctrl+Shift+P)")),
        EMPTY => ("일치하는 세션 없음", "No matching sessions"),
        EMPTY_FILES => ("일치하는 파일 없음", "No matching files"),
        EMPTY_SUBTITLE => ("다른 검색어나 필터를 시도해 보세요.", "Try a different search term or filter."),
        SECTION_ACTIONS => ("액션", "Actions"),
        SECTION_QUICK_COMMANDS => ("빠른 명령", "Quick commands"),
        WORKTREE_NEW => ("새 세션", "New session"),
        ACT_NEW_WORKTREE => ("새 워크트리 만들기", "New worktree"),
        ACT_NEW_TAB => ("새 탭", "New tab"),
        ACT_SPLIT_RIGHT => ("오른쪽에 분할", "Split right"),
        ACT_SPLIT_DOWN => ("아래에 분할", "Split down"),
        ACT_OPEN_SETTINGS => ("설정 열기", "Open settings"),
        ACT_TOGGLE_SIDEBAR => ("사이드바 전환", "Toggle sidebar"),
        ACT_TOGGLE_EXPLORER => ("파일 탐색기 전환", "Toggle file explorer"),
        ACT_TOGGLE_SEARCH => ("파일 내용 검색 전환", "Toggle search in files"),
        ACT_TOGGLE_CHAT_VIEW => ("채팅 / 터미널 보기 전환", "Toggle Chat / Terminal view"),
        ACT_OPEN_CHECKS => ("환경 점검 열기", "Open environment checks"),
        ACT_OPEN_DISK => ("디스크 용량 열기", "Open disk usage"),
        ACT_OPEN_AUTOMATIONS => ("자동화 열기", "Open automations"),
        ACT_OPEN_MOBILE => ("Krill 모바일 열기", "Open Krill Mobile"),
        ACT_EDIT_QUICK_COMMANDS => ("빠른 명령 편집", "Edit quick commands"),
        ACT_IMPORT_TERMINAL_THEMES => ("터미널 테마 가져오기 (Ghostty, Warp)", "Import terminal themes (Ghostty, Warp)"),
        RECENT_CHATS_TERMINALS => ("최근 채팅 및 터미널", "Recent Chats & Terminals"),
        OPEN_TABS => ("열린 탭", "Open Tabs"),
        RECENT_WORKSPACES => ("최근 작업 공간", "Recent Workspaces"),
        WORKSPACES => ("작업 공간", "Workspaces"),
        CURRENT_TAB => ("현재 탭", "Current Tab"),
        CURRENT_WORKTREE => ("현재 워크트리", "Current Worktree"),
        CURRENT_BADGE => ("현재", "Current"),
        PRIMARY_BADGE => ("기본", "primary"),
        LOCAL_MAC => (platform_text!("내 Mac", "내 컴퓨터"), platform_text!("My Mac", "My computer")),
        MORE_COUNT => ("{n} 더보기", "{n} more"),
        SEE_MORE => ("자세히 보기", "See more"),
        FILTER => ("필터", "Filter"),
        CLEAR_ALL => ("모두 지우기", "Clear all"),
        FOOTER_OPEN => ("열기", "Open"),
        FOOTER_CLOSE => ("닫기", "Close"),
        FOOTER_MOVE => ("이동", "Move"),
        FOOTER_FILTER => ("필터", "Filter"),
        AGE_UNDER_MIN => ("1분 미만", "<1m"),
        AGE_MIN => ("{n}분", "{n}m"),
        AGE_HOUR => ("{n}시간", "{n}h"),
        AGE_DAY => ("{n}일", "{n}d"),
    }
    onboarding {
        TITLE => ("Krill 시작하기", "Get started with Krill"),
        LATER_HINT => ("Esc 키로도 닫을 수 있습니다", "Esc also closes"),
        NEXT_STEPS_HINT => ("테마·기본 에이전트·알림은 설정에서 바꿀 수 있습니다", "You can change the theme, default agent, and notifications in Settings"),
        INSTALL => ("설치", "Install"),
        COPIED => ("복사됨", "Copied"),
        READY => ("설치됨", "Installed"),
        HOOK_TITLE => ("{name} 상태 감지 훅을 설치할까요?", "Install status detection hooks for {name}?"),
        HOOK_DETAIL => ("Krill 안에서만 동작하고(MK_PANE_ID 가드) 밖에서는 아무것도 하지 않습니다. 바꾸기 전 파일은 .krill-bak-*로 남고 `krill hook uninstall {id}`로 Krill 항목만 되돌립니다.\n\n{diff}", "Hooks run only inside Krill (MK_PANE_ID guard). Original files are backed up as .krill-bak-*. Use `krill hook uninstall {id}` to remove only Krill entries.\n\n{diff}"),
        DIFF_MORE => ("… {n}줄 더 — 전체는 `krill hook install {id} --dry-run`", "… {n} more lines — see all with `krill hook install {id} --dry-run`"),
        MISSING_BIN => ("{path} 실행 파일이 없습니다 — `cargo build --workspace --bins`를 먼저 실행하세요", "Executable missing: {path} — run `cargo build --workspace --bins` first"),
        CHECKLIST_RECHECK => ("모두 다시 검사", "Recheck all"),
        CHECKING => ("검사 중…", "Checking…"),
        GROUP_REQUIRED => ("필수", "Required"),
        GROUP_RECOMMENDED => ("권장", "Recommended"),
        GROUP_OPTIONAL => ("선택", "Optional"),
        BLOCKED_REQUIRED => ("필수 {n}개 실패: {ids}", "{n} required item(s) failing: {ids}"),
        FIX_COPY => ("복사", "Copy"),
        FIX_OPEN_SETTINGS => ("설정 열기", "Open Settings"),
        FIX_REVEAL => ("Finder에서 보기", "Reveal in Finder"),
        FIX_CHECK => ("검사", "Check"),
        FIX_ALLOW_NOTIFICATIONS => ("알림 허용", "Allow notifications"),
        HOOK_INSTALLING => ("설치 중…", "Installing…"),
        HOOK_FAILED => ("실패: {error}", "Failed: {error}"),
        DONE_SUMMARY => ("통과 {ok} · 주의 {warn} · 건너뜀 {skip} · 실패 {fail}", "{ok} passed · {warn} warnings · {skip} skipped · {fail} failed"),
        MENU_OPEN_CHECKS => ("설정 점검…", "Run Checks…"),
        STATUS_CHECKS_WARN => ("설정 점검 필요", "Checks need attention"),
        CHECKS_TITLE => ("설정 점검", "Setup checks"),
        CLOSE => ("닫기", "Close"),
        FIX_NOW => ("고치기", "Fix"),
        CANCEL => ("취소", "Cancel"),
        DETAILS => ("자세히", "Details"),
        HOOK_CONFIRM => ("설치 확정", "Confirm install"),
        FIX_ALL => ("모두 자동 설정", "Auto-setup all"),
    }
    setup_actions {
        MOVE_TITLE => ("Krill을 응용 프로그램으로 이동", "Move Krill to Applications"),
        MOVE_DETAIL => ("Finder에서 원본 Krill.app을 /Applications로 끌어 옮긴 뒤 그곳에서 다시 실행하세요. 디스크 이미지에서 실행 중이면 먼저 앱을 복사하세요.", "In Finder, drag the original Krill.app into /Applications, then launch it there. If running from a disk image, copy the app first."),
        NOTIFICATION_ERROR => ("알림 권한 요청 실패: {error}", "Notification permission request failed: {error}"),
        UNSUPPORTED => ("이 항목의 자동 조치를 지원하지 않습니다. 상세 안내를 확인하세요.", "This check has no automatic fix. See its details."),
        NO_WINDOW => ("동의 창을 열 수 없습니다. 설정 점검 화면에서 다시 시도하세요.", "Cannot open consent. Try again from Settings > Checks."),
        CANCEL => ("취소", "Cancel"),
        CANCELLED => ("조치를 취소했습니다. 설정은 변경하지 않았습니다.", "Action cancelled. Settings were not changed."),
        HELPERS_MISSING => ("{path} 실행 파일이 없거나 실행할 수 없습니다. Krill을 다시 설치하세요.", "Executable missing or not executable: {path}. Reinstall Krill."),
        INVALID_PATH => ("설정 경로는 안전한 절대 경로여야 합니다.", "The configuration path must be a safe absolute path."),
        CLI_CONFLICT => ("관리 경로의 다른 파일이나 링크를 보존했습니다. 설정 점검에서 경로 충돌을 확인하세요.", "Preserved another file or link in the managed directory. Check the path conflict in Settings."),
        CLI_PATH => (
            if cfg!(windows) {
                "사용자 관리 bin 경로가 PATH에 없습니다. PATH 설정을 확인하세요."
            } else {
                "사용자 관리 bin 경로가 로그인 셸 PATH에 없습니다. 셸 PATH에 ~/.local/bin을 추가하세요."
            },
            if cfg!(windows) {
                "The managed bin directory is not on your PATH. Check your PATH setting."
            } else {
                "The managed bin directory is not on your login shell PATH. Add ~/.local/bin to your shell PATH."
            },
        ),
        OPEN_FAILED => (
            platform_text!(
                "시스템 설정 또는 Finder를 열지 못했습니다. 다시 시도하세요.",
                "시스템 설정 또는 파일 탐색기를 열지 못했습니다. 다시 시도하세요."
            ),
            platform_text!(
                "Could not open System Settings or Finder. Try again.",
                "Could not open System Settings or File Explorer. Try again."
            ),
        ),
        HOOK_ERROR => ("훅 설치 실패: {error}", "Hook installation failed: {error}"),
        HOOK_CONFLICT => ("기존 {name} 설정과 충돌해 설치하지 않았습니다(파일 변경 없음). 펼쳐서 충돌 항목을 확인하고, 직접 병합하거나 기존 파일을 옮긴 뒤 다시 설치하세요.", "Conflicts with your existing {name} settings, so nothing was installed (no files changed). Expand to see the conflict, merge it manually or move the existing file, then install again."),
        NOTIFICATION_DENIED => ("알림이 허용되지 않았습니다. [설정 열기]에서 Krill 알림을 켜세요.", "Notifications were not allowed. Enable Krill notifications in Settings."),
        NOTIFICATION_UNAVAILABLE => ("알림 권한을 확인할 수 없습니다. 앱 번들에서 다시 시도하세요.", "Cannot check notification permission. Try again in the app bundle."),
        NOTIFICATION_TIMEOUT => ("알림 동의를 기다리는 시간이 지났습니다. 허용한 뒤 다시 검사하세요.", "Notification consent timed out. Allow notifications, then recheck."),
        ACCESS_DENIED => ("파일 접근이 거부됐습니다. 필요한 폴더 접근을 시스템 설정에서 허용하세요.", "File access was denied. Allow access in System Settings."),
        HOOK_NEEDED => ("{agent} 상태를 보려면 상태 감지를 켜세요.", "Enable status detection to see {agent} activity."),
        PREPARE_FAILED => ("시작 준비를 마치지 못했습니다: {error}", "Setup could not finish: {error}"),
    }
    checks {
        TITLE_BIN_HELPERS => ("보조 바이너리", "Helper binaries"),
        TITLE_BIN_VERSION => ("바이너리 버전", "Binary versions"),
        TITLE_STATE_WRITABLE => ("상태 디렉터리 쓰기", "State directory"),
        TITLE_DAEMON_CONNECT => ("데몬 연결", "Daemon connection"),
        TITLE_HISTORY_KEY => ("기록 키", "Recording key"),
        TITLE_SHELL_PATH => ("셸 PATH", "Shell PATH"),
        TITLE_GIT => ("Git", "Git"),
        TITLE_AGENT_ANY => ("에이전트 감지", "Agent detection"),
        TITLE_CLI_PATH => ("CLI 경로", "CLI path"),
        TITLE_HOOK => ("{name} 훅", "{name} hook"),
        TITLE_AGENT => ("{name} 에이전트", "{name} agent"),
        TITLE_APP_LOCATION => ("설치 위치", "Install location"),
        TITLE_APP_NOTIFICATIONS => ("알림 권한", "Notification permission"),
        TITLE_APP_QUARANTINE => ("격리 속성", "Quarantine flag"),
        TITLE_APP_FOLDERS => ("폴더 접근", "Folder access"),
        TITLE_APP_FULL_DISK => ("전체 디스크 접근", "Full disk access"),
        DOCTOR_FAILED_SUMMARY => ("점검 실행 실패", "Checks failed to run"),
        DOCTOR_FAILED_DETAIL => (
            platform_text!(
                "원인: {cause}. 다음 행동: [모두 다시 검사]를 눌러 보고, 계속 실패하면 Krill을 /Applications에 다시 설치하세요.",
                "원인: {cause}. 다음 행동: [모두 다시 검사]를 눌러 보고, 계속 실패하면 Krill을 다시 설치하세요."
            ),
            platform_text!(
                "Cause: {cause}. Next: press Recheck all; if it keeps failing, reinstall Krill in /Applications.",
                "Cause: {cause}. Next: press Recheck all; if it keeps failing, reinstall Krill."
            ),
        ),
        DOCTOR_CAUSE_MISSING => ("준비된 krill 실행 파일이 없습니다", "the staged krill executable is missing"),
        DOCTOR_CAUSE_SPAWN => ("{path}을(를) 실행하지 못했습니다({error})", "could not run {path} ({error})"),
        DOCTOR_CAUSE_EXIT => ("krill doctor가 보고서 없이 종료 코드 {code}로 끝났습니다 {stderr}", "krill doctor exited with code {code} without a report {stderr}"),
        DOCTOR_CAUSE_FORMAT => ("krill doctor 출력 형식을 읽지 못했습니다(앱과 krill 버전이 다를 수 있음)", "could not read the krill doctor output (app and krill versions may differ)"),
        D_HELPERS_OK => ("krill-holder와 krilld가 있습니다", "krill-holder and krilld are present"),
        D_HELPERS_OK_SHORT => ("보조 바이너리가 있습니다", "helpers are present"),
        D_HELPERS_FAIL => ("krill-holder 또는 krilld가 없거나 실행할 수 없습니다", "krill-holder or krilld is missing or not executable"),
        D_HELPERS_MISSING => ("{what}이(가) 없거나 실행할 수 없습니다(Krill을 다시 설치하세요)", "{what} missing or not executable (reinstall Krill)"),
        D_REINSTALL => ("Krill을 다시 설치하세요", "reinstall Krill"),
        D_VERSION_SKIP => ("데몬에 연결하지 못해 버전을 비교하지 않았습니다", "daemon unreachable, versions not compared"),
        D_VERSION_NOT_COMPARED => ("버전을 비교하지 않았습니다", "versions not compared"),
        D_VERSION_CALL_FAILED => ("--version 호출에 실패했습니다", "a --version call failed"),
        D_MISSING_HOOK_PLAN => ("훅 설치 계획이 없습니다", "missing hook plan"),
        D_VERSION_SKIP_DETAIL => ("데몬 연결을 먼저 해결하세요", "fix daemon.connect first"),
        D_VERSION_OK => ("바이너리 버전이 같습니다", "binaries are the same version"),
        D_VERSION_DIFF => ("krill과 krilld 빌드가 다릅니다", "krill and krilld builds differ"),
        D_VERSION_DIFF_DETAIL => ("krill {krill} ≠ krilld {krilld}(Krill을 다시 설치하세요)", "krill {krill} != krilld {krilld} (reinstall Krill)"),
        D_STATE_OK => ("상태 디렉터리에 쓸 수 있습니다", "state directory is writable"),
        D_STATE_FAIL => ("상태 디렉터리에 쓸 수 없습니다", "state directory is not writable"),
        D_STATE_FAIL_DETAIL => ("{path}에 쓸 수 없습니다(소유자 확인: ls -ld)", "{path} is not writable (check owner: ls -ld)"),
        D_DAEMON_OK => ("krilld에 연결됐습니다", "connected to krilld"),
        D_DAEMON_FAIL => ("krilld와 통신할 수 없습니다", "cannot talk to krilld"),
        D_DAEMON_SKIP => ("데몬 연결 검사를 건너뛰었습니다", "daemon connection skipped"),
        D_HOLDER_UNKNOWN => ("holder 상태를 알 수 없습니다", "holder state is unknown"),
        D_HOLDER_UNKNOWN_DETAIL => ("데몬에 연결할 수 없거나 검사를 건너뛰었습니다", "daemon is unreachable or checks were skipped"),
        D_HOLDER_OK => ("krill-holder가 연결돼 있습니다", "krill-holder is connected"),
        D_HOLDER_OK_DETAIL => ("세션을 holder가 소유하고 있습니다", "sessions are owned by the holder"),
        D_HOLDER_LOST => ("krill-holder를 잃었습니다", "krill-holder is lost"),
        D_HOLDER_LOST_DETAIL => ("세션은 보관된 마스터 파일 디스크립터로 계속 실행되지만, 새 holder가 인계받기 전에 krilld가 재시작하면 세션을 잃을 수 있습니다. 아무 krill 명령(예: `krill ls`)이나 실행해 새 holder를 띄우세요", "sessions keep running on kept master file descriptors, but if krilld restarts before a new holder takes over, sessions may be lost; run any krill command (e.g. `krill ls`) to launch a new holder"),
        D_HISTORY_OFF => ("디스크 기록이 꺼져 있습니다", "disk recording is off"),
        D_HISTORY_OFF_DETAIL => ("history.toml에 recording = false", "recording = false in history.toml"),
        D_HISTORY_WARN => ("세그먼트 키에 접근할 수 없습니다", "segment key is not accessible"),
        D_HISTORY_WARN_DETAIL => (
            platform_text!(
                "기록을 쓸 수 없습니다. history.toml을 확인하고 키체인에서 세그먼트 키 잠금을 풀거나 복원한 뒤 krilld를 다시 시작하세요",
                "기록을 쓸 수 없습니다. history.toml을 확인하고 OS 자격 증명 저장소에서 세그먼트 키를 복원한 뒤 krilld를 다시 시작하세요"
            ),
            platform_text!(
                "recording unavailable; check history.toml and unlock/restore the segment key in Keychain, then restart krilld",
                "recording unavailable; check history.toml and restore the segment key in the OS credential store, then restart krilld"
            ),
        ),
        D_HISTORY_OK => ("세그먼트 키에 접근할 수 있습니다", "segment key is accessible"),
        D_HISTORY_OK_DETAIL => ("기록 경고 없음", "no recording warning"),
        D_SHELL_OK => ("로그인 셸 PATH를 읽었습니다", "login shell PATH resolved"),
        D_SHELL_OK_DETAIL => ("에이전트 감지에 로그인 셸 PATH를 씁니다", "agent detection uses the login shell PATH"),
        D_SHELL_FAIL => ("로그인 셸 PATH를 읽지 못했습니다", "login shell PATH unavailable"),
        D_SHELL_FAIL_DETAIL => ("로그인 셸이 5초 안에 응답하지 않았습니다. 에이전트 감지가 틀릴 수 있습니다", "login shell did not answer within 5s; agent detection may be wrong"),
        D_GIT_OK => ("git이 설치돼 있습니다", "git is installed"),
        D_GIT_WARN => ("git이 설치돼 있지 않습니다", "git is not installed"),
        D_GIT_WARN_DETAIL => (
            if cfg!(target_os = "macos") {
                "`git --version` 실행 실패(Xcode 명령행 도구를 설치하세요)"
            } else if cfg!(windows) {
                "`git --version` 실행 실패(Git for Windows를 설치하세요)"
            } else {
                "`git --version` 실행 실패(git을 설치하세요)"
            },
            if cfg!(target_os = "macos") {
                "`git --version` failed (install Xcode Command Line Tools)"
            } else if cfg!(windows) {
                "`git --version` failed (install Git for Windows)"
            } else {
                "`git --version` failed (install git)"
            },
        ),
        D_GIT_WARN_DETAIL_WIN => ("`git --version` 실행 실패(Git for Windows를 설치하세요)", "`git --version` failed (install Git for Windows)"),
        D_AGENTS_FOUND => ("에이전트 {n}개 감지", "{n} agent(s) found"),
        D_AGENTS_NONE => ("감지된 에이전트가 없습니다", "no agent detected"),
        D_AGENTS_NONE_DETAIL => ("로그인 셸 PATH에서 기본 프로필 에이전트를 찾지 못했습니다", "no built-in profile agent found on the login shell PATH"),
        D_AGENT_DETECTED => ("{name} 감지됨", "{name} detected"),
        D_VERSION_UNKNOWN => ("버전 모름", "version unknown"),
        D_HOOK_NO_AGENT => ("{name} 에이전트가 설치돼 있지 않습니다", "{name} agent is not installed"),
        D_HOOK_NO_AGENT_DETAIL => ("훅 검사는 에이전트가 설치돼 있어야 합니다", "hook check needs the agent installed"),
        D_HOOK_OK => ("{name} 훅이 설치돼 있습니다", "{name} hook is installed"),
        D_HOOK_OK_DETAIL => ("설치 영수증이 있습니다", "receipt recorded"),
        D_HOOK_WARN => ("{name} 훅이 설치돼 있지 않습니다", "{name} hook is not installed"),
        D_HOOK_WARN_DETAIL => ("설치 영수증이 없습니다", "receipt not found"),
        D_CLI_OK => ("PATH의 krill이 이 설치본입니다", "PATH krill is this installation"),
        D_CLI_CONFLICT => ("PATH에 다른 krill이 있습니다", "another krill is on PATH"),
        D_CLI_CONFLICT_DETAIL => ("{path}(덮어쓰지 않음)", "{path} (not overwritten)"),
        D_CLI_MISSING => ("PATH에 krill이 없습니다", "krill is not on PATH"),
        STATUS_SKIPPED => ("건너뜀", "Skipped"),
    }
    shell {
        APP_TITLE => ("Krill", "Krill"),
        PANE => ("터미널", "Terminal"),
        NEW_TAB => (platform_text!("새 탭 (⌘T)", "새 탭 (Ctrl+Shift+T)"), platform_text!("New tab (⌘T)", "New tab (Ctrl+Shift+T)")),
        SPLIT_RIGHT => (platform_text!("좌우 분할 (⌘D)", "좌우 분할 (Ctrl+Shift+D)"), platform_text!("Split right (⌘D)", "Split right (Ctrl+Shift+D)")),
        SPLIT_DOWN => (platform_text!("상하 분할 (⇧⌘D)", "상하 분할 (Ctrl+Alt+Shift+D)"), platform_text!("Split down (⇧⌘D)", "Split down (Ctrl+Alt+Shift+D)")),
        CLOSE_TAB => (platform_text!("탭 닫기 (⇧⌘W)", "탭 닫기 (Ctrl+Alt+Shift+W)"), platform_text!("Close tab (⇧⌘W)", "Close tab (Ctrl+Alt+Shift+W)")),
        TOGGLE_SIDEBAR => (platform_text!("사이드바 토글 (⌘B)", "사이드바 토글 (Ctrl+Shift+B)"), platform_text!("Toggle sidebar (⌘B)", "Toggle sidebar (Ctrl+Shift+B)")),
        TOGGLE_PANEL => (platform_text!("오른쪽 패널 토글 (⌥⌘B)", "오른쪽 패널 토글 (Ctrl+Alt+B)"), platform_text!("Toggle right panel (⌥⌘B)", "Toggle right panel (Ctrl+Alt+B)")),
        TOGGLE_CHAT_VIEW => ("채팅 / 터미널 보기 전환", "Toggle Chat / Terminal view"),
        CONTINUE_IN_TERMINAL => ("터미널 에이전트로 계속", "Continue with Terminal Agent"),
        VIEW_TERM => ("터미널", "Term"),
        VIEW_CHAT => ("채팅", "Chat"),
        JUMP_TOOLTIP => (platform_text!("세션으로 이동 (⌘J)", "세션으로 이동 (Ctrl+Shift+J)"), platform_text!("Jump to session (⌘J)", "Jump to session (Ctrl+Shift+J)")),
        MORE_ACTIONS => ("더보기", "More actions"),
        OPEN_FOLDER => ("폴더 열기…", "Open folder…"),
        CONNECTING => ("세션에 연결하는 중…", "Connecting to session…"),
        AGENTS => ("에이전트 새 세션", "New agent session"),
        NEW_SESSION => ("새 세션", "New session"),
        NEW_TERMINAL => ("터미널", "Terminal"),
        ACCOUNT_DEFAULT => ("기본 계정으로 시작", "Start with default account"),
        ACCOUNT_LIMIT_CLEARS => ("한도 재평가까지 {seconds}초", "Rate limit re-evaluates in {seconds}s"),
        PERMISSION => ("새 에이전트 권한", "New agent permissions"),
        MANUAL => ("Manual · 매번 확인", "Manual · Ask each time"),
        YOLO => ("YOLO · 확인 건너뜀", "YOLO · Skip approval"),
        YOLO_TOGGLE => ("새 에이전트 세션의 권한을 전환합니다. YOLO는 지원하는 에이전트의 권한 확인을 건너뜁니다. 기존 세션은 바뀌지 않습니다.", "Change permissions for new agent sessions. YOLO skips permission approval for supported agents. Existing sessions keep their permissions."),
        COLD => ("프로세스가 끝난 세션의 마지막 화면입니다(읽기 전용).", "Last screen of an ended session (read only)."),
        START_NO_HOLDER => ("세션을 만들 수 없습니다. 세션 보관 프로세스(krill-holder)가 연결되지 않았습니다. 터미널에서 krill doctor로 점검하세요.", "Can't create a session: the session keeper (krill-holder) isn't connected. Run krill doctor in a terminal to check."),
        START_UNKNOWN_AGENT => ("이 에이전트 설정을 찾지 못했습니다. 설정 › 에이전트에서 확인한 뒤 다시 시작하세요.", "Couldn't find this agent's profile. Check Settings › Agents, then restart."),
        START_UNCONFIRMED => ("새 세션이 만들어졌는지 확인하지 못했습니다. 다른 세션을 열기 전에 사이드바에서 기존 세션을 확인하세요.", "Could not confirm whether the new session was created. Check the sidebar for existing sessions before opening another."),
        CLOSE_PANE => ("칸 닫기", "Close pane"),
        LAYOUT_RECOVERED => ("레이아웃을 복원하지 못했습니다. 원본은 .corrupt 파일로 보존했습니다", "Could not restore layout. The original was preserved as a .corrupt file."),
        LAYOUT_UNREADABLE => ("레이아웃을 읽거나 보존하지 못했습니다. 원본 보호를 위해 레이아웃 저장을 중단했습니다", "Could not read or preserve layout. Saving is paused to protect the original."),
        RESTART => ("다시 시작", "Restart"),
        COPY => ("복사", "Copy"),
        COPY_CLEAN => ("깔끔하게 복사", "Smart Copy"),
        PASTE => ("붙여넣기", "Paste"),
        FORK_SESSION => ("에이전트 세션 포크", "Fork agent session"),
        CONTINUE_IN_NEW_SESSION => ("새 세션에 이어하기…", "Continue in new session…"),
        HANDOFF_SENT => ("핸드오프 → {agent} (클립보드에 맥락 복사됨)", "Handoff → {agent} (context copied to clipboard)"),
        DAEMON_UP => ("데몬 연결됨", "Daemon connected"),
        DAEMON_CONNECTING => ("데몬 재연결 중…", "Reconnecting to daemon…"),
        DAEMON_FAILED => ("데몬 오류", "Daemon error"),
        SESSION_CLOSE_FAILED => ("세션을 종료하지 못했습니다.", "Could not close the session."),
        WORKER_RETAIN_FAILED => ("워커 세션을 유지하지 못했습니다.", "Could not keep the worker session open."),
        EXECUTION_LOCATION => ("실행 위치", "Execution location"),
        HOST_LOCAL => ("내 Mac", "My Mac"),
        PIN_TAB => ("탭 고정", "Pin Tab"),
        UNPIN_TAB => ("탭 고정 해제", "Unpin Tab"),
        TAB_COLOR => ("탭 색상", "Tab Color"),
        COLOR_NONE => ("없음", "None"),
        COLOR_BLUE => ("파랑", "Blue"),
        COLOR_PURPLE => ("보라", "Purple"),
        COLOR_PINK => ("분홍", "Pink"),
        COLOR_RED => ("빨강", "Red"),
        COLOR_ORANGE => ("주황", "Orange"),
        COLOR_YELLOW => ("노랑", "Yellow"),
        COLOR_GREEN => ("초록", "Green"),
        COLOR_TEAL => ("청록", "Teal"),
        COLOR_GRAY => ("회색", "Gray"),
        CLOSE_TAB_MENU => ("닫기", "Close"),
        CLOSE_OTHER_TABS => ("다른 탭 모두 닫기", "Close Others"),
        CLOSE_TABS_TO_RIGHT => ("오른쪽 탭 닫기", "Close Tabs to the Right"),
        CLOSE_TABS_TO_LEFT => ("왼쪽 탭 닫기", "Close Tabs to the Left"),
        RENAME_TAB => ("탭 이름 변경", "Rename Tab"),
        RENAME_PANE => ("칸 이름 변경", "Rename Pane"),
        CLOSE_ALL_EDITOR_TABS => ("모든 에디터 탭 닫기", "Close All Editor Tabs"),
        SCROLL_TO_BOTTOM => ("맨 아래로", "Scroll to bottom"),
        PINNED_CLOSE_TITLE => ("고정된 탭을 닫을까요?", "Close pinned tab?"),
        PINNED_CLOSE_DETAIL => ("'{title}' 탭은 고정되어 있습니다. 그래도 닫을까요?", "'{title}' is pinned. Are you sure you want to close it?"),
        PINNED_CLOSE_CONFIRM => ("탭 닫기", "Close Tab"),
        PINNED_CLOSE_CANCEL => ("취소", "Cancel"),
        RECENT_TABS_TITLE => ("최근 탭 (Ctrl+Tab)", "Recent Tabs (Ctrl+Tab)"),
        RECENT_ALL_WORKSPACES => ("모든 워크스페이스", "All workspaces"),
        HOST_SESSIONS_RECONNECTING => ("{host}: 세션에 다시 연결하는 중…", "{host}: Reconnecting sessions…"),
        AGENT_STARTUP_STALLED => ("에이전트가 시작되지 않았습니다. 셸 시작 파일에서 {command} 명령이 멈춰 있습니다.", "The agent has not started. A shell startup file is stuck at {command}."),
        EMPTY_NEW_AGENT => ("새 에이전트", "New agent"),
        EMPTY_TAGLINE => ("앱을 닫거나 업데이트해도 세션은 계속 실행됩니다", "Sessions keep running when you close or update the app"),
        EMPTY_OPEN_FILE => ("파일 열기", "Open file"),
        EMPTY_WORKSPACE_CAPTION => ("이 워크스페이스에 열린 탭이 없습니다", "No open tabs in this workspace"),
        EMPTY_REOPEN_CLOSED_TAB => ("닫은 탭 다시 열기", "Reopen closed tab"),
        WELCOME_TITLE => ("Krill 시작하기", "Getting started"),
        WELCOME_DISMISS => ("닫기", "Dismiss"),
        WELCOME_ALIVE_TITLE => ("앱을 닫아도 세션은 계속 돕니다", "Sessions outlive the app"),
        WELCOME_ALIVE_BODY => ("앱을 닫거나 업데이트해도, 앱이 멈춰도 에이전트는 계속 일합니다. 다시 열면 그대로 이어집니다.", "Close, update, or crash the app and your agents keep working. Open it again to pick up where you left off."),
        WELCOME_JUMP_TITLE => ("키 하나로 모두 찾기", "One key finds everything"),
        WELCOME_JUMP_BODY => ("세션, 워크트리, 파일을 이름으로 찾아 바로 이동합니다.", "Find sessions, worktrees, and files by name and jump straight to them."),
        WELCOME_REMOTE_TITLE => ("다른 컴퓨터와 폰 연결", "Connect other computers and your phone"),
        WELCOME_REMOTE_BODY => ("SSH나 초대 링크로 다른 컴퓨터를, QR 코드로 폰을 연결해 어디서든 세션을 봅니다.", "Add computers over SSH or an invitation link, and pair your phone with a QR code."),
        WELCOME_REMOTE_BUTTON => ("원격 연결", "Add computer"),
        WELCOME_MOBILE_BUTTON => ("폰 연결", "Pair phone"),
        WELCOME_CLI_TITLE => ("터미널에서도 krill", "krill in any terminal"),
        WELCOME_CLI_BODY => ("krill ls로 세션을 보고 krill read로 화면을 읽습니다. 에이전트도 같은 명령으로 다른 에이전트를 다룹니다.", "krill ls lists sessions and krill read shows their screens. Your agents can use the same commands to run other agents."),
        SHORTCUT_NEW_TAB => (platform_text!("⌘T", "Ctrl+Shift+T"), platform_text!("⌘T", "Ctrl+Shift+T")),
        SHORTCUT_NEW_AGENT_TAB => (platform_text!("⌘⌥T", "Ctrl+Alt+T"), platform_text!("⌘⌥T", "Ctrl+Alt+T")),
        SHORTCUT_QUICK_OPEN => (platform_text!("⌘P", "Ctrl+Shift+P"), platform_text!("⌘P", "Ctrl+Shift+P")),
        SHORTCUT_REOPEN_CLOSED_TAB => (platform_text!("⇧⌘T", "Ctrl+Alt+Shift+T"), platform_text!("⇧⌘T", "Ctrl+Alt+Shift+T")),
        SIDEBAR_NO_WINDOW => ("창을 사용할 수 없어 작업을 건너뜁니다", "Window unavailable; action skipped"),
        PANE_SELECT_ALL => ("전체 선택", "Select all"),
        PANE_CLEAR => ("화면 지우기", "Clear screen"),
        TERMINAL_OPEN_FILE => ("Krill에서 열기", "Open in Krill"),
        PANE_ZOOM_TOGGLE => ("칸 확대 전환", "Toggle pane zoom"),
        PANE_ZOOM => ("칸 확대", "Zoom pane"),
        PANE_UNZOOM => ("확대 해제", "Unzoom pane"),
        ZOOMED_BADGE => ("확대됨", "Zoomed"),
        RUNNING_CLOSE_TITLE => ("실행 중인 작업을 닫을까요?", "Close while running?"),
        RUNNING_CLOSE_DETAIL => ("'{title}'에서 에이전트가 실행 중입니다. 닫으면 작업이 중단될 수 있습니다.", "An agent is still running in '{title}'. Closing may interrupt its work."),
        RUNNING_CLOSE_PROCESS_DETAIL => ("'{title}'에서 '{process}' 프로세스가 실행 중입니다. 닫으면 작업이 중단될 수 있습니다.", "'{process}' is still running in '{title}'. Closing may interrupt its work."),
        RUNNING_CLOSE_CONFIRM => ("닫기", "Close"),
        RUNNING_CLOSE_CANCEL => ("취소", "Cancel"),
        DONT_ASK_AGAIN => ("다시 묻지 않기", "Don't ask again"),
        STALE_ACCOUNT_BANNER => ("{prev} 계정으로 실행 중입니다. {next} 계정으로 전환할 수 있습니다.", "Running on {prev}, switch to {next}"),
        STALE_ACCOUNT_SWITCH_BTN => ("전환", "Switch"),
        STALE_ACCOUNT_KEEP_BTN => ("유지", "Keep"),
        ACCOUNT_SWITCHING_BANNER => ("{next} 계정으로 전환 중입니다...", "Switching to {next}..."),
        ACCOUNT_SWITCHING_AFTER_TURN_BANNER => ("현재 응답이 끝나면 {next} 계정으로 전환합니다.", "Will switch to {next} once the current turn finishes."),
        ACCOUNT_SWITCH_CANCEL_BTN => ("전환 취소", "Cancel switch"),
        ACCOUNT_SWITCH_FAILED_BANNER => ("{next} 계정으로 전환하지 못했습니다.", "Could not switch to {next}."),
        ACCOUNT_SWITCH_FAILED_DETAIL_BANNER => ("{next} 계정으로 전환하지 못했습니다: {error}", "Could not switch to {next}: {error}"),
        LAUNCHER_TAB_TITLE => ("새 탭", "New tab"),
        LAUNCHER_SEARCH_PLACEHOLDER => ("에이전트 및 파일 검색", "Search agents and files"),
        LAUNCHER_BOT_SEARCH_PLACEHOLDER => ("파일 및 터미널 검색", "Search files and terminal"),
        LAUNCHER_NEW_NAMED_AGENT => ("새 {agent} 에이전트", "New {agent} agent"),
        LAUNCHER_NEW_AGENT => ("새 에이전트", "New Agent"),
        LAUNCHER_CHOOSE_AGENT => ("에이전트 선택", "Choose agent"),
        LAUNCHER_TERMINAL => ("터미널", "Terminal"),
        LAUNCHER_CLOSE_PANE => ("칸 닫기", "Close pane"),
        LAUNCHER_CLOSE_SPLIT_PANE => ("분할 칸 닫기", "Close split pane"),
        LAUNCHER_PANE_ACTIONS => ("칸 작업", "Pane Actions"),
        LAUNCHER_GROUP_AGENTS => ("에이전트", "Agents"),
        LAUNCHER_GROUP_NEW => ("새로 만들기", "New"),
        LAUNCHER_GROUP_FILES => ("파일", "Files"),
        LAUNCHER_NO_MATCHES => ("일치하는 항목 없음", "No matches"),
        LAUNCHER_ALIAS_CLAUDE => ("클로드 챗 채팅", "claude anthropic chat"),
        LAUNCHER_ALIAS_CODEX => ("코덱스 챗 채팅", "codex openai gpt chat"),
        LAUNCHER_ALIAS_AGY => ("안티그래비티 제미나이", "agy antigravity gemini"),
        LAUNCHER_ALIAS_OPENCODE => ("오픈코드", "opencode"),
        LAUNCHER_ALIAS_CURSOR => ("커서", "cursor"),
        LAUNCHER_ALIAS_PI => ("파이", "pi π"),
        LAUNCHER_ALIAS_AGENT => ("에이전트 챗 채팅", "agent chat"),
        LAUNCHER_ALIAS_TERMINAL => ("터미널 셸 쉘", "terminal shell"),
    }
    detached {
        TITLE => ("분리된 세션", "Detached sessions"),
        SUBTITLE => ("탭 밖에서 계속 실행 중", "Running outside tabs"),
        EXITED => ("종료됨", "Exited"),
        CLOSE => ("닫기", "Close"),
        SESSION_EXITED => ("세션 {id} · {state}", "Session {id} · {state}"),
        SESSION_PID => ("세션 {id} · pid {pid}", "Session {id} · pid {pid}"),
    }
    security {
        APP_MENU => ("Krill", "Krill"),
        SECURE_KEYBOARD_MENU => ("보안 키보드 입력 (Secure Keyboard Entry)", "Secure Keyboard Entry"),
        LINK_HINT => (platform_text!("⌘+클릭하여 열기", "Ctrl+클릭하여 열기"), platform_text!("⌘+click to open", "Ctrl+click to open")),
        LINK_COPY => ("링크 복사", "Copy link"),
        LINK_OPEN => ("브라우저에서 열기", "Open in browser"),
        PASTE_CONFIRM => ("붙여넣기", "Paste"),
        PASTE_CANCEL => ("취소", "Cancel"),
        FILE_PASTE_FAILED => ("파일 경로를 붙여넣지 못했습니다. 터미널의 셸과 경로를 확인하고 다시 시도하세요.", "Could not paste the file path. Check the terminal shell and path, then try again."),
        REMOTE_SENDING => ("전송 중…", "Sending…"),
        REMOTE_SENDING_COUNT => ("전송 중 ({count})…", "Sending ({count})…"),
        REMOTE_SENDING_TIP => ("원격 호스트로 파일·이미지를 전송하고 있습니다.", "Sending pasted or dropped file to the remote host."),
        PASTE_WARNING => ("⚠ 여러 줄 붙여넣기 경고 ({lines}줄): 이 프로그램은 bracketed paste를 쓰지 않아 줄바꿈이 바로 실행될 수 있습니다 — {preview}", "⚠ Multiline paste warning ({lines} lines): this program does not use bracketed paste, so newlines may execute immediately — {preview}"),
    }
    crash {
        TITLE => ("Krill이 지난번에 비정상 종료됐습니다", "Krill quit unexpectedly last time"),
        BUNDLE => ("진단 번들 만들기", "Create diagnostic bundle"),
        DISMISS => ("닫기", "Close"),
        BUNDLE_FAILED => ("진단 번들을 만들지 못했습니다", "Could not create the diagnostic bundle"),
        BUNDLE_FAILED_DETAIL => ("{error}\n크래시 로그는 남겨 두었고 다음 실행 때 다시 묻습니다.", "{error}\nThe crash logs were kept and you will be asked again next launch."),
        DETAIL => ("크래시 로그 {n}개가 남아 있습니다. 진단 번들은 API 키·토큰·PEM·사용자명을 가린 텍스트 파일이며 자동으로 보내지 않습니다.", "{n} crash logs remain. The diagnostic bundle is a text file with API keys, tokens, PEM data, and usernames redacted. It is never sent automatically."),
    }
    sidebar {
        TITLE => ("워크트리", "Worktrees"),
        NEEDS_YOU => ("확인 필요", "Needs You"),
        EMPTY => ("열린 프로젝트 없음", "No projects open"),
        EMPTY_HINT => ("폴더나 git 저장소를 열면 프로젝트 > 워크트리 > 세션으로 정리됩니다.", "Open a folder or Git repository to see projects, worktrees, and sessions here."),
        PROJECTS => ("프로젝트", "Projects"),
        FOLDER => ("폴더", "Folder"),
        REFRESH => ("새로고침", "Refresh"),
        PIN => ("핀 고정 / 해제", "Pin / Unpin"),
        RENAME => ("이름 변경", "Rename"),
        SAVE => ("저장", "Save"),
        CANCEL => ("취소", "Cancel"),
        SESSIONS => ("세션", "Session"),
        SESSION_COUNT => ("세션 {n}개", "{n} sessions"),
        SESSION => ("세션", "Session"),
        LOOSE_SESSIONS => ("작업 폴더 미확인 세션", "Sessions without a folder"),
        LOOSE_SESSIONS_HINT => (
            "작업 폴더를 알 수 없어 프로젝트 아래에 넣지 못한 세션입니다(셸이 현재 폴더를 알리지 않는 경우 등).",
            "Sessions whose working folder is unknown, so they cannot be placed under a project (for example, the shell does not report its folder)."
        ),
        NEW_TERMINAL => ("여기서 새 터미널", "New terminal here"),
        OPEN_SESSION => ("세션 열기", "Open session"),
        CONTINUE_SESSION => ("새 세션에 이어하기…", "Continue in new session…"),
        CLOSE_SESSION => ("세션 종료…", "End session…"),
        NEW_WORKTREE => ("새 워크트리", "New worktree"),
        REPOSITORY => ("저장소", "Repository"),
        DIRTY_COUNT => ("미커밋 {n}개", "{n} uncommitted"),
        OPEN_IN => ("{app}에서 열기", "Open in {app}"),
        FOLD => ("접기", "Collapse"),
        UNFOLD => ("펼치기", "Expand"),
        STATE_0 => ("작업 중", "Working"),
        STATE_1 => ("입력 대기", "Waiting for input"),
        STATE_2 => ("승인 대기", "Waiting for approval"),
        STATE_3 => ("완료", "Done"),
        STATE_4 => ("종료", "Exited"),
        STATE_5 => ("알 수 없음", "Unknown"),
        UNREAD => ("미확인", "Unread"),
        HOST_LOCAL => ("내 Mac", "My Mac"),
        HOST_CONNECTED => ("연결됨", "Connected"),
        HOST_CONNECTING => ("연결 중", "Connecting"),
        HOST_DISCONNECTED => ("끊김", "Disconnected"),
        HOST_NEEDS_LOGIN => ("로그인 필요 (인증 실패)", "Needs login (auth failed)"),
        HOST_RECONNECTING => ("다시 연결하는 중", "Reconnecting"),
        HOST_RECONNECT => ("다시 연결", "Reconnect"),
        HOST_REASON_OFFLINE => ("꺼져 있음", "Offline"),
        HOST_REASON_AUTH => ("인증 거부", "Auth rejected"),
        HOST_REASON_REFUSED => ("원격 로그인 꺼짐", "Remote Login off"),
        HOST_REASON_NO_KRILL => ("Krill 없음", "Krill not running"),
        DAEMON_SLOW => (
            "Krill 데몬 응답이 늦어 다시 시도하는 중입니다",
            "The Krill daemon is slow to respond. Retrying…"
        ),
        SESSION_ACCOUNT_SWITCH => ("세션 계정 변경", "Change session account"),
        SESSION_ACCOUNT_CANCEL => ("계정 전환 취소", "Cancel account switch"),
        SESSION_ACCOUNT => ("계정 {label}", "Account {label}"),
        INFERRED_STATUS_TOOLTIP => ("터미널 제목이나 화면에서 추정한 상태입니다. 실제 상태와 다를 수 있습니다.", "Status inferred from the terminal title or screen. It may differ from the actual state."),
        COORD_BADGE => ("지휘자", "coord"),
        SEARCH_SHORT => ("검색", "Search"),
        NAV_AGENT_DASHBOARD => ("에이전트 대시보드", "Agent Dashboard"),
        NAV_AUTOMATIONS => ("자동화", "Automations"),
        NAV_BOTS => ("봇", "Bots"),
        NAV_BOTS_ATTENTION => ("확인 필요 {n}건", "{n} needing attention"),
        NEW_BOT => ("새 봇", "New bot"),
        HIDE_FROM_SIDEBAR => ("사이드바에서 숨기기", "Hide from sidebar"),
        NAV_MOBILE => ("Krill 모바일", "Krill Mobile"),
        SIDEBAR_SCOPE_ALL => ("전체", "All"),
        SIDEBAR_SCOPE_PROJECTS => ("프로젝트", "Projects"),
        SIDEBAR_SCOPE_TOOLS => ("봇 · 도구", "Bots & Tools"),
        HIDING_DISCOVERED_ONE => ("감지된 워크트리 1개 숨김", "Hiding 1 discovered worktree"),
        HIDING_DISCOVERED => ("감지된 워크트리 {n}개 숨김", "Hiding {n} discovered worktrees"),
        SHOWING_DISCOVERED_ONE => ("감지된 워크트리 1개 표시 중", "Showing 1 discovered worktree"),
        SHOWING_DISCOVERED => ("감지된 워크트리 {n}개 표시 중", "Showing {n} discovered worktrees"),
        REVEAL_ACTIVE => ("활성 워크트리로 이동", "Reveal active worktree"),
        WORKSPACE_OPTIONS => ("워크스페이스 옵션", "Workspace options"),
        WORKSPACE_OPTIONS_ACTIVE => ("워크스페이스 옵션(필터 {n}개)", "Workspace options ({n} filters)"),
        SHOW_SECTION => ("표시", "Show"),
        HOSTS_ROW => ("호스트", "Hosts"),
        ALL_HOSTS => ("모든 호스트", "All hosts"),
        ALL_HOSTS_DETAIL => ("모든 호스트 표시", "Show every host"),
        HOSTS_SELECTED_COUNT => ("호스트 {n}개", "{n} hosts"),
        ALL_PROJECTS => ("모든 프로젝트", "All projects"),
        PROJECTS_SELECTED_COUNT => ("프로젝트 {n}개", "{n} projects"),
        PROJECT_SEARCH_PLACEHOLDER => ("프로젝트 검색…", "Search projects…"),
        PROJECT_SEARCH_CLEAR => ("검색어 지우기", "Clear search"),
        NO_MATCHING_PROJECTS => ("일치하는 프로젝트 없음", "No matching projects"),
        SELECT_ALL => ("모두 선택", "Select all"),
        CLEAR_SELECTION => ("지우기", "Clear"),
        GROUP_BY => ("그룹화 기준", "Group by"),
        GROUP_BY_SHORT_NONE => ("없음", "None"),
        GROUP_BY_SHORT_STATUS => ("상태", "Status"),
        GROUP_BY_SHORT_REPO => ("프로젝트", "Project"),
        SORT_BY => ("정렬 기준", "Sort by"),
        SORT_BY_SMART => ("스마트 정렬", "Smart sort"),
        SORT_BY_RECENT => ("최근 활동순", "Recent activity"),
        SORT_BY_NAME => ("이름순", "Name"),
        SORT_BY_CREATED => ("수동", "Manual"),
        SORT_BY_SHORT_SMART => ("스마트", "Smart"),
        SORT_BY_SHORT_RECENT => ("최근", "Recent"),
        SORT_BY_SHORT_NAME => ("이름", "Name"),
        SORT_BY_SHORT_CREATED => ("수동", "Manual"),
        FILTERS => ("필터", "Filters"),
        FILTER_HIDE_SLEEPING => ("유휴/수면 워크트리 숨기기", "Hide sleeping worktrees"),
        FILTER_ALWAYS_SHOW_DEFAULT => ("기본 브랜치는 항상 표시", "Always show default branch"),
        FILTER_HIDE_AUTOMATION => ("자동화 워크트리 숨기기", "Hide automation worktrees"),
        FILTER_HIDE_CLI => ("CLI 생성 워크트리 숨기기", "Hide CLI worktrees"),
        FOLLOW_SESSION => ("열린 세션으로 자동 스크롤", "Scroll to the open session"),
        FILTER_RESET => ("필터 초기화", "Reset filters"),
        CARD_LAYOUT => ("카드 레이아웃", "Card layout"),
        CARD_LAYOUT_DETAILED => ("상세 카드 (2~3줄)", "Detailed (2–3 lines)"),
        CARD_LAYOUT_COMPACT => ("압축 카드 (1줄)", "Compact (1 line)"),
        CARD_LAYOUT_SHORT_DETAILED => ("상세", "Detailed"),
        CARD_LAYOUT_SHORT_COMPACT => ("콤팩트", "Compact"),
        CARD_PROPERTIES => ("속성 표시", "Show properties"),
        SHOW_PROPERTIES_HOVER => ("호버", "Hover"),
        COMPACT_HOVER_HINT => ("콤팩트 모드에서는 호버 시 표시", "Shown on hover in compact mode"),
        PROP_ISSUE => ("이슈 배지", "Issue badge"),
        PROP_COMMENT => ("코멘트 줄", "Comment line"),
        PROP_PORTS => ("리스닝 포트 배지", "Listening ports"),
        PROP_BRANCH => ("브랜치명 부제", "Branch subtitle"),
        PROP_HOST => ("호스트 배지", "Host badge"),
        STATUS_TODO => ("할 일", "Todo"),
        STATUS_IN_PROGRESS => ("진행 중", "In Progress"),
        STATUS_IN_REVIEW => ("검토 중", "In Review"),
        STATUS_COMPLETED => ("완료", "Completed"),
        CREATE_CHILD_WORKTREE => ("자식 워크트리 만들기…", "Create Child Worktree…"),
        SET_PARENT_WORKSPACE => ("부모 워크트리 설정…", "Set Parent Workspace…"),
        REMOVE_PARENT => ("부모 연결 해제", "Remove Parent"),
        SLEEP_WORKTREE => ("워크트리 수면 전환", "Sleep"),
        WAKE_WORKTREE => ("워크트리 깨우기", "Wake"),
        SLEEP_WITH_DESCENDANTS => ("자손 포함 수면 전환 ({n})", "Sleep with Descendants ({n})"),
        DELETE_WORKTREE => ("워크트리 삭제", "Delete"),
        DELETE_WITH_DESCENDANTS => ("자손 포함 삭제 ({n})", "Delete with Descendants ({n})"),
        DELETE_TITLE => ("워크트리 삭제", "Delete worktree"),
        DELETE_DESC => ("'{name}'을(를) 삭제합니다. 이 작업은 되돌릴 수 없습니다.", "Delete '{name}'? This cannot be undone."),
        DELETE_DESC_WITH_DESCENDANTS => ("'{name}'과(와) 자손 워크트리 {n}개를 삭제합니다. 이 작업은 되돌릴 수 없습니다.", "Delete '{name}' and {n} descendant worktrees? This cannot be undone."),
        DELETE_DIRTY => ("미커밋 변경 {n}개가 있습니다.", "{n} uncommitted changes."),
        DELETE_FORCE => ("미커밋 변경도 함께 삭제합니다 (강제 삭제)", "Also delete uncommitted changes (force)"),
        DELETE_CONFIRM => ("삭제", "Delete"),
        CHILD_COUNT => ("{n} 하위", "{n} children"),
        FOLD_CHILDREN => ("자식 워크트리 {n}개 접기", "Collapse {n} children"),
        UNFOLD_CHILDREN => ("자식 워크트리 {n}개 펼치기", "Expand {n} children"),
        PINNED_GROUP => ("고정됨", "Pinned"),
        COPY_PATH => ("경로 복사", "Copy Path"),
        COPY_NAME => ("이름 복사", "Copy Name"),
        MARK_READ => ("읽음으로 표시", "Mark as Read"),
        PROJECT_SETTINGS => ("프로젝트 설정…", "Project Settings…"),
        REMOVE_PROJECT => ("프로젝트 제거", "Remove Project"),
        REMOVE_PROJECT_CONFIRM => ("사이드바에서 프로젝트를 제거할까요? 파일과 실행 중인 세션은 유지됩니다.", "Remove this project from the sidebar? Files and running sessions are kept."),
        LAST_PROMPT_LABEL => ("마지막 프롬프트", "Last prompt"),
        PREV_PROMPT_PREFIX => ("이전", "Prev"),
        PROMPT_HISTORY_BTN => ("히스토리", "History"),
        PROMPT_COPY_BTN => ("복사", "Copy"),
        PROMPT_COPIED => ("프롬프트 복사됨", "Prompt copied"),
        PROMPT_TIMELINE_TITLE => ("최근 프롬프트 히스토리", "Recent Prompt History"),
        TURN_BADGE => ("턴 {n}", "Turn {n}"),
        REPO_LOAD_LOADING_ARIA => ("Git 상태 확인 중", "Loading git status"),
        REPO_LOAD_TIMED_OUT_ARIA => ("Git 상태 응답 지연", "Git status timed out"),
        REPO_LOAD_CHECKING_TIP => ("Git 상태 확인 중", "Checking git status"),
        REPO_LOAD_SLOW_LABEL => ("지연", "Slow"),
        REPO_LOAD_SLOW_TIP => ("이 저장소의 Git 상태 응답이 지연되고 있습니다 (다른 저장소는 정상 표시)", "Git status timed out for this repository (other repositories remain unaffected)"),
    }
    link {
        RECONNECTING => ("세션 데몬에 다시 연결하는 중… 세션은 krill-holder가 보관하고 있습니다", "Reconnecting to the session daemon… krill-holder is keeping your sessions"),
        FAILED => ("세션 데몬에 연결하지 못했습니다", "Could not connect to the session daemon"),
        RETRYING => ("다시 시도하는 중", "Retrying"),
        JOB_RESTRICTED => ("작업 스케줄러 같은 제한된 환경에서 실행돼 세션 데몬을 띄울 수 없습니다. 시작 메뉴나 시작프로그램 폴더에서 Krill을 실행하세요", "Krill was started in a restricted environment such as Task Scheduler and cannot start the session daemon. Start Krill from the Start menu or the Startup folder"),
        UNCERTAIN => ("전달됐는지 알 수 없는 입력(다시 보내지 않음)", "Input delivery uncertain (not resent)"),
        EXPIRED => ("5분이 지나 보내지 않은 입력", "Input not sent after five minutes"),
        NEW_SESSION => ("새 셸이라 보내지 않은 입력", "Input not sent to the new shell"),
        SESSION_CLOSED => ("세션이 끝나 보내지 않은 입력", "Input not sent because the session ended"),
        FULL => ("보류 한도를 넘어 보내지 않은 입력", "Input not sent because the queue is full"),
        UNSUPPORTED => ("데몬이 입력 프로토콜을 지원하지 않아 보내지 않은 입력", "Input not sent because the daemon does not support the input protocol"),
        ACCOUNT_SWITCH_FAILED => ("계정 전환이 실패해 보내지 않은 입력", "Input not sent because the account switch failed"),
        STALLED => ("칸의 응답이 멈췄습니다 — 데몬이 멈췄을 수 있습니다", "Pane is not responding — the daemon may have stalled"),
        HISTORY_LIMIT => ("기록 캐시 한도에 도달했습니다. 현재 화면은 유지되며, 맨 아래로 돌아가면 새 기록 보기를 엽니다.", "History cache metadata limit reached. Current view is retained; return to the bottom to open a new view."),
        HISTORY_MISSING => ("원본 기록을 더 이상 불러올 수 없습니다. 현재 화면은 유지되며, 맨 아래로 돌아가면 새로고침됩니다.", "Original history is no longer available. Current view is retained; return to the bottom to refresh."),
        HISTORY_EXPIRED => ("기록 보기가 변경되었거나 만료되었습니다. 현재 화면은 유지되며, 맨 아래로 돌아가면 새로고침됩니다.", "History view changed or expired. Current view is retained; return to the bottom to refresh."),
    }
    menu_bar {
        OPEN => ("창 열기", "Open window"),
        QUIT => ("완전 종료", "Quit Krill"),
        DISCONNECTED => ("Krill · 연결 끊김", "Krill · Disconnected"),
        WORKING => ("작업 중", "Working"),
        WAITING => ("대기", "Waiting"),
    }
    alert {
        SESSION_NUMBER => ("세션 #{id}", "Session #{id}"),
        WAITING => ("입력 대기", "Waiting for input"),
        BLOCKED => ("권한 승인 대기", "Waiting for permission"),
        DONE => ("작업 완료", "Work completed"),
        WAITING_BODY => ("에이전트가 입력을 기다리고 있습니다.", "The agent is waiting for input."),
        BLOCKED_BODY => ("에이전트가 권한 승인을 기다리고 있습니다.", "The agent is waiting for permission approval."),
        DONE_BODY => ("에이전트 작업이 완료되었습니다.", "The agent has completed its work."),
        BELL => ("터미널 벨", "Terminal bell"),
        BELL_BODY => ("터미널에서 벨이 울렸습니다.", "The terminal rang the bell."),
    }
    add_project {
        TITLE => ("프로젝트 추가", "Add a project"),
        BROWSE => ("폴더 찾아보기", "Browse folder"),
        BROWSE_DESC => ("로컬 폴더나 Git 레포를 새 탭으로 엽니다", "Open a local folder or Git repo in a new tab"),
        OTHER => ("다른 추가 방법", "Other ways to add"),
        CLONE => ("URL에서 복제", "Clone from URL"),
        CLONE_DESC => ("원격 Git 레포를 복제합니다", "Clone a remote Git repo"),
        CREATE => ("새 프로젝트 만들기", "Create a new project"),
        CREATE_DESC => ("빈 폴더에서 시작합니다(git init)", "Start from an empty folder (git init)"),
        URL => ("Git URL", "Git URL"),
        URL_PLACEHOLDER => ("https://github.com/owner/repo.git", "https://github.com/owner/repo.git"),
        BAD_URL => ("레포 URL을 입력하세요", "Enter a repository URL"),
        BACK => ("뒤로", "Back"),
        CLONE_SUBMIT => ("위치 선택 후 복제", "Choose location and clone"),
        CLONE_LOCATION => ("복제할 위치", "Clone into"),
        LOCATION => ("실행 위치", "Execution location"),
        REMOTE_PATH => ("호스트 경로", "Path on host"),
        REMOTE_PATH_PLACEHOLDER => ("/home/user/project", "/home/user/project"),
        REMOTE_PATH_BAD => ("호스트의 절대 경로를 입력하세요", "Enter an absolute path on the host"),
        REMOTE_DEST => ("호스트에 복제할 폴더", "Destination folder on host"),
        OPEN_SUBMIT => ("열기", "Open"),
        CREATE_SUBMIT => ("만들기", "Create"),
        CLONE_SUBMIT_REMOTE => ("복제", "Clone"),
        CLOSE => ("닫기", "Close"),
        SERVER_BROWSE_TITLE => ("서버 파일 시스템 찾아보기", "Browse server filesystem"),
        SERVER_BROWSE_SUBTITLE => ("디렉터리로 이동한 후 선택을 클릭하여 선택합니다.", "Navigate to a directory, then click Select."),
        SERVER_BROWSE_FILTER_PLACEHOLDER => ("필터링하려면 입력하거나 경로를 입력하세요...", "Type to filter or enter a path..."),
        SERVER_BROWSE_UP => ("상위 폴더로 이동", "Go to parent directory"),
        SERVER_BROWSE_HOME => ("홈 폴더로 이동", "Go to home directory"),
        SERVER_BROWSE_LOADING => ("폴더 목록을 불러오는 중…", "Loading directory…"),
        SERVER_BROWSE_EMPTY => ("하위 폴더가 없습니다", "No subdirectories"),
        SERVER_BROWSE_NO_MATCH => ("일치하는 폴더가 없습니다", "No matching folders"),
        SERVER_BROWSE_FOOTER_OPEN => ("이 호스트에서 프로젝트로 열립니다 · {path}", "Opens as a project on this host · {path}"),
        SERVER_BROWSE_FOOTER_CLONE => ("이 호스트의 선택 폴더에 복제합니다 · {path}", "Clones into this folder on this host · {path}"),
        SERVER_BROWSE_SELECT => ("폴더 선택", "Select folder"),
        SERVER_BROWSE_CANCEL => ("취소", "Cancel"),
        SERVER_BROWSE_BROWSE_BTN => ("찾아보기", "Browse"),
        SERVER_BROWSE_UNAVAILABLE => ("원격 탐색기를 사용할 수 없습니다. 경로를 직접 입력해 열 수 있습니다.", "Remote browser is unavailable. You can still type a path directly."),
    }
    continue_session {
        TITLE => ("새 세션에 이어하기", "Continue in new session"),
        SUBTITLE => ("현재 세션(s{id})의 최근 터미널 맥락을 새 에이전트 탭으로 전달합니다.", "Pass recent terminal context from session s{id} to a new agent tab."),
        TARGET_AGENT => ("대상 에이전트", "Target agent"),
        PROMPT_LABEL => ("추가 지시사항", "Additional instructions"),
        OPTIONAL => ("[선택]", "[Optional]"),
        PROMPT_PLACEHOLDER => ("새 세션에서 이어서 할 작업을 입력하세요 (비우면 기본 이어하기 지시 전송)", "Instructions for the new session (leave blank for default handoff prompt)"),
        CANCEL => ("취소", "Cancel"),
        SUBMIT => ("새 세션 시작", "Start new session"),
        CLOSE => ("닫기", "Close"),
    }
    worktree {
        TITLE => ("워크트리 만들기", "Create worktree"),
        HOST_LABEL => ("실행 위치", "Run on"),
        HOST_SEARCH => ("호스트 검색…", "Search hosts…"),
        REPO_LABEL => ("프로젝트", "Project"),
        PROJECT_PLACEHOLDER => ("프로젝트 선택", "Choose project"),
        PROJECT_SEARCH => ("프로젝트 검색…", "Search projects…"),
        NAME_LABEL => ("이름", "Name"),
        BASE_LABEL => ("시작 브랜치", "Branch from"),
        SEARCH_BRANCHES => ("브랜치 검색…", "Search branches…"),
        DEFAULT_BRANCH => ("기본 브랜치", "Default branch"),
        BRANCHES_UNAVAILABLE => ("브랜치 목록을 불러오지 못했습니다. 고급 옵션에서 ref를 직접 지정할 수 있습니다.", "Could not load branches. Enter a ref in Advanced options."),
        NO_BRANCHES => ("일치하는 브랜치가 없습니다", "No branches found"),
        CUSTOM_REF => ("직접 ref 지정", "Custom ref"),
        ADVANCED => ("고급 옵션", "Advanced"),
        OPTIONAL => ("[선택]", "[Optional]"),
        NAME => ("워크트리 이름 (비우면 자동 생성)", "Worktree name (blank to generate)"),
        BASE => ("비우면 기본 브랜치", "Blank for default branch"),
        FOLDER_NOTICE => ("git 저장소가 아닌 폴더라 별도 워크트리(복사본·브랜치)를 만들 수 없습니다. 만들기를 누르면 이 폴더를 그대로 열고, 고른 에이전트도 이 폴더에서 시작합니다.", "This folder is not a git repository, so no separate worktree (copy or branch) can be created. Create opens this folder as-is and starts any selected agents here."),
        CREATE => ("만들기", "Create"),
        CLOSE => ("닫기", "Close"),
        CREATING => ("생성 중… 큰 레포는 수 초 걸릴 수 있습니다", "Creating… Large repositories may take a few seconds"),
        CREATING_ROW => ("워크트리 생성 중…", "Creating worktree…"),
        NAME_TOO_LONG => ("이름은 UTF-8 255바이트 이하여야 합니다.", "Name must be at most 255 UTF-8 bytes."),
        UNSUPPORTED => ("데몬이 워크트리 생성을 지원하지 않습니다. 데몬을 업데이트하세요", "The daemon does not support worktree creation. Update the daemon."),
        UNEXPECTED => ("데몬이 예상하지 못한 응답을 보냈습니다", "The daemon sent an unexpected response"),
        UNTRUSTED => ("이 레포의 setup 스크립트를 아직 승인하지 않았습니다. 내용을 확인하세요.", "This repository’s setup script has not been approved. Review its contents."),
        APPROVE => ("승인하고 실행", "Approve and run"),
        SKIP => ("setup 건너뛰기", "Skip setup"),
        PREPARING => ("사전 준비 중… (최대 512 MiB, 5분 뒤 정리)", "Preparing… (up to 512 MiB, cleaned up after 5 min)"),
        PREPARED => ("사전 준비 완료", "Prepared"),
        CANCEL_PREPARATION => ("사전 준비 취소", "Cancel preparation"),
        CREATED => ("만들었습니다", "Created"),
        SETUP => ("setup 세션", "Setup session"),
        SYMLINKS_PREVIEW => ("공유 심볼릭 링크: {paths}", "Shared symlinks: {paths}"),
        SETUP_PREVIEW => ("자동 setup 훅: {script}", "Setup hook: {script}"),
        ARCHIVE_PREVIEW => ("삭제 전 archive 훅: {script}", "Archive hook: {script}"),
        PROMPT_TITLE => ("Setup 스크립트 감지됨 ({source})", "Setup script detected ({source})"),
        PROMPT_DESC => ("새 워크트리 생성 시 자동으로 실행할까요?", "Run automatically when creating new worktrees?"),
        PROMPT_ENABLE => ("승인 및 저장", "Approve & Save"),
        PROMPT_DISMISS => ("숨기기", "Dismiss"),
        PROMPT_SETTINGS => ("설정 열기", "Open Settings"),
        PARENT_LABEL => ("부모 워크트리", "Parent worktree"),
        AGENTS_LABEL => ("에이전트 실행 (복수 선택 시 Fan-Out)", "Launch agents (multi-select for Fan-Out)"),
        INITIAL_PROMPT_LABEL => ("초기 프롬프트", "Initial prompt"),
        INITIAL_PROMPT_PLACEHOLDER => ("생성 직후 에이전트에 보낼 초기 지시문", "Initial instructions to send after creation"),
    }
    resources {
        TITLE => ("리소스", "Resources"),
        APP => ("앱", "App"),
        DAEMON => ("데몬", "Daemon"),
        DISK => ("디스크", "Disk"),
        TOTAL => ("합계", "Total"),
        SESSION => ("세션", "Session"),
        EXITED => ("종료됨", "Exited"),
        KILL => ("×", "×"),
        RESTART => ("데몬 재시작", "Restart daemon"),
        RESTART_TITLE => ("데몬을 재시작할까요?", "Restart the daemon?"),
        RESTART_DETAIL => ("세션은 그대로 유지됩니다. 재시작하는 동안 화면이 잠깐 재연결됩니다.", "Sessions keep running. The screen briefly reconnects during restart."),
        RESTART_SENT => ("데몬 재시작을 요청했습니다", "Daemon restart requested"),
        KILL_TITLE_NAMED => ("{name}을(를) 종료할까요?", "End {name}?"),
        KILL_DETAIL => ("세션의 프로세스(에이전트 포함)를 끝냅니다. 되돌릴 수 없습니다.", "End the session’s processes, including its agent. This cannot be undone."),
        KILL_CONFIRM => ("종료", "End session"),
        KILL_SENT => ("세션 종료를 요청했습니다", "Session termination requested"),
        CANCEL => ("취소", "Cancel"),
        FAILED => ("측정 실패", "Measurement failed"),
        OUTDATED => ("데몬 업데이트 필요", "Daemon update required"),
    }
    diff {
        TITLE => ("변경 사항", "Changes"),
        FILES => ("파일", "Files"),
        FILES_TOOLTIP => (platform_text!("파일 탐색기 (⇧⌘E)", "파일 탐색기 (Ctrl+Alt+Shift+E)"), platform_text!("File Explorer (⇧⌘E)", "File Explorer (Ctrl+Alt+Shift+E)")),
        REFRESH => ("변경 파일 새로고침", "Refresh changed files"),
        COLLAPSE => (platform_text!("오른쪽 패널 접기 (⌥⌘B)", "오른쪽 패널 접기 (Ctrl+Alt+B)"), platform_text!("Collapse right panel (⌥⌘B)", "Collapse right panel (Ctrl+Alt+B)")),
        WORKTREE => ("작업 트리", "Working tree"),
        INDEX => ("스테이징", "Staged"),
        LOADING => ("변경 사항을 읽는 중…", "Loading changes…"),
        EMPTY => ("변경 파일을 선택하세요", "Select a changed file"),
        BINARY => ("바이너리", "Binary"),
        LIMITED => ("변경 목록이 상한에 도달했습니다", "Change list limit reached"),
        OPEN_IN_EDITOR => ("에디터로 열기", "Open in Editor"),
        EXPLORER_FILTER => ("파일 이름 필터…", "Filter by file name…"),
        EXPLORER_NEW_FILE => ("새 파일", "New File"),
        EXPLORER_NEW_FOLDER => ("새 폴더", "New Folder"),
        EXPLORER_DOTFILES => ("숨김 파일 표시 (.dotfiles)", "Show hidden files (.dotfiles)"),
        EXPLORER_IGNORED => ("Git 무시 파일 표시 (.gitignore)", "Show gitignored files (.gitignore)"),
        EXPLORER_COLLAPSE_ALL => ("폴더 모두 접기", "Collapse all folders"),
        EXPLORER_RENAME => ("이름 변경", "Rename"),
        EXPLORER_DELETE => ("휴지통으로 이동", "Move to Trash"),
        EXPLORER_DELETE_FILE_TITLE => ("파일 '{name}'을(를) 휴지통으로 이동할까요?", "Move file '{name}' to Trash?"),
        EXPLORER_DELETE_FOLDER_TITLE => ("폴더 '{name}'을(를) 휴지통으로 이동할까요?", "Move folder '{name}' to Trash?"),
        EXPLORER_DELETE_FILE_DESC => ("파일이 운영체제 휴지통으로 이동됩니다.", "The file will be moved to the operating system Trash."),
        EXPLORER_DELETE_FOLDER_DESC => ("폴더와 하위 항목이 모두 운영체제 휴지통으로 이동됩니다.", "The folder and its contents will be moved to the operating system Trash."),
        EXPLORER_COPY_PATH => ("절대 경로 복사", "Copy Path"),
        EXPLORER_COPY_REL_PATH => ("상대 경로 복사", "Copy Relative Path"),
        EXPLORER_REVEAL_FINDER => (platform_text!("Finder에서 보기", "파일 탐색기에서 보기"), platform_text!("Reveal in Finder", "Show in File Explorer")),
        EXPLORER_IGNORED_LABEL => ("git", "git"),
        EXPLORER_CANCEL => ("취소", "Cancel"),
        EXPLORER_EMPTY => ("표시할 파일이 없습니다", "No files to show"),
        EXPLORER_FILTER_EMPTY => ("일치하는 파일이 없습니다", "No matching files"),
        EXPLORER_LOADING => ("파일 목록을 읽는 중…", "Loading files…"),
        SEARCH => ("검색", "Search"),
        SEARCH_TOOLTIP => (platform_text!("워크스페이스 검색 (⇧⌘F)", "워크스페이스 검색 (Ctrl+Alt+Shift+F)"), platform_text!("Search in Workspace (⇧⌘F)", "Search in Workspace (Ctrl+Alt+Shift+F)")),
        SEARCH_PLACEHOLDER => ("파일에서 검색…", "Search in files…"),
        SEARCH_CASE_LABEL => ("Aa", "Aa"),
        SEARCH_WORD_LABEL => ("ab", "ab"),
        SEARCH_CASE_SENSITIVE => ("대소문자 구분", "Match Case"),
        SEARCH_WHOLE_WORD => ("단어 단위 일치", "Match Whole Word"),
        SEARCH_REGEX => ("정규식 사용", "Use Regular Expression"),
        SEARCH_INCLUDE_LABEL => ("포함할 파일", "Include"),
        SEARCH_INCLUDE_PLACEHOLDER => ("예: *.ts, src/**", "e.g. *.ts, src/**"),
        SEARCH_EXCLUDE_LABEL => ("제외할 파일", "Exclude"),
        SEARCH_EXCLUDE_PLACEHOLDER => ("예: *.test.ts, dist/**", "e.g. *.test.ts, dist/**"),
        SEARCH_SUMMARY => ("{files}개 파일에서 {matches}개 결과", "{matches} results in {files} files"),
        SEARCH_TRUNCATED => ("{files}개 파일에서 {matches}+개 결과 (일부 생략)", "{matches}+ results in {files} files (results truncated)"),
        SEARCH_IDLE => ("검색어를 입력해 워크스페이스 파일을 검색하세요", "Type to search across files in this worktree"),
        SEARCH_LOADING => ("검색 중…", "Searching…"),
        SEARCH_NO_RESULTS => ("일치하는 결과가 없습니다", "No results found"),
        SEARCH_REMOTE_UNSUPPORTED => ("원격 호스트 작업공간은 아직 검색할 수 없습니다", "Searching a remote host workspace is not supported yet"),
        REMOTE_DISCONNECTED => ("원격 호스트에 연결되지 않았습니다. 연결되면 변경 사항을 불러옵니다", "Not connected to the remote host. Changes load once it connects"),
        SEARCH_COPY_LINE_PATH => ("상대 경로:줄 복사", "Copy Path:Line"),
        SEARCH_FILE_MORE_MATCHES => ("이 파일에 +{count}개 이상 일치 항목 생략", "+{count} more matches in this file"),
        SEARCH_FILE_MORE_MATCHES_SINGLE => ("이 파일에 추가 일치 항목 더 있음", "More matches in this file"),
    }
    editor {
        QUICK_OPEN_FAILED => ("파일 목록을 불러오지 못했습니다", "Couldn't load the file list"),
        DELETED => ("디스크에서 지워진 파일입니다.", "The file was deleted on disk."),
        OPEN_FAILED => ("파일을 열 수 없습니다: {error}", "Cannot open file: {error}"),
        TOO_LARGE => ("파일이 너무 커서 에디터로 열지 않습니다 ({size} MiB, 한도 {limit} MiB)", "File is too large for the editor ({size} MiB, limit {limit} MiB)"),
        BINARY => ("텍스트 파일이 아니라 에디터로 열 수 없습니다", "Not a text file; cannot open in the editor"),
        NOT_UTF8 => ("UTF-8 텍스트가 아니라 에디터로 열 수 없습니다", "Not UTF-8 text; cannot open in the editor"),
        DIRECTORY => ("폴더는 에디터로 열 수 없습니다", "Folders cannot be opened in the editor"),
        NOT_FILE => ("일반 파일이 아니라(파이프·소켓·장치) 에디터로 열 수 없습니다", "Not a regular file (pipe, socket or device); cannot open in the editor"),
        REMOTE_DISCONNECTED => ("원격 호스트에 연결되지 않았습니다. 연결되면 파일을 불러옵니다.", "Not connected to the remote host. The file loads once it connects."),
        PREVIEW => ("미리보기", "Preview"),
        SOURCE => ("원본", "Source"),
        OPEN_BROWSER => ("브라우저로 열기", "Open in Browser"),
        OPEN_BROWSER_TOOLTIP => ("기본 웹 브라우저에서 이 HTML 파일을 엽니다", "Open this HTML file in your default web browser"),
        TABLE => ("표", "Table"),
        CELLS => ("셀", "Cells"),
        IMAGE => ("이미지", "Image"),
    }
    search {
        CASE_LABEL => ("Aa", "Aa"),
        REGEX_LABEL => (".*", ".*"),
        CASE_SENSITIVE => ("대소문자 구분", "Match Case"),
        REGEX => ("정규식", "Regular Expression"),
        INVALID_REGEX => ("올바르지 않은 정규식", "Invalid regular expression"),
        PLACEHOLDER => (platform_text!("터미널 검색 (⌘F)", "터미널 검색 (Ctrl+Shift+F)"), platform_text!("Search terminal (⌘F)", "Search terminal (Ctrl+Shift+F)")),
        PREV => ("이전 일치 (↑)", "Previous match (↑)"),
        NEXT => ("다음 일치 (↓)", "Next match (↓)"),
        CLOSE => ("검색 닫기 (Esc)", "Close search (Esc)"),
        EMPTY => ("0건", "0 matches"),
        INCOMPLETE => ("일부 검색", "Partial"),
        INCOMPLETE_HELP => ("일부 기록을 검색하지 못했습니다. 검색을 다시 실행할 수 있습니다.", "Some history could not be searched. You can run the search again."),
        STALE => ("오래됨", "Stale"),
        WRAPPED => ("순환", "Wrapped"),
    }
    settings {
        KEYS_TEMPLATE => (
            platform_text!(
                "# 키 바인딩 재정의. 저장하면 바로 반영됩니다.\n# 값은 액션 이름(예: shell::NewTab, shell::SplitRight, shell::Jump, settings::ZoomIn).\n# 빈 문자열은 그 키의 기본 바인딩을 모두 끕니다. 한 액션의 기본 키만 끄려면 [disabled]에 적습니다.\n[bindings]\n# \"cmd-shift-t\" = \"shell::NewTab\"\n# \"cmd-d\" = \"\"\n# [disabled]\n# \"shell::NewWorktree\" = [\"cmd-n\"]\n",
                "# 키 바인딩 재정의. 저장하면 바로 반영됩니다.\n# 값은 액션 이름(예: shell::NewTab, shell::SplitRight, shell::Jump, settings::ZoomIn).\n# 빈 문자열은 그 키의 기본 바인딩을 모두 끕니다. 한 액션의 기본 키만 끄려면 [disabled]에 적습니다.\n[bindings]\n# \"ctrl-shift-t\" = \"shell::NewTab\"\n# \"ctrl-shift-d\" = \"\"\n# [disabled]\n# \"shell::NewWorktree\" = [\"ctrl-shift-n\"]\n"
            ),
            platform_text!(
                "# Key binding overrides. Saving applies changes immediately.\n# Values are action names (e.g. shell::NewTab, shell::SplitRight, settings::ZoomIn).\n# An empty string disables every default binding for that key. To disable one action's default key only, list it under [disabled].\n[bindings]\n# \"cmd-shift-t\" = \"shell::NewTab\"\n# \"cmd-d\" = \"\"\n# [disabled]\n# \"shell::NewWorktree\" = [\"cmd-n\"]\n",
                "# Key binding overrides. Saving applies changes immediately.\n# Values are action names (e.g. shell::NewTab, shell::SplitRight, settings::ZoomIn).\n# An empty string disables every default binding for that key. To disable one action's default key only, list it under [disabled].\n[bindings]\n# \"ctrl-shift-t\" = \"shell::NewTab\"\n# \"ctrl-shift-d\" = \"\"\n# [disabled]\n# \"shell::NewWorktree\" = [\"ctrl-shift-n\"]\n"
            ),
        ),
        TITLE => ("설정", "Settings"),
        THEME => ("테마", "Theme"),
        SYSTEM => ("시스템", "System"),
        LIGHT => ("라이트", "Light"),
        DARK => ("다크", "Dark"),
        DARK_THEME => ("다크 테마", "Dark theme"),
        THEME_MATCH => ("맞추기", "Match"),
        THEME_MATCH_TOOLTIP => ("터미널이 {name} 테마를 쓰고 있습니다. 앱 테마의 짝으로 맞춥니다.", "Terminals use {name}. Match them to the app theme."),
        THEME_TERMINAL_NAME => ("터미널: {name}", "Terminal: {name}"),
        LIGHT_THEME => ("라이트 테마", "Light theme"),
        UI_THEME_GRAPHITE => ("흑연", "Graphite"),
        UI_THEME_TRENCH => ("해구", "Trench"),
        UI_THEME_TOKYO_NIGHT => ("야광", "Tokyo Night"),
        UI_THEME_MOCHA => ("모카", "Catppuccin Mocha"),
        UI_THEME_ROSE_PINE => ("들장미", "Rosé Pine"),
        UI_THEME_PINE => ("해송", "Pine"),
        UI_THEME_AMETHYST => ("자수정", "Amethyst"),
        UI_THEME_PEAT => ("이탄", "Peat"),
        UI_THEME_MOONLIGHT => ("월광", "Moonlight"),
        UI_THEME_LIMESTONE => ("석회", "Limestone"),
        UI_THEME_CELADON => ("청자", "Celadon"),
        UI_THEME_GLACIER => ("빙하", "Glacier"),
        UI_THEME_DUSK => ("황혼", "Dusk"),
        UI_THEME_DEEP => ("심해", "Deep"),
        UI_THEME_ABYSS => ("심연", "Abyss"),
        UI_THEME_TIDEPOOL => ("조수", "Tidepool"),
        UI_THEME_GLOW => ("발광", "Glow"),
        UI_THEME_MIDNIGHT => ("자정", "Midnight"),
        UI_THEME_CLASSIC => ("기본", "Classic"),
        UI_THEME_PAPER => ("종이", "Paper"),
        ZOOM => ("UI 줌", "UI zoom"),
        STEP_DEC => ("{name} 줄이기", "Decrease {name}"),
        STEP_INC => ("{name} 늘리기", "Increase {name}"),
        RESET => ("기본값", "Reset"),
        NOTIFICATIONS => ("알림", "Notifications"),
        ON => ("켜기", "On"),
        OFF => ("끄기", "Off"),
        KEEP_AWAKE => ("잠자기 방지", "Keep awake"),
        AWAKE_ON => ("항상", "Always"),
        AWAKE_AGENT => ("작업 중", "While working"),
        AWAKE_OFF => ("끄기", "Off"),
        OPEN_SETTINGS => ("settings.toml 열기", "Open settings.toml"),
        OPEN_KEYS => ("keys.toml 열기 (키 바인딩)", "Open keys.toml (key bindings)"),
        NO_STATE_DIR => ("상태 디렉터리를 찾지 못해 설정을 저장할 수 없습니다", "Cannot save settings: state directory unavailable"),
        INVALID_SETTINGS => ("설정 형식이 올바르지 않습니다", "Invalid settings format"),
        SETTINGS_CONFLICT => ("다른 프로그램이 설정을 바꿨습니다. 다시 시도하십시오", "Settings were changed by another program. Please retry"),
        LANGUAGE => ("언어", "Language"),
        KO => ("한국어", "한국어"),
        EN => ("English", "English"),
        KEY_VALUE => ("{file}: \"{key}\" 값은 문자열이어야 합니다", "{file}: \"{key}\" must be a string"),
        EMPTY_KEY => ("{file}: 빈 키", "{file}: empty key"),
        TAB_ACCOUNTS => ("AI 제공자 계정", "AI Provider Accounts"),
        TERMINAL_THEME_IMPORTED_OK => ("테마 {count}개를 가져왔습니다.", "Imported {count} theme(s)."),
        TERMINAL_THEME_IMPORT_NONE => ("가져올 테마를 찾지 못했습니다.", "No themes found to import."),
        ACCOUNT_LOGIN => ("다시 로그인", "Sign in again"),
        ACCOUNT_LOGIN_REQUIRED => ("다시 로그인 필요", "Sign-in required"),
        ACCOUNT_WINDOW_RESET => ("리셋됨", "Reset"),
        ACCOUNT_STATUS_UNKNOWN => ("모름", "Unknown"),
        ACCOUNT_STATUS_STALE => ("오래됨", "Stale"),
        ACCOUNT_STATUS_ERROR => ("조회 오류", "Usage error"),
        ACCOUNT_STATUS_OK => ("정상", "Up to date"),
        ACCOUNT_STATUS_LIMITED => ("한도 도달", "Rate limited"),
        ACCOUNT_UPDATED_UNKNOWN => ("갱신 없음", "Not updated"),
        ACCOUNT_UPDATED_NOW => ("방금 전", "Just now"),
        ACCOUNT_UPDATED_SECONDS => ("{n}초 전", "{n}s ago"),
        ACCOUNT_UPDATED_MINUTES => ("{n}분 전", "{n}m ago"),
        ACCOUNT_UPDATED_HOURS => ("{n}시간 전", "{n}h ago"),
        ACCOUNT_UPDATED_DAYS => ("{n}일 전", "{n}d ago"),
        ACCOUNT_LOGIN_UNSUPPORTED => ("이 제공자의 로그인은 CLI에서 진행해 주세요", "Sign in to this provider using its CLI"),
        ACCOUNT_LOGIN_WAITING => ("브라우저에서 로그인 대기 중…", "Waiting for browser sign-in…"),
        ACCOUNT_LOGIN_LINK_PREPARING => ("로그인 링크 준비 중…", "Preparing sign-in link…"),
        ACCOUNT_LOGIN_LINK_COPIED_WAITING => ("로그인 링크를 복사했습니다. 브라우저에 붙여넣어 로그인하세요…", "Sign-in link copied. Paste it in your browser to sign in…"),
        ACCOUNT_LOGIN_COPY_LINK => ("로그인 링크 복사", "Copy sign-in link"),
        ACCOUNT_LOGIN_COPY_LINK_SHORT => ("링크 복사", "Copy link"),
        ACCOUNT_LOGIN_LINK_COPIED => ("링크 복사됨", "Link copied"),
        ACCOUNT_LOGIN_CANCEL => ("로그인 취소", "Cancel sign-in"),
        ACCOUNT_LOGIN_CANCELLING => ("취소 중…", "Cancelling…"),
        ACCOUNT_LOGIN_FAILED => ("로그인에 실패했습니다. 다시 시도해 주세요", "Sign-in failed. Please try again"),
        ACCOUNT_LOGIN_TIMED_OUT => ("브라우저 로그인이 시간 초과됐습니다. 다시 시도해 주세요", "Browser sign-in timed out. Please try again"),
        ACCOUNT_LOGIN_SPAWN_FAILED => ("로그인 명령을 시작하지 못했습니다. 다시 시도해 주세요", "Could not start the sign-in command. Please try again"),
        AGY_LOGIN_GUIDE => ("계정별 프로필을 만든 뒤 터미널에서 Google 로그인을 선택하세요. 표시된 링크를 브라우저에서 열고 인증 코드를 터미널에 붙여넣으세요. 로그인 정보는 이 계정에 저장됩니다.", "Create an account profile, then select Google sign-in in the terminal. Open the displayed link in your browser and paste the authorization code into the terminal. Credentials are saved to this account."),
        OPENCODE_LOGIN_GUIDE => ("계정별 프로필을 만든 뒤 터미널에서 사용할 제공자를 선택하고 로그인합니다. 로그인 정보는 이 계정에 저장됩니다.", "Create an account profile, then choose a provider and sign in in the terminal. Credentials are saved to this account."),
        REMOTE_CLI_LOGIN_GUIDE => ("원격 호스트에 계정 프로필을 만든 뒤 원격 터미널에서 로그인합니다. 로그인 정보는 원격 호스트의 해당 프로필에 저장됩니다.", "Create an account profile on the remote host, then sign in in the remote terminal. Credentials are saved to that profile on the remote host."),
        ACCOUNTS_HOST_TITLE => ("대상 호스트", "Target host"),
        ACCOUNTS_HOST_DESC => ("선택한 호스트의 AI 제공자 프로필과 사용량을 관리합니다.", "Manage AI provider profiles and usage on the selected host."),
        OPENCODE_LOGIN_RUN => ("터미널에서 실행", "Run in terminal"),
        OPENCODE_LOGIN_DISMISS => ("닫기", "Close"),
        OPENCODE_APIKEY_TITLE => ("OpenCode Go API 키", "OpenCode Go API key"),
        OPENCODE_APIKEY_DESC => ("선택 입력. 저장하면 /connect 키·OPENCODE_API_KEY보다 먼저 씁니다.", "Optional override. When saved, it is used before the key saved by /connect or OPENCODE_API_KEY."),
        OPENCODE_APIKEY_PLACEHOLDER => ("/connect 키·OPENCODE_API_KEY를 쓰려면 비워 두세요", "Leave blank to use the key saved by /connect or OPENCODE_API_KEY"),
        OPENCODE_APIKEY_HELP => ("상태 바 사용량 조회에 씁니다. 아래 세션 쿠키는 구형 콘솔(OpenCode Black) 계정에만 필요합니다.", "Used for OpenCode Go usage in the status bar. The session cookie below is only needed for legacy console (OpenCode Black) accounts."),
        OPENCODE_APIKEY_SAVED => ("저장됨", "Saved"),
        OPENCODE_APIKEY_NOT_SAVED => ("미저장", "Not saved"),
        OPENCODE_APIKEY_SAVE => ("저장", "Save"),
        OPENCODE_APIKEY_REPLACE => ("바꾸기", "Replace"),
        OPENCODE_APIKEY_CLEAR => ("지우기", "Clear"),
        OPENCODE_APIKEY_EMPTY => ("API 키를 입력해 주세요", "Enter an API key"),
        TAB_AGENTS => ("에이전트", "Agents"),
        TAB_INSTALL => ("설치", "Install"),
        MACHINES_ADD => ("머신 추가", "Add machine"),
        MACHINES_THIS_COMPUTER => ("이 컴퓨터", "This computer"),
        MACHINES_INVITE => ("초대 링크", "Invitation link"),
        MACHINES_SSH => ("SSH", "SSH"),
        MACHINES_LOCAL_SECTION => ("들어오는 접속", "Incoming access"),
        MACHINES_REMOTE_SECTION => ("원격 머신", "Remote machines"),
        MACHINES_MANAGE_INVITE => ("접속 관리", "Manage access"),
        MACHINES_INVITE_ROUTE_DESC => ("초대 링크로 연결한 Krill", "Krill connected through an invitation link"),
        MACHINES_EMPTY_REMOTE => ("아직 원격 머신이 없습니다.", "No remote machines yet."),
        MACHINES_ADD_DESC => ("머신에 연결할 방법을 선택하세요.", "Choose how to connect to the machine."),
        TAB_REMOTE_KRILL => ("원격 Krill", "Remote Krill"),
        TAB_SHORTCUTS => ("단축키", "Shortcuts"),
        SEARCH_SETTINGS => ("설정 찾기", "Find a setting"),
        SEARCH_RESULTS => ("'{query}' 결과 {count}개. ↑↓ 고르기, Enter 이동, Esc 지우기", "Results for \"{query}\": {count}. ↑↓ to select, Enter to go, Esc to clear"),
        SEARCH_EMPTY_TITLE => ("검색 결과 없음", "No matching settings"),
        SEARCH_EMPTY_DESC => ("'{query}'와(과) 일치하는 설정을 찾지 못했습니다.", "No settings found for \"{query}\"."),
        SEARCH_CLEAR => ("검색어 지우기", "Clear search"),
        TAB_ACCOUNTS_DESC => ("제공자별 로그인 프로필을 관리하고 한도 도달 시 자동 계정 전환을 설정합니다.", "Manage provider sign-in profiles and configure automatic account switching on rate limits."),
        TAB_INSTALL_DESC => ("프론티어 AI CLI, 필수 개발 도구(Git, Node.js, gh), 런타임을 원클릭으로 설치하고 셸 에일리어스를 설정합니다.", "Install frontier AI CLIs, core developer tools (Git, Node.js, gh), and runtimes in one click, and configure shell aliases."),
        TAB_REMOTE_KRILL_DESC => ("초대 링크로 다른 컴퓨터의 Krill에 연결하고 이 컴퓨터의 접속 허용과 페어링된 기기를 관리합니다.", "Connect to Krill on another computer with an invite link, manage incoming access, and review paired devices."),
        TAB_MOBILE_DESC => ("QR 코드로 스마트폰을 페어링해 밖에서도 터미널과 에이전트 세션을 제어합니다.", "Pair your phone via QR code to monitor and control terminal and agent sessions remotely."),
        TAB_VOICE => ("음성 / Pipito", "Voice / Pipito"),
        TAB_VOICE_DESC => ("로컬 Pipito 앱으로 음성 받아쓰기, 문장 다듬기, 자동 학습 단어장을 관리합니다.", "Configure local Pipito voice dictation, AI refinement, shortcut, and auto-learned vocabulary."),
        VOICE_PIPITO_STATUS => ("Pipito 연결 상태", "Pipito connection"),
        VOICE_STATUS_READY => ("연결됨", "Connected"),
        VOICE_STATUS_LOADING => ("로딩 중", "Loading"),
        VOICE_STATUS_NOT_RUNNING => ("Pipito 미실행", "Pipito not running"),
        VOICE_STATUS_NOT_INSTALLED => ("Pipito 미설치", "Pipito not installed"),
        VOICE_STATUS_CHECKING => ("확인 중…", "Checking…"),
        VOICE_STATUS_DESC => ("로컬 Pipito 브리지에 연결해 음성을 텍스트로 변환합니다.", "Connects to your running local Pipito app for private voice dictation."),
        VOICE_STATUS_READY_DESC => ("Pipito v{version} 로컬 브리지에 연결되었습니다.", "Connected to local Pipito v{version} bridge."),
        VOICE_STATUS_NOT_RUNNING_DESC => ("Pipito 앱을 실행하면 자동으로 연결됩니다.", "Launch the Pipito app to enable dictation automatically."),
        VOICE_STATUS_NOT_INSTALLED_DESC => ("Pipito 앱이 설치되어 있지 않습니다. 로컬 Pipito 설치 후 다시 확인하세요.", "Pipito app was not detected on this computer. Install Pipito and refresh."),
        VOICE_REFRESH => ("새로고침", "Refresh"),
        VOICE_REFINE_TITLE => ("문장 다듬기 (AI Refine)", "AI Refine"),
        VOICE_REFINE_DESC => ("받아쓴 문장의 오탈자와 문맥을 Pipito가 자연스럽게 다듬습니다. 모바일 PWA와 동기화됩니다.", "Let Pipito refine dictated text using session context. Synced with mobile PWA."),
        VOICE_SHORTCUT_TITLE => ("받아쓰기 단축키", "Dictation shortcut"),
        VOICE_SHORTCUT_DESC => ("키캡을 눌러 Krill 창에서 음성 입력을 시작·종료할 단축키를 바꾸세요.", "Click the keycap to change the shortcut for starting and stopping dictation in Krill."),
        VOICE_SHORTCUT_RECORDING => ("새 단축키 조합을 누르세요 (Esc로 취소).", "Press a new modifier + key combination (Esc to cancel)."),
        VOICE_SHORTCUT_PRESS_KEY => ("키를 누르세요…", "Press keys…"),
        VOICE_SHORTCUT_RESET => ("초기화", "Reset"),
        VOICE_VOCAB_TITLE => ("자동 학습 단어장 ({count})", "Auto-learned vocabulary ({count})"),
        VOICE_VOCAB_DESC => ("Krill 프롬프트 기록과 전송 전 수정에서 자주 쓰는 고유어·파일명을 자동으로 익힙니다.", "Learns frequent identifiers, filenames, and corrections from your Krill prompts automatically."),
        VOICE_ADD_WORD_PLACEHOLDER => ("고정할 단어 입력 (예: Pipito, krilld)…", "Add pinned word (e.g. Pipito, krilld)…"),
        VOICE_ADD_WORD => ("추가", "Add"),
        VOICE_VOCAB_EMPTY => ("아직 학습된 단어가 없습니다. 프롬프트를 보내거나 직접 추가해 보세요.", "No learned words yet. Send prompts or add words manually."),
        VOICE_START_TOOLTIP => ("음성 입력 시작", "Start voice dictation"),
        VOICE_STOP_TOOLTIP => ("녹음 중지 및 변환", "Stop and transcribe"),
        VOICE_CANCEL_TOOLTIP => ("녹음 취소", "Cancel dictation"),
        VOICE_TRANSCRIBING => ("변환 중…", "Transcribing…"),
        VOICE_PILL_LISTENING => ("듣는 중", "Listening"),
        VOICE_PILL_TRANSCRIBING => ("받아쓰는 중", "Transcribing"),
        VOICE_PILL_DONE => ("입력 완료", "Inserted"),
        VOICE_PILL_CANCELLED => ("녹음 취소", "Cancelled"),
        VOICE_PILL_NO_SPEECH => ("음성 없음", "No speech"),
        VOICE_PILL_FAILED => ("변환 실패", "Failed"),
        VOICE_STREAM_STOPPED => ("음성 스트림 작업자가 중지되었습니다.", "Voice stream worker stopped."),
        VOICE_TRANSCRIBE_TIMEOUT => ("음성 변환 시간이 초과되었습니다.", "Voice transcription timed out."),
        SYSTEM_DEFAULT => ("시스템 기본값", "System default"),
        SYSTEM_DEFAULT_EMAIL => ("시스템 기본값: {email}", "System default: {email}"),
        SYSTEM_DEFAULT_DESC_ON_HOST => ("현재 {host}의 {provider} 로그인을 사용하세요.", "Use the current {provider} login on {host}."),
        SYSTEM_DEFAULT_DESC => ("현재 이 기기 {provider} 로그인을 사용하세요.", "Use the current {provider} login on this device."),
        ACCOUNTS_SUBHEADER => ("계정", "Accounts"),
        PROVIDER_CLAUDE_DESC => ("Claude Code 세션을 실행할 계정을 선택하세요. 선택 사항은 이 호스트의 새 세션에 적용됩니다.", "Choose which account runs Claude Code sessions. Selection applies to new sessions on this host."),
        PROVIDER_CODEX_DESC => ("Codex 세션을 실행할 계정을 선택하세요. 선택 사항은 이 호스트의 새 세션에 적용됩니다.", "Choose which account runs Codex sessions. Selection applies to new sessions on this host."),
        PROVIDER_AGY_DESC => ("agy가 저장한 자체 계정을 사용합니다. 전환하면 새 agy 세션에 적용됩니다.", "Uses agy's own saved accounts. Switching applies to new agy sessions."),
        AGY_TERMINAL_DESC_WINDOWS => ("agy가 저장한 자체 계정을 사용합니다. 전환하면 호스트의 기본 agy 자격 증명에 적용됩니다.", "Uses agy's own saved accounts. Switching applies to the host default agy credential."),
        AGY_REFRESH_ACCOUNTS => ("계정 새로고침", "Refresh accounts"),
        AGY_LOAD_FAILED => ("agy 계정을 불러올 수 없습니다", "Couldn't load agy accounts"),
        AGY_VAULT_LOCKED_TITLE => ("이전 버전에서 저장한 계정 저장소가 잠겨 있습니다", "Saved account vault from a previous version is locked"),
        AGY_VAULT_LOCKED_DESC => ("현재 agy 로그인은 그대로 사용할 수 있습니다. 잠긴 저장소를 안전하게 백업·초기화하고 현재 로그인을 다시 저장하세요.", "Your current agy login still works. Back up and reset the locked vault to re-save your current account with upgrade-safe protection."),
        AGY_VAULT_RECOVER => ("백업 후 초기화", "Back up & reset"),
        AGY_RETRY => ("다시 시도", "Retry"),
        AGY_LOADING => ("계정 불러오는 중…", "Loading accounts…"),
        AGY_NOT_SIGNED_IN => ("로그인되지 않음", "Not signed in"),
        AGY_RUN_AGY => ("이 호스트에서 agy를 실행해 로그인하세요", "Run agy on this host to sign in"),
        AGY_SIGN_IN_HELP => ("로그인 도움말", "Sign-in help"),
        AGY_CURRENT_LOGIN => ("현재 agy 로그인", "Current agy login"),
        AGY_CURRENT_NOT_SAVED => ("현재 agy 로그인 · 저장되지 않음", "Current agy login · not saved"),
        AGY_NO_EMAIL_NOT_SAVED => ("agy가 이메일을 보고하지 않음 · 저장되지 않음", "agy didn't report an email · not saved"),
        AGY_SAVE_SHORT => ("저장", "Save"),
        AGY_SAVED_ACCOUNT => ("저장된 Google 계정", "Saved Google account"),
        AGY_ACTIVE => ("사용 중", "Active"),
        AGY_REMOVE => ("제거", "Remove"),
        AGY_USAGE_REFRESH => ("사용량 새로고침", "Refresh usage"),
        AGY_USAGE_READING => ("세션: {session} · 주간: {weekly}", "Session: {session} · Weekly: {weekly}"),
        AGY_READ_AT => ("{time}에 조회", "Read {time}"),
        AGY_LAST_READING => ("{reading} · {time}에 조회", "{reading} · Read {time}"),
        AGY_NO_READING => ("사용량을 알 수 없음: 아직 조회하지 않음", "Usage unknown: not read yet"),
        AGY_CHANGED => ("네이티브 계정이 변경되었습니다. agy를 실행하기 전에 저장된 계정을 다시 선택하세요.", "The native account changed. Select a saved account again before launching agy."),
        AGY_WINDOWS_CHANGED => ("호스트 기본 계정이 변경되었습니다. 저장된 계정을 선택해 다시 적용하세요.", "The host default account changed. Select a saved account to apply it again."),
        AGY_STALE_USAGE => ("사용량을 조회하는 동안 네이티브 계정이 변경되었습니다. 사용량을 다시 새로고침하세요.", "The native account changed while reading usage. Refresh usage again."),
        AGY_ADD_ACCOUNT_HELP => ("계정을 추가하려면 agy에서 /logout을 실행하고 다시 로그인한 뒤 여기에서 저장하세요.", "To add an account, run /logout in agy, sign in again, then Save it here."),
        AGY_SIGN_IN_GOOGLE => ("Google로 로그인", "Sign in with Google"),
        AGY_ADD_ACCOUNT_IN_APP => ("다른 Google 계정으로 로그인합니다. 두 계정 모두 여기에 저장되어 서로 전환할 수 있습니다.", "Sign in to another Google account. Both stay saved here to switch between."),
        AGY_SIGN_IN_STARTING => ("로그인을 시작하는 중…", "Starting sign-in…"),
        AGY_SIGN_IN_FINISH_IN_BROWSER => ("브라우저에서 마친 뒤 코드를 붙여넣으세요.", "Finish in your browser, then paste the code."),
        AGY_SIGN_IN_VERIFYING => ("로그인을 마무리하는 중…", "Finishing sign-in…"),
        AGY_SIGN_IN_OTHER_WINDOW => ("다른 창에서 로그인이 진행 중입니다.", "Sign-in is in progress in another window."),
        AGY_SIGN_IN_EXPIRED => ("로그인 시간이 초과되었습니다. 다시 시도하세요.", "Sign-in timed out. Try again."),
        AGY_SIGN_IN_FAILED => ("로그인하지 못했습니다. 다시 시도하세요.", "Sign-in failed. Try again."),
        AGY_SIGN_IN_CANCEL => ("로그인 취소", "Cancel sign-in"),
        AGY_SIGN_IN_PASTE_CODE => ("코드를 붙여넣으세요", "Paste the code"),
        AGY_SIGN_IN_CONTINUE => ("계속", "Continue"),
        AGY_SIGN_IN_PAGE_DIDNT_OPEN => ("페이지가 열리지 않았나요?", "Page didn't open?"),
        AGY_SIGN_IN_COPY_LINK => ("로그인 링크 복사", "Copy the sign-in link"),
        AGY_SIGN_IN_COPIED => ("복사됨", "Copied"),
        AGY_SIGN_IN_BAD_ANSWER => ("로그인 후 Google이 보여 주는 코드 또는 그 페이지의 주소를 붙여넣고 다시 시도하세요.", "Paste the code Google shows after you sign in, or the address of that page, then try again."),
        AGY_LAUNCHES_USE => ("새로 실행하는 agy는 이 계정을 사용합니다", "New agy launches use this account"),
        AGY_LOGIN_NOW => ("현재 agy 로그인", "agy's login right now"),
        AGY_TIME_JUST_NOW => ("방금 전", "just now"),
        AGY_TIME_MINUTES_AGO => ("{n}분 전", "{n}m ago"),
        AGY_TIME_HOURS_AGO => ("{n}시간 전", "{n}h ago"),
        AGY_TIME_DAYS_AGO => ("{n}일 전", "{n}d ago"),
        PROVIDER_OPENCODE_DESC => ("OpenCode 세션을 실행할 프로필을 선택하세요. 선택 사항은 이 호스트의 새 세션에 적용됩니다.", "Choose which profile runs OpenCode sessions. Selection applies to new sessions on this host."),
        ACCOUNTS_EMPTY_HINT => ("{host}에 추가한 계정이 없습니다. '계정 추가'로 시스템 기본값과 따로 로그인할 수 있습니다.", "No accounts added on {host}. Use \"Add account\" to sign in apart from the system default."),
        ACCOUNTS_THIS_DEVICE => ("이 기기", "this device"),
        PROVIDERS_NOT_INSTALLED => ("설치 안 됨 ({n})", "Not installed ({n})"),
        ACCOUNTS_REFRESH => ("사용량 새로고침", "Refresh usage"),
        PROVIDER_SHOW_IN_STATUS_BAR => ("하단바 표시", "Show in status bar"),
        ACCOUNTS_ADD => ("계정 추가", "Add account"),
        ACCOUNTS_ADD_COPY_LINK => ("링크 복사로 추가", "Add via copied link"),
        ACCOUNTS_OPEN_TOML => ("accounts.toml 열기", "Open accounts.toml"),
        ACCOUNT_SWITCH => ("전환", "Switch"),
        ACCOUNT_IN_USE => ("사용 중", "In use"),
        ACCOUNT_REMOVE_HINT => (
            platform_text!(
                "등록을 지우고 Krill이 만든 프로필 폴더(로그인 정보·기록 포함)를 홈 폴더의 .Trash에 보관합니다. 복원하려면 보관 폴더를 원래 위치로 옮기고 계정을 다시 등록하세요. 직접 지정한 폴더는 그대로 둡니다. 사용 중인 계정이면 시스템 기본값으로 돌아갑니다.",
                "등록을 지우고 Krill이 만든 프로필 폴더(로그인 정보·기록 포함)를 휴지통에 보관합니다. 복원하려면 보관 폴더를 원래 위치로 옮기고 계정을 다시 등록하세요. 직접 지정한 폴더는 그대로 둡니다. 사용 중인 계정이면 시스템 기본값으로 돌아갑니다."
            ),
            platform_text!(
                "Removes the account and archives the Krill-created profile folder (sign-in and history) in .Trash in your home folder. To restore, move the archived folder to its original location and register the account again. Folders you chose yourself are kept. If it is in use, Krill falls back to the system default.",
                "Removes the account and moves the Krill-created profile folder (sign-in and history) to the Trash. To restore, move the archived folder to its original location and register the account again. Folders you chose yourself are kept. If it is in use, Krill falls back to the system default."
            ),
        ),
        ACCOUNT_REMOVE_ORCA_HINT => ("Krill 목록에서만 지웁니다. Orca 앱과 Orca의 로그인 정보는 그대로 둡니다.", "Removes it from Krill's list only. Orca and its sign-in are left untouched."),
        ACCOUNT_REMOVE_TITLE => ("{name} 계정을 제거할까요?", "Remove {name}?"),
        ACCOUNT_MORE => ("계정 작업 더 보기", "More account actions"),
        ACCOUNT_SIGN_IN_TO_USE => ("이 계정을 쓰려면 다시 로그인하세요", "Sign in again to use this account"),
        ACCOUNTS_ACTIVE => ("활성 계정", "Active account"),
        ACCOUNTS_ACTIVE_HINT => ("활성 계정은 새 세션에 적용, 실행 중인 세션은 그대로", "The active account applies to new sessions, running sessions keep theirs"),
        ACCOUNTS_SEARCH_PLACEHOLDER => ("모든 공급자 및 계정 검색", "Search providers and accounts"),
        ACCOUNTS_SEARCH_EMPTY => ("검색어와 일치하는 공급자 또는 계정이 없습니다.", "No providers or accounts match your search."),
        ACCOUNTS_NOT_SIGNED_IN => ("로그인하지 않음", "Not signed in"),
        ACCOUNTS_USAGE_PERCENT_USED => ("{pct}% 사용", "{pct}% used"),
        ACCOUNTS_WINDOW_5H_SHORT => ("5h", "5h"),
        ACCOUNTS_WINDOW_WEEKLY_SHORT => ("주간", "Weekly"),
        ACCOUNTS_MORE_PROVIDERS => ("더 많은 공급자 ({n})", "More providers ({n})"),
        ACCOUNTS_EXPAND_PROVIDER => ("{provider} 펼치기", "Expand {provider}"),
        ACCOUNTS_COLLAPSE_PROVIDER => ("{provider} 접기", "Collapse {provider}"),
        ACCOUNTS_COUNT_ARIA => ("계정 {n}개", "{n} accounts"),
        ACCOUNT_METERS_MORE => ("지표 {n}개 더 보기", "Show {n} more meters"),
        ACCOUNT_METERS_LESS => ("지표 {n}개 접기", "Hide {n} meters"),
        CONNECTION_CHECKING => ("확인 중", "Checking"),
        CONNECTION_CONNECTED => ("연결됨", "Connected"),
        CONNECTION_NOT_INSTALLED => ("설치 안 됨", "Not installed"),
        CONNECTION_CHECK_FAILED => ("확인 실패", "Check failed"),
        CONNECTION_TOOLTIP => ("{connection} · 사용량 {usage} · {updated}", "{connection} · usage {usage} · {updated}"),
        ACCOUNT_DELETE_BUSY => ("이 계정 프로필로 실행한 세션이 남아 있어 삭제할 수 없습니다. 세션을 닫은 뒤 다시 시도하세요.", "A session launched with this account profile is still open. Close it and try again."),
        ACCOUNT_RENAME => ("이름 변경", "Rename"),
        ACCOUNT_RENAME_SAVE => ("저장", "Save"),
        ACCOUNT_RENAME_CANCEL => ("취소", "Cancel"),
        ACCOUNT_DUPLICATE_HOST => ("시스템 기본값과 같은 로그인", "Same sign-in as system default"),
        ACCOUNT_DUPLICATE => ("{label}과(와) 같은 로그인", "Same sign-in as {label}"),
        ORPHANS_TITLE => ("등록되지 않은 프로필 폴더 {count}개", "{count} unregistered profile folders"),
        ORPHANS_DESC => (
            platform_text!(
                "이전에 제거한 계정이 남긴 폴더입니다. 홈 폴더의 .Trash에 보관하며, 실행 중 세션이 쓰는 폴더는 건너뜁니다. 복원하려면 원래 위치로 옮기고 계정을 다시 등록하세요.",
                "이전에 제거한 계정이 남긴 폴더입니다. 휴지통에 보관하며, 실행 중 세션이 쓰는 폴더는 건너뜁니다. 복원하려면 원래 위치로 옮기고 계정을 다시 등록하세요."
            ),
            platform_text!(
                "Left behind by previously removed accounts. Archived in .Trash in your home folder; folders used by open sessions are skipped. To restore, move the folder back and register the account again.",
                "Left behind by previously removed accounts. Moved to the Trash; folders used by open sessions are skipped. To restore, move the folder back and register the account again."
            ),
        ),
        ORPHANS_PURGE => ("휴지통으로 이동", "Move to Trash"),
        ACCOUNT_REMOVE => ("제거", "Remove"),
        ACCOUNT_ORCA_MANAGED => ("Krill에서 실행 불가(Orca 관리)", "Can't run in Krill (managed by Orca)"),
        ACCOUNTS_DAEMON_REQUIRED => ("백그라운드 서비스에 연결될 때까지 계정 정보는 읽기 전용입니다.", "Background service connection required. Accounts are read-only until connected."),
        ACCOUNTS_DAEMON_RESTART_REQUIRED => ("백그라운드 서비스가 이 계정 기능을 지원하지 않습니다. 데몬을 재시작하세요.", "Background service does not support this account feature. Restart the daemon."),
        HANDOFF_RETAINED => ("새 계정 대화 준비가 끝나지 않아 기존 대화를 닫은 뒤 새 세션을 남겨 두었습니다. 직접 선택해 이어서 진행하세요.", "Kept the new session for manual selection after the original ended. Held input was not sent."),
        HANDOFF_PRESERVED => ("실행 중인 일부 대화를 이 계정으로 전환하지 못해 기존 대화를 유지했습니다.", "Couldn't switch a running session to this account. Kept the original session."),
        HANDOFF_FAILED => ("계정 전환을 마무리하지 못해 기존 대화를 유지했습니다.", "Couldn't finish switching accounts. Kept the original session."),
        ACCOUNTS_ACTION_FAILED => ("계정 작업을 완료하지 못했습니다. 잠시 후 다시 시도하세요.", "Couldn't complete the account action. Try again later."),
        ACCOUNTS_PROFILE_MISSING => ("새 계정 프로필을 찾을 수 없습니다. 다시 로그인해 주세요.", "Couldn't find the new account profile. Try signing in again."),
        REMOTE_HOST_DISCONNECTED => ("원격 호스트 연결이 끊겼습니다.", "Remote host disconnected."),
        IO_CONNECTION_LOST => ("백그라운드 서비스와의 연결이 끊겼습니다. 잠시 후 다시 시도하세요.", "Lost connection to the background service. Try again in a moment."),
        IO_CONNECTION_REFUSED => ("백그라운드 서비스에 연결할 수 없습니다. 잠시 후 다시 시도하세요.", "Couldn't connect to the background service. Try again in a moment."),
        IO_TIMED_OUT => ("응답 시간이 초과되었습니다. 잠시 후 다시 시도하세요.", "The request timed out. Try again in a moment."),
        IO_PERMISSION_DENIED => ("필요한 파일이나 작업 권한이 없습니다.", "Permission was denied for this action."),
        IO_NOT_FOUND => ("필요한 파일이나 프로그램을 찾을 수 없습니다.", "Couldn't find the required file or program."),
        IO_GENERIC => ("작업을 완료하지 못했습니다. 잠시 후 다시 시도하세요.", "Couldn't complete the operation. Try again in a moment."),
        PROVIDER_CLI_NOT_FOUND => ("이 계정 CLI 실행 파일을 찾을 수 없습니다. 설치 상태를 확인하세요.", "Couldn't find this account's CLI executable. Check that it is installed."),
        ACCOUNT_USAGE_EMPTY => ("5h — · 7d —", "5h — · 7d —"),
        ACCOUNT_USAGE_RESET_SOON => ("곧 리셋", "Resetting soon"),
        ACCOUNT_USAGE_RESET_M => ("{m}분 후 리셋", "{m}m until reset"),
        ACCOUNT_USAGE_RESET_HM => ("{h}시간 {m}분 후 리셋", "{h}h {m}m until reset"),
        ACCOUNT_USAGE_RESET_DH => ("{d}일 {h}시간 후 리셋", "{d}d {h}h until reset"),
        ACCOUNT_USAGE_RESET_STALE => ("갱신 필요", "Refresh needed"),
        AGENTS_DESC => ("에이전트 프로필과 권한 정책을 관리하고, Grok·Muse 등 추가 프로바이더를 등록합니다.", "Manage agent profiles and permission policy, and add providers like Grok or Muse."),
        AGENTS_PROFILES_TITLE => ("에이전트 실행 프로필", "Agent Launch Profiles"),
        AGENTS_PROFILES_DESC => ("명령어·인자·환경변수는 행을 펼치거나 파일에서 고칩니다.", "Edit command, arguments, and environment variables by expanding a row or in the file."),
        AGENT_CMD => ("실행 명령어", "Command"),
        AGENT_CMD_EMPTY => ("실행 명령어가 비어 있습니다.", "Command cannot be empty."),
        AGENT_DOCS => ("문서", "Docs"),
        AGENT_REMOVE => ("제거", "Remove"),
        AGENT_REMOVED => ("{name} 프로바이더를 제거했습니다.", "Removed {name} provider."),
        AGENT_ARGS => ("추가 인자 (공백으로 구분)", "Extra arguments (space-separated)"),
        AGENT_ENV => ("환경변수 (한 줄에 KEY=VALUE)", "Environment variables (KEY=VALUE per line)"),
        AGENT_SAVE => ("저장", "Save"),
        AGENT_RESET => ("초기화", "Reset"),
        AGENT_EXPAND => ("인자·환경변수 편집 펼치기", "Expand launch overrides"),
        AGENT_COLLAPSE => ("인자·환경변수 편집 접기", "Collapse launch overrides"),
        AGENT_SAVED => ("agents.toml에 저장했습니다. 다음 실행부터 적용됩니다.", "Saved to agents.toml. Applies from the next launch."),
        AGENT_ENV_BAD_LINE => ("{line}번째 줄: KEY=VALUE 형식이 아니거나 키가 비었습니다", "Line {line}: not KEY=VALUE or empty key"),
        AGENTS_OPEN_TOML => ("agents.toml 열기", "Open agents.toml"),
        AGENTS_ADD_SECTION_TITLE => ("프로바이더 추가", "Add providers"),
        AGENTS_ADD_SECTION_DESC => ("PATH에서 감지한 도구와 지원 CLI 프리셋을 추가하거나, 커스텀 프로바이더를 직접 등록합니다.", "Add detected tools and curated CLI presets, or register a custom provider."),
        AGENTS_SEARCH_PLACEHOLDER => ("프로바이더 검색 (예: grok, muse, aider)…", "Search providers (e.g. grok, muse, aider)…"),
        AGENTS_DETECTED_BADGE => ("감지됨", "Detected"),
        AGENTS_ADD_BTN => ("추가", "Add"),
        AGENTS_ADDED_MSG => ("{name} 프로바이더를 추가했습니다.", "Added {name} provider."),
        AGENTS_SHOW_ALL => ("모든 프리셋 보기 ({count}개)", "Show all presets ({count})"),
        AGENTS_SHOW_LESS => ("접기", "Show fewer"),
        AGENTS_ALL_ADDED => ("지원 프리셋 프로바이더가 모두 추가되었습니다.", "All curated preset providers are already added."),
        AGENTS_SEARCH_EMPTY => ("검색 조건에 맞는 프로바이더가 없습니다.", "No providers match your search."),
        AGENTS_CUSTOM_BTN => ("+ 커스텀 프로바이더 추가", "+ Add custom provider"),
        AGENTS_CUSTOM_TITLE => ("커스텀 프로바이더", "Custom provider"),
        AGENTS_CUSTOM_ID_LABEL => ("식별자 (소문자·숫자·하이픈)", "ID (lowercase letters, digits, hyphen)"),
        AGENTS_CUSTOM_ID_PLACEHOLDER => ("예: my-agent", "e.g. my-agent"),
        AGENTS_CUSTOM_NAME_LABEL => ("표시 이름", "Display name"),
        AGENTS_CUSTOM_NAME_PLACEHOLDER => ("예: My Agent", "e.g. My Agent"),
        AGENTS_CUSTOM_CMD_PLACEHOLDER => ("예: my-agent --interactive", "e.g. my-agent --interactive"),
        AGENTS_CUSTOM_EXISTS => ("이미 등록된 프로바이더입니다: {id}", "Provider already exists: {id}"),
        AGENTS_CUSTOM_BAD_ID => ("식별자는 영문 소문자·숫자·하이픈·밑줄만 사용할 수 있습니다.", "ID must use lowercase ASCII letters, digits, hyphens, or underscores."),
        YOLO_MODE_YOLO => ("자동 승인", "Auto-approve"),
        YOLO_MODE_MANUAL => ("매번 확인", "Ask every time"),
        SSH_TITLE => ("SSH 호스트 관리", "Manage SSH Hosts"),
        SSH_DESC => ("자주 쓰는 원격 호스트를 등록해 두면 사이드바에서 한 번에 연결합니다. 주소·포트·SSH 키를 저장하고, 연결 전에 테스트할 수 있습니다.", "Register remote hosts to connect from the sidebar in one click. Saves address, port, and SSH key, and lets you test before connecting."),
        SSH_IMPORT => ("~/.ssh/config 가져오기", "Import ~/.ssh/config"),
        SSH_DUPES_TITLE => ("같은 기기 중복 등록 {count}개", "{count} duplicate entries for the same machine"),
        SSH_DUPES_DESC => ("별칭·IP로 따로 등록됐지만 같은 기기입니다. 사이드바에는 이미 한 번만 보입니다. 먼저 등록한 항목만 남기고 지웁니다.", "Registered separately by alias or IP but they are the same machine. The sidebar already shows each once. Keeps the first entry and removes the rest."),
        SSH_DUPES_REMOVE => ("중복 정리", "Remove duplicates"),
        SSH_OPEN_TOML => ("hosts.toml 열기", "Open hosts.toml"),
        SSH_TEST => ("연결 테스트", "Test"),
        SSH_TESTING => ("연결 테스트 중…", "Testing connection…"),
        SSH_CONNECT => ("연결", "Connect"),
        SSH_DISCONNECT => ("연결 해제", "Disconnect"),
        SSH_EDIT => ("편집", "Edit"),
        SSH_REMOVE => ("SSH 제거", "Remove SSH"),
        SSH_REMOVE_DETAIL => ("이 컴퓨터의 SSH 호스트 목록에서 지웁니다.", "Removes it from this computer's SSH host list."),
        SSH_STATUS_CONNECTED => ("연결됨", "Connected"),
        SSH_STATUS_DISCONNECTED => ("연결 안 됨", "Disconnected"),
        SSH_STATUS_ERROR => ("오류", "Error"),
        SSH_ADD_TITLE => ("새 SSH 호스트 추가", "Add SSH Host"),
        SSH_EDIT_TITLE => ("SSH 호스트 편집", "Edit SSH Host"),
        SSH_NAME_LABEL => ("표시 이름", "Label"),
        SSH_NAME_PLACEHOLDER => ("예: 집 맥미니", "e.g. Home Mac mini"),
        SSH_ADDRESS_LABEL => ("호스트 (user@host)", "Host (user@host)"),
        SSH_ADDRESS_PLACEHOLDER => ("예: user@100.64.0.2 또는 ~/.ssh/config 별칭", "e.g. user@100.64.0.2 or ~/.ssh/config alias"),
        SSH_PORT_LABEL => ("포트", "Port"),
        SSH_PORT_PLACEHOLDER => ("22", "22"),
        SSH_KEY_LABEL => ("SSH 키 경로", "Identity file"),
        SSH_KEY_PLACEHOLDER => ("~/.ssh/id_ed25519", "~/.ssh/id_ed25519"),
        SSH_ADD_SUBMIT => ("호스트 추가", "Add Host"),
        SSH_EDIT_SUBMIT => ("변경사항 저장", "Save Changes"),
        SSH_EDIT_CANCEL => ("취소", "Cancel"),
        SSH_ADDED => ("호스트를 추가했습니다: {label}", "Added host: {label}"),
        SSH_UPDATED => ("호스트를 수정했습니다: {label}", "Updated host: {label}"),
        SSH_DISCONNECTED_MSG => ("{label}: 연결을 해제했습니다.", "{label}: Disconnected."),
        SSH_ERR_EMPTY_ADDRESS => ("접속 주소(예: user@host 또는 별칭)를 입력해 주세요.", "Please enter an SSH address (e.g. user@host or alias)."),
        SSH_ERR_INVALID_ADDRESS => ("접속 주소 형식이 올바르지 않습니다. 공백이나 '-'로 시작하는 문자열은 쓸 수 없습니다.", "Invalid SSH address. Spaces or leading '-' are not allowed."),
        SSH_ERR_INVALID_PORT => ("포트는 1에서 65535 사이의 숫자여야 합니다.", "Port must be a number between 1 and 65535."),
        SSH_ERR_INVALID_KEY => ("SSH 키 파일 경로가 올바르지 않습니다.", "Invalid SSH key file path."),
        SSH_DISCOVERED_TITLE => ("발견된 기기 (Tailscale)", "Discovered Devices (Tailscale)"),
        SSH_DISCOVERED_DESC => ("같은 Tailscale 네트워크의 온라인 Mac 기기입니다. Apple Silicon Mac을 한 번 눌러 추가할 수 있습니다.", "Online Macs on your Tailscale network. Add an Apple Silicon Mac in one click."),
        SSH_DISCOVERED_ADD => ("+ 추가", "+ Add"),
        SSH_DISCOVERED_ADDED => ("추가됨", "Added"),
        SSH_REGISTER_BUTTON => ("이 기기 등록하기", "Register this device"),
        SSH_KEYGEN_CONFIRM_PROMPT => ("기본 SSH 키(~/.ssh/id_ed25519)가 없습니다. 새 키를 만들고 원격 호스트에 등록할까요?", "No default SSH key (~/.ssh/id_ed25519) found. Generate a new key and register with the remote host?"),
        SSH_KEYGEN_CONFIRM_YES => ("키 생성 후 등록", "Generate key & register"),
        SSH_KEYGEN_CANCEL => ("취소", "Cancel"),
        SSH_REGISTER_STARTED => ("{label}: 새 터미널 탭에서 ssh-copy-id를 실행했습니다. 원격 호스트 비밀번호를 1회 입력해 주세요.", "{label}: Launched ssh-copy-id in a new terminal tab. Enter the remote host password once."),
        SSH_AUTH_FAILED_GUIDE => ("{label}: SSH 키가 아직 등록되지 않았습니다 ({error}). '이 기기 등록하기'를 눌러 비밀번호 1회 입력으로 등록하세요.", "{label}: SSH key is not registered yet ({error}). Click 'Register this device' to set it up with a one-time password."),
        SSH_AUTH_USER_HINT => (" 주소에 사용자를 안 적어 이 컴퓨터 계정 '{user}'로 접속했습니다. 원격 호스트 계정이 다르면 '편집'에서 주소를 '계정@{address}'로 바꾸세요(원격 터미널에서 whoami로 확인).", " No user in the address, so this computer's account '{user}' was used. If the remote host account differs, use 'Edit' to change the address to 'account@{address}' (check with whoami on the remote host)."),
        SSH_CONN_REFUSED_GUIDE => ("{label}: 원격 로그인이 꺼져 있습니다. 상대 맥에서 시스템 설정 > 일반 > 공유 > 원격 로그인 켜기를 확인해 주세요.", "{label}: Remote Login is off. On the remote Mac, enable System Settings > General > Sharing > Remote Login."),
        SSH_REMOTE_PROBE => ("원격 정보 확인", "Check remote"),
        SSH_REMOTE_REFRESH => ("새로고침", "Refresh"),
        SSH_REMOTE_CHECKING => ("원격 정보 확인 중…", "Checking remote…"),
        SSH_REMOTE_INSTALL => ("원격에 설치", "Install on remote"),
        SSH_REMOTE_UPDATE => ("업데이트", "Update"),
        SSH_REMOTE_INSTALLING => ("원격 설치 중…", "Installing…"),
        SSH_REMOTE_LINE => ("원격: {os} · {version} · {state}", "Remote: {os} · {version} · {state}"),
        SSH_REMOTE_BIN => ("설치 위치: ~/.krill/bin", "Install location: ~/.krill/bin"),
        SSH_REMOTE_UP_TO_DATE => ("최신", "Up to date"),
        SSH_REMOTE_UPDATE_AVAILABLE => ("업데이트 가능 (로컬 {local})", "Update available (local {local})"),
        SSH_REMOTE_NOT_INSTALLED => ("krill 미설치", "krill not installed"),
        SSH_REMOTE_UNKNOWN_VERSION => ("버전 알 수 없음", "Unknown version"),
        SSH_REMOTE_UNSUPPORTED => ("미지원 원격 ({os})", "Unsupported remote ({os})"),
        SSH_REMOTE_LINGER_WARN => ("Linux systemd linger가 꺼져 있어 SSH 연결이 닫히면 백그라운드 세션이 종료될 수 있습니다.", "Linux systemd linger is disabled; background sessions may stop when the last SSH login closes."),
        SSH_REMOTE_LINGER_COPY => ("명령 복사", "Copy command"),
        SSH_REMOTE_WINDOWS => ("원격: {os} · {version} · 업데이트는 그 PC에서", "Remote: {os} · {version} · Update on that PC"),
        SSH_REMOTE_PROBE_FAILED => ("원격 정보를 가져오지 못했습니다: {error}", "Could not fetch remote info: {error}"),
        SSH_REMOTE_INSTALL_OK => ("{label}: 원격 설치 완료 ({version})", "{label}: Remote install complete ({version})"),
        SSH_REMOTE_DONE => ("설치 완료 ({version})", "Installed ({version})"),        SSH_REMOTE_INSTALL_FAILED => ("{label}: 원격 설치 실패 — {guide}", "{label}: Remote install failed — {guide}"),
        SSH_REMOTE_GUIDE_AUTH => ("SSH 키가 등록되지 않았거나 호스트 키가 바뀌었습니다. '이 기기 등록하기'로 키를 등록하거나 ~/.ssh/known_hosts를 확인해 주세요. ({error})", "SSH key is not registered or the host key changed. Register with 'Register this device' or check ~/.ssh/known_hosts. ({error})"),
        SSH_REMOTE_GUIDE_PERMISSION => ("원격 쓰기 권한이 없습니다. 원격에서 ~/.krill 디렉터리 권한을 확인해 주세요. ({error})", "No write permission on the remote. Check the ~/.krill directory permissions there. ({error})"),
        SSH_REMOTE_GUIDE_NETWORK => ("네트워크 오류입니다. 원격 호스트 주소·포트와 네트워크 연결을 확인한 뒤 다시 시도해 주세요. ({error})", "Network error. Check the remote address, port, and connection, then retry. ({error})"),
        SSH_REMOTE_GUIDE_DISK => ("원격 디스크가 부족합니다. 여유 공간을 확보한 뒤 다시 시도해 주세요. ({error})", "The remote disk is full. Free up space and retry. ({error})"),
        SSH_REMOTE_GUIDE_UNSUPPORTED => ("이 원격({os})은 아직 지원하지 않습니다. macOS 원격에만 설치할 수 있습니다.", "This remote ({os}) is not supported yet. Only macOS remotes can be managed."),
        SSH_REMOTE_GUIDE_ARCH => ("로컬 바이너리를 이 원격 아키텍처에서 실행할 수 없습니다 ({os}). 같은 아키텍처의 맥에서 시도해 주세요.", "Local binaries cannot run on this remote architecture ({os}). Try from a Mac with the same architecture."),
        SSH_REMOTE_GUIDE_BOOTSTRAP => ("원격 데몬을 시작하지 못했습니다. 원격 맥에 로그인된 상태에서 다시 시도하거나, 원격에서 'launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/dev.krill.app.holder.plist'를 직접 실행해 보세요. ({error})", "Could not start the remote daemon. Retry while logged in on the remote Mac, or run 'launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/dev.krill.app.holder.plist' there. ({error})"),
        SSH_REMOTE_GUIDE_OTHER => ("원격 설치 중 오류가 발생했습니다: {error}", "Remote install failed: {error}"),
        SSH_REMOTE_RUNTIME_MISSING => ("로컬 krill 바이너리를 찾을 수 없어 원격에 설치할 수 없습니다.", "Local krill binaries not found, cannot install on the remote."),
        QUICK_COMMANDS_COUNT => ("{count}개", "{count} saved"),
        SHORTCUTS_DESC => ("Krill 단축키가 터미널보다 우선합니다. vim, tmux에서 같은 키를 쓰면 바꾸거나 끄세요.", "Krill shortcuts take precedence over the terminal. If vim or tmux needs the same key, change or disable it here."),
        RESOURCES_TITLE => ("개인정보 · 기록", "Privacy & History"),
        TAB_APPEARANCE => ("모양", "Appearance"),
        TAB_APPEARANCE_DESC => ("언어, 테마, 화면 배율과 터미널 글꼴을 설정합니다.", "Set language, theme, UI scale, and terminal font."),
        TAB_PLUGINS => ("플러그인", "Plugins"),
        TAB_PLUGINS_DESC => ("커뮤니티 테마, 번역, 단축키, 빠른 명령과 스킬 플러그인을 설치하고 관리합니다.", "Install and manage community theme, translation, shortcut, quick command, and skill plugins."),
        PLUGINS_MASTER_TITLE => ("플러그인 시스템", "Plugin system"),
        PLUGINS_MASTER_DESC => ("끄면 설치된 모든 플러그인의 테마, 번역, 명령과 단축키가 즉시 중단됩니다.", "When off, all installed plugin themes, translations, commands, and shortcuts stop immediately."),
        PLUGINS_INSTALL_TITLE => ("플러그인 설치", "Install plugin"),
        PLUGINS_INSTALL_DESC => ("로컬 폴더 경로 또는 Git 저장소 URL(선택: 태그/브랜치)을 입력해 설치 전 검증과 동의를 거칩니다.", "Enter a local folder path or Git repository URL (optional tag/branch) to inspect and approve before enabling."),
        PLUGINS_SOURCE_PLACEHOLDER => ("/경로/플러그인 또는 https://github.com/owner/repo.git", "/path/to/plugin or https://github.com/owner/repo.git"),
        PLUGINS_REF_PLACEHOLDER => ("선택: 태그 또는 브랜치 (예: v1.0.0)", "Optional tag or branch (e.g. v1.0.0)"),
        PLUGINS_INSPECT_BTN => ("검토하기", "Inspect"),
        PLUGINS_INSTALL_APPROVE_BTN => ("승인 후 설치", "Approve & install"),
        PLUGINS_INSTALL_DATA_BTN => ("설치 및 활성화", "Install & enable"),
        PLUGINS_CANCEL_BTN => ("취소", "Cancel"),
        PLUGINS_RELOAD_BTN => ("다시 불러오기", "Reload"),
        PLUGINS_ENABLE_BTN => ("켜기", "Enable"),
        PLUGINS_APPROVE_ENABLE_BTN => ("권한 승인 및 켜기", "Approve & enable"),
        PLUGINS_DISABLE_BTN => ("끄기", "Disable"),
        PLUGINS_ROLLBACK_BTN => ("이전 버전 복원", "Rollback"),
        PLUGINS_REMOVE_BTN => ("삭제", "Remove"),
        PLUGINS_INSTALLED_TITLE => ("설치된 플러그인 ({count})", "Installed plugins ({count})"),
        PLUGINS_EMPTY => ("설치된 플러그인이 없습니다. 위에서 로컬 폴더나 Git URL로 첫 플러그인을 설치해 보세요.", "No plugins installed yet. Install one from a local folder or Git URL above."),
        PLUGINS_CONSENT_TITLE => ("플러그인 승인 검토 (보안 표면)", "Plugin approval review (Security surface)"),
        PLUGINS_CONSENT_DECL_WARN => ("이 플러그인은 선언적 명령, 단축키, 빠른 명령 또는 상태바 항목을 추가합니다. 내용을 확인한 뒤 승인하세요.", "This plugin adds declarative commands, shortcuts, quick commands, or status bar items. Review before approving."),
        PLUGINS_CONSENT_DATA_INFO => ("이 플러그인은 코드 실행이 없는 정적 데이터(테마, 번역, 프리셋, 스킬)만 포함합니다.", "This plugin contains static data only (themes, translations, presets, skills) with no code execution."),
        PLUGINS_TRUST_LOCAL => ("로컬 설치", "Local"),
        PLUGINS_TRUST_DEV => ("개발 폴더", "Dev"),
        PLUGINS_TRUST_GIT => ("미검증 Git", "Unverified Git"),
        PLUGINS_TRUST_OFFICIAL => ("공식", "Official"),
        PLUGINS_TIER_DATA => ("data (정적 데이터)", "data (static)"),
        PLUGINS_TIER_DECL => ("declarative (선언적)", "declarative"),
        PLUGINS_STATUS_ACTIVE => ("활성", "Active"),
        PLUGINS_STATUS_PENDING => ("승인 대기", "Pending approval"),
        PLUGINS_STATUS_DISABLED => ("비활성", "Disabled"),
        PLUGINS_STATUS_ERROR => ("로드 오류 (격리됨)", "Load error (isolated)"),
        PLUGINS_CONFLICTS_TITLE => ("단축키 충돌 ({count}건 격리됨)", "Shortcut conflicts ({count} isolated)"),
        PLUGINS_LOGS_TITLE => ("최근 플러그인 감사·오류 로그", "Recent plugin audit & error logs"),
        PLUGINS_APP_THEMES_SECTION => ("커뮤니티 플러그인 앱 테마", "Community plugin app themes"),
        PLUGINS_TERM_THEMES_SECTION => ("커뮤니티 플러그인 터미널 테마", "Community plugin terminal themes"),
        PLUGINS_LANG_PACK_TITLE => ("플러그인 번역 팩", "Plugin language pack"),
        PLUGINS_LANG_PACK_NONE => ("사용 안 함 (내장 한국어/영어)", "None (built-in ko/en)"),
        PLUGINS_UNSUPPORTED_DAEMON => ("실행 중인 데몬이 플러그인 IPC(KFE1)를 지원하지 않습니다. Krill을 다시 시작하거나 업데이트하세요.", "Running daemon does not support plugin IPC (KFE1). Restart or update Krill."),
        TAB_REMOTE => ("원격", "Remote"),
        TAB_REMOTE_DESC => ("이 컴퓨터와 다른 컴퓨터의 원격 접속 및 SSH 호스트를 관리합니다.", "Manage incoming access to this computer and outgoing SSH or remote machine connections."),
        TAB_SYSTEM => ("시스템", "System"),
        TAB_UPDATES => ("업데이트", "Updates"),
        TAB_UPDATES_DESC => ("새 버전을 확인하고 릴리스별 변경 사항을 봅니다.", "Check for new versions and see what changed in each release."),
        TAB_SYSTEM_DESC => ("알림, 잠자기 방지, 오류 보고와 세션 기록을 관리합니다.", "Manage notifications, keep awake, error reports, and session history."),
        TAB_PROJECT => ("프로젝트 설정", "Project settings"),
        TAB_PROJECT_DESC => ("프로젝트별 워크트리 위치, 공유 파일, 자동 실행 스크립트와 예약 작업을 관리합니다.", "Manage per-project worktree location, shared files, auto-run scripts, and schedules."),
        TAB_QUICK_COMMANDS => ("빠른 명령", "Quick commands"),
        TAB_QUICK_COMMANDS_DESC => ("저장한 명령과 프롬프트를 추가하고 고칩니다.", "Add and edit saved commands and prompts."),
        TAB_DISK => ("디스크 용량", "Disk usage"),
        INSTALL_ENTRY_DESC => ("AI CLI, 개발 도구, 셸 별칭을 설치합니다.", "Install AI CLIs, developer tools, and shell aliases."),
        TAB_DISK_DESC => ("워크트리가 쓰는 디스크 용량을 확인하고 정리합니다.", "Review and clean up disk space used by worktrees."),
        DISK_OPEN => ("열기", "Open"),
        TAB_FEEDBACK => ("피드백 보내기", "Send feedback"),
        TAB_FEEDBACK_DESC => ("불편한 점이나 바라는 기능을 적어 주세요. 적은 글과 Krill 버전, OS만 개발자에게 보냅니다.", "Tell us what bothers you or what you want. Only your message, the Krill version, and your OS are sent to the developer."),
        FEEDBACK_PLACEHOLDER => ("예: 창을 나누면 커서가 사라져요.", "e.g. The cursor disappears when I split a pane."),
        FEEDBACK_SEND => ("보내기", "Send"),
        FEEDBACK_SENT => ("보냈습니다. 고맙습니다.", "Sent. Thank you."),
        FEEDBACK_FAILED => ("보내지 못했습니다. 인터넷 연결을 확인하고 다시 보내 주세요.", "Couldn't send. Check your internet connection and try again."),
        IMPORTED_TERMINAL_THEMES => ("가져온 터미널 테마", "Imported terminal themes"),
        SKILLS_TITLE => ("내장 에이전트 스킬 레지스트리 (Claude · Codex · Antigravity · OpenCode · Cursor)", "Built-in Agent Skills Registry (Claude · Codex · Antigravity · OpenCode · Cursor)"),
        SKILLS_INSTALLED => ("설치 완료: {path}", "Installed: {path}"),
        HOOK_INSTALL => ("훅 설치", "Install hook"),
        HOOK_INSTALL_TIP => ("훅 설치 명령: {cmd}", "Hook install command: {cmd}"),
        HOOK_QUEUED => ("터미널에서 훅 설치를 예약했습니다", "Hook install queued in terminal"),
        HOOK_INSTALL_FAILED => ("훅 설치 실패: {error}", "Hook install failed: {error}"),
        AUTO_SETUP_ALL_TITLE => ("원클릭 에이전트, 스킬, CLI 자동 설정", "One-Click Agent, Skill & CLI Setup"),
        AUTO_SETUP_ALL_DESC => ("상태 감지, 내장 스킬 3종, krill 명령어 연결을 한 번에 끝냅니다.", "Sets up status detection, all 3 built-in skills, and the krill command in one click."),
        AUTO_SETUP_ALL_BTN => ("모두 자동 설정", "Auto-setup all"),
        INSTALL_IN_TERMINAL => ("터미널에서 설치", "Install in terminal"),
        FONT_SIZE => ("글꼴 크기", "Font size"),
        FONT_RESET => ("{size}pt", "{size}pt"),
        ALERT_SOUND => ("알림 사운드", "Alert sound"),
        WINDOW_5H => ("5시간", "5h"),
        WINDOW_MONTHLY => ("월간", "Monthly"),
        METER_EXTRA_USAGE => ("추가 사용량", "Extra usage"),
        METER_CREDITS => ("크레딧", "Credits"),
        METER_RESET_CREDITS => ("한도 초기화 크레딧", "Reset credits"),
        METER_RESET_CREDIT_EXPIRY => ("초기화 사용권 {count}회 만료", "Reset credit expiry ({count})"),
        METER_EXPIRY_UNKNOWN => ("만료 시각 미제공", "Expiry not provided"),
        METER_EXPIRED => ("만료됨 · {time}", "Expired · {time}"),
        METER_CODE_REVIEW => ("코드 리뷰", "Code review"),
        ACCOUNT_INPUT_HELD => ("계정 전환이 끝날 때까지 입력을 보관합니다. 전환을 취소하고 원본 계정에서 계속할 수도 있습니다.", "Input is held until the account switch completes. You can cancel the switch and continue on the original account."),
        ACCOUNT_CONTINUE_ORIGINAL => ("원본 계정에서 계속 · 보관 입력 전송", "Continue on original · send held input"),
        ACCOUNT_SESSION_SWITCHING => ("실행 중인 대화를 전환하는 중…", "Switching running conversations…"),
        WINDOW_7D => ("7일", "7d"),
        DEFAULT_AGENT_TITLE => ("기본 에이전트", "Default agent"),
        DEFAULT_VIEW_MODE_TITLE => ("에이전트 세션 기본 보기", "Default agent session view"),
        DEFAULT_VIEW_MODE_DESC => ("채팅 UI를 고르면 에이전트 세션이 채팅 화면으로 열립니다. 칸 위쪽 버튼으로 언제든 바꿉니다.", "Choose Chat UI to open agent sessions in the chat view. Switch anytime from the pane header."),
        DEFAULT_VIEW_MODE_TERMINAL => ("터미널", "Terminal"),
        DEFAULT_VIEW_MODE_CHAT => ("채팅 UI", "Chat UI"),
        CHAT_AUTO_CONTINUE_TITLE => ("한도 리셋 후 채팅 자동 재개", "Auto-continue chat after rate-limit reset"),
        CHAT_AUTO_CONTINUE_DESC => ("채팅이 사용량 한도에 걸리고 24시간 안의 리셋 시각을 알면, 리셋 직후 이어서 진행하라는 메시지를 한 번 보냅니다.", "When a chat hits a usage limit with a reset within 24 hours, sends one message to continue right after the reset."),
        RESUME_WORK_ON_RESTART_TITLE => ("재시작 후 중단된 작업 자동 재개", "Resume work on restart"),
        RESUME_WORK_ON_RESTART_DESC => ("재부팅이나 데몬 크래시로 터미널 워커가 끊어지면 저장된 에이전트 대화를 한 번 자동으로 이어갑니다.", "Automatically resumes a terminal worker's saved agent conversation once if a reboot or daemon crash cuts its terminal."),
        PROMPT_CACHE_TIMER_TITLE => ("프롬프트 캐시 타이머", "Prompt cache timer"),
        PROMPT_CACHE_TIMER_DESC => ("턴 완료 후 프롬프트 캐시 만료까지 남은 시간을 채팅 입력창에 표시합니다. 기본 TTL은 5분입니다.", "Shows a countdown in the chat composer until the prompt cache expires after a turn. Default TTL is 5 minutes."),
        BOT_QUEUE_FOLLOW_UPS_TITLE => ("봇 작업 중 후속 메시지 대기열에 넣기", "Queue follow-ups while a bot works"),
        BOT_QUEUE_FOLLOW_UPS_DESC => ("켜면 봇이 현재 작업을 마친 뒤 후속 메시지를 보냅니다. 끄면 다음 단계에서 바로 반영합니다. 터미널 없이 도는 봇의 홈 채팅에는 항상 바로 보냅니다.", "Wait until the bot finishes. When off, it reads follow-ups at its next step. Home chats of bots without a terminal always send right away."),
        YOLO_TITLE => ("에이전트 자동 승인 (YOLO 모드)", "Auto-approve (YOLO mode)"),
        YOLO_DESC => ("켜면 파일 수정, 명령 실행 전에 묻지 않습니다. 원치 않는 변경이 생길 수 있습니다.", "When on, agents edit files and run commands without asking. Unwanted changes can happen."),
        SECTION_AGENT_SAFETY => ("권한과 안전", "Permissions and safety"),
        AGENT_DEFAULT_BADGE => ("기본", "Default"),
        AGENT_SET_DEFAULT => ("{name} 기본 에이전트로 지정", "Set {name} as the default agent"),
        AGENT_INSTALL_QUEUED => ("{name} 설치를 터미널에서 예약했습니다", "{name} install queued in terminal"),
        AGENT_HOOKS_TITLE => ("에이전트 상태 감지 훅", "Agent status hooks"),
        AGENT_HOOKS_DESC => ("작업 중, 입력 대기, 완료 상태와 알림을 보여 줍니다. 끄면 Krill이 넣은 훅을 되돌립니다.", "Shows working, waiting and done states and notifies you. Turning it off removes the hooks Krill added."),
        PROFILES_COUNT => ("프로필 {count}개", "{count} profile(s)"),
        RECORDING_TITLE => ("세션 히스토리 기록", "Session history recording"),
        ERROR_REPORTS_TITLE => ("오류 보고 보내기", "Send error reports"),
        ERROR_REPORTS_DESC => ("켜면 이후 발생한 오류 코드·Krill 소스 위치·버전·OS 정보와 응답 지연 구간을 서버에 보냅니다. macOS 크래시에서는 예외·신호 종류만 추출합니다. 프롬프트·터미널 출력·계정 정보·원본 로그는 보내지 않습니다. 끄면 전송 대기 항목을 지웁니다.", "When enabled, sends new error codes, Krill source locations, version and OS information, and responsiveness buckets. macOS crash reports contribute only exception and signal types. Prompts, terminal output, account information, and raw logs are excluded. Turning this off clears pending reports."),
        ERROR_REPORTS_ON => ("켜짐 · 전송 대기 {count}건", "On · {count} pending reports"),
        ERROR_REPORTS_OFF => ("꺼짐 · 오류 보고를 보내지 않습니다", "Off · No error reports are sent"),
        ERROR_REPORTS_SAVING => ("오류 보고 설정 저장 중…", "Saving error reporting setting…"),
        ERROR_REPORTS_VETO => ("{variable} 설정으로 오류 보고가 중지되어 있습니다", "Error reporting is stopped by {variable}"),
        ERROR_REPORTS_FAILED => ("오류 보고 설정을 확인하거나 저장하지 못했습니다. 다시 시도해 주세요.", "Could not read or save the error reporting setting. Please try again."),
        RECORDING_UPDATE_NEEDED => ("데몬 업데이트 필요 — 기록 일시정지가 지원되지 않습니다", "Daemon update needed — history pause is not supported"),
        RECORDING_DELETE_TITLE => ("저장된 히스토리 지금 삭제", "Delete saved history now"),
        RECORDING_DELETE_NOW => ("지금 삭제", "Delete now"),
        RECORDING_CLEAR_FAILED => ("기록을 지우지 못했습니다: {error}", "Could not clear history: {error}"),
        RECORDING_SET_FAILED => ("기록 설정을 바꾸지 못했습니다: {error}", "Could not change the recording setting: {error}"),
        RECORDING_DELETED => ("기록 삭제 완료", "History cleared"),
        RECORDING_DELETING => ("기록 삭제 중…", "Clearing history…"),
        RECORDING_DELETE_UNAVAILABLE => ("데몬 미연결 — 기록을 지우지 못했습니다", "Daemon unavailable — history not cleared"),
        SEARCH_HINT_CMD_F => (platform_text!("⌘F", "Ctrl+Shift+F"), platform_text!("⌘F", "Ctrl+Shift+F")),
        ORCH_TASK_STATUS_PENDING => ("대기", "Pending"),
        ORCH_TASK_STATUS_READY => ("준비", "Ready"),
        ORCH_TASK_STATUS_DISPATCHED => ("실행 중", "Running"),
        ORCH_TASK_STATUS_COMPLETED => ("완료", "Completed"),
        ORCH_TASK_STATUS_FAILED => ("실패", "Failed"),
        ORCH_TASK_STATUS_BLOCKED => ("막힘", "Blocked"),
        ORCH_TASK_DEPS => ("의존 {deps}", "deps {deps}"),
        ORCH_TASK_LINE => ("[{run}] {id} · {title} · {status}", "[{run}] {id} · {title} · {status}"),
        CONFIRM_AGAIN => ("다시 눌러 확인", "Click again to confirm"),
        THEME_DESC => (
            platform_text!("시스템은 macOS 설정을 따릅니다.", "시스템은 OS 설정을 따릅니다."),
            platform_text!("System follows macOS.", "System follows your OS."),
        ),
        FONT_SIZE_DESC => (platform_text!("터미널에서 ⌘= / ⌘- / ⌘0", "터미널에서 Ctrl+= / Ctrl+- / Ctrl+0"), platform_text!("In the terminal: ⌘= / ⌘- / ⌘0", "In the terminal: Ctrl+= / Ctrl+- / Ctrl+0")),
        TERMINAL_FONT => ("글꼴", "Font family"),
        TERMINAL_FONT_DESC => ("고정폭 글꼴만 나옵니다.", "Only monospace fonts are listed."),
        TERMINAL_FONT_FALLBACK => ("“{requested}”은(는) 고정폭으로 쓸 수 없어 “{effective}”(으)로 표시합니다.", "“{requested}” is not a usable monospace font, so the terminal shows “{effective}” instead."),
        TERMINAL_FONT_WEIGHT => ("일반 굵기", "Font weight"),
        TERMINAL_FONT_WEIGHT_DESC => ("터미널 기본 글자 굵기 (100–900).", "Normal terminal text weight (100–900)."),
        TERMINAL_FONT_WEIGHT_BOLD => ("굵은 글씨 굵기", "Bold weight"),
        TERMINAL_FONT_WEIGHT_BOLD_DESC => ("굵게 표시되는 터미널 글자 굵기 (100–900).", "Bold terminal text weight (100–900)."),
        TERMINAL_LINE_HEIGHT => ("줄 높이", "Line height"),
        TERMINAL_LINE_HEIGHT_DESC => ("글자 메트릭 기준 줄 높이 배율 (0.8–2.0).", "Line height multiplier over font metrics (0.8–2.0)."),
        TERMINAL_CELL_WIDTH => ("칸 너비", "Cell width"),
        TERMINAL_CELL_WIDTH_DESC => ("셀 가로 폭 배율 (0.8–2.0, 글자 가운데 정렬).", "Horizontal cell width multiplier (0.8–2.0, centered glyphs)."),
        TERMINAL_SCROLL_SPEED => ("스크롤 속도", "Scroll speed"),
        TERMINAL_SCROLL_SPEED_DESC => ("터미널 마우스·트랙패드 스크롤 배율 (0.25–5.0).", "Terminal mouse/trackpad scroll multiplier (0.25–5.0)."),
        TERMINAL_FONT_LIGATURES => ("프로그래밍 합자", "Font ligatures"),
        TERMINAL_FONT_LIGATURES_DESC => ("->, !== 같은 프로그래밍 합자를 켭니다. 커서와 선택 경계에서는 자동으로 분리됩니다.", "Enable programming ligatures (e.g. ->, !==). Breaks cleanly at cursor and selection boundaries."),
        WINDOW_STYLE => ("창 스타일", "Window style"),
        WINDOW_STYLE_DESC => (
            platform_text!(
                "반투명 애플 글래스 질감과 상단 광택을 적용합니다. 단색 화면을 원하면 클래식을 선택하세요.",
                "반투명 글래스 질감 또는 불투명 클래식 단색 화면을 고릅니다."
            ),
            platform_text!(
                "Apply translucent Apple-style glass surfaces and specular highlights. Choose Classic for solid chrome.",
                "Choose translucent glass surfaces or opaque classic solid surfaces."
            ),
        ),
        WINDOW_STYLE_GLASS => ("글래스", "Glass"),
        WINDOW_STYLE_CLASSIC => ("클래식", "Classic"),
        WINDOW_BLUR => ("창 배경 흐림", "Window blur"),
        WINDOW_BLUR_DESC => ("반투명 터미널 배경 뒤에 창 흐림 효과를 적용합니다.", "Apply native window background blur behind translucent terminals."),
        UNFOCUSED_PANE_VEIL => ("비활성 칸 가림막", "Unfocused pane veil"),
        UNFOCUSED_PANE_VEIL_DESC => ("분할 화면에서 선택되지 않은 칸을 배경색으로 은은히 덮습니다 (0–80%).", "Dim unfocused split panes with the terminal background color (0–80%)."),
        REMOTE_PREDICTIVE_ECHO => ("원격 예측 로컬 에코", "Remote predictive local echo"),
        REMOTE_PREDICTIVE_ECHO_DESC => ("지연이 있는 SSH·원격 터미널에서 입력 글자를 먼저 표시하고 원격 응답과 맞춥니다. 비밀번호 입력과 전체 화면 앱에서는 자동으로 꺼집니다.", "Display typed ASCII characters optimistically on high-latency remote terminals and reconcile with remote output. Automatically suppressed on password prompts and full-screen apps."),
        REMOTE_PREDICTIVE_ECHO_OFF => ("끄기", "Off"),
        REMOTE_PREDICTIVE_ECHO_AUTO => ("자동", "Auto"),
        REMOTE_PREDICTIVE_ECHO_ALWAYS => ("항상", "Always"),
        REMOTE_PREDICTIVE_ECHO_STYLE => ("예측 에코 표시 스타일", "Predictive echo indicator"),
        REMOTE_PREDICTIVE_ECHO_STYLE_DESC => ("원격 응답 전 예측 글자를 구분하는 방식을 고릅니다.", "Choose how unconfirmed predicted characters are visually marked."),
        REMOTE_PREDICTIVE_ECHO_STYLE_UNDERLINE => ("밑줄", "Underline"),
        REMOTE_PREDICTIVE_ECHO_STYLE_DIM => ("흐리게", "Dim"),
        REMOTE_PREDICTIVE_ECHO_STYLE_NONE => ("표시 없음", "None"),
        NOTIFICATIONS_DESC => ("Krill 창을 보고 있지 않을 때 에이전트 입력 대기·완료를 알리고, Dock 배지는 항상 표시합니다.", "Notify when an agent waits for input or finishes while Krill is not the active window. The Dock badge always shows."),
        ALERT_SOUND_DESC => ("알림을 보낼 때 소리를 함께 냅니다.", "Play a sound with notifications."),
        KEEP_AWAKE_DESC => ("Mac이 유휴 잠자기에 들어가지 않게 합니다.", "Prevent the Mac from idle sleep."),
        FILES_TITLE => ("설정 파일", "Settings files"),
        FILES_DESC => ("모든 항목은 파일로 직접 고칠 수 있고 저장하면 바로 반영됩니다.", "Every option can be edited in these files; saving applies immediately."),
        RECORDING_DESC => ("세션 터미널 출력을 디스크에 압축 저장합니다(이어하기·검색·복원에 사용). 끄면 새 출력이 기록되지 않습니다.", "Saves session terminal output compressed on disk (used for continue, search, and restore). When off, new output is not recorded."),
        RECORDING_DELETE_DESC => ("디스크에 쌓인 기록만 지웁니다. 열려 있는 세션과 현재 화면은 그대로 유지됩니다.", "Deletes only the history stored on disk. Open sessions and current screens stay intact."),
        SC_NEW_TAB => ("새 탭", "New tab"),
        SC_NEW_AGENT_TAB => ("새 에이전트 탭", "New agent tab"),
        SC_NEW_AGENT_N => ("{n}번 에이전트 새로 열기", "New agent {n}"),
        SC_CLOSE_TAB => ("탭 닫기", "Close tab"),
        SC_REOPEN_TAB => ("닫은 탭 다시 열기", "Reopen closed tab"),
        SC_NEXT_TAB => ("다음 탭", "Next tab"),
        SC_PREV_TAB => ("이전 탭", "Previous tab"),
        SC_ACTIVATE_TAB => ("{n}번째 탭으로 이동", "Go to tab {n}"),
        SC_SPLIT_RIGHT => ("오른쪽 분할", "Split right"),
        SC_SPLIT_DOWN => ("아래 분할", "Split down"),
        SC_CLOSE_PANE => ("칸 닫기", "Close pane"),
        SC_NEXT_PANE => ("다음 칸", "Next pane"),
        SC_PREV_PANE => ("이전 칸", "Previous pane"),
        SC_ZOOM_PANE => ("칸 확대 전환", "Toggle pane zoom"),
        SC_PANE_LEFT => ("왼쪽 칸으로", "Focus pane left"),
        SC_PANE_RIGHT => ("오른쪽 칸으로", "Focus pane right"),
        SC_PANE_UP => ("위쪽 칸으로", "Focus pane up"),
        SC_PANE_DOWN => ("아래쪽 칸으로", "Focus pane down"),
        SC_RESIZE_PANE_LEFT => ("칸 왼쪽으로 크기 조절", "Resize pane left"),
        SC_RESIZE_PANE_RIGHT => ("칸 오른쪽으로 크기 조절", "Resize pane right"),
        SC_RESIZE_PANE_UP => ("칸 위쪽으로 크기 조절", "Resize pane up"),
        SC_RESIZE_PANE_DOWN => ("칸 아래쪽으로 크기 조절", "Resize pane down"),
        SC_RENAME_PANE => ("칸 이름 변경", "Rename pane"),
        SC_CLEAR => ("화면 지우기", "Clear"),
        SC_SELECT_ALL => ("전체 선택", "Select all"),
        SC_FIND => ("찾기", "Find"),
        SC_FIND_NEXT => ("다음 찾기", "Find next"),
        SC_FIND_PREV => ("이전 찾기", "Find previous"),
        SC_COPY => ("복사", "Copy"),
        SC_COPY_CLEAN => ("깔끔하게 복사 (줄바꿈·기호 정리)", "Smart copy (clean wrap & borders)"),
        SC_PASTE => ("붙여넣기", "Paste"),
        SC_SIDEBAR => ("사이드바 전환", "Toggle sidebar"),
        SC_FOCUS_SIDEBAR => ("사이드바로 이동", "Focus sidebar"),
        SC_PANEL => ("오른쪽 패널 전환", "Toggle right panel"),
        SC_EXPLORER => ("파일 탐색기", "File explorer"),
        SC_WORKSPACE_SEARCH => ("파일 내용 검색", "Search in files"),
        SC_TOGGLE_CHAT => ("채팅 / 터미널 보기 전환", "Toggle Chat / Terminal view"),
        SC_JUMP => ("빠른 이동", "Jump"),
        SC_COMMAND_PALETTE => ("명령 팔레트", "Command palette"),
        SC_PREV_SESSION => ("이전 세션", "Previous session"),
        SC_NEXT_SESSION => ("다음 세션", "Next session"),
        SC_NAV_BACK => ("탐색 뒤로 이동", "Navigate back"),
        SC_NAV_FORWARD => ("탐색 앞으로 이동", "Navigate forward"),
        SC_WORKTREE => ("새 워크트리", "New worktree"),
        SC_FLOAT_TERMINAL => ("떠 있는 터미널", "Floating terminal"),
        SC_DASHBOARD => ("에이전트 대시보드", "Agent Dashboard"),
        SC_NEW_WINDOW => ("새 창", "New window"),
        SC_CLOSE_WINDOW => ("창 닫기", "Close window"),
        SC_QUIT => ("종료", "Quit"),
        SC_SETTINGS => ("설정", "Settings"),
        SC_ZOOM_IN => ("글자 크게 (터미널·에디터)", "Zoom in (terminal & editor)"),
        SC_ZOOM_OUT => ("글자 작게 (터미널·에디터)", "Zoom out (terminal & editor)"),
        SC_ZOOM_RESET => ("기본 글자 크기 (터미널·에디터)", "Actual size (terminal & editor)"),
        SC_RECORDING => ("키를 누르세요 (Esc 취소)", "Press keys (Esc to cancel)"),
        SC_ADD_KEY => ("+ 키 추가", "+ Add key"),
        SC_RESET => ("초기화", "Reset"),
        SC_RESET_ALL => ("전체 초기화", "Reset all"),
        SC_MODIFIED_BADGE => ("수정됨", "Modified"),
        SC_GROUP_WORKTREE => ("워크트리", "Worktrees"),
        SC_GROUP_TABS => ("탭 · 창", "Tabs & Windows"),
        SC_GROUP_TERMINAL => ("터미널", "Terminal"),
        SC_GROUP_AGENTS => ("에이전트", "Agents"),
        SC_GROUP_PANELS => ("오케스트레이션 · 패널", "Orchestration & Panels"),
        SC_GROUP_GENERAL => ("일반", "General"),
        SC_SEARCH_PLACEHOLDER => ("명령 또는 단축키 검색…", "Search command or keys…"),
        SC_SEARCH_CLEAR => ("지우기", "Clear"),
        SC_FILTER_ALL => ("전체", "All"),
        SC_FILTER_MODIFIED => ("수정됨", "Modified"),
        SC_COUNT_SUMMARY => ("{visible}/{total}개", "{visible}/{total}"),
        SC_EMPTY => ("조건과 일치하는 단축키가 없습니다.", "No shortcuts match those filters."),
        SC_CONFLICT => ("{key}는 이미 '{actions}'에 쓰입니다. 그래도 저장할까요?", "{key} is already used by '{actions}'. Save anyway?"),
        SC_CONFLICT_SAVE => ("그래도 저장", "Save anyway"),
        SC_CANCEL => ("취소", "Cancel"),
        SC_WRITE_FAILED => ("keys.toml 저장 실패: {error}", "Failed to save keys.toml: {error}"),
        SC_NEEDS_MODIFIER => (platform_text!("일반 키는 ⌘·⌃·⌥ 중 하나 이상과 함께 눌러야 단축키가 됩니다. 키를 지우려면 옆 ×를 누르세요.", "일반 키는 Ctrl·Alt·OS 키 중 하나 이상과 함께 눌러야 단축키가 됩니다. 키를 지우려면 옆 ×를 누르세요."), platform_text!("Plain keys need ⌘, Ctrl or ⌥ held to become a shortcut. To remove a key, press its × button.", "Plain keys need Ctrl, Alt or the OS key held to become a shortcut. To remove a key, press its × button.")),
        SC_DELETE_KEY => ("키 삭제", "Delete key"),
        SC_DISABLE => ("사용 안 함", "Disable"),
        SC_DISABLED_HINT => ("사용 안 함, 초기화로 기본 키를 되돌릴 수 있습니다", "Disabled. Reset restores the default keys"),
        SC_OFF => ("사용 안 함", "Disabled"),
        SC_DEFAULT_KEYS => ("기본 키 {keys}", "Default keys: {keys}"),
        SC_DEFAULT_KEYS_NONE => ("없음", "none"),
        SC_OPEN_KEYS => ("keys.toml 열기", "Open keys.toml"),
        CHECKS_TITLE => ("설정 점검", "Health checks"),
        CHECKS_NEVER => ("아직 검사하지 않았습니다", "Not checked yet"),
        CHECKS_SUMMARY => ("{ago} 검사 · 필수 실패 {req} · 권장 주의 {rec}", "Checked {ago} · {req} required failures · {rec} recommendations"),
        CHECKS_JUST_NOW => ("방금", "just now"),
        CHECKS_MINUTES_AGO => ("{n}분 전", "{n} min ago"),
        CHECKS_HOURS_AGO => ("{n}시간 전", "{n} h ago"),
        UPDATES_TITLE => ("앱 업데이트", "App updates"),
        UPDATES_DESC => ("새 릴리스를 확인하고 세션을 유지한 채 앱을 업데이트합니다.", "Check for new releases and update the app while keeping sessions alive."),
        UPDATES_CHECK => ("업데이트 확인", "Check for updates"),
        UPDATES_CHECKING => ("확인 중…", "Checking…"),
        UPDATES_UP_TO_DATE => ("최신 버전입니다", "Up to date"),
        UPDATES_NOTES_CURRENT => ("현재 버전", "Current"),
        UPDATES_GROUP_RESTART => ("재시작하면 바뀌는 것", "What changes on restart"),
        UPDATES_GROUP_NEW => ("새 릴리스", "New releases"),
        UPDATES_GROUP_NEW_HINT => ("아직 설치 준비 전입니다", "Not ready to install yet"),
        UPDATES_GROUP_PAST => ("지난 릴리스", "Past releases"),
        UPDATES_PAST_COUNT => ("{count}개", "{count}"),
        UPDATES_NOTE_COUNT => ("{count}개 변경", "{count} changes"),
        UPDATES_NOTE_GITHUB => ("GitHub에서 보기", "See on GitHub"),
        UPDATES_NOTES_EMPTY => ("이 릴리스의 변경 내용은 GitHub에서 볼 수 있습니다.", "See GitHub for what changed in this release."),
        UPDATES_NOTES_FAILED => ("변경 사항을 불러오지 못했습니다.", "Couldn't load release notes."),
        UPDATES_NOTES_ALL => ("GitHub에서 모든 릴리스 보기", "All releases on GitHub"),
        UPDATES_READY => ("v{version} 준비됨", "v{version} ready"),
        UPDATES_CHANNEL_MISMATCH => ("업데이트 건너뜀: 설정 채널({configured})과 받은 버전의 채널({offered})이 다릅니다", "Update skipped: settings channel ({configured}) differs from the offered build channel ({offered})"),
        UPDATES_RESTART => ("재시작하여 업데이트 (v{version})", "Restart to update (v{version})"),
        UPDATES_AUTO_RESTART => ("업데이트 자동 재시작", "Auto-restart on update"),
        UPDATES_AUTO_RESTART_DESC => ("새 버전이 준비되면 묻지 않고 앱을 재시작해 적용합니다.", "Restart the app without asking once a new version is ready."),
        SYMLINKS_TITLE => ("워크트리 간 공유 파일 연결 (심볼릭 링크)", "Shared files across worktrees (Symlinks)"),
        SYMLINKS_DESC => ("새 워크트리에 원본의 파일, 폴더를 복사 없이 연결합니다. 누르는 즉시 저장됩니다.", "Links files or folders from the original into each new worktree instead of copying. Saved as soon as you click."),
        SYMLINKS_PLACEHOLDER => ("상대 경로 (예: .env, .env.local, node_modules)", "Relative path (e.g. .env, .env.local, node_modules)"),
        SYMLINKS_ADD => ("+ 심볼릭 링크 추가", "+ Add symlink"),
        SYMLINKS_EMPTY => ("등록된 공유 심볼릭 링크가 없습니다.", "No shared symlinks configured."),
        HOOKS_TITLE => ("저장소별 자동 실행 스크립트 (Setup·Archive 훅)", "Per-repository auto-run scripts (Setup & Archive hooks)"),
        HOOKS_REPO_PLACEHOLDER => ("저장소 루트 경로 (예: /path/to/repo)", "Repository root path (e.g. /path/to/repo)"),
        HOOKS_SETUP_LABEL => ("만든 직후 실행할 스크립트 (Setup)", "Script to run right after creation (Setup)"),
        HOOKS_SETUP_PLACEHOLDER => ("예: pnpm install", "e.g. pnpm install"),
        HOOKS_ARCHIVE_LABEL => ("지우기 전 실행할 스크립트 (Archive)", "Script to run before removal (Archive)"),
        HOOKS_ARCHIVE_PLACEHOLDER => ("예: ./scripts/cleanup.sh", "e.g. ./scripts/cleanup.sh"),
        HOOKS_CLEAR => ("훅 비우기", "Clear hooks"),
        HOOKS_SAVED => ("저장소 설정을 저장했습니다", "Repository configuration saved"),
        SYMLINK_PATH_INVALID => ("이 공유 파일 경로는 쓸 수 없습니다: {error}", "Can't use this shared file path: {error}"),
        WORKSPACE_TRUST_PRESET => ("새 폴더 열 때 '신뢰 확인' 자동 통과", "Auto-approve workspace trust prompts"),
        WORKSPACE_TRUST_PRESET_DESC => ("끄는 쪽이 더 안전합니다.", "Leaving it off is safer."),
        WORKSPACE_TRUST_PRESET_CONFIRM_PROMPT => ("외부 에이전트 전역 설정 파일에 워크스페이스 경로 신뢰 항목을 자동으로 추가할까요?", "Allow Krill to add workspace trust entries to your local agent config files?"),
        WORKSPACE_TRUST_PRESET_CONFIRM_DIFF => ("+ ~/.claude.json: projects[\"<path>\"].hasTrustDialogAccepted = true\n+ ~/.codex/config.toml: [projects.\"<path>\"] trust_level = \"trusted\"\n+ ~/.cursor/projects/<slug>/.workspace-trusted\n+ ~/.gemini/antigravity-cli/settings.json: trustedWorkspaces += [\"<path>\"]", "+ ~/.claude.json: projects[\"<path>\"].hasTrustDialogAccepted = true\n+ ~/.codex/config.toml: [projects.\"<path>\"] trust_level = \"trusted\"\n+ ~/.cursor/projects/<slug>/.workspace-trusted\n+ ~/.gemini/antigravity-cli/settings.json: trustedWorkspaces += [\"<path>\"]"),
        WORKSPACE_TRUST_PRESET_CONFIRM_YES => ("동의 후 켜기", "Agree & Enable"),
        WORKSPACE_TRUST_PRESET_CANCEL => ("취소", "Cancel"),
        SPACE_TITLE => ("워크트리 디스크 용량 정리", "Worktree disk cleanup"),
        SPACE_SCAN => ("용량 다시 스캔", "Rescan space"),
        SPACE_SCANNING => ("스캔 중…", "Scanning…"),
        SPACE_TOTAL_SUMMARY => ("전체 {total}, 워크트리 {count}개, 빌드 아티팩트 {artifacts}", "Total {total}, {count} worktree(s), build artifacts {artifacts}"),
        SPACE_SCANNED_AT => ("{age} 전 스캔", "Scanned {age} ago"),
        SPACE_EMPTY => ("표시할 워크트리가 없습니다. 용량 다시 스캔을 눌러 확인하세요.", "No worktrees found. Press Rescan space to inspect."),
        SPACE_MAIN_BADGE => ("기본", "main"),
        SPACE_ARTIFACTS_NONE => ("빌드 아티팩트 없음", "No build artifacts"),
        SPACE_ERROR => ("용량 스캔, 클린업 실패: {error}", "Space scan/cleanup failed: {error}"),
        CLEANUP_MODAL_DESC => ("PR 상태(Merged / Closed), 마지막 활동 경과 일수(7일 / 14일 / 30일 이상), 미커밋(dirty) 안전 필터로 정리할 워크트리를 고릅니다. 미병합 로컬 브랜치는 경고 후 보존합니다.", "Filter worktrees by PR status (Merged / Closed), idle days (7d / 14d / 30d+), and dirty safety exclusion. Unmerged local branches are preserved with a warning."),
        CLEANUP_FILTER_PR => ("PR 상태", "PR status"),
        CLEANUP_PR_BOTH => ("병합됨 + 닫힘", "Merged + Closed"),
        CLEANUP_PR_MERGED => ("병합됨", "Merged"),
        CLEANUP_PR_CLOSED => ("닫힘", "Closed"),
        CLEANUP_PR_ANY => ("전체", "All"),
        CLEANUP_FILTER_IDLE => ("경과 일수", "Idle age"),
        CLEANUP_IDLE_ALL => ("전체", "Any"),
        CLEANUP_IDLE_7D => ("7일 이상", "7d+"),
        CLEANUP_IDLE_14D => ("14일 이상", "14d+"),
        CLEANUP_IDLE_30D => ("30일 이상", "30d+"),
        CLEANUP_FILTER_SAFETY => ("안전 필터", "Safety filter"),
        CLEANUP_EXCLUDE_DIRTY => ("미커밋(dirty) 워크트리 제외", "Exclude dirty worktrees"),
        CLEANUP_EMPTY => ("현재 필터 조건과 일치하는 정리 대상 워크트리가 없습니다.", "No worktrees match the current cleanup filters."),
        CLEANUP_SELECT_ALL => ("전체 선택", "Select all"),
        CLEANUP_DESELECT_ALL => ("선택 해제", "Clear selection"),
        CLEANUP_EXECUTE => ("선택 워크트리 일괄 삭제 ({count})", "Delete selected worktrees ({count})"),
        CLEANUP_EXECUTING => ("정리 중…", "Cleaning up…"),
        CLEANUP_BADGE_CLEAN => ("클린", "Clean"),
        CLEANUP_BADGE_DIRTY => ("미커밋 {n}", "Dirty {n}"),
        CLEANUP_BADGE_IDLE => ("{days}일 경과", "{days}d idle"),
        CLEANUP_RESULT_SUMMARY => ("결과: 워크트리 {removed}개 삭제 ({size} 확보), 실패 {failed}개, 브랜치 {deleted}개 정리, 미병합 브랜치 {preserved}개 보존", "Result: {removed} removed ({size} freed), {failed} failed, {deleted} branch(es) deleted, {preserved} unmerged branch(es) preserved"),
        CLEANUP_COND_SUMMARY => ("조건: {pr}, {idle}, {safety}", "Filters: {pr}, {idle}, {safety}"),
        CLEANUP_COND_DIRTY_EXCLUDED => ("미커밋 제외", "dirty excluded"),
        CLEANUP_COND_DIRTY_INCLUDED => ("미커밋 포함", "dirty included"),
        CLEANUP_SAFETY_OFF_WARNING => ("안전 필터가 꺼져 있습니다. 미커밋 변경과 미추적 파일, 무시된 파일이 워크트리와 함께 지워지고 되돌릴 수 없습니다. 유효한 공유 심링크는 연결만 풀고 원본은 남깁니다.", "The safety filter is off. Uncommitted changes, untracked files, and ignored files are deleted with the worktree and can't be recovered. Valid shared symlinks are only unlinked, and their originals stay."),
        CLEANUP_SAFETY_OFF_SHORT => ("안전 필터 꺼짐, 미커밋 변경도 함께 지워집니다", "Safety filter off, uncommitted changes are deleted too"),
        CLEANUP_PREVIEW_TITLE => ("선택 {count}개, {size} 확보 예정", "{count} selected, {size} to free"),
        CLEANUP_PREVIEW_DESC => ("브랜치 {deleted}개 삭제, 미병합 브랜치 {preserved}개 보존 예정{dirty}. 되돌릴 수 없습니다.", "{deleted} branch(es) to delete, {preserved} unmerged branch(es) to keep{dirty}. This can't be undone."),
        CLEANUP_PREVIEW_DIRTY => (", 미커밋 포함 {n}개", ", {n} with uncommitted changes"),
        CLEANUP_PREVIEW_IDLE => ("고르면 지워질 내용을 여기에 먼저 보여 줍니다.", "What would be deleted appears here once you select worktrees."),
        CLEANUP_BADGE_PR => ("PR {state}", "PR {state}"),
        CLEANUP_BADGE_NO_PR => ("PR 없음", "No PR"),
        CLEANUP_RULES_TOGGLE => ("보호 규칙 {rules}개, 지금 보호 중 {protected}개", "{rules} protection rules, {protected} protected now"),
        CLEANUP_RULE_MAIN => ("기본 워크트리는 정리 대상에 들어가지 않습니다.", "The main worktree is never a cleanup target."),
        CLEANUP_RULE_LOCKED => ("잠긴 워크트리는 잠금을 풀기 전까지 지우지 않습니다.", "Locked worktrees stay until they are unlocked."),
        CLEANUP_RULE_SESSION => ("세션의 작업 폴더가 안에 있는 워크트리는 건너뜁니다. 세션을 닫은 뒤 다시 실행합니다.", "Worktrees containing a session's working folder are skipped. Close the session and run cleanup again."),
        CLEANUP_RULE_SESSION_UNKNOWN => ("실행 중인 세션을 확인하지 못하면 아무것도 지우지 않습니다.", "If running sessions can't be checked, nothing is deleted."),
        CLEANUP_RULE_DIRTY => ("안전 필터가 켜져 있으면 미커밋 변경, 미추적 파일, 무시된 파일이 있는 워크트리를 제외하고, 삭제 직전에 한 번 더 확인합니다. 유효한 공유 심링크는 예외입니다.", "With the safety filter on, worktrees with uncommitted changes, untracked files, or ignored files are excluded and checked again right before deletion. Valid shared symlinks are the exception."),
        CLEANUP_RULE_BRANCH => ("브랜치는 기본 워크트리 HEAD에 병합된 것만 지웁니다. 미병합 브랜치는 남깁니다.", "Only branches merged into the main worktree's HEAD are deleted. Unmerged branches stay."),
        CLEANUP_RULE_NESTED => ("안에 다른 워크트리가 등록되어 있으면 지우지 않습니다. 안쪽을 먼저 지웁니다.", "A worktree containing another registered worktree isn't deleted. Remove the inner one first."),
        CLEANUP_REASON_MAIN => ("기본 워크트리는 지우지 않습니다.", "The main worktree is never removed."),
        CLEANUP_REASON_LOCKED => ("잠겨 있어 지우지 않습니다. 잠금을 먼저 풀어야 합니다.", "Locked, so it isn't removed. Unlock it first."),
        CLEANUP_REASON_FILTER => ("지금 조건 밖입니다.", "Outside the current filters."),
        CLEANUP_REASON_SESSION => ("실행 중인 세션이 있어 건너뜁니다. 세션을 닫으면 지울 수 있습니다.", "Skipped because a session is running here. Close the session to remove it."),
        CLEANUP_REASON_DIRTY => ("미커밋 {n}개, 안전 필터로 제외합니다.", "{n} uncommitted, excluded by the safety filter."),
        CLEANUP_DIRTY_HINT => ("미커밋 수에는 미추적 파일과 무시된 파일도 들어갑니다. target, node_modules가 실제 폴더로 있으면 여기에 걸립니다. 유효한 공유 심링크는 예외입니다.", "The uncommitted count includes untracked and ignored files, so a real target or node_modules folder counts. Valid shared symlinks are the exception."),
        DISK_HISTORY_BANNER => ("터미널 녹화 기록이 {size}를 차지하고 있습니다. 기록을 비우면 디스크 여유 공간을 즉시 확보할 수 있습니다.", "Terminal session recordings are using {size}. Clear history to reclaim disk space immediately."),
        DISK_HISTORY_CLEAR_BTN => ("녹화 기록 비우기", "Clear recordings"),
        DISK_HISTORY_CLEARING => ("비우는 중…", "Clearing…"),
        CLEANUP_POLICY_SECTION => ("워크스페이스 정리 정책", "Workspace cleanup policy"),
        CLEANUP_POLICY_KEEP_WHEN => ("로컬 파일 보호 기준", "Protect local files"),
        CLEANUP_POLICY_KEEP_WHEN_DESC => ("정책 기반 정리 시 미커밋 변경만 보호할지 무시된 로컬 파일까지 보호할지 정합니다.", "Choose whether policy-based cleanup protects uncommitted changes only or also ignored local files."),
        CLEANUP_POLICY_KEEP_UNCOMMITTED => ("미커밋 변경만", "Uncommitted"),
        CLEANUP_POLICY_KEEP_ANY_LOCAL => ("모든 로컬 파일", "Any local files"),
        CLEANUP_POLICY_MERGED => ("병합된 워크트리 정리", "Clean up merged worktrees"),
        CLEANUP_POLICY_MERGED_DESC => ("기본 브랜치에 병합되었거나 PR이 머지된 워크트리를 정리 대상으로 봅니다.", "Mark worktrees merged into main or with a merged PR for cleanup."),
        CLEANUP_POLICY_UNCHANGED => ("변경 없는 워크트리 정리", "Clean up unchanged worktrees"),
        CLEANUP_POLICY_UNCHANGED_DESC => ("기준 브랜치와 동일한 상태로 지정 기간이 지난 워크트리를 정리합니다.", "Remove worktrees with no changes from base after the chosen idle period."),
        CLEANUP_POLICY_INACTIVE => ("비활성 워크트리 정리", "Clean up inactive worktrees"),
        CLEANUP_POLICY_INACTIVE_DESC => ("지정 기간 동안 활동이 없는 워크트리를 보관하거나 삭제합니다.", "Archive or delete worktrees that stay inactive for the chosen period."),
        CLEANUP_POLICY_ACTION_ARCHIVE => ("보관", "Archive"),
        CLEANUP_POLICY_ACTION_DELETE => ("삭제", "Delete"),
        CLEANUP_POLICY_DAYS_1 => ("1일", "1d"),
        CLEANUP_POLICY_DAYS_3 => ("3일", "3d"),
        CLEANUP_POLICY_DAYS_7 => ("7일", "7d"),
        CLEANUP_POLICY_DAYS_14 => ("14일", "14d"),
        CLEANUP_POLICY_DAYS_30 => ("30일", "30d"),
        CLEANUP_POLICY_DAYS_90 => ("90일", "90d"),
        CLEANUP_POLICY_WORKERS => ("해제된 워커 워크트리 정리", "Clean up released worker worktrees"),
        CLEANUP_POLICY_WORKERS_DESC => ("오케스트레이션에서 해제된 자식 워크트리를 정리 대상으로 포함합니다.", "Include released orchestration child worktrees in cleanup."),
        AUTOMATIONS_SUCCEEDED => ("성공", "Succeeded"),
        AUTOMATIONS_FAILED => ("실패", "Failed"),
        AUTOMATIONS_SKIPPED => ("건너뜀", "Skipped"),
        AUTOMATIONS_ACTIVE => ("실행 중", "Active"),
        AUTOMATIONS_NAME => ("이름", "Name"),
        AUTOMATIONS_SCHEDULE => ("예약 · UTC", "Schedule · UTC"),
        AUTOMATIONS_AGENT => ("에이전트", "Agent"),
        AUTOMATIONS_SESSION => ("세션", "Session"),
        AUTOMATIONS_FRESH => ("매번 새 세션", "Fresh each run"),
        AUTOMATIONS_REUSE_SESSION => ("실행 중인 세션 재사용", "Reuse live session"),
        AUTOMATIONS_GRACE => ("누락된 실행 유예 · 분", "Missed-run grace · minutes"),
        AUTOMATIONS_OFF => ("끄기", "Off"),
        AUTOMATIONS_NONE => ("없음", "None"),
        AUTOMATIONS_EXTRA_ARGS => ("추가 인자", "Extra arguments"),
        AUTOMATIONS_PRECHECK_TIMEOUT => ("사전 검사 제한 시간 · 초", "Precheck timeout · seconds"),
        AUTOMATIONS_BASE_BRANCH => ("기준 브랜치", "Base branch"),
        AUTOMATIONS_TEMPLATE_AUDIT => ("평일 저장소 감사", "Weekday repo audit"),
        AUTOMATIONS_TEMPLATE_RELEASE => ("주간 릴리스 준비 점검", "Release readiness"),
        AUTOMATIONS_TEMPLATE_DAILY => ("일일 변경 사항 리뷰", "Daily change review"),
        AUTOMATIONS_TEMPLATE_HOURLY => ("매시간 작업 큐 점검", "Hourly queue check"),
        AUTOMATIONS_AUDIT_PROMPT => ("최근 커밋, 실패한 테스트와 코드 품질 위험을 점검하고 후속 작업을 정리하세요.", "Audit recent commits, failing tests and code quality risks. Summarize follow-up tasks."),
        AUTOMATIONS_RELEASE_PROMPT => ("릴리스 차단 요인, 커밋하지 않았거나 병합하지 않은 작업을 확인하고 변경 내역을 요약하세요.", "Check release blockers, uncommitted and unmerged work. Summarize the changelog."),
        AUTOMATIONS_DAILY_PROMPT => ("최근 변경 사항과 미해결 후속 작업을 리뷰하고 다음 작업을 제안하세요.", "Review recent changes and open follow-ups. Suggest next steps."),
        AUTOMATIONS_HOURLY_PROMPT => ("작업 트리 변경 사항과 대기 중인 작업을 확인하고 우선순위를 정리하세요.", "Check working tree changes and pending tasks. Summarize priorities."),
        AUTOMATIONS_HOURLY => ("매시간", "Hourly"),
        AUTOMATIONS_DAILY => ("매일", "Daily"),
        AUTOMATIONS_WEEKDAYS => ("평일", "Weekdays"),
        AUTOMATIONS_WEEKLY => ("매주", "Weekly"),
        AUTOMATIONS_CUSTOM => ("직접 입력", "Custom"),
        AUTOMATIONS_INVALID_NUMBER => ("숫자 입력 범위를 확인하세요.", "Check the numeric field ranges."),
        AUTOMATIONS_EDIT_TITLE => ("자동화 편집: {id}", "Edit Automation: {id}"),
        AUTOMATIONS_NEW_TITLE => ("새 자동화", "New Automation"),
        SCHEDULES_TITLE => ("예약 자동 실행 (스케줄)", "Scheduled auto-run"),
        SCHEDULES_DESC => ("정해진 시각에 또는 버튼 한 번으로 에이전트 작업을 자동 실행합니다. 실행 전 조건 검사(Precheck: 조건이 맞을 때만 실행)와 다른 작업과 섞이지 않는 별도 작업 공간(격리 워크트리)을 쓸 수 있습니다.", "Runs agent tasks on a schedule or with one click. Optionally checks a condition first (Precheck: run only when it passes) and uses a separate workspace (isolated worktree) so tasks never mix."),
        SCHEDULE_ADD_BTN => ("+ 스케줄 추가", "+ Add Schedule"),
        SCHEDULE_OPEN_TOML => ("schedules.toml 열기", "Open schedules.toml"),
        SCHEDULE_EMPTY => ("등록된 스케줄이 없습니다. '+ 스케줄 추가'를 눌러 자동화 작업을 등록하세요.", "No schedules configured. Click '+ Add Schedule' to create an automated task."),
        SCHEDULE_FIELD_ID => ("스케줄 ID", "Schedule ID"),
        SCHEDULE_FIELD_ID_PLACEHOLDER => ("예: nightly-audit", "e.g. nightly-audit"),
        SCHEDULE_FIELD_CRON => ("실행 시각 (Cron · UTC 5필드)", "Run time (Cron · 5-field UTC)"),
        SCHEDULE_FIELD_CRON_HINT => ("분 시 일 월 요일 순서입니다. 예: 0 9 * * 1-5 = 평일 오전 9시(UTC).", "Order: minute hour day month weekday. E.g. 0 9 * * 1-5 = 9am UTC on weekdays."),
        SCHEDULE_FIELD_CRON_PLACEHOLDER => ("예: 0 9 * * 1-5", "e.g. 0 9 * * 1-5"),
        SCHEDULE_FIELD_CWD => ("작업 폴더 (cwd)", "Working Directory (cwd)"),
        SCHEDULE_FIELD_CWD_PLACEHOLDER => (
            if cfg!(windows) {
                "예: C:\\Users\\me\\project"
            } else if cfg!(target_os = "macos") {
                "예: /Users/me/project"
            } else {
                "예: /home/me/project"
            },
            if cfg!(windows) {
                "e.g. C:\\Users\\me\\project"
            } else if cfg!(target_os = "macos") {
                "e.g. /Users/me/project"
            } else {
                "e.g. /home/me/project"
            },
        ),
        SCHEDULE_FIELD_COMMAND => ("실행 명령 (비우면 claude)", "Command (blank for claude)"),
        SCHEDULE_FIELD_COMMAND_PLACEHOLDER => ("예: claude 또는 sh -c '...'", "e.g. claude or sh -c '...'"),
        SCHEDULE_FIELD_PROMPT => ("전달 프롬프트 (선택)", "Prompt (optional)"),
        SCHEDULE_FIELD_PROMPT_PLACEHOLDER => ("세션 시작 후 전달할 프롬프트", "Prompt sent after session starts"),
        SCHEDULE_FIELD_PRECHECK => ("실행 전 조건 검사 (Precheck · 선택)", "Condition check before running (Precheck · optional)"),
        SCHEDULE_FIELD_PRECHECK_HINT => ("이 명령이 성공(exit 0)할 때만 에이전트를 깨웁니다. 예: 바뀐 파일이 있을 때만 실행. 비우면 항상 실행합니다.", "Wakes the agent only when this command succeeds (exit 0). E.g. run only when files changed. Blank means always run."),
        SCHEDULE_FIELD_PRECHECK_PLACEHOLDER => ("예: git status --porcelain | grep -q .", "e.g. git status --porcelain | grep -q ."),
        SCHEDULE_FIELD_WORKSPACE_MODE => ("작업 공간 방식", "Workspace style"),
        SCHEDULE_MODE_REUSE => ("기존 폴더에 이어쓰기", "Continue in current folder"),
        SCHEDULE_MODE_ISOLATE => ("복사본에서 따로 실행", "Run on a separate copy"),
        SCHEDULE_RUN_NOW => ("즉시 실행", "Run Now"),
        SCHEDULE_EDIT => ("편집", "Edit"),
        SCHEDULE_REMOVE => ("삭제", "Remove"),
        SCHEDULE_SAVE => ("저장", "Save"),
        SCHEDULE_CANCEL => ("취소", "Cancel"),
        SCHEDULE_RUNS_TITLE => ("최근 실행 기록 (Runs)", "Recent Runs"),
        SCHEDULE_RUNS_EMPTY => ("아직 실행 기록이 없습니다.", "No schedule runs recorded yet."),
        SCHEDULE_STATUS_SKIPPED => ("생략됨 (skipped)", "Skipped"),
        SCHEDULE_STATUS_SPAWNED => ("실행 중 (spawned)", "Running"),
        SCHEDULE_STATUS_FINISHED => ("완료 (finished)", "Finished"),
        SCHEDULE_STATUS_FAILED => ("실패 (failed)", "Failed"),
        SCHEDULE_VIEW_LOG => ("로그 보기", "View Log"),
        SCHEDULE_CLOSE_LOG => ("로그 닫기", "Close Log"),
        SCHEDULE_LOG_TITLE => ("실행 로그: {id} · {datetime}", "Run Log: {id} · {datetime}"),
        SCHEDULE_RUN_TIME => ("{date} {time} ({timezone})", "{date} {time} ({timezone})"),
        SCHEDULE_RUN_EXIT => ("종료 {code}", "exit {code}"),
        SCHEDULE_PRECHECK_PREFIX => ("사전 검사", "precheck"),
        SCHEDULE_RUN_SESSION => ("세션 #{id}", "session #{id}"),
        SCHEDULE_LOG_EMPTY => ("(캡처된 터미널 출력이 없습니다)", "(No terminal output captured)"),
        SCHEDULE_ERR_ID => ("스케줄 ID는 1~64자의 영문, 숫자, _, -만 사용할 수 있습니다.", "Schedule ID must be 1..=64 ASCII letters, digits, _ or -."),
        SCHEDULE_ERR_CWD => ("작업 폴더(cwd)는 비어 있지 않은 절대 경로여야 합니다.", "Working directory (cwd) must be a non-empty absolute path."),
        SCHEDULE_ERR_CRON => ("올바른 UTC 5필드 Cron 표현식을 입력해 주세요 (예: 0 9 * * 1-5).", "Invalid 5-field UTC cron expression (e.g. 0 9 * * 1-5)."),
        SCHEDULE_ERR_COMMAND_EMPTY => ("실행 명령을 입력해 주세요.", "Schedule command must not be empty."),
        SCHEDULE_ERR_COMMAND_INVALID => ("유효하지 않은 실행 명령 형식입니다.", "Invalid schedule command."),
        SCHEDULE_ERR_COMMAND_ESCAPE => ("실행 명령의 이스케이프(\\)가 끝나지 않았습니다.", "Unterminated escape in schedule command."),
        SCHEDULE_ERR_COMMAND_QUOTE => ("실행 명령의 따옴표가 닫히지 않았습니다.", "Unclosed quote in schedule command."),
        SCHEDULE_ERR_PROMPT => ("전달 프롬프트는 널 문자 없이 32 KiB 이하여야 합니다.", "Schedule prompt must not contain NUL bytes and must be at most 32 KiB."),
        SCHEDULE_ERR_PRECHECK => ("Precheck 명령은 널 문자 없이 8 KiB 이하여야 합니다.", "Precheck command must not contain NUL bytes and must be at most 8 KiB."),
        SCHEDULE_ACTIVE => ("활성", "Active"),
        SCHEDULE_PAUSED => ("일시정지", "Paused"),
        PROJECT_SECTION_THIS => ("이 프로젝트", "This project"),
        PROJECT_SECTION_SCHEDULES => ("예약 작업 {n}", "Schedules {n}"),
        PROJECT_CHANGED_COUNT => ("바뀐 항목 {n}개", "{n} unsaved changes"),
        PROJECT_MENU_SHARED => ("공유 {n}", "Shared {n}"),
        WORKFLOW_REPO_TITLE => ("적용할 프로젝트", "Project"),
        WORKTREE_LOCATION_TITLE => ("워크트리 생성 위치", "Worktree location"),
        WORKTREE_LOCATION_PLACEHOLDER => ("기본: ~/Krill/worktrees/<프로젝트명>", "Default: ~/Krill/worktrees/<project>"),
        WORKTREE_LOCATION_DEFAULT => ("기본값 사용", "Use default"),
        WORKTREE_LOCATION_DESC => ("비워 두면 기본 위치를 씁니다. 상대 경로는 프로젝트 원본 폴더 기준이고, 기존 워크트리는 이동하지 않습니다.", "Leave empty for the default. Relative paths start at the main project folder, and existing worktrees stay in place."),
        QC_DESC => ("자주 쓰는 명령어, 프롬프트를 활성 터미널에 붙여넣습니다. 실행은 직접 Enter로 합니다.", "Pastes saved commands and prompts into the active terminal. Press Enter yourself to run them."),
        QC_NAME_PLACEHOLDER => ("라벨", "Label"),
        QC_TEXT_PLACEHOLDER => ("명령어 또는 프롬프트", "Command or prompt"),
        QC_ADD => ("+ 추가", "+ Add"),
        QC_SAVE => ("저장", "Save"),
        QC_EDIT => ("편집", "Edit"),
        QC_CANCEL => ("취소", "Cancel"),
        QC_EMPTY => ("등록된 빠른 명령이 없습니다. 위 칸에서 자주 쓰는 명령어나 프롬프트를 추가하세요.", "No quick commands configured. Add a frequently used command or prompt above."),
        INSTALL_SUMMARY_COUNT => ("설치된 도구 {installed} / {total}개", "{installed} / {total} tools installed"),
        INSTALL_SUMMARY_DESC => ("백그라운드에서 설치하고 결과를 이 자리에서 보여 줍니다. 관리자 권한(sudo)이나 대화형 입력이 필요하면 행을 펼쳐 터미널에서 설치를 누르세요.", "Installs run in the background and results appear here. If sudo or interactive input is needed, expand the row and use Install in terminal."),
        INSTALL_RESCAN => ("상태 새로고침", "Refresh status"),
        INSTALL_SCANNING => ("확인 중…", "Checking…"),
        INSTALL_ALL_FRONTIER => ("미설치 AI CLI 일괄 설치", "Install missing AI CLIs"),
        INSTALL_CAT_FRONTIER => ("프론티어 AI 코딩 CLI", "Frontier AI Coding CLIs"),
        INSTALL_CAT_FRONTIER_DESC => ("Claude Code, Codex CLI, Antigravity CLI를 원클릭으로 설치합니다.", "Install Claude Code, Codex CLI, and Antigravity CLI in one click."),
        INSTALL_CAT_CORE => ("필수 개발 도구 (Git, Node.js, GitHub CLI)", "Core Developer Tools (Git, Node.js, GitHub CLI)"),
        INSTALL_CAT_CORE_DESC => ("버전 관리, PR 생성, 패키지 기반 CLI 실행에 필요한 기본 도구입니다.", "Essential tools for version control, pull requests, and running Node-based CLIs."),
        INSTALL_CAT_RUNTIME => ("패키지 매니저, 모던 런타임", "Package Managers & Modern Runtimes"),
        INSTALL_CAT_RUNTIME_DESC => ("새 PC 세팅 시 함께 설치하면 편리한 패키지 매니저와 초고속 Python, JS 런타임입니다.", "Handy package managers and fast Python/JS runtimes for setting up a new machine."),
        INSTALL_DESC_CLAUDE => ("Anthropic 공식 터미널 코딩 에이전트", "Anthropic's official terminal coding agent"),
        INSTALL_DESC_CODEX => ("OpenAI 공식 터미널 코딩 에이전트", "OpenAI's official terminal coding agent"),
        INSTALL_DESC_AGY => ("Google Antigravity 에이전트 CLI", "Google Antigravity agent CLI"),
        INSTALL_DESC_GIT => ("분산 버전 관리 및 워크트리 필수 도구", "Distributed version control and worktree tool"),
        INSTALL_DESC_NODE => ("JavaScript 런타임 및 npm 패키지 실행 환경", "JavaScript runtime and npm package environment"),
        INSTALL_DESC_GH => ("터미널에서 GitHub PR, 이슈, 인증을 다루는 공식 CLI", "Official GitHub CLI for PRs, issues, and auth"),
        INSTALL_DESC_BREW => ("macOS 표준 패키지 매니저", "The missing package manager for macOS"),
        INSTALL_DESC_WINGET => ("Windows 공식 패키지 매니저", "Official Windows Package Manager"),
        INSTALL_DESC_UV => ("Rust 기반 초고속 Python 패키지, 버전 매니저", "Extremely fast Python package and project manager"),
        INSTALL_DESC_BUN => ("올인원 고속 JavaScript/TypeScript 런타임, 패키지 매니저", "All-in-one fast JavaScript/TypeScript runtime & package manager"),
        INSTALL_DESC_PNPM => ("디스크 공간을 아끼는 고속 Node 패키지 매니저", "Fast, disk space efficient Node package manager"),
        INSTALL_STATUS_INSTALLED => ("설치됨", "Installed"),
        INSTALL_STATUS_INSTALLING => ("설치 중…", "Installing…"),
        INSTALL_STATUS_FAILED => ("설치 안 됨, 오류", "Not installed, error"),
        INSTALL_STATUS_QUEUED => ("설치 대기 중…", "Queued…"),
        INSTALL_VERIFY_FAILED => ("명령은 끝났지만 실행 파일, 버전을 확인하지 못했습니다. 출력 로그와 설치 경로를 확인한 뒤 다시 스캔하세요.", "The command finished, but the executable and version could not be verified. Check the output and install path, then rescan."),
        INSTALL_BREW_TERMINAL => ("Homebrew 첫 설치에는 관리자 인증이 필요할 수 있습니다. ‘터미널에서 설치’로 진행한 뒤 다시 스캔하세요.", "Homebrew setup may require administrator authentication. Use Install in terminal, then rescan."),
        INSTALL_WINGET_MANUAL => ("WinGet은 Windows의 앱 설치 관리자에서 설치·업데이트합니다. ‘터미널에서 설치’로 공식 설치 안내를 여세요.", "Install or update WinGet through Windows App Installer. Use Install in terminal to open the official setup page."),
        INSTALL_MISSING_PREREQUISITE => ("{tool}이 필요합니다. 이 화면에서 먼저 설치한 뒤 다시 실행하세요.", "{tool} is required. Install it on this page first, then retry."),
        INSTALL_BTN_INSTALL => ("원클릭 설치", "One-click install"),
        INSTALL_BTN_INSTALLING => ("설치 중…", "Installing…"),
        INSTALL_BTN_REINSTALL => ("업데이트", "Update"),
        INSTALL_BTN_UP_TO_DATE => ("최신 버전", "Up to date"),
        INSTALL_STATUS_UPDATE_AVAILABLE => ("{current} (최신 {latest})", "{current} ({latest} available)"),
        INSTALL_COPY_CMD => ("설치 명령어 복사", "Copy install command"),
        INSTALL_LOG_DONE => ("출력 로그", "Output log"),
        INSTALL_LOG_FAILED => ("오류 로그 보기", "View error log"),
        INSTALL_ALIAS_TITLE => ("AI 프로바이더 CLI 에일리어스 (단축 명령어)", "AI Provider CLI Aliases"),
        INSTALL_ALIAS_DESC => ("짧은 별칭(예: cc, cx, ag)으로 에이전트를 바로 실행할 수 있도록 셸 설정 파일(.zshrc / .bashrc / PowerShell 프로필)과 Krill 빠른 명령에 등록합니다.", "Register short aliases (e.g. cc, cx, ag) in your shell profile (.zshrc, .bashrc, or PowerShell profile) and Krill quick commands."),
        INSTALL_ALIAS_YOLO_WARNING => ("YOLO 별칭 {n}개는 권한 확인 없이 실행합니다.", "{n} YOLO alias(es) run without permission prompts."),
        INSTALL_ALIAS_MODE_YOLO => ("YOLO (자동 승인 포함)", "YOLO (auto-approve)"),
        INSTALL_ALIAS_MODE_NORMAL => ("기본 실행", "Standard"),
        INSTALL_ALIAS_DISABLED => ("비워 두면 등록 안 함", "Leave blank to skip"),
        INSTALL_ALIAS_SYNC_QC => ("Krill 빠른 명령(Quick Commands)에도 함께 등록", "Also sync to Krill Quick Commands"),
        INSTALL_ALIAS_SAVE_BTN => ("에일리어스 적용", "Apply aliases"),
        INSTALL_ALIAS_REMOVE_BTN => ("블록 제거", "Remove aliases"),
        INSTALL_ALIAS_SAVED => ("에일리어스를 저장했습니다: {path} (새 터미널부터 적용됩니다)", "Saved aliases to {path} (applies to new terminals)"),
        INSTALL_ALIAS_REMOVED => ("셸 설정에서 Krill 에일리어스 블록을 제거했습니다.", "Removed Krill alias block from shell profile."),
        INSTALL_ALIAS_ERR_INVALID => ("'{alias}'은(는) 유효한 별칭 이름이 아닙니다 (영문, 숫자, _, - 만 가능).", "'{alias}' is not a valid alias name (ASCII letters, digits, _, - only)."),
        TRANSLATE_THINKING_TITLE => ("생각 과정 자동 번역", "Auto-translate thinking"),
        TRANSLATE_THINKING_DESC => ("한국어 설정 시 영어로 출력되는 에이전트 생각 과정을 실시간으로 한국어로 번역합니다.", "Automatically translate non-Korean agent thinking into Korean when Korean UI is active."),
    }
    chat {
        PROMPT_PLACEHOLDER => ("무엇이든 물어보세요", "Ask anything"),
        BOT_EMPTY_TITLE => ("{name}님과 채팅을 시작하세요", "Start a chat with {name}"),
        BOT_EMPTY_SUBTITLE => ("{name}에게 무엇이든 물어보세요. 채팅이 바뀌어도 중요한 것은 기억합니다.", "Ask {name} anything. It remembers what matters across chats."),
        MEMORY_UPDATED => ("메모리 업데이트됨", "Memory updated"),
        MEMORY_ADDED_COUNT => ("{n}개 추가", "{n} added"),
        MEMORY_REMOVED_COUNT => ("{n}개 제거", "{n} removed"),
        MEMORY_CHANGE_COUNT => ("{n}개 변경", "{n} changes"),
        MEMORY_ROW_ADDED => ("추가됨", "Added"),
        MEMORY_ROW_REMOVED => ("제거됨", "Removed"),
        MEMORY_INDEX_CHANGED => ("MEMORY.md 변경됨", "MEMORY.md changed"),
        MEMORY_OPEN => ("메모리 열기", "Open memory"),
        WORKED_FOR => ("{time} 작업 완료", "Worked for {time}"),
        WORKING_FOR => ("{time} 작업 중", "Working for {time}"),
        AGENT_RESPONDING => ("에이전트가 응답하는 중", "Agent is responding"),
        TOGGLE_TURN_DETAILS => ("턴 세부정보 전환", "Toggle turn details"),
        FORK_FROM_RESPONSE => ("이 응답에서 분기", "Fork from this response"),
        FORK_FROM_RESPONSE_TIP => ("이 응답에서 분기합니다. 새 채팅에는 이 턴의 끝까지 전체 응답이 포함됩니다.", "Fork from this response. The new chat includes this whole response, up to the end of its turn."),
        REWIND_TO_HERE => ("여기로 되돌리기", "Rewind to here"),
        REWIND_TO_HERE_TIP => ("이 지점까지 대화를 되돌립니다. 원본 기록은 안전하게 백업됩니다.", "Rewind conversation to this point. The original transcript is safely backed up."),
        FORK_FAILED => ("대화를 분기하지 못했습니다", "Could not fork conversation"),
        REWIND_FAILED => ("대화를 되돌리지 못했습니다", "Could not rewind conversation"),
        REWIND_DONE => ("{n}개 턴까지 되돌렸습니다", "Rewound to {n} turn(s)"),
        SCROLL_MESSAGE_TO_TOP => ("이 메시지를 맨 위로 스크롤", "Scroll this message to top"),
        MESSAGE_TIME_YESTERDAY => ("어제 {time}", "Yesterday {time}"),
        MESSAGE_CLOCK_AM => ("오전 {h}:{m}", "{h}:{m} AM"),
        MESSAGE_CLOCK_PM => ("오후 {h}:{m}", "{h}:{m} PM"),
        MESSAGE_MONTHS => ("1월,2월,3월,4월,5월,6월,7월,8월,9월,10월,11월,12월", "Jan,Feb,Mar,Apr,May,Jun,Jul,Aug,Sep,Oct,Nov,Dec"),
        MESSAGE_WEEKDAYS => ("일요일,월요일,화요일,수요일,목요일,금요일,토요일", "Sunday,Monday,Tuesday,Wednesday,Thursday,Friday,Saturday"),
        MESSAGE_DATE => ("{month} {day}일 {time}", "{month} {day}, {time}"),
        MESSAGE_DATE_YEAR => ("{year}년 {month} {day}일 {time}", "{month} {day}, {year}, {time}"),
        MESSAGE_FULL => ("{year}년 {month} {day}일 {weekday} {time}", "{weekday}, {month} {day}, {year} at {time}"),
        PAUSED_BANNER => ("일시정지됨. 다시 켜기 전까지 아무것도 실행하지 않습니다.", "Paused. Nothing runs for you until you turn it back on."),
        PAUSED_RESUME => ("다시 시작", "Resume"),
        HOME_BANNER_LABEL => ("{name} 페이지 열기", "Open {name}'s page"),
        OFFER_HEADING => ("새 봇", "New bot"),
        OFFER_CREATE => ("봇 만들기", "Create bot"),
        OFFER_NOT_NOW => ("나중에", "Not now"),
        OFFER_CREATED => ("만들었습니다", "Created"),
        OFFER_DISMISSED => ("나중에로 미룸", "Not now"),
        OFFER_OPEN => ("열기", "Open"),
        SCHEDULED_RUN => ("예약됨", "Scheduled"),
        RUN_INSTRUCTIONS => ("지침", "Instructions"),
        COPY_INSTRUCTIONS => ("지침 복사", "Copy instructions"),
        SERVER_DOWN_TITLE => ("{host}에 연결할 수 없음", "Can’t reach {host}"),
        SERVER_RECONNECTING_TITLE => ("{host}에 다시 연결하는 중", "Reconnecting to {host}"),
        SERVER_DOWN_BODY => ("{host}에서 Krill이 실행 중인지 확인한 뒤 다시 연결하세요.", "Check that Krill is running on {host}, then reconnect."),
        SERVER_RECONNECTING_BODY => ("서버 연결이 끊겼습니다. Krill이 자동으로 다시 시도하고 있습니다.", "The connection to the server dropped. Krill is retrying automatically."),
        SERVER_RECONNECT => ("다시 연결", "Reconnect"),
        SERVER_DOWN_SECS => ("연결 끊김 {n}초", "Down for {n} sec"),
        SERVER_DOWN_MINS => ("연결 끊김 {n}분", "Down for {n} min"),
        PERMISSION_FULL_ACCESS => ("전체 접근", "Full access"),
        PERMISSION_ASK => ("승인 요청", "Ask for approval"),
        PERMISSION_FULL_ACCESS_DESC => ("편집이나 명령 전에 묻지 않습니다", "Never asks before edits or commands"),
        PERMISSION_ASK_DESC => ("설정에서 허용하지 않은 편집과 명령 전에 묻습니다", "Asks before edits and commands your settings don't allow"),
        WORKSPACE_FOLDER => ("폴더", "Folder"),
        NOTE_ADDED => ("{item} 추가", "Added {item}"),
        NOTE_COMMENTED => ("{item} 댓글", "Commented on {item}"),
        NOTE_LINKED => ("{item}에 {link} 연결", "Linked {link} to {item}"),
        NOTE_STARTED => ("{item} 시작", "Started {item}"),
        NOTE_MARKED => ("{item} 완료로 표시", "Marked {item} done"),
        NOTE_CANCELED => ("{item} 취소", "Canceled {item}"),
        NOTE_ASKED => ("{item} 확인 요청", "Asked you about {item}"),
        NOTE_MOVED => ("{item} 상태를 {status}으로 변경", "Moved {item} to {status}"),
        NOTE_UPDATED => ("{item} 수정", "Updated {item}"),
        NOTE_YOU_ADDED => ("내가 {item} 추가", "You added {item}"),
        NOTE_YOU_COMMENTED => ("내가 {item} 댓글 작성", "You commented on {item}"),
        NOTE_YOU_MARKED => ("내가 {item} 완료로 표시", "You marked {item} done"),
        NOTE_YOU_CANCELED => ("내가 {item} 취소", "You canceled {item}"),
        NOTE_YOU_MOVED => ("내가 {item} 상태를 {status}으로 변경", "You moved {item} to {status}"),
        NOTE_YOU_CHANGED => ("내가 {item} 수정", "You changed {item}"),
        NOTE_OPEN_ITEM => ("항목 열기: {title}", "Open item: {title}"),
        NOTICE_UPDATE => ("{name}의 업데이트", "Update from {name}"),
        NOTICE_MESSAGE => ("{name}의 메시지", "Message from {name}"),
        REVIEW_DONE => ("터미널에서 확인했어요 · 입력 다시 허용", "Checked in Term · enable sending"),
        PROMPT_REVIEW => ("본문을 붙여넣은 뒤 전송을 마치지 못했습니다. 초안을 보존했습니다. 중복 전송 전에 터미널에서 확인하세요.", "The text was pasted but submission did not finish. Your draft is preserved. Check in Term before sending again."),
        MULTILINE_BLOCKED => ("이 터미널은 여러 줄 붙여넣기를 지원하지 않습니다. 초안을 보존했습니다. 터미널에서 확인하세요.", "This terminal does not support multiline paste. Your draft is preserved. Check in Term."),
        YOU => ("나", "You"),
        ASSISTANT => ("에이전트", "Assistant"),
        REASONING => ("생각 과정", "Thinking"),
        TOOL_CALL => ("도구 실행", "Tool call"),
        TOOL_RESULT => ("도구 결과", "Tool result"),
        QUESTION => ("질문", "Question"),
        PERMISSION => ("승인 요청", "Approval required"),
        DETAILS => ("상세", "Details"),
        SHOW_DETAILS => ("상세 펼치기", "Show details"),
        HIDE_DETAILS => ("상세 접기", "Hide details"),
        CODE => ("코드", "Code"),
        JUMP_LATEST => ("최신 메시지로", "Jump to latest"),
        EMPTY_TITLE => ("에이전트와 작업을 시작하세요", "Start working with your agent"),
        PROMPT_FAILED => ("입력을 전달하지 못했습니다. 초안을 보존했습니다. 다시 전송하세요.", "Could not deliver input. Your draft is preserved. Retry sending."),
        ACCOUNT_SWITCHING_BLOCKED => ("계정 전환이 진행 중입니다. 완료되거나 취소한 뒤 보낼 수 있습니다.", "Account switch in progress. Wait for it to finish or cancel it before sending."),
        ACCOUNT_SWITCH_FAILED_BLOCKED => ("계정 전환이 실패해 입력이 일시 중지되었습니다. 전환을 취소하면 원래 계정으로 계속할 수 있습니다.", "Account switch failed and input is paused. Cancel the switch to continue on the original account."),
        REQUEST_READY => ("현재 터미널 요청과 일치합니다", "Matches the current terminal request"),
        REQUEST_UNVERIFIED => ("현재 요청을 확인할 수 없습니다. 터미널에서 확인하세요.", "Cannot verify the current request. Check in Term."),
        REQUEST_SENDING => ("입력을 전달하는 중…", "Delivering input…"),
        REQUEST_QUEUED => ("입력 큐에 전달했습니다. 응답 확인 대기 중…", "Input queued. Waiting for response confirmation…"),
        REQUEST_CONFIRMED => ("응답 결과를 확인했습니다", "Response result confirmed"),
        REQUEST_FAILED => ("입력을 전달하지 못했습니다. 선택을 유지했습니다. 다시 시도하세요.", "Could not deliver input. Your selection is preserved. Retry."),
        REQUEST_REVIEW => ("응답을 확인하지 못했습니다. 중복 입력을 피하려면 터미널에서 확인하세요.", "Response unconfirmed. Check in Term before sending more input."),
        SEND => ("전송", "Send"),
        STOP => ("정지", "Stop"),
        STOPPING => ("정지 중…", "Stopping…"),
        SEND_AFTER_STOP => ("정지 후 실행할 메시지 보내기", "Send a message to run after the stop"),
        TOOL_ERROR => ("실행 오류", "Error"),
        POLL_FAILED => ("대화 기록을 불러오지 못했습니다. 자동으로 다시 시도합니다. 터미널에서 세션을 확인할 수 있습니다.", "Could not load conversation history. Retrying automatically. You can view the session in Term."),
        EMPTY_BOUND => ("새 메시지를 입력하세요", "Enter a new message"),
        EMPTY_UNBOUND => ("새 메시지를 입력하세요. 오른쪽 위 터미널 버튼으로 언제든 원시 터미널을 볼 수 있습니다.", "Enter a new message. Switch to Term in the top-right to view the raw terminal at any time."),
        SUBMIT => ("제출 ({n})", "Submit ({n})"),
        APPROVE => ("승인 (y)", "Approve (y)"),
        DENY => ("거부 (n)", "Deny (n)"),
        REFRESH => ("새로고침", "Refresh"),
        TERM => ("터미널 →", "Term →"),
        AGENT_FALLBACK => ("에이전트", "Agent"),
        MODEL_DEFAULT => ("기본값", "Default"),
        ELAPSED_SEC => ("{s}초", "{s}s"),
        ELAPSED_MIN => ("{m}분", "{m}m"),
        ELAPSED_MIN_SEC => ("{m}분 {s}초", "{m}m {s}s"),
        ELAPSED_HOUR => ("{h}시간", "{h}h"),
        ELAPSED_HOUR_MIN => ("{h}시간 {m}분", "{h}h {m}m"),
        COPY => ("복사", "Copy"),
        COPIED => ("복사됨", "Copied"),
        COPY_CODE => ("코드 복사", "Copy code"),
        STEP_READ => ("읽기", "Read"),
        STEP_EDIT => ("수정", "Edit"),
        STEP_SEARCH => ("검색", "Search"),
        STEP_COMMAND => ("명령", "Command"),
        STEP_OTHER => ("도구", "Tool"),
        STATE_WORKING => ("작업 중", "Working"),
        STATE_WAITING => ("응답 대기", "Waiting"),
        STATE_BLOCKED => ("승인 대기", "Blocked"),
        PICKER_MODEL => ("모델", "Model"),
        PICKER_EFFORT => ("사고 수준", "Thinking level"),
        PICKER_WAIT => ("에이전트가 입력을 기다릴 때 바꿀 수 있습니다", "Available while the agent waits for input"),
        PICKER_MODEL_SEARCH_PLACEHOLDER => ("모델 검색…", "Search models…"),
        PICKER_MODEL_NO_MATCH => ("일치하는 모델이 없습니다", "No matching models"),
        PICKER_MODEL_LOADING => ("모델 목록 불러오는 중...", "Loading models..."),
        PICKER_MODEL_RETRY => ("다시 불러오기", "Retry"),
        PICKER_LOADING => ("모델 목록을 불러오는 중입니다", "Loading models…"),
        PICKER_UNAVAILABLE => ("이 세션에서는 실시간 모델 변경을 지원하지 않습니다", "Live model switching isn't available in this session"),
        PICKER_CLI_NOT_FOUND => ("Antigravity CLI를 찾을 수 없습니다", "Antigravity CLI was not found"),
        PICKER_CLI_TOO_OLD => ("모델 변경에는 최신 버전의 CLI가 필요합니다", "Update the CLI to switch models here"),
        PICKER_LIST_FAILED => ("모델 목록을 불러오지 못했습니다. 잠시 후 다시 시도하세요", "Could not load models. Try again in a moment"),
        PICKER_WINDOWS_UNAVAILABLE => ("Windows에서는 실시간 모델 변경을 지원하지 않습니다", "Live model switching isn't available on Windows"),
        PICKER_CONFIRM_IN_TERM => ("터미널에서 확인이 필요합니다. Term 보기에서 진행하세요", "Confirmation needed in terminal. Confirm in Term"),
        PICKER_NOT_CONFIRMED => ("변경 확인 응답을 받지 못했습니다. 터미널을 확인해 주세요", "Model change wasn't confirmed. Check the terminal"),
        PICKER_SESSION_UNAVAILABLE => ("세션이 응답하지 않아 변경하지 못했습니다", "Could not reach the session to apply changes"),
        EFFORT_AUTO => ("자동", "Auto"),
        EFFORT_DEFAULT => ("기본", "Default"),
        EFFORT_MINIMAL => ("최소", "Minimal"),
        EFFORT_LOW => ("낮음", "Low"),
        EFFORT_MEDIUM => ("보통", "Medium"),
        EFFORT_HIGH => ("높음", "High"),
        EFFORT_XHIGH => ("매우 높음", "Extra high"),
        EFFORT_MAX => ("최대", "Max"),
        EFFORT_ULTRA => ("울트라", "Ultra"),
        EFFORT_NONE => ("없음", "None"),
        EFFORT_OFF => ("끄기", "Off"),
        CONTEXT_USED => ("컨텍스트 {percent}% 사용", "{percent}% of context used"),
        CONTEXT_BREAKDOWN_TIP => ("컨텍스트 {percent}% ({used}/{window})\n입력: {input} · 캐시 읽기: {cache_read} · 캐시 생성: {cache_write} · 출력: {output}", "Context {percent}% ({used}/{window})\nInput: {input} · Cache read: {cache_read} · Cache write: {cache_write} · Output: {output}"),
        PROMPT_CACHE_REMAINING => ("프롬프트 캐시 남은 시간 {time}", "Prompt cache expires in {time}"),
        RUN_READ => ("파일 {n}개 확인", "Read {n} file(s)"),
        RUN_EDIT => ("파일 {n}개 수정", "Changed {n} file(s)"),
        RUN_SEARCH => ("{n}번 검색", "Searched {n} time(s)"),
        RUN_COMMAND => ("명령 {n}번 실행", "Ran {n} command(s)"),
        RUN_OTHER => ("기타 작업 {n}건", "Did {n} other step(s)"),
        RUN_REASONING => ("생각 {n}회", "Thought {n} time(s)"),
        RUN_ACTIVITY => ("작업 내역", "Tool activity"),
        RUN_ERROR => ("일부 작업 실패", "Tool error"),
        RUN_SHOW => ("작업 내역 펼치기", "Show tool activity"),
        RUN_HIDE => ("작업 내역 접기", "Hide tool activity"),
        STEP_INPUT => ("실행 입력", "Tool input"),
        STEP_OUTPUT => ("실행 결과", "Tool output"),
        STEP_NOTE => ("메모", "Note"),
        SHOW_FULL_MESSAGE => ("전체 보기", "Show full message"),
        SHOW_LESS => ("접기", "Show less"),
        WRAP_LINES => ("줄 바꿈 켜기", "Wrap lines"),
        DISABLE_LINE_WRAP => ("줄 바꿈 끄기", "Disable line wrap"),
        COPY_MESSAGE => ("메시지 복사", "Copy message"),
        QUOTE_MESSAGE => ("인용", "Quote"),
        REUSE_PROMPT => ("다시 입력", "Reuse"),
        MINIMAP_TURN => ("턴 {n}", "Turn {n}"),
        DIFF_MORE_LINES => ("… +{n}줄 더", "… +{n} more line(s)"),
        RUN_FAILED_N => ("{n}개 실패", "{n} failed"),
        RUN_READ_ONE => ("파일 {n}개 읽음", "Read {n} file"),
        RUN_READ_MANY => ("파일 {n}개 읽음", "Read {n} files"),
        RUN_READ_LIVE_ONE => ("파일 {n}개 읽는 중", "Reading {n} file"),
        RUN_READ_LIVE_MANY => ("파일 {n}개 읽는 중", "Reading {n} files"),
        RUN_EDIT_ONE => ("파일 {n}개 수정", "Edited {n} file"),
        RUN_EDIT_MANY => ("파일 {n}개 수정", "Edited {n} files"),
        RUN_EDIT_LIVE_ONE => ("파일 {n}개 수정 중", "Editing {n} file"),
        RUN_EDIT_LIVE_MANY => ("파일 {n}개 수정 중", "Editing {n} files"),
        RUN_SEARCH_ONE => ("{n}번 검색", "Searched {n} time"),
        RUN_SEARCH_MANY => ("{n}번 검색", "Searched {n} times"),
        RUN_SEARCH_LIVE => ("검색 중", "Searching"),
        RUN_SEARCH_LIVE_MANY => ("{n}번 검색 중", "Searching {n} times"),
        RUN_LIST_ONE => ("폴더 {n}개 확인", "Listed {n} directory"),
        RUN_LIST_MANY => ("폴더 {n}개 확인", "Listed {n} directories"),
        RUN_LIST_LIVE_ONE => ("폴더 {n}개 확인 중", "Listing {n} directory"),
        RUN_LIST_LIVE_MANY => ("폴더 {n}개 확인 중", "Listing {n} directories"),
        RUN_COMMAND_ONE => ("명령 {n}번 실행", "Ran {n} command"),
        RUN_COMMAND_MANY => ("명령 {n}번 실행", "Ran {n} commands"),
        RUN_COMMAND_LIVE_ONE => ("명령 {n}번 실행 중", "Running {n} command"),
        RUN_COMMAND_LIVE_MANY => ("명령 {n}번 실행 중", "Running {n} commands"),
        RUN_FETCH_ONE => ("페이지 {n}개 확인", "Fetched {n} page"),
        RUN_FETCH_MANY => ("페이지 {n}개 확인", "Fetched {n} pages"),
        RUN_FETCH_LIVE_ONE => ("페이지 {n}개 읽는 중", "Fetching {n} page"),
        RUN_FETCH_LIVE_MANY => ("페이지 {n}개 읽는 중", "Fetching {n} pages"),
        RUN_WEB_ONE => ("웹 {n}번 검색", "Searched web {n} time"),
        RUN_WEB_MANY => ("웹 {n}번 검색", "Searched web {n} times"),
        RUN_WEB_LIVE => ("웹 검색 중", "Searching the web"),
        RUN_AGENT_ONE => ("서브에이전트 {n}개 실행", "Ran {n} subagent"),
        RUN_AGENT_MANY => ("서브에이전트 {n}개 실행", "Ran {n} subagents"),
        RUN_AGENT_LIVE_ONE => ("서브에이전트 {n}개 실행 중", "Running {n} subagent"),
        RUN_AGENT_LIVE_MANY => ("서브에이전트 {n}개 실행 중", "Running {n} subagents"),
        RUN_TODO_ONE => ("할 일 {n}개 정리", "Updated {n} task"),
        RUN_TODO_MANY => ("할 일 {n}개 정리", "Updated {n} tasks"),
        RUN_TODO_LIVE_ONE => ("할 일 {n}개 정리 중", "Updating {n} task"),
        RUN_TODO_LIVE_MANY => ("할 일 {n}개 정리 중", "Updating {n} tasks"),
        RUN_MCP_ONE => ("외부 도구 {n}번 호출", "Called {n} external tool"),
        RUN_MCP_MANY => ("외부 도구 {n}번 호출", "Called {n} external tools"),
        RUN_MCP_LIVE_ONE => ("외부 도구 {n}번 호출 중", "Calling {n} external tool"),
        RUN_MCP_LIVE_MANY => ("외부 도구 {n}번 호출 중", "Calling {n} external tools"),
        RUN_TOOL_ONE => ("도구 {n}개 실행", "Ran {n} tool"),
        RUN_TOOL_MANY => ("도구 {n}개 실행", "Ran {n} tools"),
        RUN_TOOL_LIVE_ONE => ("도구 {n}개 실행 중", "Running {n} tool"),
        RUN_TOOL_LIVE_MANY => ("도구 {n}개 실행 중", "Running {n} tools"),
        VERB_READ_DONE => ("읽음", "Read"),
        VERB_READ_LIVE => ("읽는 중", "Reading"),
        VERB_READ_FAIL => ("읽기 실패", "Tried to read"),
        VERB_EDIT_DONE => ("수정", "Edited"),
        VERB_EDIT_LIVE => ("수정 중", "Editing"),
        VERB_EDIT_FAIL => ("수정 실패", "Tried to edit"),
        VERB_RUN_DONE => ("실행", "Ran"),
        VERB_RUN_LIVE => ("실행 중", "Running"),
        VERB_RUN_FAIL => ("실행 실패", "Tried to run"),
        VERB_SEARCH_DONE => ("검색", "Searched"),
        VERB_SEARCH_LIVE => ("검색 중", "Searching"),
        VERB_SEARCH_FAIL => ("검색 실패", "Tried to search"),
        VERB_LIST_DONE => ("목록", "Listed"),
        VERB_LIST_LIVE => ("목록 확인 중", "Listing"),
        VERB_LIST_FAIL => ("목록 실패", "Tried to list"),
        VERB_FETCH_DONE => ("가져옴", "Fetched"),
        VERB_FETCH_LIVE => ("가져오는 중", "Fetching"),
        VERB_FETCH_FAIL => ("가져오기 실패", "Tried to fetch"),
        VERB_WEB_DONE => ("웹 검색", "Searched the web"),
        VERB_WEB_LIVE => ("웹 검색 중", "Searching the web"),
        VERB_WEB_FAIL => ("웹 검색 실패", "Tried to search the web"),
        VERB_AGENT_DONE => ("서브에이전트", "Subagent"),
        VERB_AGENT_LIVE => ("서브에이전트 실행 중", "Running subagent"),
        VERB_AGENT_FAIL => ("서브에이전트 실패", "Subagent failed"),
        VERB_TODO_DONE => ("할 일", "Updated tasks"),
        VERB_TODO_LIVE => ("할 일 정리 중", "Updating tasks"),
        VERB_TODO_FAIL => ("할 일 실패", "Tried to update tasks"),
        VERB_MCP_DONE => ("호출", "Called"),
        VERB_MCP_LIVE => ("호출 중", "Calling"),
        VERB_MCP_FAIL => ("호출 실패", "Tried to call"),
        VERB_OTHER_DONE => ("실행", "Ran"),
        VERB_OTHER_LIVE => ("실행 중", "Running"),
        VERB_OTHER_FAIL => ("실행 실패", "Tried to run"),
        ATTACH_FILE => ("파일 첨부…", "Attach file…"),
        ATTACH_IMAGE_BADGE => ("이미지", "Image"),
        ATTACH_REMOVE => ("첨부파일 삭제", "Remove attachment"),
        QUEUED_ATTACHMENT_ONE => ("+첨부 {n}개", "+{n} attachment"),
        QUEUED_ATTACHMENT_MANY => ("+첨부 {n}개", "+{n} attachments"),
        DISMISS_ERROR => ("닫기", "Dismiss"),
        ATTACH_REMOTE_UPLOAD_FAILED => ("원격 호스트로 첨부 파일을 올리지 못했습니다.", "Could not upload attachment to the remote host."),
        IMAGE_NUMBER => ("이미지 #{number}", "Image #{number}"),
        IMAGE_VIEW => ("이미지 보기", "View image"),
        IMAGE_PREVIEW_UNAVAILABLE => ("미리보기를 사용할 수 없습니다.", "Preview unavailable"),
        IMAGE_PREVIOUS => ("이전 이미지", "Previous image"),
        IMAGE_NEXT => ("다음 이미지", "Next image"),
        IMAGE_CLOSE => ("닫기", "Close"),
        IMAGE_REMOVED => ("이미지가 제거됨", "Image removed"),
        IMAGE_ZOOM_OUT => ("축소", "Zoom out"),
        IMAGE_ZOOM_IN => ("확대", "Zoom in"),
        IMAGE_FIT => ("화면에 맞추기", "Fit to screen"),
        IMAGE_COPY_PNG => ("PNG로 복사", "Copy as PNG"),
        IMAGE_COPIED_PNG => ("PNG로 복사했습니다", "Copied as PNG"),
        PENDING_SENDING => ("전송 중…", "Sending…"),
        PENDING_QUEUED => ("대기열에 등록됨", "Queued"),
        PENDING_QUEUED_BEHIND_TURN => ("현재 작업 후 실행 대기 중", "Queued behind current turn"),
        PENDING_CANCEL_QUEUED => ("취소", "Cancel"),
        PENDING_CANCEL_ALREADY_RUNNING => ("이미 실행 중이라 취소할 수 없습니다", "Already running and can no longer be cancelled"),
        PENDING_CANCEL_DAEMON_OUTDATED => ("대기 중인 메시지를 취소하려면 데몬을 재시작해 업데이트하세요", "Restart the daemon to update it, then you can cancel queued messages"),
        PENDING_PROMOTE_PARALLEL => ("지금 바로 병렬 실행", "Run in parallel now"),
        PENDING_PROMOTE_ALREADY_STARTED => ("이미 실행이 시작되어 병렬로 분리할 수 없습니다", "Already started and can no longer be run in parallel"),
        PENDING_PROMOTE_DAEMON_OUTDATED => ("대기 중인 메시지를 바로 병렬 실행하려면 데몬을 재시작해 업데이트하세요", "Restart the daemon to update it, then you can run queued messages in parallel"),
        PENDING_REVIEW_REQUIRED => ("전송 확인 필요", "Review required"),
        PENDING_RETRY => ("재시도", "Retry"),
        AUTOCOMPLETE_FILES => ("워크스페이스 파일", "Workspace files"),
        AUTOCOMPLETE_BOTS => ("봇 멘션", "Bots"),
        AUTOCOMPLETE_BOT_BADGE => ("봇", "Bot"),
        AUTOCOMPLETE_PAUSED_BADGE => ("일시정지", "Paused"),
        DELEGATION_TITLE => ("위임", "Delegation"),
        DELEGATION_STATUS_RUNNING => ("진행 중", "Running"),
        DELEGATION_STATUS_NEEDS_YOU => ("확인 필요", "Needs you"),
        DELEGATION_STATUS_COMPLETED => ("완료", "Completed"),
        DELEGATION_STATUS_FAILED => ("실패", "Failed"),
        DELEGATION_STATUS_CANCELED => ("취소됨", "Canceled"),
        DELEGATION_OPEN_TARGET => ("대상 봇 열기", "Open target bot"),
        DELEGATION_TARGET_NOT_FOUND => ("대상 봇을 찾을 수 없습니다.", "Target bot not found."),
        DELEGATION_TO_BOT => ("{bot}에게 위임", "Delegated to {bot}"),
        DELEGATION_FALLBACK_TARGET => ("다른 봇", "another bot"),
        AUTOCOMPLETE_COMMANDS => ("명령 및 스킬", "Commands and skills"),
        AUTOCOMPLETE_LOADING => ("검색 중…", "Searching…"),
        AUTOCOMPLETE_EMPTY => ("일치하는 항목 없음", "No matches"),
        AUTOCOMPLETE_SKILL_BADGE => ("스킬", "Skill"),
        AUTOCOMPLETE_CMD_BADGE => ("명령", "Command"),
        SLASH_MODEL_DESC => ("모델 또는 사고 수준 전환", "Switch model or thinking level"),
        SLASH_COMPACT_DESC => ("대화 컨텍스트 압축", "Compact conversation context"),
        SLASH_CLEAR_DESC => ("현재 대화 비우기", "Clear current conversation"),
        SLASH_REVIEW_DESC => ("현재 변경 사항 리뷰", "Review current changes"),
        SLASH_INIT_AGENTS_DESC => ("AGENTS.md 지침 초기화", "Initialize AGENTS.md instructions"),
        SLASH_STATUS_DESC => ("세션 설정 및 토큰 사용량 보기", "Show session configuration and token usage"),
        SLASH_PERMISSIONS_DESC => ("샌드박스 승인 모드 변경", "Adjust sandbox approval mode"),
        SLASH_DIFF_DESC => ("미커밋 Git 변경 사항 확인", "Inspect uncommitted git diff"),
        SLASH_PLAN_DESC => ("실행 전 단계별 계획 수립", "Plan step-by-step before execution"),
        SLASH_BOOST_DESC => ("다각도 심층 교차 검증", "Deep multi-perspective verification"),
        SLASH_GOAL_DESC => ("목표 완료까지 자율 실행", "Thorough autonomous goal execution"),
        SLASH_UNDO_DESC => ("마지막 턴 되돌리기", "Undo the last turn"),
        SLASH_REDO_DESC => ("되돌린 턴 다시 적용", "Redo an undone turn"),
        SLASH_SHARE_DESC => ("현재 세션 공유", "Share current session"),
        SLASH_INIT_CLAUDE_DESC => ("CLAUDE.md 가이드 초기화", "Initialize CLAUDE.md codebase guide"),
        SLASH_COST_DESC => ("세션 토큰 사용량 보기", "Show session token usage"),
        SLASH_DOCTOR_DESC => ("설치 및 연결 상태 점검", "Check installation health"),
        SLASH_THINKING_DESC => ("추론(사고) 강도 변경", "Switch thinking level"),
        SLASH_TREE_DESC => ("세션 분기 트리 탐색", "Navigate session branch tree"),
        SLASH_FORK_DESC => ("현재 지점에서 새 세션으로 분기", "Fork a new session from here"),
        SLASH_SESSION_DESC => ("세션 정보 및 사용량 보기", "Show session info and usage"),
        SLASH_SETTINGS_DESC => ("에이전트 설정 열기", "Open agent settings"),
        SLASH_RELOAD_DESC => ("확장·스킬·프롬프트 다시 불러오기", "Reload extensions, skills, and prompts"),
        FIND_PLACEHOLDER => ("채팅에서 검색", "Search in chat"),
        FIND_NO_MATCH => ("0건", "0"),
        FIND_COUNT => ("{cur}/{total}", "{cur}/{total}"),
        EARLIER_HISTORY_CAP => ("최근 {n}개 항목까지만 채팅에 표시됩니다.", "Showing the latest {n} items."),
        SWITCH_TO_CHAT => ("채팅 보기로 전환", "Switch to Chat view"),
        QUEUED_N => ("대기 중 ({n})", "Queued ({n})"),
        QUEUE_HINT => ("대기열 추가", "Queue"),
        STEER_HINT => ("즉시 개입", "Steer"),
        REMOVE_QUEUED => ("대기 메시지 취소", "Remove queued prompt"),
        RUN_CHANGED_FILES => ("파일 {files}개 변경 (+{added} -{deleted})", "Changed {files} file(s) (+{added} -{deleted})"),
        UNREAD_DIVIDER => ("새 메시지", "New"),
        SWITCH_ACCOUNT => ("계정 전환", "Switch account"),
        LIMIT_TITLE_USAGE => ("{agent} 사용량 한도에 도달했습니다", "{agent} usage limit reached"),
        LIMIT_TITLE_WEEKLY => ("{agent} 주간 한도에 도달했습니다", "{agent} weekly limit reached"),
        LIMIT_TITLE_EXTRA => ("{agent} 추가 사용량 한도에 도달했습니다", "{agent} extra usage limit reached"),
        LIMIT_RESET_UNKNOWN => ("초기화 시각 알 수 없음", "Reset time unknown"),
        LIMIT_CAN_CONTINUE_AT => ("{time}에 계속 가능", "Can continue at {time}"),
        LIMIT_CONTINUES_AT => ("{time}에 계속", "Continues at {time}"),
        LIMIT_TURN_ON_AUTO => ("초기화 시 자동 계속", "Continue automatically at reset"),
        LIMIT_CANCEL_AT => ("{time}에 계속하지 않기", "Don't continue at {time}"),
        LIMIT_AGENT => ("에이전트", "Agent"),
        AUTO_CONTINUE_PROMPT => ("중단된 곳부터 이어서 진행해 주세요.", "Continue from where you stopped."),
        ORCHESTRATION_SENDER => ("Krill 오케스트레이션", "Krill orchestration"),
        ORCH_MAIL_LABEL => ("워커 알림", "Worker update"),
        ORCH_MAIL_SUMMARY_ONE => ("워커 알림 · {item} ({kind})", "Worker update · {item} ({kind})"),
        ORCH_MAIL_SUMMARY_MANY => ("워커 알림 {n}건 · {first} 외 {rest}건", "{n} worker updates · {first} +{rest} more"),
        ORCH_MAIL_SUMMARY_PLAIN => ("워커 알림 · {worker} ({kind})", "Worker update · {worker} ({kind})"),
        ORCH_MAIL_SUMMARY_GENERIC => ("워커 알림", "Worker notification"),
        ORCH_KIND_DONE => ("완료", "done"),
        ORCH_KIND_QUESTION => ("질문", "question"),
        ORCH_KIND_ESCALATION => ("에스컬레이션", "escalation"),
        ORCH_KIND_DECISION => ("결정 요청", "decision"),
        ORCH_KIND_UPDATE => ("업데이트", "update"),
        PLAIN_TEXT => ("텍스트", "Text"),
        TOOL_NOT_CONFIGURED => ("도구 `{name}`이 이 봇에 설정되어 있지 않습니다", "Tool `{name}` is not configured on this bot"),
        ATTACH_LIMIT_EXCEEDED => ("첨부 파일은 한 번에 최대 {limit}개까지 추가할 수 있습니다", "Up to {limit} attachments per message"),
        ATTACH_UNREADABLE => ("첨부 파일을 읽을 수 없습니다: {name}", "Could not read attachment: {name}"),
        FIND_PREV => ("이전 결과", "Previous match"),
        FIND_NEXT => ("다음 결과", "Next match"),
        FIND_CLOSE => ("검색 닫기", "Close search"),
        MORE_OPTIONS => ("더 보기", "More options"),
        WORKER_STARTING => ("시작 중", "Starting"),
        PENDING_DISMISS => ("닫기", "Dismiss"),
        SLASH_NEW_DESC => ("새 대화 시작", "Start a new conversation"),
        SHORT_AGO_NOW => ("방금", "now"),
        SHORT_AGO_MINUTES => ("{n}분", "{n}m"),
        SHORT_AGO_HOURS => ("{n}시간", "{n}h"),
        SHORT_AGO_DAYS => ("{n}일", "{n}d"),
        SHORT_AGO_WEEKS => ("{n}주", "{n}w"),
        SHORT_AGO_MONTHS => ("{n}개월", "{n}mo"),
        SHORT_AGO_YEARS => ("{n}년", "{n}y"),
        MANAGE_ACCOUNTS => ("계정 관리…", "Manage accounts…"),
        ADD_ACCOUNT => ("계정 추가…", "Add account…"),
        PLAN_APPROVAL_BADGE => ("계획 승인", "Plan approval"),
        OTHER_OPTION_PLACEHOLDER => ("직접 입력…", "Other…"),
        OTHER_SUBMIT => ("전송", "Send"),
        // Domain B (Wave 2B): central bot chat, composer, footer, worker dock, interactive cards.
        CONTEXT_CLEARED => ("컨텍스트 지워짐", "Context cleared"),
        BOT_FIRST_SUBTITLE => ("새 봇 · {agent} 실행", "Your new bot · runs your {agent}"),
        BOT_FIRST_STEP_CREATE => ("봇 만들기", "Create bot"),
        BOT_FIRST_STEP_START => ("{agent} 시작", "Start {agent}"),
        BOT_FIRST_STEP_REPLY => ("첫 메시지", "First message"),
        BOT_HOW_TO_ASK_HINT => ("무엇을 도와드릴까요? 작업, 조사, 자동화를 바로 요청해 보세요.", "What should we work on? Ask for a task, research, or an automation."),
        WORKER_AUTO_CLOSE_TITLE => ("임시 워커 · {time} 후 자동 종료", "Temporary worker · closes in {time}"),
        WORKER_AUTO_CLOSE_DONE => ("임시 워커 · 곧 자동 종료됩니다", "Temporary worker · closing soon"),
        WORKER_KEEP_OPEN => ("계속 열어두기", "Keep open"),
        LIMIT_CONTINUE_NOW => ("계속", "Continue"),
        LIMIT_SWITCHED_READY => ("계정이 전환되었습니다 · 바로 계속할 수 있습니다", "Account switched · ready to continue"),
        LIMIT_COPY_ERROR => ("오류 복사", "Copy error"),
        LIMIT_AUTO_SETTINGS => ("자동 계속 설정…", "Auto-continue settings…"),
        RETRY_TURN => ("다시 시도", "Retry"),
        SIDE_CHAT_PILL => ("사이드 채팅", "Side chat"),
        EDIT_QUEUED => ("수정", "Edit"),
        QUEUED_SEND_NOW => ("전송", "Send"),
        WORKER_DOCK_COUNT_ONE => ("워커 1개 활성", "1 active worker"),
        WORKER_DOCK_COUNT_MANY => ("워커 {n}개 활성", "{n} active workers"),
        WORKER_DOCK_EMPTY => ("활성 워커 없음", "0 active workers"),
        WORKER_DOCK_STOP_ALL => ("중지", "Stop"),
        WORKER_DOCK_CLEAR_ALL => ("모두 지우기", "Clear all"),
        WORKER_STATE_STOPPED => ("중지됨", "Stopped"),
        WORKER_STATE_RUNNING => ("실행 중", "Running"),
        WORKER_STATE_WAITING => ("응답 대기", "Waiting"),
        WORKER_STATE_FAILED => ("실패", "Failed"),
        WORKER_STATE_DONE => ("완료", "Done"),
        QUESTION_STEP_OF => ("{cur} / {total}", "{cur} of {total}"),
        QUESTION_PREV => ("이전 질문", "Previous question"),
        QUESTION_NEXT => ("다음 질문", "Next question"),
        QUESTION_SKIP => ("건너뛰기", "Skip"),
        QUESTION_NEXT_BTN => ("다음", "Next"),
        QUESTION_CANCEL => ("취소", "Cancel"),
        QUESTION_ANSWERED => ("응답됨", "Answered"),
        APPROVAL_REASON => ("사유", "Reason"),
        APPROVAL_NEEDS_ACCESS => ("접근 필요", "Needs access to"),
        APPROVAL_OPEN_TERM => ("터미널에서 열기", "Open in Terminal"),
        AGY_PROGRAM_YOUR => ("내 agy", "Your agy"),
        AGY_PROGRAM_YOUR_VER => ("내 agy · v{version}", "Your agy · v{version}"),
        AGY_AUTH_TITLE => ("Antigravity 로그인 방식", "Antigravity signs in with"),
        AGY_AUTH_ITEM => ("agy 자체 로그인", "agy's own login"),
        AGY_AUTH_HINT => ("이 채팅은 이 호스트의 Antigravity CLI로 실행됩니다.", "This chat runs the Antigravity CLI on this host."),
        AGY_AUTH_RUNS_ON => ("실행 환경: {program}", "Runs on: {program}"),
        AGY_AUTH_SETTINGS => ("로그인 설정…", "Sign-in settings…"),
        RESUME_SEARCH_TITLE => ("세션 이어하기 검색", "Resume session search"),
        RESUME_SEARCH_PLACEHOLDER => ("이전 세션 검색…", "Search previous sessions…"),
        RESUME_TOAST_TITLE => ("이전 세션에서 이어서 진행할 수 있습니다", "Ready to resume previous session"),
        RESUME_TOAST_BTN => ("이어하기", "Resume"),
        AUTOMATION_RESULT_LABEL => ("자동화 결과", "Automation result"),
        AUTOMATION_WAIT_LABEL => ("대기 중", "Waiting"),
        BOT_CREATED_LABEL => ("새 봇 생성됨", "Created bot"),
        TYPED_BY_LABEL => ("입력: {name}", "Typed by {name}"),
        CONNECTOR_ASKER_LABEL => ("{source} · {name}", "{source} · {name}"),
        CARD_CONNECTOR_HEADING => ("커넥터", "Connector"),
        CARD_CONNECTOR_CONNECT => ("{service} 연결", "Connect {service}"),
        CARD_CONNECTOR_CONNECTED => ("연결됨", "Connected"),
        CARD_GOOGLE_HEADING => ("Google 연결", "Google"),
        CARD_GOOGLE_CONNECT => ("Google 연결", "Connect Google"),
        CARD_TOOL_ADDED => ("도구 추가됨", "Added tool"),
        CARD_TOOL_REMOVED => ("도구 제거됨", "Removed tool"),
        CARD_TOOL_REMOVE => ("제거", "Remove"),
        CARD_WEBHOOK_HEADING => ("웹훅 설정", "Webhook setup"),
        CARD_WEBHOOK_COPY_URL => ("URL 복사", "Copy URL"),
        CARD_WEBHOOK_READY => ("준비됨", "Ready"),
        CARD_IMPORT_PLAN_HEADING => ("봇 가져오기 계획", "Import bot"),
        CARD_IMPORT_CONFIRM => ("가져오기", "Import"),
        CARD_IMPORT_DONE_HEADING => ("봇 가져오기 완료", "Bot imported"),
        CARD_SIGNIN_HEADING => ("로그인 필요", "Sign in required"),
        CARD_SIGNIN_BTN => ("로그인", "Sign in"),
        // Delta merge (bench-c-chat-ux): worker dock retention/clear, temp worker countdown,
        // side chat pill UX, cross-message lightbox, selection quote.
        WORKER_DOCK_NEEDS_YOU => ("확인 필요 {n}개", "{n} needs you"),
        WORKER_DOCK_FAILED => ("실패 {n}개", "{n} failed"),
        WORKER_DOCK_CLEAR => ("지우기", "Clear"),
        WORKER_DOCK_STATE_NEEDS_YOU => ("확인 필요", "Needs you"),
        WORKER_DOCK_STATE_IDLE => ("대기", "Idle"),
        WORKER_DOCK_EXPAND => ("워커 목록 펼치기", "Expand workers"),
        WORKER_DOCK_COLLAPSE => ("워커 목록 접기", "Collapse workers"),
        TEMP_WORKER_RUNNING => ("임시 워커 · 완료 후 2분 뒤 자동으로 닫힙니다", "Temporary worker · Closes 2 minutes after it finishes"),
        TEMP_WORKER_FINISHED => ("임시 워커 완료 · {countdown} 후 닫힘", "Temporary worker finished · Closes in {countdown}"),
        TEMP_WORKER_CLOSING_SOON => ("임시 워커 완료 · 곧 닫힘", "Temporary worker finished · Closing soon"),
        SIDE_CHAT_PLACEHOLDER => ("사이드 질문을 입력하세요…", "Ask a side question…"),
        SIDE_CHAT_DISMISS => ("사이드 채팅 해제", "Dismiss side chat"),
        SIDE_CHAT_UNSUPPORTED_NOTICE => ("사이드 채팅(/btw)은 터미널 보기에서만 지원됩니다. 터미널로 전환해 사용해 주세요.", "Side chat (/btw) is only supported in Terminal view. Switch to Term to use it."),
        AUTH_REQUIRED_TITLE => ("로그인이 필요합니다", "Sign-in required"),
        AUTH_REQUIRED_BODY => ("{agent} 인증이 필요합니다. 터미널에서 로그인을 완료해 주세요.", "{agent} requires sign-in. Complete login in Terminal to continue."),
        PERMISSION_CHIP_LABEL => ("권한 모드: {mode}", "Permission mode: {mode}"),
        MODEL_CHIP_LABEL => ("모델 선택: {model}", "Select model: {model}"),
        EFFORT_CHIP_LABEL => ("사고 수준 선택: {effort}", "Select thinking level: {effort}"),
        SLASH_BTW_DESC => ("흐름을 끊지 않고 사이드 질문하기", "Ask a quick side question"),
        SLASH_SIDE_DESC => ("현재 대화에서 사이드 질문하기", "Ask a side question"),
        IMAGE_LOAD_FAILED_NAMED => ("{name}을(를) 불러올 수 없습니다.", "Couldn't load {name}"),
        ADD_TO_CHAT => ("채팅에 추가", "Add to chat"),
        // Rich native chat: turn diff summary, follow-up suggestion chips, inline visuals.
        TURN_DIFF_FILES_CHANGED_ONE => ("파일 1개 변경됨", "1 file changed"),
        TURN_DIFF_FILES_CHANGED_MANY => ("파일 {n}개 변경됨", "{n} files changed"),
        TURN_DIFF_EXPAND_TIP => ("변경된 파일 목록 펼치기", "Expand changed files"),
        TURN_DIFF_COLLAPSE_TIP => ("변경된 파일 목록 접기", "Collapse changed files"),
        TURN_DIFF_OPEN_FILE_TIP => ("파일 열기", "Open file"),
        TURN_DIFF_CREATED_BADGE => ("신규", "New"),
        SUGGESTIONS_ARIA_LABEL => ("추천 후속 프롬프트", "Suggested follow-up prompts"),
        QUESTION_OUTLINE => ("질문 목차", "Question outline"),
        SHOW_DETAILS_MODE => ("상세 보기로 전환", "Switch to detailed view"),
        SHOW_SIMPLE_MODE => ("일반 보기로 전환", "Switch to simple view"),
        SHOW_TABLE => ("원본 표 보기", "Show original table"),
        SHOW_COMPARISON => ("그래프로 보기", "Show chart"),
        SHOW_REPLY => ("전체 답변 보기", "Show full reply"),
        HIDE_REPLY => ("요약만 보기", "Show summary"),
        SHOW_CODE => ("코드 보기", "Show code"),
        HIDE_CODE => ("코드 접기", "Hide code"),
        REPLY_ACTIONS => ("응답 메뉴", "Response actions"),
        WORK_HISTORY => ("작업 기록", "Activity"),
        WORK_ERRORS => ("중간 오류 {n}건", "{n} tool errors"),
        WORK_READ => ("자료를 확인하고 있어요", "Reviewing the material"),
        WORK_SEARCH => ("관련 자료를 찾고 있어요", "Looking for relevant information"),
        WORK_EDIT => ("변경 사항을 적용하고 있어요", "Applying changes"),
        WORK_PLAN => ("작업 순서를 정리하고 있어요", "Updating the plan"),
        WORK_AGENT => ("다른 에이전트와 함께 작업하고 있어요", "Working with another agent"),
        WORK_TOOL => ("작업을 실행하고 있어요", "Running a task"),
        // v0.5.20 structured-first bots: hairline dividers, in-place switching, takeover, streaming, prompts.
        HARNESS_SWITCH_DEFAULT => ("에이전트 전환됨", "Agent switched"),
        AGENT_SWITCH_PICKER_TITLE => ("에이전트 전환", "Switch agent"),
        AGENT_SWITCH_CHIP_LABEL => ("에이전트: {agent}", "Agent: {agent}"),
        AGENT_SWITCH_STAGED => ("다음 턴: {target}", "Next turn: {target}"),
        AGENT_SWITCH_STAGED_NOTICE => ("현재 턴이 끝나면 {target}로 전환됩니다.", "Will switch to {target} after the current turn."),
        AGENT_SWITCH_DONE_NOTICE => ("{agent}로 전환했습니다. 대화 기록은 유지됩니다.", "Switched to {agent}. Conversation history is preserved."),
        AGENT_SWITCH_UNSUPPORTED => ("에이전트 전환은 최신 데몬에서 지원됩니다.", "In-place agent switching requires a newer daemon."),
        TAKEOVER_BUSY_TITLE => ("에이전트가 아직 응답하는 중입니다", "Agent is still working"),
        TAKEOVER_BUSY_DESC => ("진행 중인 턴을 중단하고 터미널로 전환할까요?", "Interrupt the active turn and switch to terminal?"),
        TAKEOVER_FORCE_BTN => ("중단하고 터미널 열기", "Interrupt and open terminal"),
        STREAMING_THINKING => ("생각하는 중", "Thinking"),
        STREAMING_REPLYING => ("응답 작성 중", "Replying"),
        STRUCTURED_PROMPT_APPROVE => ("승인", "Approve"),
        STRUCTURED_PROMPT_DENY => ("거부", "Deny"),
        STRUCTURED_PROMPT_SUBMIT => ("응답 전송", "Submit"),
        STRUCTURED_PROMPT_ANSWER_PLACEHOLDER => ("답변을 입력하세요…", "Type your answer…"),
        STRUCTURED_PROMPT_CUSTOM_PLACEHOLDER => ("직접 답변 입력…", "Or type a custom answer…"),
        WORK_RESULT => ("결과를 정리하고 있어요", "Preparing the reply"),
        REPLY_FAILED => ("요청을 완료하지 못했어요", "The request could not be completed"),
        SUGGESTION_CALC => ("계산 근거를 보여줘", "Show how you calculated this"),
        SUGGESTION_LOSS => ("손실이 난 이유를 설명해줘", "Explain what caused the loss"),
        SUGGESTION_COMPARE => ("비교 기준을 설명해줘", "Explain the comparison criteria"),
        SUGGESTION_SHORTEN => ("더 짧게 다듬어줘", "Make it more concise"),
        SUGGESTION_CHANGES => ("바뀐 부분만 보여줘", "Show just what changed"),
        SUGGESTION_RUN_TESTS => ("테스트 실행해줘", "Run tests"),
        SUGGESTION_REVIEW_DIFF => ("변경사항 검토해줘", "Review diff"),
        SUGGESTION_COMMIT_CHANGES => ("변경사항 커밋해줘", "Commit changes"),
        SUGGESTION_FIX_TESTS => ("실패한 테스트 고쳐줘", "Fix failing tests"),
        SUGGESTION_EXPLAIN_ROOT_CAUSE => ("근본 원인 설명해줘", "Explain root cause"),
        SUGGESTION_VERIFY_FIX => ("수정 사항 다시 검증해줘", "Re-run verification"),
        SUGGESTION_PROCEED_PLAN => ("이 계획대로 진행해줘", "Proceed with this plan"),
        SUGGESTION_SHOW_ALTERNATIVES => ("다른 대안도 보여줘", "Show alternatives"),
        SUGGESTION_SUMMARIZE_NEXT => ("다음 단계 정리해줘", "Summarize next steps"),
        SUGGESTION_ADD_TESTS => ("테스트 코드 추가해줘", "Add tests"),
        SUGGESTION_EXPLAIN_CODE => ("핵심 동작 설명해줘", "Explain how it works"),
        VISUAL_CHART_LABEL => ("차트", "Chart"),
        VISUAL_DIAGRAM_LABEL => ("다이어그램", "Diagram"),
        VISUAL_PREVIEW_LABEL => ("시각 미리보기", "Visual preview"),
        VISUAL_VIEW_VISUAL => ("시각 보기", "Visual"),
        VISUAL_VIEW_SOURCE => ("소스 보기", "Source"),
        VISUAL_OPEN_ARTIFACTS => ("아티팩트에서 열기", "Open in Artifacts"),
        VISUAL_COPY_SOURCE => ("소스 복사", "Copy source"),
        VISUAL_NODES_EDGES => ("노드 {nodes}개 · 연결 {edges}개", "{nodes} nodes · {edges} edges"),
        VISUAL_SERIES_ITEMS => ("{n}개 항목", "{n} items"),
        VISUAL_EMPTY_PREVIEW => ("미리보기할 항목이 없습니다", "Nothing to preview"),
        VISUAL_HTML_SUMMARY => ("HTML/SVG 시각 자료 ({lines}줄)", "HTML/SVG visual ({lines} lines)"),
        NO_AGENT_TITLE => ("실행 중인 에이전트가 없습니다", "No agent running"),
        NO_AGENT_SUBTITLE => ("사용할 에이전트를 선택해 바로 시작하거나, 아래에서 에이전트를 고른 뒤 메시지를 보내세요.", "Pick an agent to launch here, or select one below and send your first message."),
        NO_AGENT_NONE_INSTALLED => ("설치된 에이전트 CLI를 찾지 못했습니다. 터미널로 전환하거나 설정에서 에이전트를 설치해 주세요.", "No installed agent CLI was found. Switch to Terminal or install an agent in Settings."),
        NO_AGENT_NONE_INSTALLED_SHORT => ("설치된 에이전트가 없습니다", "No installed agents found"),
        NO_AGENT_SUBMIT_BLOCKED => ("실행할 에이전트를 먼저 선택하거나 터미널로 전환하세요.", "Select an agent to start or switch to Terminal before sending."),
        SWITCH_TO_TERMINAL => ("터미널로 전환", "Switch to Terminal"),
        PROVIDER_PICKER_TITLE => ("에이전트 선택", "Select agent"),
        PROVIDER_CHIP_LABEL => ("에이전트 선택: {provider}", "Select agent: {provider}"),
        START_AND_SEND => ("{agent} 시작 후 전송", "Start {agent} and send"),
        SHOW_ORIGINAL_THINKING => ("원문 보기", "Show original"),
        SHOW_TRANSLATED_THINKING => ("번역 보기", "Show translation"),
        THINKING_TRANSLATED_BADGE => ("번역됨", "Translated"),
    }
    updater_relaunch {
        ROLLBACK_DONE_TITLE => ("업데이트 실패로 이전 버전으로 롤백했습니다", "Update failed; restored the previous version"),
        ROLLBACK_DONE_DETAIL => ("Krill {to} 실행 확인에 실패해 이전 버전({from})으로 복원했습니다.\n사유: {reason}", "Krill {to} failed its launch check; restored version {from}.\nReason: {reason}"),
        OK_BUTTON => ("확인", "OK"),
        CARD_READY_TITLE => ("설치 준비 완료", "Ready to Install"),
        CARD_READY_BODY => ("Krill v{version} 다운로드가 완료되었습니다. 준비되면 재시작하세요.", "Krill v{version} is downloaded. Restart when you're ready."),
        CARD_READY_SUBTITLE => ("업데이트 중에도 터미널 세션은 끊기지 않습니다.", "Your terminal sessions won't be interrupted during the update."),
        UPDATE_ERR_CONFIG => ("업데이트 설정 오류: {detail}", "Updater config error: {detail}"),
        UPDATE_ERR_MANIFEST => ("업데이트 정보가 올바르지 않습니다: {detail}", "Invalid update manifest: {detail}"),
        UPDATE_ERR_URL => ("업데이트 주소가 올바르지 않습니다: {detail}", "Invalid update URL: {detail}"),
        UPDATE_ERR_VERSION => ("업데이트 버전이 올바르지 않습니다: {detail}", "Invalid update version: {detail}"),
        UPDATE_ERR_DOWNGRADE => ("낮은 버전으로는 업데이트할 수 없습니다(현재 {current}, 제공 {offered})", "Downgrade refused (current {current}, offered {offered})"),
        UPDATE_ERR_PROTOCOL => ("v{version} 업데이트에는 데몬 프로토콜 {required} 이상이 필요합니다(현재 {supported})", "Update v{version} requires daemon protocol {required} or newer (current {supported})"),
        UPDATE_ERR_ROLLOUT => ("순차 배포 대상이 아닙니다(rollout {pct}%)", "Not in the rollout cohort (rollout {pct}%)"),
        UPDATE_SKIP_ROLLED_BACK => ("v{version}은 시작 확인에 실패해 롤백되어 자동 업데이트에서 건너뜁니다. 업데이트 확인을 누르면 다시 시도합니다", "v{version} rolled back after a failed launch check, so automatic updates skip it. Check for updates to try again"),
        UPDATE_ERR_SIGNATURE => ("업데이트 서명 검증에 실패했습니다", "Update signature verification failed"),
        UPDATE_ERR_SHA256 => ("업데이트 파일 검증에 실패했습니다(무결성 불일치)", "Update file integrity check failed (sha256 mismatch)"),
        UPDATE_ERR_CODESIGN => ("업데이트 코드서명 검증에 실패했습니다: {detail}", "Update code signature verification failed: {detail}"),
        UPDATE_ERR_BUNDLE => ("업데이트 번들이 올바르지 않습니다: {detail}", "Invalid update bundle: {detail}"),
        UPDATE_ERR_NETWORK => ("업데이트 다운로드에 실패했습니다: {detail}", "Update download failed: {detail}"),
        UPDATE_ERR_UNPACK => ("업데이트 압축 해제에 실패했습니다: {detail}", "Update unpack failed: {detail}"),
        UPDATE_ERR_BACKUP => ("롤백용 백업이 없습니다", "No backup bundle found for rollback"),
        UPDATE_ERR_JOURNAL => ("업데이트 기록이 없어 백업을 확인할 수 없습니다. 롤백하지 않았습니다", "No update journal to verify the backup; rollback was not performed"),
        UPDATE_ERR_DIR_NOT_WRITABLE => ("설치 폴더에 쓸 수 없습니다: {path}", "Install directory is not writable: {path}"),
        UPDATE_ERR_IO => ("업데이트 중 파일 오류: {detail}", "Updater file error: {detail}"),
        REASON_INTERRUPTED => ("교체 중 중단됨", "Interrupted during bundle replacement"),
        REASON_EXITED_EARLY => ("새 앱이 준비 신호 전에 종료됨({status})", "New app exited before ready ({status})"),
        REASON_NO_READY_SIGNAL => ("새 앱이 {ms}ms 안에 준비 신호를 보내지 않음", "New app did not report ready within {ms}ms"),
        REASON_OLD_APP_LINGERING => ("이전 앱이 종료되지 않아 교체 중단됨", "Old app did not exit; replacement aborted"),
        CARD_RELEASE_NOTES => ("릴리스 노트", "Release notes"),
        CARD_MINIMIZE_TOOLTIP => ("상태바로 축소", "Minimize to status bar"),
        CARD_RESTART_BTN => ("재시작하여 업데이트", "Restart to Update"),
        CARD_RESTARTING_BTN => ("재시작 준비 중…", "Preparing restart…"),
        CARD_RESTART_FAILED_TITLE => ("재시작 준비에 실패했습니다", "Could not prepare restart"),
        CARD_RETRY_BTN => ("다시 시도", "Try again"),
        CARD_RESTART_EXITED => ("앱이 종료되기 전에 재시작기가 종료되었습니다. 다시 시도해 주세요.", "The restart helper exited before the app closed. Try again."),
        CARD_PAYLOAD_CHANGED => ("준비된 업데이트가 변경되었습니다. 업데이트를 다시 확인해 주세요.", "The prepared update changed. Check for updates again."),
        STATUS_READY_BADGE => ("↑ 업데이트 준비됨 v{version}", "↑ Update ready v{version}"),
    }
    star_nag {
        TITLE => ("Krill이 도움이 되고 있나요?", "Enjoying Krill?"),
        BODY => ("GitHub 별 하나가 개발을 이어 가는 데 큰 힘이 됩니다.", "A GitHub star helps keep Krill going."),
        ONBOARDING_TITLE => ("온보딩 완료!", "Onboarding completed!"),
        ONBOARDING_BODY => ("Krill이 마음에 드신다면 GitHub 별표가 다른 개발자가 Krill을 발견하는 데 도움이 됩니다.", "If you’re enjoying Krill so far, a GitHub star helps other developers discover it."),
        STAR => ("GitHub에 별 주기", "Star on GitHub"),
        STARRING => ("별 주는 중…", "Starring…"),
        OPEN_GITHUB => ("GitHub 열기", "Open GitHub"),
        STARRED_ON_GITHUB => ("GitHub에 별표 표시됨", "Starred on GitHub"),
        HIDE => ("숨기기", "Hide"),
        LATER => ("나중에", "Later"),
        THANKS => ("별 고맙습니다!", "Thanks for the star!"),
    }
    general {
        ERR_CLI_MISSING => ("krill CLI 실행 파일을 찾을 수 없습니다", "Could not find the krill CLI binary"),
        CONTROL_UNAVAILABLE => ("현재 사용할 수 없음", "Currently unavailable"),
        HASH => ("SHA-256 {hash}", "SHA-256 {hash}"),
        SETTINGS_MENU => ("설정…", "Settings…"),
        QUIT => ("Krill 종료", "Quit Krill"),
        FILE => ("파일", "File"),
        VIEW => ("보기", "View"),
        NEW_WINDOW => ("새 창", "New window"),
        NEW_TERMINAL => ("새 터미널", "New terminal"),
        CLOSE_PANE => ("칸 닫기", "Close pane"),
        CLOSE_TAB => ("탭 닫기", "Close Tab"),
        CLOSE_WINDOW => ("창 닫기", "Close window"),
        EDIT => ("편집", "Edit"),
        UNDO => ("실행 취소", "Undo"),
        REDO => ("다시 실행", "Redo"),
        CUT => ("잘라내기", "Cut"),
        COPY_ITEM => ("복사", "Copy"),
        PASTE_ITEM => ("붙여넣기", "Paste"),
        SELECT_ALL_ITEM => ("모두 선택", "Select All"),
        SIDEBAR_TOGGLE => ("사이드바 토글", "Toggle Sidebar"),
        PANEL_TOGGLE => ("오른쪽 패널 토글", "Toggle Right Panel"),
        SHOW_MOBILE_BUTTON => ("Krill 모바일 버튼 표시", "Show Krill Mobile Button"),
        ZOOM_IN_ITEM => ("확대", "Zoom In"),
        ZOOM_OUT_ITEM => ("축소", "Zoom Out"),
        ZOOM_RESET_ITEM => ("실제 크기", "Actual Size"),
        FULLSCREEN_TOGGLE => ("전체 화면 전환", "Toggle Full Screen"),
        WINDOW_MENU => ("창", "Window"),
        MINIMIZE => ("최소화", "Minimize"),
        ZOOM_WINDOW => ("확대/축소", "Zoom"),
        BRING_ALL_FRONT => ("모두 앞으로 가져오기", "Bring All to Front"),
        HELP => ("도움말", "Help"),
        SHORTCUTS_HELP => ("단축키 보기", "View Keyboard Shortcuts"),
        SEND_FEEDBACK => ("피드백 보내기…", "Send Feedback…"),
        HIDE_APP => ("Krill 가리기", "Hide Krill"),
        HIDE_OTHERS => ("다른 앱 가리기", "Hide Others"),
        SHOW_ALL => ("모두 보기", "Show All"),
        SETTINGS_HINT => (platform_text!("설정 (⌘,)", "설정 (Ctrl+,)"), platform_text!("Settings (⌘,)", "Settings (Ctrl+,)")),
        DEFAULT => ("기본", "Default"),
        SEARCH => ("검색…", "Search…"),
        AGENT_CHOICE => ("에이전트 선택", "Choose agent"),
        HIDDEN_WORKTREES => (".claude/worktrees 숨김", "Hide .claude/worktrees"),
        YOLO => ("YOLO", "YOLO"),
        INFERRED => ("추정", "Estimated"),
    }
    open_in {
        FOLDER => ("폴더를 선택하세요", "Select a folder"),
        FAILED => ("{app} 열기 실패 (앱 설치를 확인하세요): {error}", "Could not open {app} (check that it is installed): {error}"),
        FINDER => ("Finder", "Finder"),
        FILE_EXPLORER => ("파일 탐색기", "File Explorer"),
        FILE_MANAGER => ("파일 관리자", "File Manager"),
    }
    recording {
        WARNING => (
            platform_text!(
                "기록 중단 · 키체인/기록 설정 확인",
                "기록 중단 · 자격 증명/기록 설정 확인"
            ),
            platform_text!(
                "Recording paused · Check Keychain and recording settings",
                "Recording paused · Check credential store and recording settings"
            ),
        ),
    }
    pull_request {
        OPEN => ("PR 열림", "PR Open"),
        DRAFT => ("PR 초안", "PR Draft"),
        MERGED => ("PR 병합됨", "PR Merged"),
        CLOSED => ("PR 닫힘", "PR Closed"),
    }
    agent_history {
        TITLE => ("세션 히스토리", "Session history"),
        REFRESH => ("새로고침", "Refresh"),
        RESUME => ("이어하기", "Resume"),
        BUSY => ("처리 중…", "Loading…"),
        EMPTY => ("세션 기록이 없습니다", "No session history"),
        LIMITED => ("일부 기록만 표시됨 · 새로고침으로 다시 스캔", "Showing partial history · Refresh to rescan"),
        SKIPPED => ("읽을 수 없거나 지원하지 않는 기록은 건너뛰었습니다", "Unreadable or unsupported entries were skipped"),
        OUTDATED => ("데몬 업데이트 필요", "Daemon update required"),
        SEARCH_PLACEHOLDER => ("대화 제목·요약·메시지 전문 검색…", "Search titles, summaries, and messages…"),
        SCOPE_ALL => ("전체", "All"),
        SCOPE_PROJECT => ("프로젝트", "Project"),
        SCOPE_WORKSPACE => ("워크스페이스", "Workspace"),
        AGENT_ALL => ("전체 에이전트", "All agents"),
    }
    commands {
        QUICK => ("저장 명령", "Quick commands"),
        EMPTY => ("저장한 명령이 없습니다", "No saved commands"),
        EDIT => ("편집…", "Edit…"),
        COPY => ("맥락 복사", "Copy context"),
        COPY_HINT => ("최근 출력 {n}줄 복사", "Copy last {n} output lines"),
        SEARCH => ("저장 명령 검색…", "Search quick commands…"),
        FAILED => ("맥락 복사 실패", "Failed to copy context"),
    }
    popout {
        FLOAT_BUTTON => ("↗ 터미널", "↗ Terminal"),
        FLOAT_LABEL => (platform_text!("플로팅 터미널 (⌥⌘A)", "플로팅 터미널 (Ctrl+Alt+A)"), platform_text!("Floating terminal (⌥⌘A)", "Floating terminal (Ctrl+Alt+A)")),
        DASHBOARD => ("에이전트 대시보드", "Agent Dashboard"),
        DASHBOARD_LABEL => (platform_text!("에이전트 대시보드 (⇧⌘L)", "에이전트 대시보드 (Ctrl+Alt+Shift+L)"), platform_text!("Agent Dashboard (⇧⌘L)", "Agent Dashboard (Ctrl+Alt+Shift+L)")),
        FLOAT_MENU => ("플로팅 터미널", "Floating terminal"),
        STATUS_OPEN_SETTINGS => ("설정 열기", "Open settings"),
        DAEMON_UP => ("데몬 연결됨", "Daemon connected"),
        DAEMON_CONNECTING => ("데몬 재연결 중…", "Reconnecting to daemon…"),
        DAEMON_FAILED => ("데몬 오류", "Daemon error"),
        EMPTY => ("세션 없음", "No sessions"),
        PREVIEW => ("메인 창에서 보이는 화면 미리보기", "Preview of screen visible in main window"),
        NO_PREVIEW => ("눌러서 세션으로 이동", "Click to go to session"),
        LANE_WORKING => ("작업 중", "Working"),
        LANE_NEEDS_YOU => ("확인 필요", "Needs You"),
        LANE_DONE => ("완료", "Done"),
        LANE_UNKNOWN => ("알 수 없음", "Unknown"),
        COUNTS => ("세션 {sessions} · 확인 필요 {needs_you}", "Sessions {sessions} · Needs You {needs_you}"),
        OPEN_ADMIN_ACCOUNTS => ("관리자 페이지 (계정 · SSH · 설정)…", "Admin & Settings (Accounts, SSH)…"),
        OPEN_SSH_SETTINGS => ("SSH 호스트 설정…", "SSH Host Settings…"),
        SSH_MENU_BTN => ("SSH ({count})", "SSH ({count})"),
        SSH_MENU_TITLE => ("원격 SSH 호스트 연결 (PC-to-PC)", "Connect to SSH Host (PC-to-PC)"),
        ORCH_MENU_BTN => ("오케스트레이션 ({runs}·{tasks})", "Orch ({runs}·{tasks})"),
        ORCH_MENU_TITLE => ("멀티 에이전트 오케스트레이션 · 핸드오프", "Multi-Agent Orchestration & Handoff"),
        ORCH_GATE_APPROVE => ("승인: {id} ({summary})", "Approve: {id} ({summary})"),
        ORCH_GATE_REJECT => ("거절: {id} ({summary})", "Reject: {id} ({summary})"),
        ORCH_HANDOFF_CODEX => ("현재 세션 맥락 → Codex 핸드오프 복사", "Copy Session Handoff -> Codex"),
        ORCH_HANDOFF_CLAUDE => ("현재 세션 맥락 → Claude 핸드오프 복사", "Copy Session Handoff -> Claude"),
        PORTS_MENU_BTN => ("포트 ({count})", "Ports ({count})"),
        PORTS_MENU_TITLE => ("감지된 로컬 서버 · URL 열기", "Detected Local Servers & URLs"),
        PORTS_EMPTY => ("감지된 로컬 포트 없음", "No local ports detected"),
        PENDING_QUESTIONS => ("대기 중인 질문", "Pending Questions"),
        QUESTION_YES => ("예", "Yes"),
        QUESTION_NO => ("아니오", "No"),
        WORKERS => ("워커", "Workers"),
        WORKER_RELEASE => ("[해제]", "[Release]"),
        HANDOFF_WAITING => ("핸드오프 → {agent} 준비 대기 중…", "Handoff → {agent} waiting for the agent…"),
        HANDOFF_ERR_TIMEOUT => ("핸드오프 → {agent} 실패: 에이전트가 준비되지 않았습니다. 클립보드의 브리프를 직접 붙여넣으세요", "Handoff → {agent} failed: the agent did not become ready. Paste the brief from the clipboard manually"),
        HANDOFF_ERR_EXITED => ("핸드오프 → {agent} 실패: 에이전트가 시작 중 종료됐습니다. 클립보드의 브리프를 직접 붙여넣으세요", "Handoff → {agent} failed: the agent exited during startup. Paste the brief from the clipboard manually"),
        HANDOFF_ERR_BLOCKED => ("핸드오프 → {agent} 실패: trust/권한 확인에 멈춰 있습니다. 먼저 답한 뒤 클립보드의 브리프를 붙여넣으세요", "Handoff → {agent} failed: it is blocked on a trust/permission prompt. Answer it first, then paste the brief from the clipboard"),
        HANDOFF_ERR_SEND => ("핸드오프 → {agent} 실패: {reason}. 클립보드의 브리프를 직접 붙여넣으세요", "Handoff → {agent} failed: {reason}. Paste the brief from the clipboard manually"),
        WORKER_RELEASE_FAILED => ("워커 해제 실패: {reason}", "Worker release failed: {reason}"),
        QUESTION_ANSWER_FAILED => ("질문 응답 실패: {reason}", "Failed to answer question: {reason}"),
        GATE_RESOLVE_FAILED => ("승인 처리 실패: {reason}", "Failed to resolve gate: {reason}"),
        ORCH_EMPTY => ("아직 Run이 없습니다 · `krill orchestration run-create`로 만들거나 에이전트에게 /krill-orchestration을 요청하세요", "No runs yet · Create one with `krill orchestration run-create` or ask an agent for /krill-orchestration"),
    }
    file_format {
        KIND_MEDIA => ("오디오·비디오 파일", "Audio or video file"),
        KIND_FONT => ("글꼴 파일", "Font file"),
        KIND_PDF => ("PDF 문서", "PDF document"),
        KIND_HTML => ("HTML 웹 문서", "HTML web document"),
        KIND_BINARY => ("바이너리 파일", "Binary file"),
        KIND_TOO_LARGE => ("미리보기 한도를 넘는 큰 파일", "File exceeds the preview limit"),
        NO_PREVIEW => ("앱 안에서 미리볼 수 없습니다", "This file can't be previewed in the app"),
        HTML_PREVIEW_DESC => ("브라우저에서 렌더링된 화면을 확인하거나 코드 편집기로 소스를 수정할 수 있습니다.", "Open in your browser to view the rendered page, or switch to the code editor to edit the source."),
        OPEN_DEFAULT => ("기본 앱으로 열기", "Open with Default App"),
        OPEN_ON_THIS_PC => ("이 Mac에서 열기", "Open on This Mac"),
        REVEAL => ("Finder에서 보기", "Reveal in Finder"),
        DOWNLOAD_AND_REVEAL => ("내려받아 Finder에서 보기", "Download and Reveal in Finder"),
        DOWNLOADING_PERCENT => ("내려받는 중 {percent}%", "Downloading {percent}%"),
        CANCEL_DOWNLOAD => ("취소", "Cancel"),
        STAGE_FAILED => ("원격 파일을 내려받지 못했습니다: {error}", "Couldn't download the remote file: {error}"),
        STAGE_NO_SPACE => ("디스크 여유 공간이 부족해 원격 파일을 내려받을 수 없습니다", "Not enough disk space to download the remote file"),
        STAGE_TOO_LARGE => ("파일이 너무 커서 내려받을 수 없습니다(최대 {limit})", "File is too large to download (limit {limit})"),
        FIT => ("맞춤", "Fit"),
        ACTUAL_SIZE => ("100%", "100%"),
        ZOOM_IN => ("확대", "Zoom In"),
        ZOOM_OUT => ("축소", "Zoom Out"),
        IMAGE_INVALID => ("이미지 크기를 읽을 수 없습니다", "Couldn't read the image dimensions"),
        IMAGE_TOO_LARGE => ("{width}×{height} 이미지는 미리보기 한도를 넘습니다", "The {width}×{height} image exceeds the preview limit"),
        CSV_TRUNCATED => ("앞부분 {rows}행만 표시합니다", "Showing only the first {rows} rows"),
        IPYNB_INVALID => ("노트북을 읽을 수 없습니다(nbformat 4 JSON만 지원)", "Couldn't read the notebook (only nbformat 4 JSON is supported)"),
        IPYNB_EMPTY => ("셀이 없습니다", "No cells"),
        IPYNB_OUTPUT_OMITTED => ("{mime} 출력 생략", "{mime} output omitted"),
        MARKDOWN_INLINE_TRUNCATED => ("+{kib} KiB 더 있음 (전체 블록을 보려면 파일 미리보기에서 여세요)", "+{kib} KiB more (open full file preview to scroll all blocks)"),
    }
    permissions {
        LOCATION_SKIP_SUMMARY => ("개발 실행에서는 설치 위치 점검을 건너뜁니다.", "Location check skipped for dev runs."),
        LOCATION_SKIP_DETAIL => ("비번들 실행(`cargo run` 등)에는 App Translocation이 적용되지 않습니다.", "App Translocation does not apply to unbundled runs (`cargo run`, etc.)."),
        LOCATION_TRANSLOCATED_SUMMARY => ("Krill.app이 격리 실행(App Translocation) 중입니다.", "Krill.app is running translocated (App Translocation)."),
        LOCATION_TRANSLOCATED_DETAIL => ("현재 경로: {current}. Krill.app을 응용 프로그램 폴더로 옮긴 뒤 다시 여세요.", "Current path: {current}. Move Krill.app to the Applications folder and reopen it."),
        LOCATION_DMG_SUMMARY => ("Krill.app이 디스크 이미지 마운트에서 실행 중입니다.", "Krill.app is running from a mounted disk image."),
        LOCATION_DMG_DETAIL => ("현재 경로: {current}. Krill.app을 응용 프로그램 폴더로 옮긴 뒤 다시 여세요.", "Current path: {current}. Move Krill.app to the Applications folder and reopen it."),
        LOCATION_OK_SUMMARY => ("설치 위치가 정상입니다.", "Install location looks good."),
        LOCATION_OK_DETAIL => ("실행 경로: {current}", "Executable path: {current}"),
        NOTIFICATIONS_SKIP_SUMMARY => ("알림 권한을 조회할 수 없습니다.", "Couldn't read the notification permission."),
        NOTIFICATIONS_SKIP_DETAIL => ("비번들 실행이거나 조회 시간 초과입니다. 번들로 실행한 뒤 다시 검사하세요.", "Unbundled run or query timeout. Run the bundled app and check again."),
        NOTIFICATIONS_OK_SUMMARY => ("알림이 허용되어 있습니다.", "Notifications are allowed."),
        NOTIFICATIONS_OK_DETAIL => ("입력 대기·작업 완료 알림이 배너로 표시됩니다.", "Input-wait and completion alerts show as banners."),
        NOTIFICATIONS_EPHEMERAL_SUMMARY => ("알림이 허용되어 있습니다(임시 세션).", "Notifications are allowed (ephemeral session)."),
        NOTIFICATIONS_EPHEMERAL_DETAIL => ("현재 세션 동안 알림이 표시됩니다.", "Notifications show for the current session."),
        NOTIFICATIONS_PROVISIONAL_SUMMARY => ("알림이 임시 허용(조용히 전달) 상태입니다.", "Notifications are provisionally allowed (delivered quietly)."),
        NOTIFICATIONS_PROVISIONAL_DETAIL => ("알림 센터에만 쌓이고 배너·소리가 나지 않을 수 있습니다. 배너 알림이 필요하면 설정에서 허용으로 바꾸세요.", "They may pile up in Notification Center without banners or sound. Switch to Allow in Settings for banner alerts."),
        NOTIFICATIONS_NOTDETERMINED_SUMMARY => ("알림 허용을 아직 묻지 않았습니다.", "Notification permission hasn't been asked for yet."),
        NOTIFICATIONS_NOTDETERMINED_DETAIL => ("[알림 허용]을 누르면 시스템 허용 대화상자가 뜹니다.", "Pressing the allow button shows the system permission dialog."),
        NOTIFICATIONS_DENIED_SUMMARY => ("알림이 거부되어 있습니다.", "Notifications are denied."),
        NOTIFICATIONS_DENIED_DETAIL => ("입력 대기·작업 완료 알림이 조용히 사라집니다. 설정에서 Krill 알림을 켜세요.", "Input-wait and completion alerts silently disappear. Turn on Krill notifications in Settings."),
        QUARANTINE_SKIP_SUMMARY => ("개발 실행에서는 격리 속성 점검을 건너뜁니다.", "Quarantine check skipped for dev runs."),
        QUARANTINE_SKIP_DETAIL => ("비번들 실행에는 번들 격리 속성이 없습니다.", "Unbundled runs have no bundle quarantine attribute."),
        QUARANTINE_WARN_SUMMARY => ("번들에 격리 속성이 남아 있습니다.", "The bundle still has a quarantine attribute."),
        QUARANTINE_WARN_DETAIL => ("다운로드·디스크 이미지 경유 설치 흔적입니다. 응용 프로그램 폴더로 옮기고 한 번 실행하면 해소됩니다.", "A leftover from a download or disk-image install. Move it to the Applications folder and launch it once to clear."),
        QUARANTINE_OK_SUMMARY => ("번들에 격리 속성이 없습니다.", "The bundle has no quarantine attribute."),
        QUARANTINE_OK_DETAIL => ("Gatekeeper 재확인 대상이 아닙니다.", "Not subject to Gatekeeper re-checks."),
        FOLDERS_IDLE_SUMMARY => ("폴더 접근은 버튼을 눌러 검사합니다.", "Press the button to check folder access."),
        FOLDERS_IDLE_DETAIL => ("문서·데스크톱·다운로드 읽기 프로브는 동의 대화상자를 띄울 수 있어 자동 실행하지 않습니다.", "Reading Documents, Desktop, and Downloads can show a consent dialog, so it never runs automatically."),
        FOLDERS_OK_SUMMARY => ("문서·데스크톱·다운로드 폴더를 읽을 수 있습니다.", "Documents, Desktop, and Downloads are readable."),
        FOLDERS_OK_DETAIL => ("세션 셸의 작업 폴더 접근이 막히지 않습니다.", "Session shells can reach working folders."),
        FOLDERS_FAIL_SUMMARY => ("폴더 접근이 막혀 있습니다({denied}).", "Folder access is blocked ({denied})."),
        FOLDERS_FAIL_DETAIL => ("에이전트 세션이 이 폴더의 파일을 읽지 못합니다. 설정에서 Krill의 파일 및 폴더 접근을 허용하세요.", "Agent sessions can't read files here. Allow file and folder access for Krill in Settings."),
        FULLDISK_OK_SUMMARY => ("전체 디스크 접근이 허용되어 있습니다.", "Full disk access is allowed."),
        FULLDISK_OK_DETAIL => ("에이전트가 보호 경로(`~/Library` 등)를 읽을 수 있습니다.", "Agents can read protected locations (`~/Library`, etc.)."),
        FULLDISK_WARN_SUMMARY => ("전체 디스크 접근이 없습니다.", "No full disk access."),
        FULLDISK_WARN_DETAIL => ("에이전트가 보호 경로(`~/Library` 등)를 볼 때만 필요합니다. 평소에는 허용하지 않아도 됩니다.", "Only needed when agents must see protected locations (`~/Library`, etc.). Leave it off otherwise."),
        FOLDER_DOCUMENTS => ("문서", "Documents"),
        FOLDER_DESKTOP => ("데스크톱", "Desktop"),
        FOLDER_DOWNLOADS => ("다운로드", "Downloads"),
    }
    // krilld가 영어로 보내는 알림. 앱이 `cached_notice`로 언어에 맞춘다. 한글은 예전 버전이 남긴 값도 맞춘다.
    session_switch {
        TITLE => ("{next} 계정으로 전환됨", "Switched to {next}"),
        DETAIL => ("실행 중인 세션을 재시작해 {next} 계정으로 이어갑니다. 작업 중인 세션은 현재 작업을 멈추고 재시작됩니다.", "Restart running sessions to continue on {next}. Working sessions stop their current task and restart."),
        REVIEW_DETAIL => ("일부 세션이 {next}로 이동되지 않았습니다.", "Some sessions didn't move to {next}."),
        GROUP_PREVIOUS => ("이전 계정({prev})에서 실행 중 ({count})", "Running on previous account ({prev}) ({count})"),
        GROUP_ELSEWHERE => ("다른 계정에서 실행 중 ({count})", "Running on other accounts ({count})"),
        GROUP_CANT_MOVE => ("이동 불가 ({count})", "Can't move ({count})"),
        NO_SESSION => ("재개 불가", "Can't resume"),
        UNKNOWN_ACCOUNT => ("계정 미상", "Account unknown"),
        OWN_FOLDER => ("개인 폴더 사용", "Uses your own folder"),
        SHARED_SESSION => ("다른 패인에 열림", "Also open in another pane"),
        PENDING_HANDOFF => ("전환 진행 중", "Switch in progress"),
        BUSY => ("작업 중", "Working"),
        IDLE => ("대기 중", "Idle"),
        DONT_ASK => ("다시 묻지 않기 (자동 재시작)", "Don't ask again (restart automatically)"),
        KEEP => ("그대로 유지", "Keep as is"),
        RESTART => ("{count}개 세션 재시작", "Restart {count} sessions"),
        POLICY_TITLE => ("실행 중 세션 처리", "Running sessions on switch"),
        POLICY_ASK => ("매번 묻기", "Ask every time"),
        POLICY_RESTART => ("자동 재시작", "Restart automatically"),
        POLICY_KEEP => ("기존 세션 유지", "Keep existing sessions"),
    }
    daemon_notice {
        MOBILE_MODE_CHANGED => ("모바일 연결 모드가 변경되었습니다", "Mobile connection mode changed"),
        PAIRING_CANCELLED => ("페어링 요청이 취소되었거나 만료되었습니다", "The pairing request was cancelled or expired"),
        TAILSCALE_BACKUP => ("Tailscale 백업 주소를 열 수 없습니다. Tailscale 연결을 확인하세요", "Can't open the Tailscale backup address. Check your Tailscale connection"),
        MOBILE_WEB_NOT_DEPLOYED => ("이 버전의 모바일 웹앱이 아직 배포되지 않아 새 기기를 연결할 수 없습니다", "This version's mobile web app isn't deployed yet, so new devices can't connect"),
        RELAY_FAILED => ("모바일 릴레이에 연결하지 못했습니다. 네트워크를 확인한 뒤 다시 시도하세요", "Couldn't connect to the mobile relay. Check your network and try again"),
        USAGE_CREDENTIALS => ("저장된 계정 로그인 정보를 읽지 못했습니다", "Couldn't read saved sign-in credentials for this account"),
        USAGE_EXPIRED => ("계정 로그인이 만료되었습니다. 해당 CLI에서 갱신하거나 다시 로그인하세요", "Account sign-in expired. Refresh it in that account's CLI or sign in again"),
        USAGE_REQUEST => ("지금은 사용량을 확인할 수 없습니다", "Couldn't check usage right now"),
        USAGE_TRANSPORT => ("사용량 서버에 연결하지 못했습니다. 네트워크를 확인하세요", "Couldn't reach the usage service. Check your network"),
        USAGE_HTTP_401 => ("사용량을 확인하려면 이 계정에 다시 로그인하세요", "Sign in to this account again to check usage"),
        USAGE_HTTP_403 => ("이 계정의 사용량을 확인할 수 없습니다", "Couldn't check usage for this account"),
        USAGE_UNSUPPORTED => ("이 계정은 사용량 조회를 지원하지 않습니다", "Usage details aren't available for this account"),
        USAGE_RESPONSE => ("사용량 응답을 확인하지 못했습니다. 잠시 후 다시 시도하세요", "Couldn't read usage details right now. Try again later"),
        USAGE_INTERNAL => ("지금은 사용량을 확인할 수 없습니다. 잠시 후 다시 시도하세요", "Couldn't check usage right now. Try again later"),
        USAGE_RATE_LIMITED => ("사용량 조회 요청이 잠시 제한되었습니다", "Usage check is temporarily rate-limited"),
        USAGE_REFRESH_FAILED => ("사용량 새로고침에 실패했습니다", "Usage refresh failed"),
        USAGE_LAST_VALUE => ("마지막 확인 값", "last known value"),
        VOICE_PIPITO_NOT_RUNNING => ("Pipito가 실행 중이 아닙니다. Pipito를 연 뒤 다시 시도하세요", "Pipito is not running. Open Pipito and try again"),
        VOICE_PIPITO_NOT_INSTALLED => ("Pipito가 설치되어 있지 않습니다", "Pipito is not installed"),
        VOICE_PIPITO_INVALID_RESPONSE => ("Pipito 응답을 읽지 못했습니다", "Could not read the Pipito response"),
        VOICE_TRANSCRIBE_FAILED => ("음성 받아쓰기에 실패했습니다. 잠시 후 다시 시도하세요", "Voice transcription failed. Try again in a moment"),
        VOICE_LEARN_FAILED => ("단어 학습에 실패했습니다. 잠시 후 다시 시도하세요", "Could not save vocabulary learning. Try again in a moment"),
        VOICE_EMPTY_AUDIO => ("마이크에서 녹음된 음성이 없습니다", "No audio captured from the microphone"),
        VOICE_TOO_LONG => ("녹음이 너무 깁니다. 더 짧게 나눠 말해 주세요", "Recording is too long. Try a shorter clip"),
        VOICE_DAEMON_OUTDATED => ("데몬이 음성 기능을 지원하지 않습니다. 데몬을 재시작해 업데이트하세요", "The daemon does not support voice dictation. Restart the daemon to update"),
        VOICE_MIC_START_FAILED => (
            platform_text!(
                "마이크를 시작하지 못했습니다. macOS 마이크 권한을 확인하세요",
                "마이크를 시작하지 못했습니다. OS 마이크 권한을 확인하세요"
            ),
            platform_text!(
                "Could not start the microphone. Check macOS Microphone permission",
                "Could not start the microphone. Check OS microphone permission"
            ),
        ),
        VOICE_MIC_UNAVAILABLE => ("마이크를 사용할 수 없습니다. 오디오 입력 장치와 권한을 확인하세요", "Microphone is unavailable. Check your audio input device and permissions"),
        VOICE_UNEXPECTED_REPLY => ("음성 서비스에서 예상하지 못한 응답이 왔습니다. 다시 시도하세요", "Unexpected response from the voice service. Please try again"),
        TAILSCALE_NOT_CONNECTED => ("Tailscale이 연결되어 있지 않습니다", "Tailscale is not connected"),
        TAILSCALE_SERVE_STOPPED => ("Tailscale Serve가 중지되었습니다", "Tailscale Serve stopped"),
        TAILSCALE_HTTPS_FAILED => ("Tailscale HTTPS 설정에 실패했습니다. Tailscale 설정을 확인하세요", "Tailscale HTTPS setup failed. Check your Tailscale configuration"),
        RELAY_INVALID_RESPONSE => ("릴레이 서버 응답을 읽지 못했습니다", "Could not read the relay server response"),
        RELAY_REQUEST_FAILED => ("릴레이 요청에 실패했습니다. 잠시 후 다시 시도하세요", "Relay request failed. Try again in a moment"),
        MOBILE_WORKER_UNAVAILABLE => ("모바일 연결 서비스를 사용할 수 없습니다. 잠시 후 다시 시도하세요", "Mobile service is unavailable. Try again in a moment"),
        PASTE_REFUSED_NO_BRACKETED => ("붙여넣기가 거부되었습니다: 이 프로그램은 bracketed paste를 사용하지 않습니다", "Paste refused: the program does not use bracketed paste"),
        COMPOSER_MODEL_WIN_UNAVAILABLE => ("Windows에서는 검증된 모델 전환을 지원하지 않습니다. 현재 모델로 계속 대화하세요.", "Verified model changes are unavailable on Windows. Keep chatting with the current model."),
        BOTS_DAEMON_OUTDATED => ("데몬이 봇 기능을 지원하지 않습니다. 데몬을 재시작해 업데이트하세요", "The daemon does not support bots. Restart the daemon to update"),
        BOTS_UNEXPECTED_REPLY => ("데몬에서 예상하지 못한 응답이 왔습니다. 다시 시도하세요", "Unexpected response from the daemon. Please try again"),
        OAUTH_CANCELLED => ("로그인을 취소했습니다", "Sign-in was cancelled"),
        OAUTH_TIMED_OUT => ("로그인 응답 시간이 초과되었습니다. 다시 시도하세요", "Sign-in timed out. Please try again"),
        GOOGLE_TOKEN_EXPIRED => ("Google 인증이 만료되었습니다. 다시 로그인하세요", "Google sign-in expired. Please sign in again"),
        MCP_PKCE_UNSUPPORTED => ("MCP OAuth 서버가 필수 보안 방식(PKCE S256)을 지원하지 않습니다", "The MCP OAuth server does not support required PKCE S256"),
        GITHUB_TOKEN_MISSING => ("GitHub 토큰이 설정되어 있지 않고 gh CLI 대체도 꺼져 있습니다", "GitHub token is not set and gh CLI fallback is disabled"),
        GH_TIMED_OUT => ("GitHub CLI(gh) 응답 시간이 초과되었습니다", "GitHub CLI (gh) timed out"),
        GH_FAILED => ("GitHub CLI(gh) 실행에 실패했습니다. gh auth status를 확인하세요", "GitHub CLI (gh) failed. Check gh auth status"),
        GITHUB_RATE_LIMITED => ("GitHub API 요청 한도에 도달했습니다. 잠시 후 다시 시도하세요", "GitHub API rate limit reached. Try again later"),
        LINEAR_KEY_MISSING => ("Linear API 키가 설정되어 있지 않습니다", "Linear API key is not configured"),
        LINEAR_AUTH_REJECTED => ("Linear 인증이 거부되었습니다. API 키를 확인하세요", "Linear authentication was rejected. Check your API key"),
        COMPOSIO_KEY_MISSING => ("Composio API 키가 설정되어 있지 않습니다", "Composio API key is not configured"),
        COMPOSIO_KEY_REJECTED => ("Composio API 키가 거부되었습니다. 키를 확인하세요", "Composio API key was rejected. Check your key"),
        CREDENTIALS_REJECTED => ("서비스 인증이 거부되었습니다. 로그인이나 API 키를 확인하세요", "Service rejected credentials. Check your sign-in or API key"),
        SERVICE_RATE_LIMITED => ("서비스 요청 한도에 도달했습니다. 잠시 후 다시 시도하세요", "Service rate limit reached. Try again later"),
        BOT_NOT_FOUND => ("봇을 찾을 수 없습니다", "Bot not found"),
        TASK_BOT_PAUSED => ("봇이 일시정지되어 작업을 옮길 수 없습니다", "The bot is paused, so its work can't be moved"),
        TASK_CLOSED => ("이미 끝난 작업입니다", "This work is already closed"),
        TASK_HELD_BY_WORKER => ("워커가 맡은 작업은 옮길 수 없습니다", "A worker is on this, so it can't be moved"),
        TASK_NOT_PARALLEL => ("별도로 진행 중인 작업이 아닙니다", "This isn't running as its own work"),
        TASK_ALREADY_PARALLEL => ("이미 별도 작업으로 진행 중입니다", "This already runs as its own work"),
        BOT_NOT_SET_UP => ("봇 설정이 아직 완료되지 않았습니다", "Bot is not set up yet"),
        BOT_HISTORY_UNREADABLE => ("이전 대화 기록을 읽지 못해 이어지지 않았습니다", "Earlier conversation could not be read and was not carried over"),
        BOT_ALREADY_RUNNING => ("이미 실행 중입니다", "Already running"),
        GROUP_NO_ACTIVE_BOTS => ("그룹에 활성 상태인 봇이 없습니다", "This group has no active member bots"),
    }
    // CLI·모바일·다른 호스트에서 바뀐 기본 계정 안내.
    // Orca's "Import from another app" (`bots.import`).
    import_bot {
        TITLE => ("다른 앱에서 가져오기", "Import from another app"),
        DESCRIPTION => ("새 봇이 옛 봇을 읽고 스스로 설정합니다.", "Your new bot reads the old one and sets itself up."),
        EXPORT_DESCRIPTION => ("옛 봇에게 자신의 사본을 만들어 달라고 한 뒤, 그 사본을 새 봇에게 주세요.", "Ask your old bot for a copy of itself, then give the copy to your new bot."),
        NAME_PLACEHOLDER => ("봇 이름", "Name your bot"),
        SUGGESTION => ("{name}(으)로 이름 짓기", "Name it {name}"),
        OLD_BOT => ("옛 봇", "Old bot"),
        NEW_BOT_LABEL => ("새 봇", "New bot"),
        BRING_OVER => ("가져올 봇", "Bring over"),
        LOOKING => ("이 컴퓨터에서 찾는 중…", "Looking on this computer…"),
        FOUND => ("{n}개 찾음", "{n} found"),
        FILTER => ("이름으로 찾기", "Filter by name"),
        ROW_DETAIL => ("{app} {kind}", "{app} {kind}"),
        AGENT => ("에이전트", "agent"),
        PROFILE => ("프로필", "profile"),
        DEFAULT_PROFILE => ("기본 프로필", "default profile"),
        OTHER_APP => ("다른 앱…", "Another app…"),
        OTHER_APP_NOTE => ("옛 봇이 자기 파일을 복사해 줍니다", "Your old bot copies its files for you"),
        SEND_STEP => ("옛 봇에게 이 메시지를 보내세요", "Send your old bot this message"),
        COPY_MESSAGE => ("메시지 복사", "Copy message"),
        COPIED => ("복사함", "Copied"),
        SEE_MESSAGE => ("메시지 보기", "See the message"),
        ADD_STEP => ("옛 봇이 만든 폴더 추가", "Add the folder it made"),
        DROP_HINT => ("여기에 놓거나", "Drop it here, or"),
        CHOOSE_FOLDER => ("폴더 고르기…", "choose a folder…"),
        REMOVE_PATH => ("{name} 빼기", "Remove {name}"),
        REPLY_PLACEHOLDER => ("옛 봇이 답을 썼다면 붙여 넣으세요", "Paste its reply, if it wrote one"),
        NONE_FOUND => ("OpenClaw(~/.openclaw), Hermes(~/.hermes), OpenBot에서 봇을 찾지 못했습니다.", "No bots found in OpenClaw (~/.openclaw), Hermes (~/.hermes) or OpenBot."),
        EXPORT_NOT_ON_SERVER => ("이 컴퓨터의 내보내기 폴더는 아직 원격 컴퓨터로 보낼 수 없습니다. 폴더를 그 컴퓨터로 복사하거나 여기에서 봇을 만드세요.", "Export folders on this computer can’t go to another computer yet. Copy the folder there, or create the bot here."),
        ADD_FOLDER => ("폴더를 추가하세요", "Add its folder"),
        NAME_IT => ("봇 이름을 정하세요", "Name your bot"),
        KEYS_STAY => ("키와 로그인은 옮겨지지 않습니다", "Keys and logins stay behind"),
        NEVER_COPIED => ("키, 토큰, 로그인은 복사하지 않습니다. 여기에서 다시 연결하세요.", "Keys, tokens and logins are never copied; you reconnect them here."),
        BACK => ("뒤로", "Back"),
        CANCEL => ("취소", "Cancel"),
        CREATE => ("만들기", "Create"),
        CREATE_NAMED => ("{name} 만들기", "Create {name}"),
        CREATING => ("만드는 중…", "Creating…"),
        NOTHING_IMPORTED => ("가져온 봇이 없습니다.", "Nothing was imported."),
        NUDGE_ONE => ("{app}에서 봇 1개를 찾았습니다.", "We found a bot in {app}."),
        NUDGE_MANY => ("{app}에서 봇 {count}개를 찾았습니다.", "We found {count} bots in {app}."),
        NUDGE_ACTION_ONE => ("가져오기", "Bring it over"),
        NUDGE_ACTION_MANY => ("하나 가져오기", "Bring one over"),
        NUDGE_DISMISS => ("다시 보지 않기", "Don't show again"),
        USE_SUGGESTION => ("“{name}” 쓰기", "Use “{name}”"),
        TAB_KEY => ("Tab", "Tab"),
        IMPORTED_AS => ("이전에 {bot}(으)로 가져옴", "imported before as {bot}"),
        IMPORTED_BEFORE => ("{bot}을(를) 이 봇에서 가져왔습니다", "{bot} came from this bot"),
        NAME_ANOTHER => ("새 복사본 봇 이름", "Name a new bot"),
        UPDATE_BOT => ("{bot} 업데이트", "Update {bot}"),
        UPDATE_DRAFT => ("{app}의 {name}에서 새로 바뀐 내용을 가져와 반영해 줘.", "Bring over anything new from {name} in {app}."),
        CHANGE_PICTURE => ("사진 바꾸기", "Change picture"),
        CLOSE => ("닫기", "Close"),
        REPLY_LABEL => ("옛 봇의 답변", "Its reply"),
        NO_FILE_SELECTED => ("추가할 수 있는 폴더나 파일이 없습니다.", "No readable folders or files found."),
        NO_MATCH => ("일치하는 봇이 없습니다", "No matching bots"),
    }
    bot_misc_ux {
        IMPORT_ADD_MORE => ("+ 폴더나 파일 추가", "+ Choose folder / files"),
        DEFAULT_TRACKER_UNSET => ("기본 트래커 봇 지정 해제", "Unset default tracker bot"),
        TPL_BACK => ("뒤로", "Back"),
        AVATAR_GEN_CANCEL_EDIT => ("취소", "Cancel"),
    }
    external_switch {
        SWITCHED => ("외부에서 {provider} 계정이 {account}(으)로 전환되었습니다", "{provider} switched to {account} outside this window"),
        SWITCHED_KEEP => ("외부에서 {provider} 계정이 {account}(으)로 전환되었습니다 (실행 중 세션 유지)", "{provider} switched to {account} outside this window (running sessions kept)"),
        SWITCHED_MOVED => ("외부에서 {provider} 계정이 {account}(으)로 전환되어 세션 {n}개를 옮겼습니다", "{provider} switched to {account} outside this window; moved {n} sessions"),
        SWITCHED_CANT_MOVE => ("{account}(으)로 전환됨, {n}개 세션을 옮기지 못했습니다", "Switched to {account}; {n} sessions couldn't be moved"),
        SUMMARY => ("전환 가능 {movable}개, 이동 불가 {cant}개", "{movable} can switch, {cant} can't move"),
        SWITCH_SESSIONS => ("세션 전환", "Switch sessions"),
        REVIEW_UNMOVED => ("미이동 확인", "Review unmoved"),
        KEEP => ("유지", "Keep"),
        OK => ("확인", "OK"),
    }
    // A bot's Home in the right sidebar (Orca `bots.panel`, `bots.automations`, `bots.upNext`, `bots.items`).
    bot_home {
        TODAY_AT => ("오늘 {time}", "Today at {time}"),
        TOMORROW_AT => ("내일 {time}", "Tomorrow at {time}"),
        TOMORROW_LOWER => ("내일 {time}", "tomorrow {time}"),
        AM => ("오전", "AM"),
        PM => ("오후", "PM"),
        CLOCK_FULL => ("{ampm} {hour}:{minute}", "{hour}:{minute} {ampm}"),
        CLOCK_HOUR => ("{ampm} {hour}시", "{hour} {ampm}"),
        MONTH_DAY => ("{month} {day}일", "{month} {day}"),
        DATE_TIME => ("{date} {time}", "{date}, {time}"),
        MONTH_YEAR => ("{year}년 {month}", "{month} {year}"),
        WEEKDAY_SUN => ("일", "Sun"),
        WEEKDAY_MON => ("월", "Mon"),
        WEEKDAY_TUE => ("화", "Tue"),
        WEEKDAY_WED => ("수", "Wed"),
        WEEKDAY_THU => ("목", "Thu"),
        WEEKDAY_FRI => ("금", "Fri"),
        WEEKDAY_SAT => ("토", "Sat"),
        CAL_SUN => ("일", "S"),
        CAL_MON => ("월", "M"),
        CAL_TUE => ("화", "T"),
        CAL_WED => ("수", "W"),
        CAL_THU => ("목", "T"),
        CAL_FRI => ("금", "F"),
        CAL_SAT => ("토", "S"),
        MONTH_SHORT_01 => ("1월", "Jan"),
        MONTH_SHORT_02 => ("2월", "Feb"),
        MONTH_SHORT_03 => ("3월", "Mar"),
        MONTH_SHORT_04 => ("4월", "Apr"),
        MONTH_SHORT_05 => ("5월", "May"),
        MONTH_SHORT_06 => ("6월", "Jun"),
        MONTH_SHORT_07 => ("7월", "Jul"),
        MONTH_SHORT_08 => ("8월", "Aug"),
        MONTH_SHORT_09 => ("9월", "Sep"),
        MONTH_SHORT_10 => ("10월", "Oct"),
        MONTH_SHORT_11 => ("11월", "Nov"),
        MONTH_SHORT_12 => ("12월", "Dec"),
        MONTH_FULL_01 => ("1월", "January"),
        MONTH_FULL_02 => ("2월", "February"),
        MONTH_FULL_03 => ("3월", "March"),
        MONTH_FULL_04 => ("4월", "April"),
        MONTH_FULL_05 => ("5월", "May"),
        MONTH_FULL_06 => ("6월", "June"),
        MONTH_FULL_07 => ("7월", "July"),
        MONTH_FULL_08 => ("8월", "August"),
        MONTH_FULL_09 => ("9월", "September"),
        MONTH_FULL_10 => ("10월", "October"),
        MONTH_FULL_11 => ("11월", "November"),
        MONTH_FULL_12 => ("12월", "December"),
        RAN_AT => ("{time}에 실행함", "Ran {time}"),
        RAN_YESTERDAY => ("어제 실행함", "Ran yesterday"),
        LOOKED => ("{time}에 둘러봄", "Looked {time}"),
        LOOKED_YESTERDAY => ("어제 {time}에 둘러봄", "Looked yesterday {time}"),
        RUNNING_NAMED => ("{name} 실행 중", "Running {name}"),
        IDLE_NEXT => ("대기 중 · 다음 {when} · {name}", "Idle · next {when} · {name}"),
        NEXT_AT => ("다음 {when}", "Next {when}"),
        EVERY_MINUTE => ("1분마다", "every minute"),
        EVERY_MINUTES => ("{n}분마다", "every {n} minutes"),
        EVERY_HOUR => ("1시간마다", "every hour"),
        EVERY_HOURS => ("{n}시간마다", "every {n} hours"),
        EVERY_DAY => ("매일", "every day"),
        EVERY_DAYS => ("{n}일마다", "every {n} days"),
        RUNS_EVERY => ("{every} 실행", "Runs {every}"),
        NEXT => ("다음", "Next"),
        DUE_NOW => ("곧 실행", "Due now"),
        FAILED => ("실패", "Failed"),
        RUNNING => ("실행 중", "Running"),
        PAUSED => ("일시정지됨", "Paused"),
        PAUSE_SHORT => ("일시정지", "Pause"),
        RESUME_SHORT => ("재개", "Resume"),
        RUN_NOW => ("지금 실행", "Run now"),
        RUN_QUEUED => ("자동화 실행을 시작했습니다.", "Automation run queued."),
        OPEN_IN_SETTINGS => ("봇 설정에서 열기", "Open in Bot settings"),
        NEW_AUTOMATION => ("새 자동화", "New automation"),
        NEW_AUTOMATION_DRAFT => ("다음 일을 하는 자동화를 만들어 줘: ", "Set up an automation that "),
        ALL_AUTOMATIONS => ("자동화 {n}개 모두", "All {n} automations"),
        PAUSED_COUNT => ("{n}개 일시정지됨", "{n} paused"),
        TIDY_SETTINGS => ("메모리 정리 설정", "Tidy memory settings"),
        LOOK_SETTINGS => ("둘러보기 설정", "Look around settings"),
        LOOK_NOW => ("지금 둘러보기", "Look now"),
        LOOKING_SHORT => ("둘러보는 중", "Looking around"),
        NEW_COUNT => ("새 항목 {n}개", "{n} new"),
        START => ("시작", "Start"),
        DISMISS => ("무시", "Dismiss"),
        MORE => ("더 보기", "More"),
        SNOOZE_WEEK => ("1주 뒤", "In a week"),
        SNOOZE_UNTIL => ("다시 알릴 때", "Snooze until"),
        SNOOZE_PICK => ("시간 고르기…", "Pick a time…"),
        SNOOZE_CUSTOM => ("직접 정하기", "Custom time"),
        SNOOZE_TIME => ("시간", "Time"),
        PREV_MONTH => ("이전 달", "Previous month"),
        NEXT_MONTH => ("다음 달", "Next month"),
        BACK => ("뒤로", "Back"),
        CLOSE => ("닫기", "Close"),
        CANCEL_ALL => ("모두 취소", "Cancel all"),
        SELECT_ROW => ("{title} 선택", "Select {title}"),
        MOVE_TO => ("옮기기", "Move to"),
        MOVE_ONE => ("항목 1개를 옮길 곳", "Move 1 item to"),
        MOVE_MANY => ("항목 {n}개를 옮길 곳", "Move {n} items to"),
        SELECTED_COUNT => ("{n}개 선택됨", "{n} selected"),
        CLEAR_SELECTION => ("선택 해제", "Clear selection"),
        CANCEL_REASON => ("이유", "Reason"),
        CANCEL_TITLE_ONE => ("{title}을(를) 취소할까요?", "Cancel {title}?"),
        CANCEL_TITLE_MANY => ("항목 {n}개를 취소할까요?", "Cancel {n} items?"),
        CANCEL_WHY => ("봇이 이유를 봅니다. 아무것도 지워지지 않습니다.", "The bot sees the reason. Nothing is deleted."),
        KEEP => ("유지", "Keep"),
        CANCEL_CONFIRM_ONE => ("항목 취소", "Cancel item"),
        CANCEL_CONFIRM_MANY => ("{n}개 취소", "Cancel {n}"),
        STALE_REASON => ("{n}일 동안 활동이 없습니다.", "No activity for {n} days."),
        STALE_CONFIRM_ONE => ("오래된 항목 1개를 취소할까요?", "Cancel 1 stale item?"),
        STALE_CONFIRM_MANY => ("오래된 항목 {n}개를 취소할까요?", "Cancel {n} stale items?"),
        STALE_CONFIRM_WHY => ("봇에게 보내는 이유: “{reason}” 아무것도 지워지지 않습니다.", "Reason sent to the bot: “{reason}” Nothing is deleted."),
        CHAT => ("채팅", "Chat"),
        CHAT_FALLBACK => ("채팅", "Chat"),
        ITEM_NAV => ("항목 {index}/{total}", "Item {index} of {total}"),
        PREV_ITEM => ("이전 항목", "Previous item"),
        NEXT_ITEM => ("다음 항목", "Next item"),
        STOP => ("중지", "Stop"),
        STOP_NAMED => ("{name} 중지", "Stop {name}"),
        PR_NUMBER => ("PR #{n}", "PR #{n}"),
        WORKER_FALLBACK => ("워커 #{id}", "Worker #{id}"),
        FIELD_TITLE => ("제목", "title"),
        FIELD_DESCRIPTION => ("설명", "description"),
        FIELD_DONE_MEANS => ("완료 조건", "done means"),
        CHANGED_FIELD => ("{field}을(를) 바꿈", "changed {field}"),
        WORKER_STARTED => ("워커 시작:", "Worker started:"),
        WORKER_FINISHED => ("워커 끝남:", "Worker finished:"),
        WORKER_STOPPED => ("워커 멈춤:", "Worker stopped:"),
        SHOW_EARLIER => ("이전 활동 보기", "Show earlier"),
        PREV_QUESTION => ("이전 질문", "Previous question"),
        NEXT_QUESTION => ("다음 질문", "Next question"),
        STEP_OF => ("{n}/{total}", "{n} of {total}"),
        NOT_SENT_YET => ("아직 안 보냄", "not sent yet"),
        HELD_ONE => ("보내지 않은 답 1개", "1 answer not sent yet"),
        HELD_MANY => ("보내지 않은 답 {n}개", "{n} answers not sent yet"),
        SEND_NOW => ("지금 보내기", "Send now"),
        REPLY_OR_PICK => ("직접 답하거나 선택지를 고르세요", "Reply in your own words, or pick an option"),
        REPLY_TO => ("{name}에게 답하기…", "Reply to {name}…"),
        ADD_COMMENT => ("댓글 추가…", "Add a comment…"),
        REPLYING_TO => ("답하는 질문:", "Replying to:"),
        SHOW_QUESTION => ("질문 보기", "Show question"),
        HIDE => ("숨기기", "Hide"),
        ATTACH => ("파일 첨부", "Attach files"),
        CLIPBOARD_IMAGE_SAVE_FAILED => ("클립보드 이미지를 저장하지 못했습니다.", "Could not save the clipboard image."),
        REMOVE_ATTACHMENT => ("{name} 빼기", "Remove {name}"),
        ATTACHED => ("첨부:", "Attached:"),
        NEED_CHAT => ("{name}와(과)의 채팅", "Your chat with {name}"),
        NEED_PERMISSION => ("권한 필요", "Permission needed"),
        NEED_WAITING => ("답을 기다리는 중", "Waiting for you"),
        NEED_OPEN => ("열기", "Open"),
        NEED_OPEN_NAMED => ("{name} 열기", "Open {name}"),
        NEED_CONNECTOR => ("{name}에 다시 로그인하거나 고쳐야 합니다.", "{name} needs you to sign in again or fix it."),
        NEED_ACCESS => ("{person}님이 접근을 요청함", "{person} asked for access"),
        NEED_REVIEW => ("검토", "Review"),
        NEED_ACTION_FOR => ("{action}: {title}", "{action}: {title}"),
        ADD => ("추가", "Add"),
        ADDED => ("추가됨", "Added"),
        ADD_CONNECTOR => ("커넥터 추가", "Add a connector"),
        ADD_TO => ("{bot}에 추가", "Add to {bot}"),
        SEARCH_APPS => ("앱 검색", "Search apps"),
        ALL_APPS => ("모든 앱", "All apps"),
        ADDED_TO => ("{bot}에 추가된 앱", "Added to {bot}"),
        MANAGE => ("관리", "Manage"),
        NO_APPS => ("일치하는 앱이 없습니다.", "No apps match."),
        CAT_CODING => ("코딩", "Coding"),
        CAT_CHAT => ("채팅", "Chat"),
        CAT_DOCS => ("문서와 프로젝트", "Docs and projects"),
        CAT_MAIL => ("메일과 회의", "Mail and meetings"),
        CAT_MORE => ("더 많은 앱", "More apps"),
        CONNECTORS_EMPTY => ("사람들이 Slack, GitHub, Linear에서 {name}에게 말을 걸게 하고, Google과 다른 앱에서 일하게 하세요.", "Let people reach {name} in Slack, GitHub and Linear, and let it work in your Google and other apps."),
        // Domain C parity additions
        YESTERDAY_AT => ("어제 {time}", "Yesterday {time}"),
        STATUS_WAITING => ("대기 중", "Waiting"),
        WAIT_ON_TITLE_ONE => ("{title}이(가) 무엇을 기다리고 있나요?", "What is {title} waiting on?"),
        WAIT_ON_TITLE_MANY => ("항목 {n}개가 무엇을 기다리고 있나요?", "What are {n} items waiting on?"),
        WAIT_ON_PLACEHOLDER => ("기다리는 대상", "Waiting on"),
        WAIT_ON_CONFIRM => ("대기 중으로 설정", "Set Waiting"),
        WAIT_ON_CARD_TITLE => ("대기 중", "Waiting on"),
        WAIT_ON_CANCEL => ("취소", "Cancel"),
        HELD_SEND_ANYWAY_ONE => ("아직 보내지 않은 답 1개, ", "1 answer not sent yet, "),
        HELD_SEND_ANYWAY_MANY => ("아직 보내지 않은 답 {n}개, ", "{n} answers not sent yet, "),
        SEND_ANYWAY => ("그냥 보내기", "send anyway"),
        ASK_SKIPPED => ("건너뜀", "Skipped"),
        ASK_REPLACED => ("새 질문으로 대체됨", "Replaced by a newer question"),
        ADD_TO_CHAT => ("채팅에 추가", "Add to chat"),
        COMMENT_NOT_SENT => ("전송되지 않음.", "Not sent."),
        COMMENT_RETRY => ("다시 시도", "Retry"),
        COMMENT_DISCARD => ("버리기", "Discard"),
        COMMENT_DICTATE => ("음성 입력", "Dictate"),
        WORKER_STOP_OFFLINE => ("호스트 연결 끊김", "host disconnected"),
        WORKER_STOP_NO_SESSION => ("세션 종료됨", "session ended"),
        LINKS_TITLE => ("첨부와 작업", "Attachments and work"),
        LINKS_COUNT => ("{n}개", "{n}"),
        LINKS_LABEL => ("첨부와 작업 {n}개", "Attachments and work, {n} items"),
        CHAT_OPEN => ("열기", "Open"),
        CHAT_DELETE => ("채팅 삭제", "Delete chat"),
        CHAT_NEW_TAG => ("신규", "New"),
        CHAT_SHOW_MORE_WORKERS => ("{n}개 더 보기", "Show {n} more"),
        CHAT_SHOW_FEWER => ("접기", "Show fewer"),
        CHAT_SHOW_OLDER => ("이전 채팅 {n}개 더 보기", "Show {n} older"),
        CHAT_WAITING_COUNT => ("{n}개 대기", "{n} waiting"),
        CHAT_WORKERS_HEADING => ("워커", "Workers"),
        CHAT_CHATS_HEADING => ("채팅", "Chats"),
        CHAT_ASKING_BOT => ("{name}에게 묻는 중", "Asking {name}"),
        CHAT_NEEDS_YOU => ("확인 필요", "Needs you"),
        CHAT_EMPTY_HINT => ("사이드 채팅, Slack·Linear 스레드, 자동화 실행이 시작된 워커와 함께 여기에 표시됩니다.", "Side chats, Slack and Linear threads and automation runs show up here, each with the workers it starts."),
        WEBHOOKS_NAME => ("웹훅", "Webhooks"),
        WEBHOOKS_COPY_URL => ("URL 복사", "Copy URL"),
        WEBHOOKS_COPIED => ("복사됨", "Copied"),
        WEBHOOKS_HOOK_COUNT => ("훅 {n}개", "Hooks: {n}"),
        WEBHOOKS_ADD_IN_CHAT => ("채팅에서 추가", "Add in chat"),
        WEBHOOKS_ADD_DRAFT => ("다음 이벤트를 받는 웹훅을 설정해 줘: ", "Set up a webhook that "),
        CONN_RECONNECT_HINT => ("인증이 만료되었거나 연결이 끊어졌습니다. 다시 연결해 주세요.", "Sign-in expired or disconnected. Reconnect to resume."),
        CONN_REMOTE_HOST_NOTICE => ("원격 호스트({host})에서 실행되는 커넥터입니다. 호스트가 온라인일 때 변경이 반영됩니다.", "Connectors run on {host}. Changes apply while that host is online."),
        CONN_GITHUB_REFRESH => ("새로고침", "Refresh"),
        CONN_GOOGLE_NEW_APP_HINT => ("새 Google 앱을 설정하려면 Google Cloud Console에서 데스크톱 OAuth 클라이언트 JSON을 받아 선택하세요.", "To set up a new Google app, download a Desktop OAuth client JSON from Google Cloud Console and pick it here."),
        LOOK_STEPS_CHECKING => ("둘러보기 진행 중…", "Looking around…"),
        LOOK_STEPS_TOGGLE => ("둘러보기 단계 보기", "Toggle look steps"),
        CHAT_HOME_TITLE => ("홈 채팅", "Home Chat"),
    }
    bot_item_ux {
        REPLY_BTN => ("답하기", "Reply"),
        HM_YOU_SUBJECT => ("내가", "You"),
        CHANGED_FIELD => ("{field} 바꿈", "changed {field}"),
        NEEDS_REPLY_TITLE => ("답이 필요합니다", "Needs your reply"),
        NEEDS_REPLY_BODY => ("답하면 {bot} 작업이 다시 이어집니다.", "Replying resumes {bot}."),
        PICK_CHOICE_TITLE => ("선택지를 고르세요", "Pick an option"),
        PICK_CHOICE_BODY => ("고르거나 직접 답하면 {bot} 작업이 다시 이어집니다.", "Pick one, or reply in your own words, to resume {bot}."),
        TYPE_OWN_ANSWER => ("직접 답하기", "Type your own answer"),
        CHOICE_ANSWER => ("{n}번: {choice}", "Option {n}: {choice}"),
        QUICK_PROCEED => ("진행해줘", "Proceed"),
        QUICK_PROCEED_SEND => ("진행해 주세요.", "Please proceed."),
        QUICK_MARK_DONE => ("완료 처리", "Mark done"),
        QUICK_SNOOZE => ("미루기", "Snooze"),
        QUOTE_IN_COMMENT => ("댓글에 인용", "Quote in comment"),
        REPLY_TO_QUESTION => ("질문에 답하기", "Reply to question"),
        WAITING_NEEDS_YOU_DISABLED => ("대기 중 (먼저 질문에 답하세요)", "Waiting (answer the question first)"),
        MULTI_HINT => ("여러 개를 고를 수 있습니다", "Pick one or more"),
        MULTI_SEND => ("선택 보내기", "Send selection"),
        SENDING => ("보내는 중…", "Sending…"),
        FOLLOWUP_DELIVERED_WORKER => ("실행 중인 워커에 전달됨", "Delivered to active worker"),
        FOLLOWUP_DELIVERED_HOME => ("봇 홈에 전달됨", "Delivered to bot home"),
        FOLLOWUP_QUEUED_WORKER => ("워커 대기열에 등록됨", "Queued for worker"),
        FOLLOWUP_REJECTED_PAUSED => ("봇이 일시정지되어 전달할 수 없습니다", "Cannot deliver while bot is paused"),
        FOLLOWUP_REJECTED_REASON => ("전달할 수 없습니다: {reason}", "Cannot deliver: {reason}"),
    }
    chat_work {
        STRIP => ("이 봇의 활성 작업", "This bot's active tasks"),
        STRIP_NEEDS_YOU => ("결정 {n}", "Decide {n}"),
        STRIP_WORKING => ("실행 중 {n}", "Running {n}"),
        STRIP_WAITING => ("대기 {n}", "Waiting {n}"),
        STRIP_OPEN => ("작업실 열기", "Open workroom"),
        STRIP_OPEN_STATUS => ("{status}, 작업실에서 보기", "{status}, show in workroom"),
        OPEN_ITEM => ("#{n} {title}, 작업실에서 열기", "#{n} {title}, open in workroom"),
        OPEN_ITEM_STATUS => ("#{n} {title}, {status}, 작업실에서 열기", "#{n} {title}, {status}, open in workroom"),
        MORE_TAGS => ("+{n}", "+{n}"),
        MOVE_MERGE => ("기존 작업에 합치기", "Merge into current work"),
        MOVE_SPLIT => ("별도 작업으로 분리", "Split into its own work"),
        MOVE_MERGED => ("메인 채팅에 합쳤습니다", "Merged into the main chat"),
        MOVE_WAS_SPLIT => ("별도 작업으로 분리했습니다", "Now runs as its own work"),
        MOVE_REFUSED => ("지금은 옮길 수 없는 작업입니다", "This work can't be moved now"),
        MOVE_DAEMON_OUTDATED => ("작업을 옮기려면 데몬을 재시작해 업데이트하세요", "Restart the daemon to update it, then you can move work"),
        DECISION_TASK => ("작업", "Task"),
        DECISION_ASKED => ("요청 시각", "Asked"),
        DECISION_STEP => ("질문 {n}/{count}", "Question {n} of {count}"),
        DECISION_MORE => ("결정 {n}건 더 보기", "{n} more to decide"),
        DECISION_FAILED => ("전송 실패", "Not sent"),
        OPTION_RECOMMENDED => ("{option}, 추천", "{option}, recommended"),
        ARTIFACT_OPEN => ("{name} 열기", "Open {name}"),
        ARTIFACT_SHARED => ("아티팩트", "Artifact"),
        ARTIFACT_LINK => ("링크", "Link"),
        ARTIFACT_FILE => ("파일", "File"),
        ARTIFACT_MISSING => ("찾을 수 없음", "Not found"),
    }
}

/// Korean particles that change with the final consonant (받침) of the word before them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KoParticle {
    /// 이 / 가
    IGa,
    /// 을 / 를
    EulReul,
    /// 과 / 와
    GwaWa,
    /// 으로 / 로 (ㄹ 받침도 로)
    EuroRo,
    /// 은 / 는
    EunNeun,
}

/// Whether `word` ends in a final consonant when read in Korean, and whether that consonant
/// is ㄹ. `None` when it cannot tell (symbols, unknown scripts).
fn ko_final_consonant(word: &str) -> Option<(bool, bool)> {
    let trimmed = word.trim_end_matches(|c: char| {
        c.is_whitespace() || matches!(c, ')' | ']' | '"' | '\'' | '”' | '’' | '」' | '』')
    });
    let last = trimmed.chars().last()?;
    if ('\u{ac00}'..='\u{d7a3}').contains(&last) {
        let jong = (u32::from(last) - 0xac00) % 28;
        return Some((jong != 0, jong == 8));
    }
    let prev_is_letter = trimmed
        .chars()
        .rev()
        .nth(1)
        .is_some_and(|c| c.is_ascii_alphabetic());
    match last.to_ascii_lowercase() {
        // 영, 일, 삼, 육, 칠, 팔 end in a consonant; 일, 칠, 팔 in ㄹ.
        '0' | '3' | '6' => Some((true, false)),
        '1' | '7' | '8' => Some((true, true)),
        '2' | '4' | '5' | '9' => Some((false, false)),
        // A word reads as a word: Krill (ㄹ), Grok, Slack, Bot, Team end in a consonant;
        // Codex, Claude, Gemini, Docker in a vowel.
        'l' if prev_is_letter => Some((true, true)),
        'm' | 'n' | 'k' | 'p' | 'b' | 't' if prev_is_letter => Some((true, false)),
        c if c.is_ascii_alphabetic() && prev_is_letter => Some((false, false)),
        // A lone letter reads as its name: 엘, 알 end in ㄹ; 엠, 엔 in another consonant.
        'l' | 'r' => Some((true, true)),
        'm' | 'n' => Some((true, false)),
        c if c.is_ascii_alphabetic() => Some((false, false)),
        _ => None,
    }
}

/// The particle for `word` (`크릴` + [`KoParticle::IGa`] is `이`, `Grok` is `이`, `Codex` is `가`).
/// Falls back to the combined form (`이(가)`) when the word's ending cannot be read.
#[must_use]
pub fn ko_particle(word: &str, particle: KoParticle) -> &'static str {
    let Some((batchim, rieul)) = ko_final_consonant(word) else {
        return match particle {
            KoParticle::IGa => "이(가)",
            KoParticle::EulReul => "을(를)",
            KoParticle::GwaWa => "과(와)",
            KoParticle::EuroRo => "(으)로",
            KoParticle::EunNeun => "은(는)",
        };
    };
    match (particle, batchim) {
        (KoParticle::IGa, true) => "이",
        (KoParticle::IGa, false) => "가",
        (KoParticle::EulReul, true) => "을",
        (KoParticle::EulReul, false) => "를",
        (KoParticle::GwaWa, true) => "과",
        (KoParticle::GwaWa, false) => "와",
        (KoParticle::EuroRo, true) if !rieul => "으로",
        (KoParticle::EuroRo, _) => "로",
        (KoParticle::EunNeun, true) => "은",
        (KoParticle::EunNeun, false) => "는",
    }
}

/// `word` followed by its particle (`크릴이`, `Codex가`).
#[must_use]
pub fn with_ko_particle(word: &str, particle: KoParticle) -> String {
    format!("{word}{}", ko_particle(word, particle))
}

/// Words a bot uses to tag a numbered choice as the one it recommends, e.g. `(1, 추천)`.
pub const CHOICE_RECOMMENDED_MARKERS: &[&str] =
    &["추천", "권장", "recommended", "recommend", "suggested"];

/// Words a bot puts between inline numbered choices (`(1) A vs (2) B`, `(1) A 또는 (2) B`).
pub const CHOICE_JOINERS: &[&str] = &["vs.", "vs", "versus", "or", "또는", "아니면", "혹은"];

/// Tails a bot adds after the last inline choice that are not part of it
/// (`(2) B 결정 요청.`, `(2) B 중 선택해 주세요`).
pub const CHOICE_TRAILERS: &[&str] = &[
    "결정 요청",
    "선택 요청",
    "결정을 요청",
    "중 선택해 주세요",
    "중 선택",
    "중 결정",
    "중에서 골라 주세요",
    "중 하나를 골라 주세요",
    "please decide",
    "please choose",
    "which one?",
];

#[cfg(test)]
mod ko_particle_tests {
    use super::{KoParticle, ko_particle, with_ko_particle};

    #[test]
    fn particles_follow_the_final_consonant() {
        assert_eq!(with_ko_particle("크릴", KoParticle::IGa), "크릴이");
        assert_eq!(with_ko_particle("비서", KoParticle::IGa), "비서가");
        assert_eq!(with_ko_particle("항목", KoParticle::EulReul), "항목을");
        assert_eq!(with_ko_particle("메모리", KoParticle::EulReul), "메모리를");
        assert_eq!(with_ko_particle("SOUL", KoParticle::GwaWa), "SOUL과");
        assert_eq!(with_ko_particle("Codex", KoParticle::GwaWa), "Codex와");
        assert_eq!(with_ko_particle("Grok", KoParticle::EuroRo), "Grok으로");
        assert_eq!(with_ko_particle("크릴", KoParticle::EuroRo), "크릴로");
        assert_eq!(with_ko_particle("Claude", KoParticle::EuroRo), "Claude로");
        assert_eq!(with_ko_particle("봇 3", KoParticle::EunNeun), "봇 3은");
        assert_eq!(ko_particle("…", KoParticle::IGa), "이(가)");
    }
}

fn is_last_value_suffix(value: &str) -> bool {
    let trimmed = value.trim();
    matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "last successful value" | "last known value"
    ) || matches!(trimmed, "마지막 성공 값" | "마지막 확인 값")
}

fn find_catalog_message(trimmed: &str) -> Option<Message> {
    ALL.iter()
        .chain(link_ui::ALL.iter())
        .copied()
        .find(|key| key.ko == trimmed || key.en == trimmed)
}

fn is_account_or_usage_error(lower: &str, trimmed: &str) -> bool {
    lower.contains("usage api")
        || trimmed.contains("사용량 api")
        || lower.contains("account")
        || trimmed.contains("계정")
}

fn has_internal_diagnostic_marker(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.contains("usage api")
        || lower.contains("사용량 api")
        || lower.contains("(os error")
        || lower.contains("os error ")
        || lower.contains("feat_")
        || lower.contains(".sock")
        || lower.contains("http 4")
        || lower.contains("http 5")
        || lower.contains("(http ")
        || lower.contains("(401)")
        || lower.contains("(403)")
        || lower.contains("(429)")
}

fn translate_daemon_notice_atom(trimmed: &str, lang: Language) -> Option<String> {
    let lower = trimmed.to_ascii_lowercase();
    let key = match lower.as_str() {
        "tailscale 백업 주소를 열 수 없습니다 — tailscale 연결을 확인하세요"
        | "can't open the tailscale backup address. check your tailscale connection" => {
            catalog::daemon_notice::TAILSCALE_BACKUP
        }
        "tailscale is not connected" => catalog::daemon_notice::TAILSCALE_NOT_CONNECTED,
        "tailscale serve stopped" => catalog::daemon_notice::TAILSCALE_SERVE_STOPPED,
        "모바일 릴레이에 연결하지 못했습니다 — 네트워크 확인 후 다시 시도"
        | "couldn't connect to the mobile relay. check your network and try again" => {
            catalog::daemon_notice::RELAY_FAILED
        }
        "invalid relay response" | "invalid relay status" | "unexpected relay account response" => {
            catalog::daemon_notice::RELAY_INVALID_RESPONSE
        }
        "relay request failed" | "relay account request failed" => {
            catalog::daemon_notice::RELAY_REQUEST_FAILED
        }
        "mobile ipc worker unavailable" | "mobile relay ipc worker unavailable" => {
            catalog::daemon_notice::MOBILE_WORKER_UNAVAILABLE
        }
        "pipito is not running" => catalog::daemon_notice::VOICE_PIPITO_NOT_RUNNING,
        "pipito is not installed" => catalog::daemon_notice::VOICE_PIPITO_NOT_INSTALLED,
        "invalid pipito health response" => catalog::daemon_notice::VOICE_PIPITO_INVALID_RESPONSE,
        "empty audio recording" | "no audio captured from microphone" => {
            catalog::daemon_notice::VOICE_EMPTY_AUDIO
        }
        "recording too long" => catalog::daemon_notice::VOICE_TOO_LONG,
        "krilld does not support voice rpc (restart daemon to update)"
        | "krilld does not support feat_control" => catalog::daemon_notice::VOICE_DAEMON_OUTDATED,
        "audio capture initialization failed" | "failed to create audio event" => {
            catalog::daemon_notice::VOICE_MIC_UNAVAILABLE
        }
        "unexpected reply for voicerequest"
        | "unexpected voice status reply"
        | "unexpected voice warm reply"
        | "unexpected voice config reply"
        | "unexpected voice config update reply"
        | "unexpected voice feedback reply"
        | "unexpected voice transcribe reply"
        | "unexpected chunked transcribe reply"
        | "chunked transcription finished without result" => {
            catalog::daemon_notice::VOICE_UNEXPECTED_REPLY
        }
        "google oauth sign-in cancelled" | "oauth sign-in cancelled" => {
            catalog::daemon_notice::OAUTH_CANCELLED
        }
        "google oauth callback timed out" | "mcp oauth sign-in timed out awaiting callback" => {
            catalog::daemon_notice::OAUTH_TIMED_OUT
        }
        "google access token expired and no refresh token is stored" => {
            catalog::daemon_notice::GOOGLE_TOKEN_EXPIRED
        }
        "mcp oauth server does not support required pkce s256" => {
            catalog::daemon_notice::MCP_PKCE_UNSUPPORTED
        }
        "github token not set and gh cli fallback is disabled" => {
            catalog::daemon_notice::GITHUB_TOKEN_MISSING
        }
        "gh cli timed out" => catalog::daemon_notice::GH_TIMED_OUT,
        "linear api key not configured in secret vault" => {
            catalog::daemon_notice::LINEAR_KEY_MISSING
        }
        "composio api key not configured in secret vault" => {
            catalog::daemon_notice::COMPOSIO_KEY_MISSING
        }
        "bot is not set up" => catalog::daemon_notice::BOT_NOT_SET_UP,
        "bot is paused" => catalog::daemon_notice::TASK_BOT_PAUSED,
        "item is already closed" => catalog::daemon_notice::TASK_CLOSED,
        "item is handled by an orchestration worker" => catalog::daemon_notice::TASK_HELD_BY_WORKER,
        "item has no parallel work to merge" => catalog::daemon_notice::TASK_NOT_PARALLEL,
        "item already has its own parallel work" => catalog::daemon_notice::TASK_ALREADY_PARALLEL,
        "earlier conversation could not be read and was not carried over" => {
            catalog::daemon_notice::BOT_HISTORY_UNREADABLE
        }
        "paste refused: the program does not use bracketed paste" => {
            catalog::daemon_notice::PASTE_REFUSED_NO_BRACKETED
        }
        "verified model changes are unavailable on windows. keep chatting with the current model." => {
            catalog::daemon_notice::COMPOSER_MODEL_WIN_UNAVAILABLE
        }
        "refresh failed" => catalog::daemon_notice::USAGE_REFRESH_FAILED,
        "rate limited" => catalog::daemon_notice::USAGE_RATE_LIMITED,
        "사용량 자격증명 읽기 실패" | "failed to read usage credentials" => {
            catalog::daemon_notice::USAGE_CREDENTIALS
        }
        "사용량 자격증명 만료 — 해당 계정 cli에서 갱신하거나 다시 로그인하세요"
        | "usage credentials expired. refresh them in that account's cli or sign in again" => {
            catalog::daemon_notice::USAGE_EXPIRED
        }
        "사용량 요청 구성 실패" | "failed to build the usage request" => {
            catalog::daemon_notice::USAGE_REQUEST
        }
        "사용량 api 연결·전송 실패" | "usage api connection failed" => {
            catalog::daemon_notice::USAGE_TRANSPORT
        }
        "사용량 api 인증 거절(http 401) — 계정 로그인을 확인하세요"
        | "usage api rejected the sign-in (http 401). check the account login" => {
            catalog::daemon_notice::USAGE_HTTP_401
        }
        "사용량 api 접근 거절(http 403)"
        | "usage api denied access (http 403)"
        | "usage api returned http 403" => catalog::daemon_notice::USAGE_HTTP_403,
        "사용량 api 응답 해석 실패" | "failed to read the usage api response" => {
            catalog::daemon_notice::USAGE_RESPONSE
        }
        "사용량 조회 작업 실패" | "usage lookup failed" => {
            catalog::daemon_notice::USAGE_INTERNAL
        }
        "사용량 api 요청 제한(429)"
        | "usage api rate limited (429)"
        | "usage api rate limited (http 429); wait and retry" => {
            catalog::daemon_notice::USAGE_RATE_LIMITED
        }
        "마지막 성공 값" | "last successful value" | "last known value" => {
            catalog::daemon_notice::USAGE_LAST_VALUE
        }
        "remote host disconnected" => catalog::settings::REMOTE_HOST_DISCONNECTED,
        "feat_usage not negotiated"
        | "daemon does not support this account extension; restart daemon" => {
            catalog::settings::ACCOUNTS_DAEMON_RESTART_REQUIRED
        }
        "daemon closed usage stream" | "broken pipe" | "not connected" | "daemon not connected" => {
            catalog::settings::IO_CONNECTION_LOST
        }
        "account handoff cancellation requires the daemon"
        | "session account switching requires the daemon" => {
            catalog::settings::ACCOUNTS_DAEMON_REQUIRED
        }
        "new account missing from daemon reply" | "new account profile missing" => {
            catalog::settings::ACCOUNTS_PROFILE_MISSING
        }
        "unexpected account reply" | "unexpected account input recovery reply" => {
            catalog::settings::ACCOUNTS_ACTION_FAILED
        }
        "provider executable not found" => catalog::settings::PROVIDER_CLI_NOT_FOUND,
        "timed out" | "operation timed out" => catalog::settings::IO_TIMED_OUT,
        "connection refused" => catalog::settings::IO_CONNECTION_REFUSED,
        "permission denied" => catalog::settings::IO_PERMISSION_DENIED,
        _ => {
            let is_usage = lower.contains("usage") || trimmed.contains("사용량");
            if lower.starts_with("pipito transcribe failed")
                || lower.starts_with("invalid pipito transcribe response")
            {
                catalog::daemon_notice::VOICE_TRANSCRIBE_FAILED
            } else if lower.starts_with("pipito learn failed") {
                catalog::daemon_notice::VOICE_LEARN_FAILED
            } else if lower.starts_with("microphone start failed") {
                catalog::daemon_notice::VOICE_MIC_START_FAILED
            } else if lower.starts_with("microphone unavailable")
                || lower.starts_with("microphone buffer enqueue failed")
                || lower.starts_with("microphone capture unavailable")
            {
                catalog::daemon_notice::VOICE_MIC_UNAVAILABLE
            } else if lower.starts_with("tailscale https setup failed") {
                catalog::daemon_notice::TAILSCALE_HTTPS_FAILED
            } else if lower.starts_with("tailscale serve exited") {
                catalog::daemon_notice::TAILSCALE_SERVE_STOPPED
            } else if lower.starts_with("krilld does not support feat_bots") {
                catalog::daemon_notice::BOTS_DAEMON_OUTDATED
            } else if lower.starts_with("unexpected daemon response")
                || (lower.starts_with("unexpected ") && lower.contains(" response:"))
            {
                catalog::daemon_notice::BOTS_UNEXPECTED_REPLY
            } else if lower.starts_with("gh cli exited non-zero") {
                catalog::daemon_notice::GH_FAILED
            } else if lower.starts_with("github api rate limited") {
                catalog::daemon_notice::GITHUB_RATE_LIMITED
            } else if lower.starts_with("linear authentication rejected") {
                catalog::daemon_notice::LINEAR_AUTH_REJECTED
            } else if lower.starts_with("composio api key rejected") {
                catalog::daemon_notice::COMPOSIO_KEY_REJECTED
            } else if lower.contains("rejected credentials (http ") {
                catalog::daemon_notice::CREDENTIALS_REJECTED
            } else if !is_usage && lower.contains("rate limited (http 429)") {
                catalog::daemon_notice::SERVICE_RATE_LIMITED
            } else if lower.starts_with("bot not found:") {
                catalog::daemon_notice::BOT_NOT_FOUND
            } else if lower.ends_with(" is already running") {
                catalog::daemon_notice::BOT_ALREADY_RUNNING
            } else if lower.starts_with("group '") && lower.ends_with("has no active member bots") {
                catalog::daemon_notice::GROUP_NO_ACTIVE_BOTS
            } else if is_usage && (lower.contains("401") || lower.contains("rejected the sign-in"))
            {
                catalog::daemon_notice::USAGE_HTTP_401
            } else if is_usage && (lower.contains("403") || lower.contains("denied access")) {
                catalog::daemon_notice::USAGE_HTTP_403
            } else if is_usage && (lower.contains("429") || lower.contains("rate limit")) {
                catalog::daemon_notice::USAGE_RATE_LIMITED
            } else if is_usage && lower.contains("credentials expired") {
                catalog::daemon_notice::USAGE_EXPIRED
            } else if is_usage && (lower.contains("credential") || trimmed.contains("자격증명"))
            {
                catalog::daemon_notice::USAGE_CREDENTIALS
            } else if is_usage
                && (lower.contains("connection failed")
                    || lower.contains("transport")
                    || trimmed.contains("연결"))
            {
                catalog::daemon_notice::USAGE_TRANSPORT
            } else if is_usage && (lower.contains("response") || trimmed.contains("응답")) {
                catalog::daemon_notice::USAGE_RESPONSE
            } else if is_usage
                && (lower.contains("build the usage request") || trimmed.contains("요청 구성"))
            {
                catalog::daemon_notice::USAGE_REQUEST
            } else if lower.contains("usage api")
                || lower.contains("사용량 api")
                || lower.starts_with("usage lookup")
            {
                catalog::daemon_notice::USAGE_INTERNAL
            } else {
                return None;
            }
        }
    };
    Some(key.in_language(lang).to_owned())
}

pub fn translate_daemon_notice_in(value: &str, lang: Language) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((reason, suffix)) = trimmed.rsplit_once(" — ")
        && is_last_value_suffix(suffix)
    {
        let reason_trimmed = reason.trim();
        let reason_msg = translate_daemon_notice_atom(reason_trimmed, lang)
            .or_else(|| {
                find_catalog_message(reason_trimmed).map(|k| k.in_language(lang).to_owned())
            })
            .unwrap_or_else(|| {
                if has_internal_diagnostic_marker(reason_trimmed) {
                    catalog::daemon_notice::USAGE_INTERNAL
                        .in_language(lang)
                        .to_owned()
                } else {
                    reason_trimmed.to_owned()
                }
            });
        return Some(format!(
            "{reason_msg} ({})",
            catalog::daemon_notice::USAGE_LAST_VALUE.in_language(lang),
        ));
    }
    if let Some(rest) = trimmed
        .strip_prefix("Tailscale HTTPS setup failed: ")
        .or_else(|| trimmed.strip_prefix("tailscale https setup failed: "))
    {
        let raw_detail = rest
            .split_once(". Check that Tailscale is running")
            .map_or(rest, |(head, _)| head)
            .trim();
        let prefix = catalog::daemon_notice::TAILSCALE_HTTPS_FAILED.in_language(lang);
        if raw_detail.is_empty() {
            return Some(prefix.to_owned());
        }
        let localized_detail =
            translate_daemon_notice_atom(raw_detail, lang).unwrap_or_else(|| raw_detail.to_owned());
        return Some(format!("{prefix}: {localized_detail}"));
    }
    if let Some(rest) = trimmed
        .strip_prefix("Tailscale Serve exited")
        .or_else(|| trimmed.strip_prefix("tailscale serve exited"))
        && let Some((_, detail)) = rest.split_once(": ")
        && !detail.trim().is_empty()
    {
        let prefix = catalog::daemon_notice::TAILSCALE_SERVE_STOPPED.in_language(lang);
        return Some(format!("{prefix}: {}", detail.trim()));
    }
    translate_daemon_notice_atom(trimmed, lang)
}

pub fn translate_daemon_notice(value: &str) -> Option<String> {
    translate_daemon_notice_in(value, language())
}

fn is_session_id_prefix(trimmed: &str) -> bool {
    trimmed
        .strip_prefix("Session ")
        .and_then(|rest| rest.split_once(':'))
        .is_some_and(|(id, _)| !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()))
}

fn try_sanitize_handoff_error_in(trimmed: &str, lang: Language) -> Option<String> {
    let lower = trimmed.to_ascii_lowercase();
    let key = if lower.contains("was retained") {
        catalog::settings::HANDOFF_RETAINED
    } else if is_session_id_prefix(trimmed)
        || lower.contains("could not resume")
        || lower.contains("could not retire")
    {
        catalog::settings::HANDOFF_PRESERVED
    } else if lower.contains("replacement session is unavailable")
        || lower.contains("selected account is unavailable")
        || lower.contains("original session preserved")
        || lower.contains("automatic resume cancelled")
        || lower.contains("unconfirmed replacement")
    {
        catalog::settings::HANDOFF_FAILED
    } else {
        return None;
    };
    Some(key.in_language(lang).to_owned())
}

pub fn sanitize_handoff_error_in(raw: &str, lang: Language) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(handoff) = try_sanitize_handoff_error_in(trimmed, lang) {
        return handoff;
    }
    if let Some(notice) = translate_daemon_notice_in(trimmed, lang) {
        return notice;
    }
    if let Some(key) = find_catalog_message(trimmed) {
        return key.in_language(lang).to_owned();
    }
    if has_internal_diagnostic_marker(trimmed) {
        return catalog::settings::HANDOFF_FAILED
            .in_language(lang)
            .to_owned();
    }
    trimmed.to_owned()
}

pub fn sanitize_handoff_error(raw: &str) -> String {
    sanitize_handoff_error_in(raw, language())
}

fn cached_notice_line_in(value: &str, lang: Language) -> String {
    let trimmed = value.trim();
    if let Some(notice) = translate_daemon_notice_in(trimmed, lang) {
        return notice;
    }
    if let Some(handoff) = try_sanitize_handoff_error_in(trimmed, lang) {
        return handoff;
    }
    if let Some(key) = find_catalog_message(trimmed) {
        return key.in_language(lang).to_owned();
    }
    if let Some((label, detail)) = trimmed.split_once(": ")
        && let Some(app) = label
            .strip_suffix(" 열기 실패")
            .or_else(|| label.strip_prefix("Failed to open "))
    {
        let clean_detail = translate_daemon_notice_in(detail, lang)
            .or_else(|| {
                has_internal_diagnostic_marker(detail)
                    .then(|| catalog::settings::IO_GENERIC.in_language(lang).to_owned())
            })
            .unwrap_or_else(|| detail.to_owned());
        return catalog::open_in::FAILED.format_in(lang, &[("app", app), ("error", &clean_detail)]);
    }
    let parts = trimmed
        .split_once(": ")
        .map(|(label, detail)| (label, detail, ": "))
        .into_iter()
        // 데몬 알림의 "<이유> — <상태>". 이유 안에도 줄표가 있을 수 있어 마지막에서 나눈다.
        .chain(
            trimmed
                .rsplit_once(" — ")
                .map(|(label, detail)| (label, detail, " — ")),
        );
    for (label, detail, separator) in parts {
        let label_msg = translate_daemon_notice_in(label, lang)
            .or_else(|| find_catalog_message(label).map(|k| k.in_language(lang).to_owned()));
        let detail_msg = translate_daemon_notice_in(detail, lang)
            .or_else(|| find_catalog_message(detail).map(|k| k.in_language(lang).to_owned()));
        if label_msg.is_some() || detail_msg.is_some() {
            if separator == " — " && is_last_value_suffix(detail) {
                return format!(
                    "{} ({})",
                    label_msg.as_deref().unwrap_or(label),
                    catalog::daemon_notice::USAGE_LAST_VALUE.in_language(lang),
                );
            }
            return format!(
                "{}{separator}{}",
                label_msg.as_deref().unwrap_or(label),
                detail_msg.as_deref().unwrap_or(detail),
            );
        }
    }
    if has_internal_diagnostic_marker(trimmed) {
        let fallback = if is_account_or_usage_error(&trimmed.to_ascii_lowercase(), trimmed) {
            catalog::settings::ACCOUNTS_ACTION_FAILED
        } else {
            catalog::settings::IO_GENERIC
        };
        return fallback.in_language(lang).to_owned();
    }
    trimmed.to_owned()
}

pub fn cached_notice_in(value: &str, lang: Language) -> String {
    if !value.contains('\n') {
        return cached_notice_line_in(value, lang);
    }
    value
        .split('\n')
        .map(|line| cached_notice_line_in(line, lang))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Resolve an app-owned cached notice again after a language change. Only complete
/// messages or catalog labels/details around `: ` are translated; error details and input
/// previews are copied verbatim. Do not use this for terminal output or user-authored content.
pub fn cached_notice(value: &str) -> String {
    cached_notice_in(value, language())
}

/// 설정 검색 색인(OWE-656) — 한·영 키워드는 UI 문구라 카탈로그에 둔다. 사용처: `settings/search.rs`.
pub const SETTINGS_SEARCH_INDEX: &[(crate::admin_tab::AdminTab, Message, &[&str])] = &[
    (
        crate::admin_tab::AdminTab::Appearance,
        catalog::settings::LANGUAGE,
        &["한국어", "영어", "korean", "english"],
    ),
    (
        crate::admin_tab::AdminTab::Appearance,
        catalog::settings::THEME,
        &["다크", "라이트", "외관", "dark", "light", "appearance"],
    ),
    (
        crate::admin_tab::AdminTab::Appearance,
        catalog::settings::ZOOM,
        &["확대", "축소", "크기", "scale"],
    ),
    (
        crate::admin_tab::AdminTab::Plugins,
        catalog::settings::PLUGINS_MASTER_TITLE,
        &[
            "플러그인",
            "커뮤니티",
            "테마",
            "번역",
            "언어팩",
            "단축키",
            "plugin",
            "plugins",
            "extension",
            "extensions",
            "language pack",
        ],
    ),
    (
        crate::admin_tab::AdminTab::Appearance,
        catalog::settings::TERMINAL_FONT,
        &[
            "글꼴",
            "폰트",
            "서체",
            "고정폭",
            "font",
            "typeface",
            "monospace",
            "menlo",
        ],
    ),
    (
        crate::admin_tab::AdminTab::Appearance,
        catalog::settings::FONT_SIZE,
        &["글꼴", "폰트", "글자", "font", "text size"],
    ),
    (
        crate::admin_tab::AdminTab::Appearance,
        catalog::settings::TERMINAL_FONT_WEIGHT,
        &["굵기", "weight", "font weight"],
    ),
    (
        crate::admin_tab::AdminTab::Appearance,
        catalog::settings::TERMINAL_FONT_WEIGHT_BOLD,
        &["굵기", "굵은", "bold weight", "font weight"],
    ),
    (
        crate::admin_tab::AdminTab::Appearance,
        catalog::settings::TERMINAL_LINE_HEIGHT,
        &["줄 높이", "행간", "line height", "leading"],
    ),
    (
        crate::admin_tab::AdminTab::Appearance,
        catalog::settings::TERMINAL_CELL_WIDTH,
        &["칸 너비", "자간", "cell width", "letter spacing"],
    ),
    (
        crate::admin_tab::AdminTab::Appearance,
        catalog::settings::TERMINAL_SCROLL_SPEED,
        &["스크롤", "휠", "scroll speed", "wheel"],
    ),
    (
        crate::admin_tab::AdminTab::Appearance,
        catalog::settings::TERMINAL_FONT_LIGATURES,
        &["합자", "리가처", "ligature", "ligatures", "calt"],
    ),
    (
        crate::admin_tab::AdminTab::Appearance,
        catalog::settings::WINDOW_STYLE,
        &[
            "글래스",
            "글라스",
            "유리",
            "클래식",
            "단색",
            "창 스타일",
            "glass",
            "classic",
            "solid",
            "apple",
            "liquid",
            "vibrancy",
        ],
    ),
    (
        crate::admin_tab::AdminTab::Appearance,
        catalog::settings::WINDOW_BLUR,
        &["흐림", "블러", "blur", "vibrancy", "translucent"],
    ),
    (
        crate::admin_tab::AdminTab::Appearance,
        catalog::settings::UNFOCUSED_PANE_VEIL,
        &["가림막", "비활성", "veil", "dim", "unfocused pane"],
    ),
    (
        crate::admin_tab::AdminTab::Appearance,
        catalog::settings::REMOTE_PREDICTIVE_ECHO,
        &[
            "예측",
            "에코",
            "로컬 에코",
            "원격",
            "지연",
            "mosh",
            "predict",
            "predictive",
            "local echo",
            "latency",
        ],
    ),
    (
        crate::admin_tab::AdminTab::Appearance,
        catalog::settings::REMOTE_PREDICTIVE_ECHO_STYLE,
        &[
            "예측",
            "에코",
            "밑줄",
            "흐리게",
            "predict",
            "underline",
            "dim",
            "echo style",
        ],
    ),
    (
        crate::admin_tab::AdminTab::System,
        catalog::settings::NOTIFICATIONS,
        &[
            "배지", "dock", "badge", "notify", "입력", "input", "승인", "완료", "done", "벨",
            "bell",
        ],
    ),
    (
        crate::admin_tab::AdminTab::System,
        catalog::settings::ALERT_SOUND,
        &["소리", "sound"],
    ),
    (
        crate::admin_tab::AdminTab::System,
        catalog::settings::KEEP_AWAKE,
        &["잠자기", "슬립", "sleep", "caffeinate"],
    ),
    (
        crate::admin_tab::AdminTab::System,
        catalog::settings::FILES_TITLE,
        &[
            "settings.toml",
            "커서",
            "cursor",
            "깜박임",
            "blink",
            "투명",
            "opacity",
            "옵션",
            "option",
            "meta",
            "복사",
            "copy",
            "에디터",
            "editor",
        ],
    ),
    (
        crate::admin_tab::AdminTab::Updates,
        catalog::settings::UPDATES_TITLE,
        &[
            "업데이트",
            "버전",
            "릴리스",
            "변경 사항",
            "update",
            "version",
            "release",
            "what's new",
            "changelog",
        ],
    ),
    (
        crate::admin_tab::AdminTab::Updates,
        catalog::settings::UPDATES_AUTO_RESTART,
        &["자동 재시작", "업데이트", "auto restart", "relaunch"],
    ),
    (
        crate::admin_tab::AdminTab::Accounts,
        catalog::settings::ACCOUNTS_SUBHEADER,
        &["로그인", "사용량", "login", "usage", "provider"],
    ),
    (
        crate::admin_tab::AdminTab::Agents,
        catalog::settings::DEFAULT_AGENT_TITLE,
        &[
            "claude",
            "codex",
            "agy",
            "antigravity",
            "cursor",
            "opencode",
        ],
    ),
    (
        crate::admin_tab::AdminTab::Appearance,
        catalog::settings::DEFAULT_VIEW_MODE_TITLE,
        &[
            "채팅 ui",
            "chat ui",
            "기본 보기",
            "기본 모드",
            "화면 모드",
            "채팅",
            "터미널",
            "대화",
            "default mode",
            "view mode",
            "chat",
            "terminal",
            "hybrid chat",
        ],
    ),
    (
        crate::admin_tab::AdminTab::Agents,
        catalog::settings::CHAT_AUTO_CONTINUE_TITLE,
        &[
            "자동 재개",
            "한도",
            "리셋",
            "auto continue",
            "rate limit",
            "reset",
        ],
    ),
    (
        crate::admin_tab::AdminTab::Agents,
        catalog::settings::RESUME_WORK_ON_RESTART_TITLE,
        &[
            "재시작",
            "작업 재개",
            "워커 복구",
            "resume work",
            "restart",
            "worker recovery",
        ],
    ),
    (
        crate::admin_tab::AdminTab::Agents,
        catalog::settings::PROMPT_CACHE_TIMER_TITLE,
        &[
            "캐시",
            "타이머",
            "프롬프트 캐시",
            "prompt cache",
            "cache timer",
            "ttl",
        ],
    ),
    (
        crate::admin_tab::AdminTab::Agents,
        catalog::settings::BOT_QUEUE_FOLLOW_UPS_TITLE,
        &[
            "봇",
            "후속",
            "대기열",
            "즉시 반영",
            "queue follow-ups",
            "steer",
            "bot follow ups",
        ],
    ),
    (
        crate::admin_tab::AdminTab::Agents,
        catalog::settings::YOLO_TITLE,
        &["권한", "자동 승인", "yolo", "permission"],
    ),
    (
        crate::admin_tab::AdminTab::Agents,
        catalog::settings::WORKSPACE_TRUST_PRESET,
        &[
            "신뢰",
            "프리셋",
            "워크스페이스",
            "trust",
            "preset",
            "workspace",
        ],
    ),
    (
        crate::admin_tab::AdminTab::Agents,
        catalog::settings::AGENT_ARGS,
        &["인자", "args", "arguments"],
    ),
    (
        crate::admin_tab::AdminTab::Agents,
        catalog::settings::AGENT_ENV,
        &["환경변수", "env", "environment"],
    ),
    (
        crate::admin_tab::AdminTab::Agents,
        catalog::settings::AUTO_SETUP_ALL_TITLE,
        &[
            "자동 설정",
            "원클릭",
            "스킬",
            "훅",
            "auto setup",
            "one click",
            "skill",
            "hook",
        ],
    ),
    (
        crate::admin_tab::AdminTab::Agents,
        catalog::settings::AGENT_HOOKS_TITLE,
        &["훅", "상태 감지", "hook", "status"],
    ),
    (
        crate::admin_tab::AdminTab::Machines,
        catalog::settings::TAB_REMOTE_KRILL,
        &[
            "초대",
            "페어링",
            "다른 컴퓨터",
            "원격 컴퓨터",
            "다른 기기",
            "접속 허용",
            "invite",
            "pair",
            "computer",
            "device",
            "p2p",
        ],
    ),
    (
        crate::admin_tab::AdminTab::Machines,
        catalog::settings::SSH_TITLE,
        &[
            "원격",
            "호스트",
            "ssh",
            "remote",
            "host",
            "tailscale",
            "테일스케일",
            "머신",
            "machine",
        ],
    ),
    (
        crate::admin_tab::AdminTab::Mobile,
        catalog::mobile::SHOW_MOBILE_BUTTON,
        &[
            "사이드바",
            "숨기기",
            "표시",
            "버튼",
            "바로가기",
            "모바일",
            "sidebar",
            "hide",
            "show",
            "button",
            "shortcut",
            "mobile",
        ],
    ),
    (
        crate::admin_tab::AdminTab::Mobile,
        catalog::mobile::PAIR_SECTION,
        &[
            "스마트폰",
            "휴대폰",
            "모바일",
            "qr",
            "페어링",
            "phone",
            "mobile",
            "ios",
            "android",
            "pairing",
        ],
    ),
    (
        crate::admin_tab::AdminTab::Mobile,
        catalog::mobile::PAGE_TAILSCALE,
        &["tailscale", "테일스케일", "vpn", "사설망"],
    ),
    (
        crate::admin_tab::AdminTab::Mobile,
        catalog::mobile::PAGE_TUNNEL,
        &["릴레이", "구글", "relay", "google", "tunnel", "터널"],
    ),
    (
        crate::admin_tab::AdminTab::Voice,
        catalog::settings::TAB_VOICE,
        &[
            "음성",
            "마이크",
            "받아쓰기",
            "pipito",
            "피피토",
            "voice",
            "dictation",
            "vocab",
            "단어장",
            "refine",
            "다듬기",
        ],
    ),
    (
        crate::admin_tab::AdminTab::Project,
        catalog::settings::SCHEDULES_TITLE,
        &[
            "스케줄",
            "크론",
            "자동화",
            "precheck",
            "schedule",
            "cron",
            "isolate",
        ],
    ),
    (
        crate::admin_tab::AdminTab::Project,
        catalog::settings::SYMLINKS_TITLE,
        &[
            "심볼릭 링크",
            "심링크",
            "워크트리",
            "symlink",
            "symlinks",
            ".env",
            "sharedDirectories",
        ],
    ),
    (
        crate::admin_tab::AdminTab::Project,
        catalog::settings::HOOKS_TITLE,
        &[
            "훅",
            "스크립트",
            "아카이브",
            "setup",
            "archive",
            "hook",
            "orca.yaml",
        ],
    ),
    (
        crate::admin_tab::AdminTab::QuickCommands,
        catalog::settings::TAB_QUICK_COMMANDS,
        &[
            "빠른 명령",
            "단축 명령",
            "스니펫",
            "quick command",
            "quick commands",
            "snippet",
        ],
    ),
    (
        crate::admin_tab::AdminTab::Shortcuts,
        catalog::settings::TAB_SHORTCUTS,
        &["단축키", "키 바인딩", "shortcut", "keybinding", "keys.toml"],
    ),
    (
        crate::admin_tab::AdminTab::System,
        catalog::settings::RESOURCES_TITLE,
        &["개인정보", "privacy"],
    ),
    (
        crate::admin_tab::AdminTab::System,
        catalog::settings::RECORDING_TITLE,
        &["기록", "히스토리", "history", "recording"],
    ),
    (
        crate::admin_tab::AdminTab::System,
        catalog::settings::ERROR_REPORTS_TITLE,
        &[
            "오류 보고",
            "크래시",
            "개인정보",
            "error reporting",
            "crash",
            "privacy",
        ],
    ),
    (
        crate::admin_tab::AdminTab::Disk,
        catalog::settings::SPACE_TITLE,
        &[
            "용량",
            "디스크",
            "클린업",
            "워크트리",
            "space",
            "disk",
            "cleanup",
            "worktree cleanup",
            "target",
            "node_modules",
        ],
    ),
    (
        crate::admin_tab::AdminTab::Disk,
        catalog::settings::CLEANUP_POLICY_KEEP_WHEN,
        &[
            "자동 정리",
            "로컬 파일",
            "보호",
            "keep when",
            "ignored files",
            "cleanup policy",
        ],
    ),
    (
        crate::admin_tab::AdminTab::Disk,
        catalog::settings::CLEANUP_POLICY_MERGED,
        &["병합", "머지", "merged", "cleanup policy"],
    ),
    (
        crate::admin_tab::AdminTab::Disk,
        catalog::settings::CLEANUP_POLICY_UNCHANGED,
        &["변경 없는", "unchanged", "cleanup policy"],
    ),
    (
        crate::admin_tab::AdminTab::Disk,
        catalog::settings::CLEANUP_POLICY_INACTIVE,
        &["비활성", "보관", "inactive", "archive", "cleanup policy"],
    ),
    (
        crate::admin_tab::AdminTab::Disk,
        catalog::settings::CLEANUP_POLICY_WORKERS,
        &[
            "워커",
            "오케스트레이션",
            "orchestration workers",
            "cleanup policy",
        ],
    ),
    (
        crate::admin_tab::AdminTab::Feedback,
        catalog::settings::TAB_FEEDBACK,
        &[
            "피드백",
            "의견",
            "버그",
            "제보",
            "문의",
            "feedback",
            "bug",
            "report",
        ],
    ),
    (
        crate::admin_tab::AdminTab::Install,
        catalog::settings::INSTALL_ALIAS_TITLE,
        &[
            "에일리어스",
            "별칭",
            "단축 명령어",
            "yolo",
            "alias",
            "aliases",
        ],
    ),
    (
        crate::admin_tab::AdminTab::Install,
        catalog::settings::TAB_INSTALL,
        &[
            "설치",
            "원클릭",
            "프론티어",
            "노드",
            "깃",
            "브루",
            "install",
            "setup",
            "claude",
            "codex",
            "agy",
            "git",
            "node",
            "nodejs",
            "npm",
            "gh",
            "homebrew",
            "brew",
            "winget",
            "uv",
            "bun",
            "pnpm",
        ],
    ),
];

/// Formats a structured [`krill_proto::bots::BotSessionRefusal`] in Korean from the reader's
/// perspective, routing any embedded English `detail` through [`cached_notice_in`].
#[must_use]
pub fn format_bot_refusal_ko(
    refusal: &krill_proto::bots::BotSessionRefusal,
    host_name: Option<&str>,
) -> String {
    use krill_proto::bots::{BotRefusalCode, bot_agent_display_name};

    let agent = refusal
        .agent
        .as_deref()
        .map_or_else(|| "에이전트".to_owned(), bot_agent_display_name);
    let on_host = host_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|h| format!("{h}의 "))
        .unwrap_or_default();
    let on_host_loc = host_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|h| format!("{h}에 "))
        .unwrap_or_default();
    let detail_ko = refusal
        .detail
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|d| cached_notice_in(d, Language::Ko));
    match refusal.code {
        BotRefusalCode::CliTooOld => match (&refusal.installed_version, &refusal.minimum_version) {
            (Some(installed), Some(min)) => {
                format!(
                    "{on_host}{agent} CLI 버전이 {installed}입니다. 채팅을 시작하려면 {min} 이상이 필요합니다."
                )
            }
            (_, Some(min)) => {
                format!(
                    "{on_host}{agent} CLI가 너무 오래되었습니다. 채팅을 시작하려면 {min} 이상이 필요합니다."
                )
            }
            _ => format!("{on_host}{agent} CLI 버전이 채팅 지원 기준보다 오래되었습니다."),
        },
        BotRefusalCode::CliNotInstalled => {
            format!("{on_host_loc}{agent} CLI가 설치되어 있지 않습니다.")
        }
        BotRefusalCode::BotPaused => match refusal
            .detail
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(name) => {
                format!("'{name}' 봇이 일시정지되었습니다. 재개한 뒤 채팅을 시작하세요.")
            }
            None => "봇이 일시정지되었습니다. 재개한 뒤 채팅을 시작하세요.".to_owned(),
        },
        BotRefusalCode::UnknownAgent => {
            format!("{on_host_loc}'{agent}' 에이전트를 사용할 수 없습니다.")
        }
        BotRefusalCode::InvalidLaunchConfig => match detail_ko {
            Some(detail) => format!("{agent} 채팅을 시작할 수 없습니다: {detail}"),
            None => format!("{agent} 실행 설정이 올바르지 않습니다."),
        },
        BotRefusalCode::HostUnsupported => match detail_ko {
            Some(detail) => detail,
            None => format!("{on_host_loc}채팅을 지원하지 않습니다."),
        },
        BotRefusalCode::AuthRequired => {
            format!("채팅을 시작하려면 {on_host_loc}{agent}에 로그인해야 합니다.")
        }
        BotRefusalCode::QuotaExceeded => match detail_ko {
            Some(detail) => format!("{agent} 사용량 한도에 도달했습니다: {detail}"),
            None => format!("{agent} 사용량 한도에 도달했습니다."),
        },
        BotRefusalCode::SpawnFailed => match detail_ko {
            Some(detail) => {
                format!("{on_host_loc}{agent} 채팅을 시작하지 못했습니다: {detail}")
            }
            None => format!("{on_host_loc}{agent} 채팅을 시작하지 못했습니다."),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::catalog;

    /// UI/UX 다듬기 회귀: 새로 넣은 키가 에이전트명·개수를 치환한다.
    #[test]
    fn inserted_keys_format_their_args() {
        let handoff = catalog::shell::HANDOFF_SENT.format(&[("agent", "codex")]);
        assert!(handoff.contains("codex"), "{handoff}");
        let dirty = catalog::sidebar::DIRTY_COUNT.format(&[("n", "3")]);
        assert!(dirty.contains('3'), "{dirty}");
        assert!(!catalog::sidebar::EMPTY.get().is_empty());
    }

    /// OWE-899: 글꼴 폴백 경고가 지정값·대체값을 모두 밝힌다.
    #[test]
    fn terminal_font_fallback_names_both_fonts() {
        let msg = catalog::settings::TERMINAL_FONT_FALLBACK
            .format(&[("requested", "SF Mono"), ("effective", "Menlo")]);
        assert!(msg.contains("SF Mono"), "{msg}");
        assert!(msg.contains("Menlo"), "{msg}");
        assert!(
            catalog::settings::TERMINAL_FONT_FALLBACK
                .in_language(super::Language::En)
                .contains("{requested}")
        );
    }

    #[test]
    fn window_terminology_unified_to_chang() {
        use super::Language::Ko;
        assert_eq!(catalog::settings::SC_NEW_WINDOW.in_language(Ko), "새 창");
        assert_eq!(
            catalog::settings::SC_NEW_WINDOW.in_language(Ko),
            catalog::general::NEW_WINDOW.in_language(Ko)
        );
        assert_eq!(
            catalog::settings::SC_CLOSE_WINDOW.in_language(Ko),
            "창 닫기"
        );
        assert_eq!(
            catalog::settings::SC_CLOSE_WINDOW.in_language(Ko),
            catalog::general::CLOSE_WINDOW.in_language(Ko)
        );
        assert_eq!(catalog::general::WINDOW_MENU.in_language(Ko), "창");
        assert_eq!(catalog::settings::SC_CLOSE_PANE.in_language(Ko), "칸 닫기");
        for m in super::ALL.iter().chain(super::link_ui::ALL.iter()) {
            assert!(
                !m.in_language(Ko).contains("윈도우"),
                "{} still contains '윈도우': {}",
                m.id,
                m.in_language(Ko)
            );
        }
    }

    #[test]
    fn daemon_notice_and_handoff_sanitization_covers_ko_and_en() {
        use super::{
            Language::{En, Ko},
            cached_notice, cached_notice_in, sanitize_handoff_error, sanitize_handoff_error_in,
        };

        for lang in [Ko, En] {
            let msg_401 = cached_notice_in(
                "Usage API rejected the sign-in (HTTP 401). Check the account login",
                lang,
            );
            assert_eq!(
                msg_401,
                catalog::daemon_notice::USAGE_HTTP_401.in_language(lang)
            );
            assert!(!msg_401.contains("401") && !msg_401.contains("Usage API"));

            let msg_403 = cached_notice_in("Usage API denied access (HTTP 403)", lang);
            assert_eq!(
                msg_403,
                catalog::daemon_notice::USAGE_HTTP_403.in_language(lang)
            );
            assert_eq!(
                cached_notice_in("  usage API returned HTTP 403  ", lang),
                catalog::daemon_notice::USAGE_HTTP_403.in_language(lang)
            );

            let msg_500 = cached_notice_in("Usage API error (HTTP 500)", lang);
            assert_eq!(
                msg_500,
                catalog::daemon_notice::USAGE_INTERNAL.in_language(lang)
            );
            assert!(!msg_500.contains("500") && !msg_500.contains("HTTP"));

            let msg_429_last =
                cached_notice_in("Usage API rate limited (429) — last successful value", lang);
            assert_eq!(
                msg_429_last,
                format!(
                    "{} ({})",
                    catalog::daemon_notice::USAGE_RATE_LIMITED.in_language(lang),
                    catalog::daemon_notice::USAGE_LAST_VALUE.in_language(lang),
                )
            );
            assert!(!msg_429_last.contains('—') && !msg_429_last.contains("429"));

            let resume_err = sanitize_handoff_error_in(
                "Session 41205: could not resume with selected account (exit 1); original session preserved",
                lang,
            );
            assert_eq!(
                resume_err,
                catalog::settings::HANDOFF_PRESERVED.in_language(lang)
            );
            assert!(!resume_err.contains("41205"));
            assert_eq!(
                cached_notice_in(
                    "Session 41205: could not resume with selected account",
                    lang
                ),
                catalog::settings::HANDOFF_PRESERVED.in_language(lang)
            );

            let retained = sanitize_handoff_error_in("replacement 99 was retained", lang);
            assert_eq!(
                retained,
                catalog::settings::HANDOFF_RETAINED.in_language(lang)
            );
            assert!(!retained.contains("99"));

            let unavailable = sanitize_handoff_error_in(
                "Replacement session is unavailable; original session preserved",
                lang,
            );
            assert_eq!(
                unavailable,
                catalog::settings::HANDOFF_FAILED.in_language(lang)
            );

            let selected_unavail = sanitize_handoff_error_in(
                "Selected account is unavailable; original session preserved",
                lang,
            );
            assert_eq!(
                selected_unavail,
                catalog::settings::HANDOFF_FAILED.in_language(lang)
            );

            let retire = sanitize_handoff_error_in(
                "Could not retire original session (busy); original session preserved",
                lang,
            );
            assert_eq!(
                retire,
                catalog::settings::HANDOFF_PRESERVED.in_language(lang)
            );

            assert_eq!(
                cached_notice_in("Custom calm notice", lang),
                "Custom calm notice"
            );
        }

        // Also check active-language entry points do not leak raw diagnostics.
        assert!(!cached_notice("Usage API error (HTTP 500)").contains("HTTP"));
        assert!(!sanitize_handoff_error("Session 41205: could not resume").contains("41205"));
    }
}

/// 기기 페어링 화면(MK-133b, OWE-669) 다국어 문구 카탈로그.
/// 비개발자용 문구 원칙에 따라 IP·포트·SSH·키 같은 기술 용어를 쓰지 않는다.
pub mod link_ui {
    use super::Message;

    macro_rules! link_ui_catalog {
        ($($key:ident => ($ko:expr, $en:expr)),* $(,)?) => {
            $(pub const $key: Message = Message {
                id: concat!("link_ui.", stringify!($key)),
                ko: $ko,
                en: $en,
            };)*
            pub const ALL: &[Message] = &[$($key),*];
        };
    }

    link_ui_catalog! {
        SERVER_TITLE => ("이 컴퓨터에 다른 기기 접속 허용", "Allow other devices to connect to this computer"),
        SERVER_DESC_ON => ("켜져 있습니다. 초대한 내 다른 컴퓨터에서만 이 컴퓨터의 작업 화면에 연결할 수 있습니다.", "Enabled. Only other computers you invite can connect to this computer."),
        SERVER_DESC_OFF => ("이 컴퓨터로 들어오는 연결을 허용하지 않습니다. 다른 컴퓨터에 연결하는 기능은 계속 사용할 수 있습니다.", "When off, incoming access is disabled. You can still connect to other computers."),
        SERVER_OFF_NOTICE => ("현재 접속 허용이 꺼져 있습니다. 초대하려면 스위치를 켜 주세요.", "Incoming access is off. Turn it on to create an invite."),
        TOGGLE_ON => ("켜짐", "On"),
        TOGGLE_OFF => ("꺼짐", "Off"),
        ENABLE_BUTTON => ("켜기", "Turn on"),
        DISABLE_BUTTON => ("끄기", "Turn off"),
        CREATE_INVITE => ("초대 링크 만들기", "Create invite link"),
        RECREATE_INVITE => ("새로 만들기", "Create new link"),
        INVITE_HEADING => ("1회용 초대 링크", "One-time invite link"),
        INVITE_GUIDE => ("아래 링크를 복사하거나 QR 코드를 다른 컴퓨터에서 스캔해 연결하세요.", "Copy the link below or scan the QR code from your other computer to connect."),
        COPY_LINK => ("링크 복사", "Copy link"),
        COPIED_LINK => ("복사됨", "Copied"),
        EXPIRES_IN_MS => ("남은 유효 시간: {m}분 {s}초", "Expires in {m}m {s}s"),
        EXPIRES_IN_S => ("남은 유효 시간: {s}초", "Expires in {s}s"),
        INVITE_EXPIRED => ("초대 링크의 유효 시간이 지났습니다. 새로 만들어 주세요.", "This invite link has expired. Please create a new one."),
        DEVICES_TITLE => ("이 컴퓨터에 접근 가능한 기기", "Devices allowed to access this computer"),
        HUB_SUMMARY_ON => ("허용 중, 기기 {count}대", "Allowed, {count} devices"),
        HUB_SUMMARY_OFF => ("꺼짐, 들어오는 연결 없음", "Off, no incoming connections"),
        ROUTE_SUMMARY => ("초대 링크로 연결", "Connected via invite link"),
        REMOTE_DISCONNECT_DETAIL => ("이 컴퓨터의 연결 목록에서 제거합니다. 원격 세션은 계속 실행되며, 다시 연결하려면 초대 링크가 필요합니다.", "Remove this connection from this computer. Remote sessions keep running. An invite link is needed to reconnect."),
        DEVICES_EMPTY => ("이 컴퓨터에 접근을 허용한 기기가 없습니다. 위의 초대 링크로 다른 컴퓨터를 연결하면 여기에 표시됩니다.", "No devices are allowed to access this computer yet. Share an invite link above to allow one."),
        DEVICE_META => ("추가: {added} · 마지막 접속: {last_seen}", "Added: {added} · Last seen: {last_seen}"),
        TIME_JUST_NOW => ("방금 전", "Just now"),
        TIME_MINUTES_AGO => ("{m}분 전", "{m}m ago"),
        TIME_HOURS_AGO => ("{h}시간 전", "{h}h ago"),
        TIME_DAYS_AGO => ("{d}일 전", "{d}d ago"),
        LAST_SEEN_NEVER => ("접속 기록 제공 안 됨", "History unavailable"),
        REVOKE_BUTTON => ("연결 끊기", "Disconnect"),
        RENAME_HOST_BUTTON => ("이름 바꾸기", "Rename"),
        UPDATE_HOST_BUTTON => ("업데이트", "Update"),
        UPDATE_HOST_STARTED => ("업데이트를 요청했습니다. 상대 컴퓨터의 Krill이 새 버전으로 다시 시작됩니다.", "Update requested. Krill on the other computer will restart on the new version."),
        RENAME_HOST_SAVE => ("저장", "Save"),
        RENAME_HOST_CANCEL => ("취소", "Cancel"),
        REVOKE_CONFIRM_TITLE => ("'{name}' 기기의 연결을 끊을까요?", "Disconnect '{name}'?"),
        REVOKE_CONFIRM_DETAIL => ("연결을 끊으면 이 기기에서는 더 이상 이 컴퓨터의 작업 화면을 볼 수 없습니다. 다시 연결하려면 새 초대 링크가 필요합니다.", "Once disconnected, this device can no longer view sessions on this computer. A new invite link will be required to reconnect."),
        REVOKE_CONFIRM_YES => ("연결 끊기", "Disconnect"),
        REVOKE_CONFIRM_AGAIN => ("다시 눌러 연결 끊기", "Click again to disconnect"),
        REVOKE_CONFIRM_CANCEL => ("취소", "Cancel"),
        CLIENT_TITLE => ("다른 컴퓨터 추가", "Add another computer"),
        CLIENT_DESC => ("다른 컴퓨터에서 만든 초대 링크를 붙여넣어 연결하세요.", "Paste an invite link created on another computer to connect."),
        PAIRING_TITLE => ("다른 컴퓨터 연결", "Connect another computer"),
        CLIENT_CLEAR => ("지우기", "Clear"),
        LINK_LABEL => ("초대 링크", "Invite link"),
        LINK_PLACEHOLDER => ("krill://pair?... 링크를 붙여넣으세요", "Paste krill://pair?... link here"),
        PASTE_BUTTON => ("붙여넣기", "Paste"),
        CLIPBOARD_FOUND => ("클립보드에 초대 링크가 있습니다", "Invite link found in clipboard"),
        CLIPBOARD_AUTO_FILL => ("클립보드 링크 자동 채움", "Fill from clipboard"),
        HOST_NAME_LABEL => ("연결할 컴퓨터 이름 (이 컴퓨터에서 보일 이름)", "Name for the other computer (shown on this computer)"),
        HOST_NAME_PLACEHOLDER => ("비워 두면 상대 컴퓨터가 알려준 이름을 씁니다", "Leave empty to use the other computer’s own name"),
        DEVICE_NAME_LABEL => ("이 컴퓨터 이름 (상대 컴퓨터에서 보일 이름)", "This computer’s name (shown on the other computer)"),
        DEVICE_NAME_PLACEHOLDER => ("예: 내 노트북", "e.g. My laptop"),
        DEFAULT_DEVICE_NAME => ("내 컴퓨터", "My computer"),
        USER_MAC_NAME => ("{user}의 컴퓨터", "{user}’s computer"),
        CONNECT_BUTTON => ("연결", "Connect"),
        CLOSE_BUTTON => ("닫기", "Close"),
        STATUS_CONNECTING => ("연결 중… 상대 컴퓨터와 페어링을 진행하고 있습니다.", "Connecting… Pairing with the other computer."),
        STATUS_PAIRED => ("페어링 완료! '{name}' 기기와 연결되었습니다.", "Pairing complete! Connected to '{name}'."),
        STATUS_FAILED_PREFIX => ("연결 실패: {reason}", "Connection failed: {reason}"),
        ERR_EXPIRED_LINK => ("만료된 링크입니다. 상대 컴퓨터에서 초대 링크를 새로 만들어 다시 시도해 주세요.", "This invite link has expired. Create a new link on the other computer and try again."),
        ERR_ALREADY_USED_LINK => ("이미 쓴 링크입니다. 초대 링크는 한 번만 사용할 수 있으니 새로 만들어 주세요.", "This invite link was already used. Each link works once; please create a new one."),
        ERR_REMOTE_MAC_OFFLINE => ("상대 컴퓨터가 꺼져 있거나 접속 허용이 꺼져 있습니다. 상대 컴퓨터를 확인한 뒤 다시 시도해 주세요.", "The other computer is turned off or has remote access disabled. Check the other computer and try again."),
        ERR_NO_INTERNET => ("인터넷 연결이 없습니다. Wi-Fi나 네트워크 상태를 확인한 뒤 다시 시도해 주세요.", "No internet connection. Check your Wi-Fi or network connection and try again."),
        ERR_SERVER_CHANGE => ("접속 허용 설정을 바꾸지 못했습니다. 잠시 후 다시 시도해 주세요.", "Could not change access settings. Please try again."),
        ERR_SERVER_NOT_READY => ("이 컴퓨터의 접속 허용을 켜고 준비가 끝난 뒤 초대 링크를 만들어 주세요.", "Turn on access to this computer and wait until it is ready before creating an invite."),
        ERR_UNAVAILABLE => ("연결을 완료하지 못했습니다. 상대 컴퓨터와 네트워크를 확인한 뒤 다시 시도해 주세요.", "Could not connect. Check the other computer and your network, then try again."),
        ERR_UPDATE => ("원격 컴퓨터를 업데이트하지 못했습니다. 상대 컴퓨터에 Krill이 설치돼 있는지 확인해 주세요.", "Could not update the remote computer. Check that Krill is installed there."),
        ERR_UPDATE_UNSUPPORTED => ("상대 컴퓨터의 Krill이 원격 업데이트를 지원하지 않습니다. 그 컴퓨터에서 직접 업데이트해 주세요.", "Krill on the other computer does not support remote updates. Update it there directly."),
        ERR_DISCONNECT => ("연결을 해제하지 못했습니다. 잠시 후 다시 시도해 주세요.", "Could not disconnect. Please try again."),
        ERR_RATE_LIMITED => ("시도가 너무 많습니다. 잠시 기다린 뒤 다시 연결해 주세요.", "Too many attempts. Wait a moment and try again."),
        ERR_QR => ("QR 코드를 만들지 못했습니다. 초대 링크를 새로 만들어 주세요.", "Could not create the QR code. Please create a new invite."),
        ERR_REVOKED => ("이 컴퓨터의 접속 권한이 해제됐습니다. 다시 초대받아 주세요.", "This computer’s access has been revoked. Please ask for a new invite."),
        ROUTE_DIRECT => ("직접 연결", "Direct"),
        ROUTE_RELAY => ("중계 연결", "Relay"),
        RTT => ("응답 {ms}ms", "RTT {ms}ms"),
        ERR_INVALID_LINK => ("올바른 초대 링크 형식이 아닙니다. 상대 컴퓨터에서 복사한 초대 링크(krill://pair?...)를 붙여넣어 주세요.", "Not a valid invite link. Paste the krill://pair?... link copied from the other computer."),
        NEARBY_TITLE => ("근처 컴퓨터 (같은 Wi-Fi)", "Nearby computers (Same Wi-Fi)"),
        NEARBY_REFRESH => ("다시 찾기", "Refresh"),
        NEARBY_EMPTY => ("근처 컴퓨터 자동 찾기는 아직 지원하지 않습니다. 초대 링크로 연결해 주세요.", "Nearby discovery is not available yet. Please use an invite link."),
        NEARBY_SELECT => ("선택", "Select"),
        NEARBY_CONNECT => ("연결", "Connect"),
        DEMO_DEVICE_AIR => ("내 노트북", "My laptop"),
        DEMO_DEVICE_STUDIO => ("작업실 데스크톱", "Studio desktop"),
        DEMO_NEARBY_HOME => ("집 컴퓨터", "Home computer"),
        DEMO_NEARBY_IMAC => ("거실 컴퓨터", "Living Room computer"),
    }
}

/// Orca `#47241`: Korean translations for all 24 built-in bot templates (commit `510b0f63`).
#[derive(Debug, Clone, Copy)]
pub struct BotTemplateKo {
    pub name: &'static str,
    pub description: &'static str,
    pub first_chat: &'static str,
    pub watches: &'static str,
    pub does: &'static str,
    pub reports: &'static str,
    pub needs_setup: Option<&'static str>,
    pub examples: [&'static str; 2],
}

#[expect(
    clippy::too_many_lines,
    reason = "static Korean localization table for all 24 built-in bot templates"
)]
#[must_use]
pub fn bot_template_ko(id: &str) -> Option<BotTemplateKo> {
    Some(match id {
        "pr-review" => BotTemplateKo {
            name: "PR 리뷰",
            description: "리뷰를 요청받은 PR을 살펴보고 위험한 변경을 정리합니다.",
            first_chat: "어떤 저장소를 볼지 물어본 뒤, 내 리뷰를 기다리는 열린 PR을 리뷰하고 결과를 파일과 줄 번호와 함께 이 채팅에 올립니다. 허락하기 전에는 GitHub에 댓글을 달지 않습니다.",
            watches: "선택한 저장소에서 내 리뷰를 기다리는 PR",
            does: "PR을 하나씩 검토해 위험한 변경과 빠진 테스트를 파일과 줄 번호와 함께 정리합니다.",
            reports: "이 채팅에서, 리뷰가 요청될 때",
            needs_setup: None,
            examples: [
                "#4121: 재시도 카운터가 초기화되지 않아 두 번째 장애부터는 재시도가 멈춥니다.",
                "새 타임아웃 경로를 다루는 테스트가 없습니다.",
            ],
        },
        "bug-investigation" => BotTemplateKo {
            name: "버그 조사",
            description: "제보된 버그를 재현하고 원인 위치를 찾습니다.",
            first_chat: "버그 리포트나 이슈 링크를 건네 주세요. 새 워크스페이스에서 에이전트를 시작해 재현 방법을 기록한 뒤 원인을 보고합니다. 수정은 동의한 뒤에만 작성합니다.",
            watches: "건네 주신 버그 리포트와 내게 할당된 Linear 이슈",
            does: "새 워크스페이스에서 버그를 재현하고, 시작 지점을 찾아 수정안을 제안합니다.",
            reports: "이 채팅에서, 재현과 원인을 찾았을 때",
            needs_setup: None,
            examples: [
                "Windows에서 KRL-640을 재현했습니다. 줄바꿈 없이 끝나는 텍스트를 붙여넣으면 마지막 줄이 사라집니다.",
                "원인: 붙여넣기 종료 마커가 마지막 청크보다 먼저 전송됩니다. 수정을 시작할까요?",
            ],
        },
        "dependency-updates" => BotTemplateKo {
            name: "의존성 업데이트",
            description: "오래되었거나 취약한 패키지를 확인하고 업그레이드를 제안합니다.",
            first_chat: "선택한 저장소의 오래되었거나 취약한 패키지를 긴급한 순서대로 정리합니다. 동의하면 에이전트가 그룹별로 PR을 하나씩 엽니다.",
            watches: "선택한 저장소의 패키지",
            does: "보안 권고와 오래된 패키지를 긴급한 순서로 정리하고, 동의하면 그룹별로 PR 하나씩 업그레이드합니다.",
            reports: "이 채팅에서, 매주 월요일 오전 9시",
            needs_setup: None,
            examples: [
                "권고 1건: http-client 6.19에 심각도 높음 취약점이 있으며 6.21에서 수정되었습니다.",
                "마이너 업그레이드 4건은 PR 하나로 묶어 올릴 수 있습니다.",
            ],
        },
        "unreviewed-work" => BotTemplateKo {
            name: "검토 안 된 에이전트 작업",
            description: "아직 아무도 보지 않은 에이전트 작업 결과를 매일 정리한 목록입니다.",
            first_chat: "에이전트가 변경을 마쳤지만 검토하지 않았거나 PR로 만들지 않은 워크스페이스를 정리합니다. 에이전트가 내 응답을 기다릴 때는 Krill이 이미 알려 주므로, 이 봇은 이미 끝난 작업을 다룹니다.",
            watches: "내 Krill 워크스페이스",
            does: "에이전트가 변경을 마쳤지만 아무도 검토하지 않았거나 PR을 열지 않은 워크스페이스를 정리합니다.",
            reports: "이 채팅에서, 평일 오전 9시",
            needs_setup: None,
            examples: [
                "mobile-pairing이 어제 340줄 변경으로 끝났고 PR이 없습니다.",
                "이번 주에 2건이 더 완료되었습니다.",
            ],
        },
        "workspace-cleanup" => BotTemplateKo {
            name: "워크스페이스 정리",
            description: "완료되었거나 방치된 워크스페이스를 찾아 삭제를 제안합니다.",
            first_chat: "PR이 병합되었거나 2주 동안 변경이 없는 워크스페이스를 커밋되지 않은 변경과 함께 정리합니다. 선택한 항목만 삭제합니다.",
            watches: "내 Krill 워크스페이스와 PR",
            does: "완료되었거나 방치된 워크스페이스를 커밋되지 않은 변경과 함께 정리하고, 선택한 항목만 삭제합니다.",
            reports: "이 채팅에서, 매주 금요일 오후 4시",
            needs_setup: None,
            examples: [
                "워크스페이스 6개가 완료되었습니다. 이번 주에 PR이 병합되었습니다.",
                "폴더 2개가 10월 20일 이후 변경이 없습니다.",
            ],
        },
        "security-check" => BotTemplateKo {
            name: "보안 점검",
            description: "병합된 변경에서 유출된 시크릿과 위험한 코드를 찾습니다.",
            first_chat: "선택한 저장소에서 지난주에 병합된 PR을 검토하고, 다시 살펴볼 항목을 파일과 줄 번호와 함께 정리합니다.",
            watches: "선택한 저장소에서 병합된 PR",
            does: "시크릿 유출, 인젝션, 인증 누락, 안전하지 않은 기본값을 점검합니다.",
            reports: "이 채팅에서, 매주 월요일 오전 9시와 PR이 병합될 때",
            needs_setup: None,
            examples: [
                "#4133이 인증 토큰을 포함한 요청 헤더 전체를 로그로 남깁니다.",
                "이번 주에는 그 외 항목이 없습니다.",
            ],
        },
        "release" => BotTemplateKo {
            name: "릴리스 준비 상태",
            description: "다음 릴리스를 막는 요소를 추적합니다.",
            first_chat: "실패한 체크, 리뷰 대기 중인 PR, 열린 블로커를 담은 짧은 준비 상태 목록을 유지합니다.",
            watches: "PR, 체크, 워크스페이스",
            does: "실패한 체크, 리뷰 대기 중인 PR, 열린 블로커를 담은 짧은 준비 상태 목록을 유지합니다.",
            reports: "이 채팅에서, 평일 아침",
            needs_setup: None,
            examples: [
                "1.5는 체크 1건 실패로 막혀 있습니다. #4121의 typecheck입니다.",
                "아직 리뷰가 필요한 PR이 2건 있습니다: #4108, #4130.",
            ],
        },
        "release-notes" => BotTemplateKo {
            name: "릴리스 노트",
            description: "병합된 PR로 다음 릴리스 노트 초안을 작성합니다.",
            first_chat: "마지막 릴리스 태그를 찾아 신규, 수정, 변경 세 그룹으로 노트 초안을 작성합니다. 편집은 이 채팅에서 하면 됩니다.",
            watches: "마지막 릴리스 이후 병합된 PR",
            does: "사용자용 릴리스 노트 초안을 신규, 수정, 변경 세 그룹으로 작성합니다.",
            reports: "이 채팅에서, 요청할 때",
            needs_setup: None,
            examples: [
                "1.5 초안: 신규 4건, 수정 9건, 변경 2건.",
                "가장 큰 변경: 봇끼리 스킬을 공유할 수 있습니다.",
            ],
        },
        "ci-failures" => BotTemplateKo {
            name: "CI 실패",
            description: "실패한 체크를 설명하고 불안정한 체크 목록을 관리합니다.",
            first_chat: "최근 2주간의 체크 실행 기록을 읽어 불안정한 체크를 정리한 뒤, 내 열린 PR에서 실패한 체크를 하나씩 설명합니다. 수정은 동의한 뒤에만 시작합니다.",
            watches: "선택한 저장소의 체크 실행 기록",
            does: "불안정한 체크와 진짜 실패를 구분하고, 실패마다 원인을 설명하며, 불안정한 체크 목록을 관리합니다.",
            reports: "이 채팅에서, 매주 월요일 오전 9시와 체크가 실패할 때",
            needs_setup: Some(
                "GitHub는 아직 브랜치별로 실패를 필터링할 수 없어, 봇이 저장소의 모든 실패를 보고 중요하지 않은 것은 건너뜁니다. 실패마다 턴이 한 번씩 사용됩니다.",
            ),
            examples: [
                "#4130 typecheck: export 이름이 바뀌었는데 호출 위치 2곳이 빠졌습니다. 수정은 커밋 1개입니다.",
                "이번 주 가장 불안정한 항목: 터미널 크기 조절 테스트, 30회 중 4회 실패.",
            ],
        },
        "deploy-watch" => BotTemplateKo {
            name: "배포 모니터링",
            description: "배포마다 바뀐 내용을 올리고 실패한 배포를 알려 줍니다.",
            first_chat: "배포 도구가 호출할 자동화 주소를 알려 주고, 배포된 PR을 바탕으로 배포마다 요약합니다.",
            watches: "배포 도구의 호출",
            does: "배포된 PR을 바탕으로 배포마다 요약하고 실패한 배포를 알려 줍니다.",
            reports: "이 채팅에서, 배포가 끝날 때마다",
            needs_setup: Some(
                "배포 도구 커넥터가 없어, 자동화 주소를 배포 도구에 직접 추가해야 합니다.",
            ),
            examples: [
                "운영 배포 14:02: PR 5건, 릴레이 재시도 수정 포함.",
                "스테이징 배포가 migrate 단계에서 실패했습니다: 컬럼이 이미 존재합니다.",
            ],
        },
        "support" => BotTemplateKo {
            name: "지원 분류",
            description: "아무도 답하지 않은 질문 목록을 관리합니다.",
            first_chat: "선택한 Slack 채널에서 답변이 없는 질문을 링크와 함께 정리하고, 이미 이슈가 있는 질문을 표시합니다.",
            watches: "선택한 Slack 채널",
            does: "답변이 없는 질문을 링크와 함께 정리하고, 이미 Linear 이슈가 있는 질문을 표시합니다.",
            reports: "이 채팅에서, 평일 2시간마다",
            needs_setup: None,
            examples: [
                "오전 11시 이후 #help에 새 질문 3건. 가장 오래된 질문: SSH 원격 연결이 계속 끊김, 2시간 경과.",
                "\"봇을 내보낼 수 있나요?\"는 이미 SUP-212가 있습니다.",
            ],
        },
        "feedback" => BotTemplateKo {
            name: "피드백 요약",
            description: "피드백을 주간 주제 목록으로 정리합니다.",
            first_chat: "선택한 채널의 최근 한 달 피드백을 주제별로 묶어 개수와 인용문을 함께 정리합니다.",
            watches: "Slack 피드백 채널",
            does: "피드백을 주제별로 묶어 인용문과 개수를 정리하고, 이미 있는 Linear 이슈를 연결합니다.",
            reports: "이 채팅에서, 매주 월요일 오전 9시",
            needs_setup: None,
            examples: [
                "가장 많은 주제: Windows 터미널에서 붙여넣기, 7명, KRL-640 연결됨.",
                "이번 주 새 요청: 3명이 봇 내보내기를 요청했습니다.",
            ],
        },
        "bug-intake" => BotTemplateKo {
            name: "버그 리포트 접수",
            description: "Slack의 버그 리포트를 재현 단계가 담긴 추적 가능한 이슈로 바꿉니다.",
            first_chat: "선택한 채널을 읽고 새 버그 리포트마다 이슈 초안을 작성합니다. 승인한 뒤에만 등록합니다.",
            watches: "버그가 제보되는 Slack 채널",
            does: "버그 리포트마다 재현 단계가 담긴 Linear 이슈 초안을 작성하고, 승인하면 등록합니다.",
            reports: "이 채팅에서, 버그가 제보될 때",
            needs_setup: None,
            examples: [
                "초안 작성: \"macOS 27에서 절전 후 터미널이 멈춤\", 재현 단계는 스레드에서 가져왔습니다.",
                "KRL-702와 중복일 수 있습니다.",
            ],
        },
        "issue-triage" => BotTemplateKo {
            name: "GitHub 이슈 분류",
            description: "새 이슈에 라벨을 붙이고, 중복을 찾고, 빠진 정보를 요청합니다.",
            first_chat: "선택한 저장소의 지난주 새 이슈를 훑어보고 라벨과 중복 후보를 이 채팅에 제안합니다.",
            watches: "선택한 저장소의 새 이슈",
            does: "새 이슈마다 라벨과 중복 후보를 제안하고 빠진 정보를 정리합니다.",
            reports: "이 채팅에서, 이슈가 열릴 때",
            needs_setup: None,
            examples: [
                "#2210: 버그, windows, #2188과 중복.",
                "#2214에 버전과 재현 단계가 없습니다. 요청할까요?",
            ],
        },
        "briefing" => BotTemplateKo {
            name: "프로젝트 브리핑",
            description: "선택한 프로젝트의 주간 브리핑입니다.",
            first_chat: "선택한 프로젝트에서 바뀐 점, 막힌 점, 결정이 필요한 점을 정리합니다.",
            watches: "Linear 프로젝트와 GitHub 저장소",
            does: "바뀐 점, 막힌 점, 결정이 필요한 점을 정리합니다.",
            reports: "이 채팅에서, 매주 금요일 오후 3시",
            needs_setup: None,
            examples: [
                "모바일 v2: 이슈 6건 완료, 2건은 디자인 대기 중입니다.",
                "결정 필요: KRL-902, 푸시 권한 문구.",
            ],
        },
        "docs-upkeep" => BotTemplateKo {
            name: "문서 관리",
            description: "병합된 코드와 더 이상 맞지 않는 문서를 알려 줍니다.",
            first_chat: "지난주에 병합된 PR을 읽고, 이제 내용이 틀려진 문서 페이지를 정리합니다.",
            watches: "선택한 저장소의 병합된 PR과 문서",
            does: "병합된 내용과 맞지 않는 문서 페이지를 지금 틀린 줄과 함께 정리합니다.",
            reports: "이 채팅에서, 매주 수요일 오전 10시",
            needs_setup: None,
            examples: [
                "docs/remote.md에는 SSH에 재시작이 필요하다고 되어 있지만, #4108에서 이미 없어졌습니다.",
                "옛 설정 이름이 남은 페이지가 1개 더 있습니다.",
            ],
        },
        "spec-drafts" => BotTemplateKo {
            name: "스펙 초안 작성",
            description: "논의 내용을 공유할 수 있는 짧은 스펙으로 정리합니다.",
            first_chat: "Slack 스레드나 문서를 건네 주세요. 한 페이지 스펙 초안을 작성하고 정해지지 않은 부분은 질문합니다.",
            watches: "건네 주신 Slack 스레드와 문서",
            does: "문제, 결정, 범위, 열린 질문을 담은 한 페이지 스펙 초안을 작성합니다.",
            reports: "이 채팅에서, 요청할 때",
            needs_setup: None,
            examples: [
                "초안: \"봇 공유 v2\". 결정 3건, 열린 질문 2건.",
                "내 Drive에 문서로 저장했습니다.",
            ],
        },
        "backlog-cleanup" => BotTemplateKo {
            name: "백로그 정리",
            description: "오래된 이슈, 중복 이슈, 담당자 없는 이슈를 찾습니다.",
            first_chat: "선택한 팀에서 60일 동안 변동이 없는 이슈, 중복으로 보이는 이슈, 담당자가 없는 이슈를 정리합니다.",
            watches: "선택한 팀의 Linear 이슈",
            does: "오래된 이슈, 중복으로 보이는 이슈, 담당자 없는 이슈를 정리합니다.",
            reports: "이 채팅에서, 매월 1일",
            needs_setup: None,
            examples: [
                "8월 이후 변동이 없는 이슈 14건.",
                "KRL-511과 KRL-688은 같은 버그로 보입니다.",
            ],
        },
        "incident-notes" => BotTemplateKo {
            name: "장애 기록",
            description: "장애 채널의 타임라인을 기록하고 회고 문서 초안을 작성합니다.",
            first_chat: "선택한 장애 채널과 스레드를 따라가며 시각이 찍힌 타임라인을 기록하고, 장애가 끝나면 비난 없는 회고 문서 초안을 작성합니다.",
            watches: "선택한 장애 채널과 그 스레드",
            does: "시각이 찍힌 타임라인을 기록한 뒤 비난 없는 회고 문서 초안을 작성합니다.",
            reports: "이 채팅에서, 장애 중과 장애 후",
            needs_setup: None,
            examples: [
                "14:02 알림 발생, 14:09 롤백 시작, 14:21 오류 정상화.",
                "회고 문서 초안이 준비되었습니다.",
            ],
        },
        "oncall-handoff" => BotTemplateKo {
            name: "온콜 인수인계",
            description: "알림, 장애, 남은 후속 조치를 주간으로 요약합니다.",
            first_chat: "지난주의 알림 채널과 장애 이슈를 읽고 인수인계 문서를 작성합니다.",
            watches: "내 알림 채널과 장애 이슈",
            does: "한 주의 알림과 장애를 요약하고 남은 후속 조치를 정리합니다.",
            reports: "이 채팅에서, 매주 금요일 오후 4시",
            needs_setup: Some("호출 도구 커넥터가 없어 Slack에 올라온 알림만 읽습니다."),
            examples: [
                "알림 12건, 장애 2건. cell-3의 디스크 알림이 5번 발생했습니다.",
                "후속 조치 3건이 아직 열려 있습니다.",
            ],
        },
        "followup" => BotTemplateKo {
            name: "답장할 항목",
            description: "아직 답장하지 않은 항목을 알려 줍니다.",
            first_chat: "Slack 스레드와 이슈 댓글에서 아직 답하지 않은 나에게 온 질문과 내가 하겠다고 말한 일을 찾습니다.",
            watches: "Slack 스레드와 Linear 댓글",
            does: "아직 답하지 않은 나에게 온 질문과 내가 하겠다고 말한 일을 찾습니다.",
            reports: "이 채팅에서, 매일 오후 4시",
            needs_setup: None,
            examples: [
                "2일 전 #design에서 팀원에게 \"내일 확인해 볼게요\"라고 말했습니다.",
                "KRL-881에 어제 온 질문이 있습니다.",
            ],
        },
        "standup" => BotTemplateKo {
            name: "데일리 스탠드업 노트",
            description: "어제 나와 에이전트가 한 일과 다음 할 일을 정리합니다.",
            first_chat: "내 워크스페이스, 병합된 PR, 상태가 바뀐 이슈를 바탕으로 어제 노트를 작성합니다. 팀이 보는 곳에는 직접 복사해 붙여넣으세요.",
            watches: "내 워크스페이스, PR, 이슈",
            does: "어제 노트와 오늘 계획을 작성합니다.",
            reports: "이 채팅에서, 평일 오전 9시",
            needs_setup: None,
            examples: [
                "어제: #4121 병합(릴레이 재시도). 에이전트가 워크스페이스 2개를 완료했습니다.",
                "오늘: KRL-702, #4130 리뷰.",
            ],
        },
        "email-digest" => BotTemplateKo {
            name: "이메일 요약",
            description: "하루 두 번, 내 답장이 필요한 이메일을 알려 줍니다.",
            first_chat: "오늘 받은 편지함을 읽고 답장이 필요한 이메일을 최신순으로 정리합니다. 이메일은 절대 보내지 않습니다.",
            watches: "내 받은 편지함",
            does: "답장이 필요한 이메일을 최신순으로 정리합니다. 이메일은 보내지 않습니다.",
            reports: "이 채팅에서, 평일 오전 9시와 오후 2시",
            needs_setup: None,
            examples: [
                "답장이 필요한 메일 2건: 보안 리뷰 일정, 청구서 문의.",
                "뉴스레터 14건은 건너뛰었습니다.",
            ],
        },
        "meeting-prep" => BotTemplateKo {
            name: "미팅 준비",
            description: "미팅마다 관련된 이슈, PR, 문서를 미리 정리합니다.",
            first_chat: "오늘 캘린더를 보고 미팅마다 짧은 준비 노트를 작성합니다.",
            watches: "내 캘린더",
            does: "미팅 전에 관련된 이슈, PR, 문서를 정리합니다.",
            reports: "이 채팅에서, 각 미팅 전에",
            needs_setup: None,
            examples: [
                "11시 모바일 싱크: KRL-902는 결정이 필요하고, #4130이 내 리뷰를 기다립니다.",
                "문서: \"푸시 권한 문구\".",
            ],
        },
        _ => return None,
    })
}

#[must_use]
pub fn bot_template_schedule_ko(
    tpl_id: &str,
    sched_id: &str,
) -> Option<(&'static str, &'static str)> {
    Some(match (tpl_id, sched_id) {
        ("dependency-updates", "weekly-check") => {
            ("매주 월요일 오전 9시", "새 보안 권고와 메이저 버전")
        }
        ("unreviewed-work", "daily-list") => ("평일 오전 9시", "검토를 기다리는 완료된 작업"),
        ("workspace-cleanup", "weekly-list") => {
            ("매주 금요일 오후 4시", "삭제할 수 있는 워크스페이스")
        }
        ("security-check", "weekly-review") => ("매주 월요일 오전 9시", "이번 주에 병합된 변경"),
        ("release", "readiness-list") => ("평일 오전 9시", "준비 상태 목록"),
        ("ci-failures", "flaky-list") => ("매주 월요일 오전 9시", "불안정한 체크"),
        ("support", "unanswered") => ("평일 오전 9시~오후 5시, 2시간마다", "답변 없는 질문"),
        ("feedback", "weekly-themes") => ("매주 월요일 오전 9시", "이번 주 주제"),
        ("briefing", "weekly-brief") => ("매주 금요일 오후 3시", "브리핑"),
        ("docs-upkeep", "weekly-docs") => ("매주 수요일 오전 10시", "수정할 문서"),
        ("backlog-cleanup", "monthly-list") => ("매월 1일 오전 9시", "정리 목록"),
        ("oncall-handoff", "weekly-handoff") => ("매주 금요일 오후 4시", "인수인계"),
        ("followup", "daily-owed") => ("매일 오후 4시", "아직 남은 답장"),
        ("standup", "daily-notes") => ("평일 오전 9시", "스탠드업 노트"),
        ("email-digest", "morning") => ("평일 오전 9시", "내 답장이 필요한 이메일"),
        ("email-digest", "afternoon") => ("평일 오후 2시", "내 답장이 필요한 이메일"),
        _ => return None,
    })
}

#[must_use]
pub fn bot_template_event_ko(tpl_id: &str, event_id: &str) -> Option<&'static str> {
    Some(match (tpl_id, event_id) {
        ("pr-review", "review-requested") => "PR 리뷰를 요청받을 때 · 리뷰하고 이 채팅에 올리기",
        ("bug-investigation", "linear-assigned") => "Linear 이슈가 나에게 할당될 때 · 조사하기",
        ("security-check", "pr-merged") => "PR이 병합될 때 · 확인하기",
        ("ci-failures", "check-failed") => {
            "체크가 실패할 때 · 불안정한 체크인지 진짜 실패인지 알려 주기"
        }
        ("deploy-watch", "deploy-called") => "배포 도구가 호출할 때 · 배포 요약하기",
        ("bug-intake", "bug-posted") => "버그 채널에 누군가 글을 올릴 때 · 이슈 초안 작성하기",
        ("issue-triage", "issue-opened") => "이슈가 열릴 때 · 라벨과 중복 후보 제안하기",
        ("incident-notes", "incident-posted") => {
            "장애 채널에 누군가 글을 올릴 때 · 타임라인에 추가하기"
        }
        ("meeting-prep", "meeting-soon") => "미팅 15분 전 · 준비 노트",
        _ => return None,
    })
}

#[must_use]
pub fn bot_skill_ko(skill_id: &str) -> Option<(&'static str, &'static str)> {
    Some(match skill_id {
        "pr-review-checklist" => (
            "PR 리뷰 체크리스트",
            "diff에서 동작 변경, 빠진 테스트, 위험한 수정을 읽어내고 각 지적마다 근거를 제시합니다.",
        ),
        "bug-reproduction" => (
            "버그 재현 절차",
            "원인을 찾기 전에 버그를 보여 주는 정확한 단계를 먼저 기록합니다.",
        ),
        "ci-failure-triage" => (
            "CI 실패 분류",
            "불안정한 체크, 진짜 실패, 인프라 문제를 구분하고 문제가 시작된 커밋을 찾습니다.",
        ),
        "release-readiness" => (
            "릴리스 준비 점검",
            "릴리스를 막는 요소와 목록 작성 방법: 체크, 리뷰, 열린 블로커.",
        ),
        "release-notes-style" => (
            "릴리스 노트 작성 규칙",
            "사용자용 노트: 신규, 수정, 변경. 리팩터링과 코드명은 제외합니다.",
        ),
        "dependency-upgrade" => (
            "의존성 업그레이드",
            "한 번에 한 그룹씩 업그레이드하고, 변경 내역을 읽고, 테스트를 실행하고, 그룹마다 PR을 하나씩 만듭니다.",
        ),
        "security-checklist" => (
            "보안 체크리스트",
            "변경에서 살펴볼 시크릿, 인젝션, 인증 확인, 안전하지 않은 기본값.",
        ),
        "issue-triage" => (
            "이슈 분류",
            "라벨을 붙이고, 중복을 찾고, 빠진 재현 정보를 댓글 하나로 요청합니다.",
        ),
        "feedback-themes" => (
            "피드백 주제 정리",
            "피드백을 개수와 짧은 인용문이 있는 주제별로 묶고, 기존 이슈를 연결합니다.",
        ),
        "status-brief" => (
            "상태 브리핑",
            "바뀐 점, 막힌 점, 결정이 필요한 점을 열 줄 이내 브리핑으로 정리합니다.",
        ),
        "spec-format" => ("스펙 형식", "한 페이지 스펙: 문제, 결정, 범위, 열린 질문."),
        "incident-timeline" => (
            "장애 타임라인",
            "시각이 찍힌 타임라인을 기록한 뒤 비난 없는 회고 문서 초안을 작성합니다.",
        ),
        "workspace-hygiene" => (
            "워크스페이스 정리 규칙",
            "워크스페이스가 완료되었거나 방치된 시점과, 삭제 전에 확인할 사항.",
        ),
        _ => return None,
    })
}

/// Korean descriptions for the 13 curated MCP apps in `krill_proto::bots::BOT_MCP_APPS`.
#[must_use]
pub fn bot_mcp_app_desc_ko(id: &str) -> Option<&'static str> {
    Some(match id {
        "vercel" => "배포 상태를 확인하고 로그를 읽습니다",
        "sentry" => "오류와 관련 이벤트를 살펴봅니다",
        "datadog" => "로그, 메트릭, 모니터를 검색합니다",
        "posthog" => "제품 분석 데이터와 피처 플래그를 조회합니다",
        "cloudflare" => "Workers, DNS 등 계정 리소스를 관리합니다",
        "supabase" => "데이터베이스를 조회하고 프로젝트를 관리합니다",
        "neon" => "SQL을 실행하고 Postgres 브랜치를 관리합니다",
        "netlify" => "사이트를 배포하고 빌드를 확인합니다",
        "gitlab" => "이슈와 머지 리퀘스트를 읽고 업데이트합니다",
        "context7" => "코드 라이브러리의 최신 문서와 예제를 조회합니다",
        "atlassian" => "Jira 이슈와 Confluence 페이지를 다룹니다",
        "notion" => "페이지를 검색하고 읽고 편집합니다",
        "stripe" => "결제, 고객, 구독 정보를 조회합니다",
        _ => return None,
    })
}

#[cfg(test)]
mod platform_shortcut_tests {
    use super::*;

    #[test]
    fn remote_pairing_copy_is_platform_neutral_in_both_languages() {
        for message in link_ui::ALL.iter().chain([
            &catalog::settings::TAB_REMOTE_KRILL_DESC,
            &catalog::mobile::PAGE_DESC,
            &catalog::settings::SSH_DESC,
            &catalog::settings::SSH_KEYGEN_CONFIRM_PROMPT,
            &catalog::settings::SSH_REGISTER_STARTED,
            &catalog::settings::SSH_AUTH_USER_HINT,
        ]) {
            for language in [Language::Ko, Language::En] {
                let copy = message.in_language(language).to_ascii_lowercase();
                assert!(!copy.contains("mac"), "{}: {copy}", message.id);
                assert!(!copy.contains("맥"), "{}: {copy}", message.id);
            }
        }
        assert_eq!(
            link_ui::DEFAULT_DEVICE_NAME.in_language(Language::En),
            "My computer"
        );
        assert_eq!(
            link_ui::USER_MAC_NAME.in_language(Language::Ko),
            "{user}의 컴퓨터"
        );
    }

    #[test]
    fn catalog_shortcut_hints_match_platform_bindings() {
        use catalog::{security, settings, shell};
        if cfg!(target_os = "macos") {
            assert_eq!(shell::SHORTCUT_NEW_TAB.in_language(Language::En), "⌘T");
            assert_eq!(settings::SEARCH_HINT_CMD_F.in_language(Language::En), "⌘F");
        } else {
            for message in ALL {
                for language in [Language::Ko, Language::En] {
                    assert!(
                        !message.in_language(language).contains(['⌘', '⌥', '⇧', '⌃']),
                        "{}",
                        message.id
                    );
                }
            }
            assert_eq!(
                shell::SHORTCUT_NEW_TAB.in_language(Language::En),
                "Ctrl+Shift+T"
            );
            assert_eq!(
                settings::SEARCH_HINT_CMD_F.in_language(Language::En),
                "Ctrl+Shift+F"
            );
            assert_eq!(
                security::LINK_HINT.in_language(Language::En),
                "Ctrl+click to open"
            );
        }
    }

    #[test]
    fn bot_refusal_ko_formats_versions_hosts_and_translates_detail() {
        use krill_proto::bots::{BotRefusalCode, BotSessionRefusal};

        let too_old = BotSessionRefusal::cli_too_old("hermes", "0.20.5", "0.23.0");
        let ko_msg = super::format_bot_refusal_ko(&too_old, Some("이 컴퓨터"));
        assert!(
            ko_msg.contains("Hermes") && ko_msg.contains("0.20.5") && ko_msg.contains("0.23.0"),
            "{ko_msg}"
        );
        let no_host = super::format_bot_refusal_ko(&too_old, None);
        assert!(!no_host.contains("이 컴퓨터"), "{no_host}");

        let spawn_err = BotSessionRefusal {
            code: BotRefusalCode::SpawnFailed,
            agent: Some("claude".to_owned()),
            installed_version: None,
            minimum_version: None,
            detail: Some("remote host disconnected".to_owned()),
        };
        let ko_spawn = super::format_bot_refusal_ko(&spawn_err, None);
        assert!(
            ko_spawn
                .contains(catalog::settings::REMOTE_HOST_DISCONNECTED.in_language(Language::Ko)),
            "{ko_spawn}"
        );
    }

    #[test]
    fn bots_sidebar_section_title_is_translated_in_korean() {
        assert_eq!(
            catalog::bots::SB_SECTION_TITLE.in_language(Language::Ko),
            "봇"
        );
        assert_eq!(
            catalog::bots::SB_SECTION_TITLE.in_language(Language::En),
            "Bots"
        );
    }

    #[test]
    fn project_filter_search_i18n_keys_complete_ko_en() {
        use catalog::sidebar;

        assert_eq!(
            sidebar::NO_MATCHING_PROJECTS.in_language(Language::Ko),
            "일치하는 프로젝트 없음"
        );
        assert_eq!(
            sidebar::NO_MATCHING_PROJECTS.in_language(Language::En),
            "No matching projects"
        );
        for message in [
            sidebar::PROJECT_SEARCH_PLACEHOLDER,
            sidebar::PROJECT_SEARCH_CLEAR,
            sidebar::NO_MATCHING_PROJECTS,
        ] {
            assert!(
                !message.in_language(Language::Ko).trim().is_empty(),
                "missing Korean translation for {}",
                message.id
            );
            assert!(
                !message.in_language(Language::En).trim().is_empty(),
                "missing English translation for {}",
                message.id
            );
        }
        for message in ALL {
            assert!(
                !message.in_language(Language::Ko).trim().is_empty(),
                "missing Korean translation for {}",
                message.id
            );
            assert!(
                !message.in_language(Language::En).trim().is_empty(),
                "missing English translation for {}",
                message.id
            );
        }
    }

    #[test]
    fn open_in_and_pinned_close_detail_format_correctly_in_ko_and_en() {
        assert_eq!(
            catalog::sidebar::OPEN_IN.format_in(Language::Ko, &[("app", "VS Code")]),
            "VS Code에서 열기"
        );
        assert_eq!(
            catalog::sidebar::OPEN_IN.format_in(Language::En, &[("app", "VS Code")]),
            "Open in VS Code"
        );
        for lang in [Language::Ko, Language::En] {
            let formatted =
                catalog::shell::PINNED_CLOSE_DETAIL.format_in(lang, &[("title", "my-tab")]);
            assert!(formatted.contains("my-tab"), "{formatted}");
            assert!(!formatted.contains("{title}"), "{formatted}");
        }
        assert_eq!(
            catalog::updater_relaunch::UPDATE_ERR_DIR_NOT_WRITABLE
                .format_in(Language::Ko, &[("path", "/Applications")]),
            "설치 폴더에 쓸 수 없습니다: /Applications"
        );
        assert_eq!(
            catalog::updater_relaunch::UPDATE_ERR_DIR_NOT_WRITABLE
                .format_in(Language::En, &[("path", "/Applications")]),
            "Install directory is not writable: /Applications"
        );
        assert_eq!(
            catalog::settings::CLEANUP_POLICY_SECTION.in_language(Language::Ko),
            "워크스페이스 정리 정책"
        );
        assert_eq!(
            catalog::settings::CLEANUP_POLICY_SECTION.in_language(Language::En),
            "Workspace cleanup policy"
        );
        assert_eq!(
            catalog::settings::CLEANUP_POLICY_KEEP_WHEN_DESC.in_language(Language::Ko),
            "정책 기반 정리 시 미커밋 변경만 보호할지 무시된 로컬 파일까지 보호할지 정합니다."
        );
        assert_eq!(
            catalog::settings::CLEANUP_POLICY_KEEP_WHEN_DESC.in_language(Language::En),
            "Choose whether policy-based cleanup protects uncommitted changes only or also ignored local files."
        );
    }

    #[test]
    fn thinking_translation_i18n_keys_complete_ko_en() {
        assert_eq!(
            catalog::settings::TRANSLATE_THINKING_TITLE.in_language(Language::Ko),
            "생각 과정 자동 번역"
        );
        assert_eq!(
            catalog::settings::TRANSLATE_THINKING_TITLE.in_language(Language::En),
            "Auto-translate thinking"
        );
        assert_eq!(
            catalog::settings::TRANSLATE_THINKING_DESC.in_language(Language::Ko),
            "한국어 설정 시 영어로 출력되는 에이전트 생각 과정을 실시간으로 한국어로 번역합니다."
        );
        assert_eq!(
            catalog::settings::TRANSLATE_THINKING_DESC.in_language(Language::En),
            "Automatically translate non-Korean agent thinking into Korean when Korean UI is active."
        );
        assert_eq!(
            catalog::chat::SHOW_ORIGINAL_THINKING.in_language(Language::Ko),
            "원문 보기"
        );
        assert_eq!(
            catalog::chat::SHOW_ORIGINAL_THINKING.in_language(Language::En),
            "Show original"
        );
        assert_eq!(
            catalog::chat::SHOW_TRANSLATED_THINKING.in_language(Language::Ko),
            "번역 보기"
        );
        assert_eq!(
            catalog::chat::SHOW_TRANSLATED_THINKING.in_language(Language::En),
            "Show translation"
        );
        assert_eq!(
            catalog::chat::THINKING_TRANSLATED_BADGE.in_language(Language::Ko),
            "번역됨"
        );
        assert_eq!(
            catalog::chat::THINKING_TRANSLATED_BADGE.in_language(Language::En),
            "Translated"
        );
    }

    #[test]
    fn bot_item_followup_i18n_keys_complete_ko_en() {
        assert_eq!(
            catalog::bot_item_ux::FOLLOWUP_DELIVERED_WORKER.in_language(Language::Ko),
            "실행 중인 워커에 전달됨"
        );
        assert_eq!(
            catalog::bot_item_ux::FOLLOWUP_DELIVERED_WORKER.in_language(Language::En),
            "Delivered to active worker"
        );
        assert_eq!(
            catalog::bot_item_ux::FOLLOWUP_DELIVERED_HOME.in_language(Language::Ko),
            "봇 홈에 전달됨"
        );
        assert_eq!(
            catalog::bot_item_ux::FOLLOWUP_DELIVERED_HOME.in_language(Language::En),
            "Delivered to bot home"
        );
        assert_eq!(
            catalog::bot_item_ux::FOLLOWUP_QUEUED_WORKER.in_language(Language::Ko),
            "워커 대기열에 등록됨"
        );
        assert_eq!(
            catalog::bot_item_ux::FOLLOWUP_QUEUED_WORKER.in_language(Language::En),
            "Queued for worker"
        );
        assert_eq!(
            catalog::bot_item_ux::FOLLOWUP_REJECTED_PAUSED.in_language(Language::Ko),
            "봇이 일시정지되어 전달할 수 없습니다"
        );
        assert_eq!(
            catalog::bot_item_ux::FOLLOWUP_REJECTED_PAUSED.in_language(Language::En),
            "Cannot deliver while bot is paused"
        );
        assert_eq!(
            catalog::bot_item_ux::FOLLOWUP_REJECTED_REASON
                .format_in(Language::Ko, &[("reason", "offline")]),
            "전달할 수 없습니다: offline"
        );
        assert_eq!(
            catalog::bot_item_ux::FOLLOWUP_REJECTED_REASON
                .format_in(Language::En, &[("reason", "offline")]),
            "Cannot deliver: offline"
        );
    }
}
