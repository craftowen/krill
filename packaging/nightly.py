#!/usr/bin/env python3
"""자정에 고정한 dev 후보를 전체 검증하고, 같은 HEAD만 공식 게시 경로로 배포한다."""

import argparse
import contextlib
from ci_evidence import CANDIDATE_BRANCH, Evidence, EvidenceError, FailedRun, Pending, gh_json
from macos.identity_paths import keychain_path
from datetime import datetime, timedelta
import fcntl
import json
import os
from pathlib import Path
import plistlib
import random
import re
import select
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import time

LABEL = "dev.krill.nightly"
SUPPORT = Path.home() / "Library/Application Support" / LABEL
CONFIG = SUPPORT / "config.json"
LOGS = Path.home() / "Library/Logs/Krill/nightly"
PLIST = Path.home() / "Library/LaunchAgents" / f"{LABEL}.plist"
VOLUME = Path("/Volumes/krill-build")
TARGETS = VOLUME / "targets"
PUBLISH_LOCK = Path("/tmp/krill-publish.lock")
# 출고 로컬 검사 동안 잡는다. 이 맥의 cargo 래퍼(~/.local/bin/cargo)는 이 잠금이 잡혀 있으면 다른 빌드를 새로
# 시작하지 않고, 출고 자신의 cargo(KRILL_RELEASE_BUILD=1)만 통과시킨다. 래퍼가 없는 머신에서는 효과가 없다.
QUIET_BUILDS_LOCK = Path("/tmp/cargo-slots/release.lock")
DISPATCH_ATTEMPTS = 3
DISPATCH_RETRY_DELAY = 15
# `start`가 분리 실행한 실행기의 즉시 실패(잠금·설정 오류)를 기다려 확인하는 초.
START_GRACE = 5
# 외장 빌드 볼륨(/Volumes/krill-build) I/O·TCC 블로킹 시 잠금을 오래 점유하지 않도록 제한하는 프로브 타임아웃(초).
VOLUME_PROBE_TIMEOUT = 15
VOLUME_PROBE_ATTEMPTS = 4
VOLUME_PROBE_RETRY_DELAYS = (5, 15, 30)
VOLUME_PROBE_RETRY_DELAY = VOLUME_PROBE_RETRY_DELAYS[0]
# 멱등 원격 읽기(git fetch/ls-remote, gh api/release view) 일시 오류 재시도 설정.
READ_RETRY_ATTEMPTS = 3
READ_RETRY_BACKOFFS = (2, 4)
# 워크플로 실패 분류별 재시도 예산과 대기 시간.
MAX_RUNNER_UNACQUIRED_RERUNS = 8
RUNNER_UNACQUIRED_BACKOFFS = (60, 90, 120, 180, 240, 300, 300, 300)
RUNNER_UNACQUIRED_JITTER = 0.15
MAX_CODE_RERUNS = 1
WAIT_CI_DEADLINE = 14400
SETTLE_CHECKS_DEADLINE = 7200
MAX_TRANSIENT_EVIDENCE_ERRORS = 5
TRANSIENT_EVIDENCE_BACKOFFS = (5, 10, 20, 30, 60)
AGGREGATOR_JOBS = frozenset({"ci-macos", "ci-windows", "ci"})
UNACQUIRED_CONCLUSIONS = frozenset({"cancelled", "failure", "timed_out"})
UNACQUIRED_ANNOTATION_MARKERS = (
    "not acquired by runner of type hosted",
    "capacity constraints",
)
# 같은 프로세스 안에서 main()이 이미 잡은 run.lock 경로(BSD flock은 fd별이라 중복 잠금을 피한다).
_HELD_RUN_LOCKS = set()
AUTHORIZATION = "사용자 지시: 매일 한국시간 자정 dev 전체 검증 후 main·태그·릴리스 자동 배포"
# `start`가 사용자 출고 지시를 실행기에 넘기는 환경 변수. 보호 ref push 사유로 쓴다.
REASON_ENV = "KRILL_RELEASE_REASON"
# `start --version`이 수동 마이너·메이저 출고 버전을 실행기에 넘기는 환경 변수.
VERSION_ENV = "KRILL_RELEASE_VERSION"


class NightlyError(RuntimeError):
    pass


# 앱 설정 > 업데이트는 main의 이 파일에서 버전별 한국어 항목을 읽고, 없으면 영어 커밋 제목을 보여 준다.
KOREAN_NOTES = Path("docs/releases/ko.json")
# 앱 release_notes.rs의 HIDDEN_KINDS와 같다: 사용자에게 보이는 동작을 바꾸지 않는 커밋 종류.
HIDDEN_KINDS = ("build", "chore", "ci", "docs", "refactor", "style", "test")
# launchd PATH에는 ~/.local/bin이 없다.
TRANSLATOR = Path.home() / ".local/bin/claude"
# 결과를 사람에게 알리는 명령(stdin 본문). 없는 머신에서는 알리지 않는다.
NOTIFIER = Path.home() / ".local/bin/discord-notify"
KOREAN_PROMPT = """다음은 Krill(AI 코딩 에이전트 세션 관리 앱) 새 버전에 들어간 커밋 제목이다.
사용자에게 보이는 변화만 골라 한국어 항목 최대 10개로 요약하라. 비슷한 것은 하나로 묶는다.
각 항목은 '~합니다' 또는 '~했습니다'로 끝나는 한 문장이다. 내부 테스트, CI, 빌드 변경은 뺀다.
가운뎃점, 대시, 이모지를 쓰지 않는다. 출력은 JSON 문자열 배열 하나뿐이다.

"""


def release_titles(log):
    """`git log --format=%s` 출력에서 사용자에게 보일 커밋 제목만 순서대로 고른다."""
    titles = []
    for line in log.splitlines():
        title = re.sub(r" \(#\d+\)$", "", line.strip())
        if not title or title.startswith(("Merge ", "Release v", "Revert ")):
            continue
        conventional = re.match(r"^(\w+)(\([^)]*\))?!?: (.+)$", title)
        if conventional:
            if conventional[1] in HIDDEN_KINDS:
                continue
            title = conventional[3]
        title = title[:1].upper() + title[1:]
        if title not in titles:
            titles.append(title)
    return titles


def korean_items(output):
    """번역기 출력에서 한국어 항목 배열을 꺼낸다. 형식이 어긋나면 ValueError."""
    start, end = output.find("["), output.rfind("]")
    if start < 0 or end < start:
        raise ValueError("translator returned no JSON array")
    items = json.loads(output[start:end + 1])
    if (not isinstance(items, list) or not 1 <= len(items) <= 12
            or not all(isinstance(item, str) and 0 < len(item.strip()) <= 300
                       and re.search(r"[가-힣]", item) for item in items)):
        raise ValueError("translator output is not 1-12 Korean sentences")
    return [item.strip() for item in items]


def write_json(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_suffix(".tmp")
    temporary.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n")
    temporary.replace(path)


def command(args, cwd=None, env=None, timeout=300):
    args = [str(arg) for arg in args]
    print(f"$ {shlex.join(args)}", flush=True)
    # 빌드·검사는 로그 파일에 바로 흘려 중간 진행 상황도 볼 수 있게 한다.
    capture = timeout <= 300
    child = subprocess.Popen(args, cwd=cwd, env=env, stdout=subprocess.PIPE if capture else sys.stdout,
                             stderr=subprocess.STDOUT, start_new_session=True)
    try:
        output, _ = child.communicate(timeout=timeout)
    except BaseException:
        with contextlib.suppress(ProcessLookupError):
            os.killpg(child.pid, signal.SIGTERM)
        try:
            child.wait(timeout=5)
        except subprocess.TimeoutExpired:
            pass
        with contextlib.suppress(ProcessLookupError):
            os.killpg(child.pid, signal.SIGKILL)
        raise
    text = output.decode("utf-8", errors="replace") if output is not None else ""
    if capture:
        print(text, end="" if text.endswith("\n") else "\n", flush=True)
    if child.returncode:
        with contextlib.suppress(ProcessLookupError):
            os.killpg(child.pid, signal.SIGKILL)
        raise NightlyError(f"command failed ({child.returncode}): {shlex.join(args)}")
    return text.strip()


def version_tuple(version):
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        raise NightlyError(f"expected stable semantic version, got {version}")
    return tuple(map(int, version.split(".")))


def normalize_target_version(target):
    cleaned = target.strip().removeprefix("v")
    version_tuple(cleaned)
    return cleaned


def bump_version(current, published, target=None):
    floor = max(version_tuple(current), version_tuple(published))
    if target:
        cleaned = normalize_target_version(target)
        if version_tuple(cleaned) <= floor:
            raise NightlyError(
                f"target version {cleaned} must be newer than workspace ({current}) and latest release ({published})"
            )
        return cleaned
    major, minor, patch = floor
    return f"{major}.{minor}.{patch + 1}"


def workflow_filename(run, workflow=None):
    if workflow:
        return Path(str(workflow).split("@")[0]).name
    path = run.get("path") if isinstance(run, dict) else None
    if path:
        return Path(str(path).split("@")[0]).name
    return ""


def workflow_results(runs, sha, branch, expected):
    # API 순서에 기대지 않고 같은 워크플로의 최신 실행·재시도를 고른다.
    latest = {}
    for run in runs:
        name = Path(run["path"].split("@")[0]).name
        if run["head_sha"] != sha or run["head_branch"] != branch or name not in expected:
            continue
        previous = latest.get(name)
        if previous is None or (run["id"], run.get("run_attempt", 1)) > (
                previous["id"], previous.get("run_attempt", 1)):
            latest[name] = run
    for name, run in latest.items():
        if run["status"] == "completed" and run["conclusion"] != "success":
            raise NightlyError(f"{name}: {run['conclusion']} ({run['html_url']})")
    if len(latest) != len(expected) or any(run["status"] != "completed" for run in latest.values()):
        return None
    return latest


def launch_agent(runner, config, logs):
    local_bin = str(Path.home() / ".local/bin")
    return {
        "Label": LABEL,
        "ProgramArguments": ["/usr/bin/python3", str(runner), "dispatch", "--config", str(config)],
        "StartCalendarInterval": {"Hour": 0, "Minute": 0},
        "ProcessType": "Background",
        "LowPriorityIO": True,
        "Nice": 10,
        "EnvironmentVariables": {
            "PATH": f"{local_bin}:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin",
            "PYTHONUNBUFFERED": "1",
        },
        "StandardOutPath": str(logs / "launchd.log"),
        "StandardErrorPath": str(logs / "launchd-error.log"),
    }


def jittered_backoff(base_seconds, jitter_ratio=RUNNER_UNACQUIRED_JITTER, jitter=None):
    """Return base_seconds with symmetric ±jitter_ratio jitter.

    `jitter` may be injected for deterministic tests as a callable `(low, high) -> multiplier`
    (default: `random.uniform`).
    """
    if base_seconds <= 0:
        return 0.0
    if jitter_ratio <= 0:
        return float(base_seconds)
    sampler = jitter or random.uniform
    multiplier = sampler(1.0 - jitter_ratio, 1.0 + jitter_ratio)
    return max(0.0, round(float(base_seconds) * float(multiplier), 3))


def run_idempotent_read(fn, *args, attempts=READ_RETRY_ATTEMPTS, backoffs=READ_RETRY_BACKOFFS,
                        sleep=None, label=None, **kwargs):
    """Retry a read-only command up to `attempts` times with exponential backoff."""
    if attempts < 1:
        raise ValueError("attempts must be >= 1")
    sleeper = sleep or time.sleep
    for attempt in range(1, attempts + 1):
        try:
            return fn(*args, **kwargs)
        except (NightlyError, subprocess.TimeoutExpired) as error:
            if attempt >= attempts:
                raise
            delay = backoffs[min(attempt - 1, len(backoffs) - 1)] if backoffs else 0
            desc = label or "read"
            print(f"Transient failure during {desc} (attempt {attempt}/{attempts}); "
                  f"retrying in {delay}s: {error}", flush=True)
            if delay > 0:
                sleeper(delay)


def _annotation_indicates_unacquired(repository, job_id, read, markers=UNACQUIRED_ANNOTATION_MARKERS):
    if type(job_id) is not int:
        return False
    try:
        annotations = read(f"repos/{repository}/check-runs/{job_id}/annotations")
    except (EvidenceError, OSError, ValueError, KeyError, TypeError):
        return False
    if isinstance(annotations, dict):
        annotations = annotations.get("annotations") or []
    if not isinstance(annotations, list):
        return False
    for item in annotations:
        if not isinstance(item, dict):
            continue
        text = f"{item.get('title') or ''} {item.get('message') or ''}".lower()
        if any(marker in text for marker in markers):
            return True
    return False


def classify_run_failure(repository, run, read=gh_json):
    """Classify a failed workflow run as pure `runner_unacquired` or real `code_failure`.

    A run is `runner_unacquired` ONLY when at least one job failed/cancelled due to runner
    unacquisition AND zero non-aggregator jobs had a real code/test failure. Pure aggregator
    jobs (`ci-macos`, `ci-windows`, `ci`) failing only on downstream result checks are ignored
    when all non-aggregator failed jobs are `runner_unacquired`.
    """
    run_id = run["id"]
    attempt = run.get("run_attempt", 1)
    endpoint = f"repos/{repository}/actions/runs/{run_id}/attempts/{attempt}/jobs?per_page=100"
    pages = read(endpoint, paginate=True)
    jobs = [job for page in pages for job in page.get("jobs", [])]

    unacquired_jobs = []
    code_failure_jobs = []
    ignored_aggregators = []

    for job in jobs:
        conclusion = job.get("conclusion")
        if conclusion in ("success", "skipped", "neutral", None):
            continue
        name = job.get("name") or f"job-{job.get('id', '?')}"
        runner_name = (job.get("runner_name") or "").strip()
        steps = job.get("steps") or []
        has_failed_step = any(
            isinstance(step, dict) and step.get("conclusion") in ("failure", "timed_out")
            for step in steps
        )

        # 1. Zero-runner, zero-step failure/cancellation/timeout -> runner_unacquired.
        if not runner_name and not steps and conclusion in UNACQUIRED_CONCLUSIONS:
            unacquired_jobs.append(name)
            continue

        # 2. Pure aggregator job (ci-macos / ci-windows / ci) failing/cancelled on result check.
        if name in AGGREGATOR_JOBS and conclusion in ("failure", "cancelled"):
            ignored_aggregators.append(name)
            continue

        # 3. Any job that executed steps and failed/timed out is a real code/test failure
        #    (even if GitHub also attached a queue capacity-constraints warning earlier).
        if has_failed_step or (bool(steps) and conclusion in ("failure", "timed_out")):
            code_failure_jobs.append(name)
            continue

        # 4. Remaining candidates (no steps, no runner, or cancelled without failed steps):
        #    consult check-run annotations when available.
        if not steps or not runner_name or conclusion == "cancelled":
            markers = (
                UNACQUIRED_ANNOTATION_MARKERS
                if (not steps or not runner_name)
                else ("not acquired by runner of type hosted",)
            )
            if _annotation_indicates_unacquired(repository, job.get("id"), read, markers=markers):
                unacquired_jobs.append(name)
                continue

        # 5. Any remaining non-cancelled failure/timeout is a real code failure.
        if conclusion != "cancelled":
            code_failure_jobs.append(name)

    if unacquired_jobs and not code_failure_jobs:
        return {
            "kind": "runner_unacquired",
            "unacquired_jobs": unacquired_jobs,
            "code_failure_jobs": [],
            "ignored_aggregators": ignored_aggregators,
        }
    return {
        "kind": "code_failure",
        "unacquired_jobs": unacquired_jobs,
        "code_failure_jobs": code_failure_jobs or ignored_aggregators,
        "ignored_aggregators": [],
    }


_VOLUME_PROBE_SCRIPT = """\
import os, sys, tempfile
from pathlib import Path
def stage(name):
    sys.stdout.write(name + "\\n")
    sys.stdout.flush()
stage("resolve-volume")
volume = Path(sys.argv[1]).resolve()
targets = volume / "targets"
stage("ismount")
if not os.path.ismount(volume):
    sys.stderr.write(f"external build volume is not mounted: {volume}\\n")
    sys.exit(10)
stage("resolve-paths")
root = Path(sys.argv[2]).resolve()
target = Path(sys.argv[3]).resolve()
if volume not in root.parents or targets not in target.parents:
    sys.stderr.write(f"nightly work and Cargo targets must stay on {volume}\\n")
    sys.exit(11)
stage("mkdir")
root.mkdir(parents=True, exist_ok=True)
stage("write")
with tempfile.TemporaryFile(dir=root) as probe:
    probe.write(b"nightly volume access check")
stage("done")
sys.stdout.write(f"resolved-target:{target}\\n")
sys.stdout.flush()
"""


def _close_pipes(proc):
    for stream in (proc.stdout, proc.stderr):
        if stream is not None:
            with contextlib.suppress(OSError):
                stream.close()


def _drain_nonblocking(stream, max_bytes=65536):
    if stream is None:
        return b""
    chunks = []
    total = 0
    with contextlib.suppress(OSError, ValueError):
        fd = stream.fileno()
        os.set_blocking(fd, False)
        while total < max_bytes:
            ready, _, _ = select.select([fd], [], [], 0)
            if not ready:
                break
            try:
                chunk = os.read(fd, min(4096, max_bytes - total))
            except BlockingIOError:
                break
            if not chunk:
                break
            chunks.append(chunk)
            total += len(chunk)
    return b"".join(chunks)


def _probe_retry_delay(attempt, retry_delay):
    if retry_delay is None:
        delays = VOLUME_PROBE_RETRY_DELAYS
        return max(0, delays[min(attempt - 1, len(delays) - 1)])
    if isinstance(retry_delay, (tuple, list)):
        if not retry_delay:
            return 0
        return max(0, retry_delay[min(attempt - 1, len(retry_delay) - 1)])
    return max(0, retry_delay)


def probe_volume_access(volume, run_root, target_dir, timeout=VOLUME_PROBE_TIMEOUT,
                        probe_script=_VOLUME_PROBE_SCRIPT, attempts=VOLUME_PROBE_ATTEMPTS,
                        retry_delay=None, sleep=None):
    """외장 볼륨 마운트·경로 경계·쓰기 접근을 자식 프로세스로 타임아웃 제한해 확인하고, 해석된 target 경로를 반환한다.

    macOS 이동식 볼륨 TCC 대기나 APFS I/O 멈춤은 부모 프로세스의 동기 syscall을 영구 블로킹할 수 있어
    별도 자식 프로세스에서 검사하고, 초과 시 kill만 보낸 뒤 비차단으로 진행 단계를 회수한다.
    일시적 콜드스타트 지연에 대비해 점진적 백오프(5, 15, 30초)로 최대 4회 재시도한 뒤 실패해 잠금을 놓는다.
    """
    if attempts < 1:
        raise ValueError("attempts must be >= 1")
    sleeper = sleep or time.sleep
    last_stage = "startup"
    for attempt in range(1, attempts + 1):
        proc = subprocess.Popen(
            [sys.executable, "-c", probe_script, str(volume), str(run_root), str(target_dir)],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        try:
            rc = proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            with contextlib.suppress(OSError):
                proc.kill()
            output = _drain_nonblocking(proc.stdout).decode("utf-8", errors="replace")
            _close_pipes(proc)
            lines = [line.strip() for line in output.splitlines()
                     if line.strip() and not line.startswith("resolved-target:")]
            last_stage = lines[-1] if lines else "startup"
            if attempt < attempts:
                delay = _probe_retry_delay(attempt, retry_delay)
                if delay:
                    sleeper(delay)
                continue
            raise NightlyError(
                f"external build volume access timed out after {timeout}s "
                f"({attempts} attempt(s), last stage: {last_stage}): {volume}"
            ) from None
        stdout = ""
        stderr = ""
        try:
            if rc == 0 and proc.stdout is not None:
                stdout = proc.stdout.read().decode("utf-8", errors="replace")
            if rc != 0 and proc.stderr is not None:
                stderr = proc.stderr.read().decode("utf-8", errors="replace").strip()
        finally:
            _close_pipes(proc)
        if rc != 0:
            raise NightlyError(
                stderr or f"external build volume access check failed (exit {rc}): {volume}"
            )
        for line in stdout.splitlines():
            if line.startswith("resolved-target:"):
                resolved = line.split(":", 1)[1].strip()
                if resolved:
                    return Path(resolved)
        return Path(target_dir)


def preflight(config):
    if sys.platform != "darwin":
        raise NightlyError("nightly release requires macOS")
    if datetime.now().astimezone().utcoffset() != timedelta(hours=9):
        raise NightlyError("launchd calendar must run in the Mac's Asia/Seoul timezone")
    # launchd는 Documents 접근 권한을 상속하지 않는다. 런타임 입력은 원격 dev뿐이다.
    if not re.fullmatch(r"[\w.-]+/[\w.-]+", config["repo"]):
        raise NightlyError("invalid GitHub repository")
    # target_dir 해석(resolve)까지 타임아웃이 걸린 자식 프로브 안에서 완료해 부모 블로킹을 막는다.
    probe_volume_access(VOLUME, config["run_root"], config["target_dir"])
    for name in ("git", "gh", "cargo", "cargo-nextest", "cargo-deny", "zsh", "lockf", "codesign", "sccache"):
        if not shutil.which(name):
            raise NightlyError(f"required tool is missing: {name}")
    env = dict(os.environ)
    for key in ("CARGO_TARGET_DIR", "CARGO_BUILD_JOBS", "CARGO_BUILD_TARGET_DIR"):
        env.pop(key, None)
    run_idempotent_read(command, ["gh", "api", "user", "--jq", ".login"], env=env, label="gh api user")
    command(["git", "check-ref-format", "--branch", config["branch"]])
    ref_endpoint = f"repos/{config['repo']}/git/ref/heads/{config['branch']}"
    run_idempotent_read(command, ["gh", "api", ref_endpoint, "--jq", ".object.sha"],
                        env=env, label=f"gh api {ref_endpoint}")
    key = Path(config["key_file"])
    if not key.is_file():
        raise NightlyError(f"existing update signing key is missing: {key}")
    public_key = command(["/usr/bin/python3", config["key_tool"],
                          "keygen", "--key-file", key], env=env)
    if not re.fullmatch(r"[0-9a-f]{64}", public_key):
        raise NightlyError("invalid update public key")
    print("Preflight passed (no build, push, tag, or release).", flush=True)
    return public_key


SESSION_ENV = ("KRILL_STATE_DIR", "CLAUDE_CONFIG_DIR", "CODEX_HOME", "KRILL_CLI", "KRILL_ROOT_PATH",
               "KRILL_WORKSPACE_NAME", "KRILL_WORKTREE_PATH")


class Release:
    def __init__(self, config, state_dir, sleep=None, jitter=None, gh_read=None):
        self.config = config
        self.state_dir = state_dir
        self._sleep = sleep
        self._jitter = jitter
        self._gh_read = gh_read
        self.root = Path(config["run_root"])
        self.work = self.root / "repository"
        reason = os.environ.get(REASON_ENV, "").strip()
        raw_target = os.environ.get(VERSION_ENV, "").strip()
        self.target_version = normalize_target_version(raw_target) if raw_target else None
        # CARGO_* 환경변수는 sccache 캐시 키를 오염시키므로 내보내지 않고 상속도 제거한다.
        self.env = dict(os.environ,
                        KRILL_ALLOW_PROTECTED_PUSH=reason or AUTHORIZATION, KRILL_RELEASE_BUILD="1",
                        KRILL_UPDATE_KEY_FILE=config["key_file"], RUSTC_WRAPPER="sccache")
        for key in ("CARGO_TARGET_DIR", "CARGO_BUILD_JOBS", "CARGO_BUILD_TARGET_DIR"):
            self.env.pop(key, None)
        # 예약 실행은 유료 VM이나 사람 전용 가드 탈출구를 상속하지 않는다.
        for key in ("KRILL_GCP_PROJECT", "KRILL_WIN_VM_DIR", "KRILL_PUBLISH_FORCE",
                    "KRILL_RELEASE_SIGNING_KEY", "KRILL_RELEASE_ASSET_DIR", "KRILL_PUBLISH_LOCKED",
                    "KRILL_PUBLICATION_AUDIT_DIR", "KRILL_MOBILE_CLOUD_DIR", REASON_ENV, VERSION_ENV):
            self.env.pop(key, None)
        # 세션에서 직접 돌리면 운영 Krill 상태 폴더와 실제 에이전트 설정 경로를 물려받는다. 검사·테스트가
        # 그 경로에 쓰지 않게 CI와 같은 빈 환경으로 시작한다.
        for key in SESSION_ENV:
            self.env.pop(key, None)
        # 전용 clone에는 저장소 밖 cloud/가 없다. 설치한 체크아웃의 모바일 PWA 배포 도구를 게시 가드에 넘긴다.
        if config.get("mobile_cloud"):
            self.env["KRILL_MOBILE_CLOUD_DIR"] = config["mobile_cloud"]
        self.state = {"started_at": datetime.now().astimezone().isoformat(), "status": "running",
                      "trigger": f"manual: {reason}" if reason else "schedule"}
        # 실행 id → {"last_attempt": int, "runner_unacquired": int, "code_failure": int}.
        self.reruns = {}

    def _sleep_for(self, seconds):
        if seconds <= 0:
            return
        (self._sleep or time.sleep)(seconds)

    def _read_gh(self, endpoint, paginate=False):
        return (self._gh_read or gh_json)(endpoint, paginate=paginate)

    def update(self, **values):
        self.state.update(values)
        write_json(self.state_dir / "status.json", self.state)

    def run(self, *args, timeout=300):
        started = time.monotonic()
        outcome = "passed"
        try:
            return command(args, cwd=self.work, env=self.env, timeout=timeout)
        except BaseException:
            outcome = "failed"
            raise
        finally:
            self.state.setdefault("commands", []).append({"command": list(map(str, args)),
                "seconds": round(time.monotonic() - started, 3), "outcome": outcome})
            self.update()

    def run_read(self, *args, timeout=300):
        return run_idempotent_read(
            self.run, *args,
            sleep=self._sleep,
            label=shlex.join(map(str, args)),
            timeout=timeout,
        )

    def git(self, *args):
        return self.run("git", *args)

    def git_read(self, *args):
        return run_idempotent_read(
            self.git, *args,
            sleep=self._sleep,
            label=shlex.join(("git", *map(str, args))),
        )

    def ancestor(self, older, newer):
        result = subprocess.run(["git", "merge-base", "--is-ancestor", older, newer],
                                cwd=self.work, env=self.env, capture_output=True)
        if result.returncode not in (0, 1):
            raise NightlyError(result.stderr.decode(errors="replace"))
        return result.returncode == 0

    def wait_ci(self, sha, branch, workflows):
        deadline = time.monotonic() + WAIT_CI_DEADLINE
        evidence = Evidence(self.config["repo"], read=self._read_gh)
        consecutive_errors = 0
        while time.monotonic() < deadline:
            # 매번 모든 workflow를 본다. 여러 개가 실패해도 재실행을 한꺼번에 시작한다.
            results, waiting = {}, []
            poll_error = None
            for workflow in sorted(workflows):
                try:
                    try:
                        results[workflow] = evidence.proof(workflow, sha, branch, allow_reuse=branch == "main")
                    except Pending as pending:
                        waiting.append(str(pending))
                    except FailedRun as failed:
                        self.rerun_once(failed.run, workflow=workflow)
                        waiting.append(f"rerunning {workflow} run {failed.run['id']}")
                except EvidenceError as error:
                    poll_error = (workflow, error)
                    break
            if poll_error is not None:
                workflow, error = poll_error
                consecutive_errors += 1
                if consecutive_errors > MAX_TRANSIENT_EVIDENCE_ERRORS:
                    raise error
                delay = TRANSIENT_EVIDENCE_BACKOFFS[
                    min(consecutive_errors - 1, len(TRANSIENT_EVIDENCE_BACKOFFS) - 1)
                ]
                print(
                    f"Transient CI API error during wait_ci ({workflow}, "
                    f"attempt {consecutive_errors}/{MAX_TRANSIENT_EVIDENCE_ERRORS}); "
                    f"retrying in {delay}s: {error}",
                    flush=True,
                )
                self._sleep_for(delay)
                continue
            consecutive_errors = 0
            if not waiting:
                self.update(ci={**self.state.get("ci", {}), branch: results})
                return results
            print("; ".join(waiting), flush=True)
            self._sleep_for(30)
        raise NightlyError(f"CI timed out at {sha} ({branch})")

    def rerun_once(self, run, workflow=None):
        """실패한 workflow 실행을 원인별로 분류해 예산 안에서 다시 돌린다.

        - 순수 러너 미할당(`runner_unacquired`): 지터 지수 백오프(60~300s ±15%)로 최대 8회 재시도.
        - 실제/혼합 코드·테스트 실패(`code_failure`): 보수적으로 1회만 재시도해 진짜 회귀를 빠르게 중단.
        - CI 검증 워크플로(release.yml 외)는 --failed를 우선 사용해 통과한 잡의 러너 점유를 피하고,
          --failed가 실패하면 전체 재실행으로 폴백한다. release.yml은 attempt 정합성을 위해 전체 재실행한다."""
        run_id, attempt = run["id"], run.get("run_attempt", 1)
        wf = workflow_filename(run, workflow) or workflow or "unknown"
        tracker = self.reruns.get(run_id)
        if tracker is not None and attempt <= tracker["last_attempt"]:
            return None  # 재실행 요청이 아직 API에 반영되지 않았다.

        classification = classify_run_failure(self.config["repo"], run, read=self._read_gh)
        kind = classification["kind"]
        budget = MAX_RUNNER_UNACQUIRED_RERUNS if kind == "runner_unacquired" else MAX_CODE_RERUNS
        used = tracker[kind] if tracker is not None else 0

        if used >= budget:
            raise NightlyError(
                f"run {run_id} ({wf}) failed again after {used}/{budget} {kind} rerun(s) "
                f"(unacquired={classification['unacquired_jobs']}, "
                f"failed={classification['code_failure_jobs']}): {run.get('html_url', '')}"
            )

        attempt_num = used + 1
        if kind == "runner_unacquired":
            base_delay = RUNNER_UNACQUIRED_BACKOFFS[min(used, len(RUNNER_UNACQUIRED_BACKOFFS) - 1)]
            backoff = jittered_backoff(base_delay, jitter=self._jitter)
        else:
            backoff = 0.0

        print(
            f"CI rerun: workflow={wf} run={run_id} run_attempt={attempt} "
            f"classification={kind} attempt {attempt_num}/{budget} backoff={backoff:.1f}s "
            f"unacquired={classification['unacquired_jobs']} "
            f"failed={classification['code_failure_jobs']} "
            f"ignored_aggregators={classification['ignored_aggregators']}",
            flush=True,
        )

        if backoff > 0:
            self._sleep_for(backoff)

        if wf == "release.yml":
            self.run("gh", "run", "rerun", str(run_id), "--repo", self.config["repo"])
        else:
            try:
                self.run("gh", "run", "rerun", str(run_id), "--failed", "--repo", self.config["repo"])
            except NightlyError:
                self.run("gh", "run", "rerun", str(run_id), "--repo", self.config["repo"])

        if tracker is None:
            tracker = {"last_attempt": attempt, "runner_unacquired": 0, "code_failure": 0}
            self.reruns[run_id] = tracker
        tracker["last_attempt"] = attempt
        tracker[kind] = attempt_num
        self.update(
            ci_reruns=sorted(self.reruns),
            ci_rerun_details={str(rid): dict(info) for rid, info in sorted(self.reruns.items())},
        )
        notify(
            f"Krill 릴리스 CI 실패 ({wf}, {kind}, 재시도 {attempt_num}/{budget}, 대기 {backoff:.0f}s): "
            f"{run.get('html_url') or run_id}"
        )
        return classification

    def settle_checks(self, sha):
        """게시 가드는 이 SHA의 모든 check-run이 성공이어야 통과한다. 진행 중인 workflow 실행은 끝날 때까지 기다리고,
        실패·취소된 실행은 원인별 예산 안에서 다시 돌린다(예: 게시 실패 뒤 재개할 때 이미 dev로 올라간 출고 커밋의 dev push CI)."""
        deadline = time.monotonic() + SETTLE_CHECKS_DEADLINE
        endpoint = f"repos/{self.config['repo']}/actions/runs?head_sha={sha}&per_page=100"
        consecutive_errors = 0
        while time.monotonic() < deadline:
            try:
                runs = [run for page in self._read_gh(endpoint, paginate=True) for run in page["workflow_runs"]]
                waiting = [run for run in runs if run["status"] != "completed"]
                for run in runs:
                    if run["status"] == "completed" and run["conclusion"] not in ("success", "skipped"):
                        self.rerun_once(run, workflow=workflow_filename(run) or None)
                        waiting.append(run)
            except EvidenceError as error:
                consecutive_errors += 1
                if consecutive_errors > MAX_TRANSIENT_EVIDENCE_ERRORS:
                    raise
                delay = TRANSIENT_EVIDENCE_BACKOFFS[
                    min(consecutive_errors - 1, len(TRANSIENT_EVIDENCE_BACKOFFS) - 1)
                ]
                print(
                    f"Transient CI API error during settle_checks "
                    f"(attempt {consecutive_errors}/{MAX_TRANSIENT_EVIDENCE_ERRORS}); "
                    f"retrying in {delay}s: {error}",
                    flush=True,
                )
                self._sleep_for(delay)
                continue
            consecutive_errors = 0
            if not waiting:
                return
            print(f"waiting for {len(waiting)} workflow run(s) on {sha[:12]} before publishing", flush=True)
            self._sleep_for(30)
        raise NightlyError(f"workflow runs on {sha} did not finish before publishing")

    def write_korean_notes(self, version, published):
        """Release 커밋에 이 버전의 한국어 변경 사항을 넣는다. 번역 실패는 게시를 막지 않는다(앱은 영어로 대신한다)."""
        path = self.work / KOREAN_NOTES
        if not path.is_file():
            return
        notes = json.loads(path.read_text(encoding="utf-8"))
        if version in notes:
            return
        titles = release_titles(self.git("log", "--no-merges", "--format=%s", f"{published}..HEAD"))[:60]
        if not titles:
            return
        translator = Path(self.config.get("translator", TRANSLATOR))
        try:
            with tempfile.TemporaryDirectory() as neutral:
                # 저장소 밖에서 실행해 저장소 지침·훅을 읽히지 않는다.
                output = command([translator, "-p", "--model", "haiku",
                                  KOREAN_PROMPT + "\n".join(f"- {title}" for title in titles)],
                                 cwd=neutral, env=self.env, timeout=300)
            items = korean_items(output)
        except (NightlyError, ValueError, OSError, subprocess.TimeoutExpired) as error:
            self.update(korean_notes=f"skipped: {error}")
            print(f"Korean release notes skipped: {error}", flush=True)
            return
        path.write_text(json.dumps({version: items, **notes}, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        self.git("add", str(KOREAN_NOTES))
        self.update(korean_notes=f"added {len(items)} items")

    def prepare(self):
        self.root.mkdir(parents=True, exist_ok=True)
        if not self.work.exists():
            command(["git", "init", "--initial-branch=nightly", self.work])
            self.git("config", "krill.nightlyOwned", "true")
            self.git("remote", "add", "origin", f"https://github.com/{self.config['repo']}.git")
        if self.git("config", "--get", "krill.nightlyOwned") != "true":
            raise NightlyError("refusing to reset a repository not created by this scheduler")
        # 개발 체크아웃은 읽기만 하고 reset/clean은 전용 clone에만 실행한다.
        self.git("reset", "--hard")
        self.git("clean", "-fdx")
        self.git_read("fetch", "--prune", "--tags", "origin")
        main = self.git("rev-parse", "origin/main")
        remote = self.git("rev-parse", f"origin/{self.config['branch']}")
        published_release = json.loads(self.run_read("gh", "release", "view", "--repo", self.config["repo"],
                                                     "--json", "tagName,assets"))
        latest = published_release["tagName"]
        published = self.git("rev-parse", f"refs/tags/{latest}^{{commit}}")
        self.update(source_head=remote, base_main=main, previous_release=latest)
        floor = self.config.get("after_release")
        if floor and version_tuple(latest.removeprefix("v")) < version_tuple(floor):
            self.update(status="skipped", reason=f"waiting for the existing v{floor} release owner")
            return None
        if floor and latest == f"v{floor}":
            required = {f"Krill-{floor}.dmg", f"Krill-{floor}-windows-x64.zip", "latest.json", "latest-windows.json"}
            available = {asset["name"] for asset in published_release.get("assets", [])}
            if not required.issubset(available):
                self.update(status="skipped", reason=f"waiting for v{floor} macOS/Windows release assets")
                return None
        pending_file = self.state_dir / "pending.json"
        pending = json.loads(pending_file.read_text()) if pending_file.exists() else {}
        if pending.get("candidate_head") == published and latest != pending.get("previous_release"):
            # 원격 create 뒤 응답/readback이 실패해도 증거를 버리거나 단순 skip하지 않는다.
            audit = self.root / "publications" / published
            plan = audit / "publication.json"
            if not plan.is_file():
                raise NightlyError("published candidate has no preserved signed plan; operator readback required")
            self.git("checkout", "--detach", published)
            self.run("/usr/bin/python3", "packaging/release_verify.py", "verify", "--plan", plan,
                              "--head", published, "--repo", self.config["repo"],
                              "--public-key", self.state["public_key"], "--output", audit / "public-verification.json", timeout=1800)
            proof = json.loads((audit / "public-verification.json").read_text())
            if proof.get("head") != published or len(proof.get("verified_assets", [])) != 11:
                raise NightlyError("recovered publication readback does not match the complete candidate")
            write_json(audit / "public-verification.json", proof)
            self.update(status="published", tag=latest, publication=proof, readback_recovered=True)
            pending_file.unlink()
            return None
        def skip_unchanged():
            required = {f"Krill-{latest[1:]}.dmg", f"Krill-{latest[1:]}-windows-x64.zip", "latest.json", "latest-windows.json"}
            if not required.issubset({asset["name"] for asset in published_release.get("assets", [])}):
                raise NightlyError("latest release is incomplete; refusing a no-change success")
            self.update(status="skipped", reason="no committed changes since the last published release")

        if all(self.ancestor(sha, published) for sha in (remote, main)):
            skip_unchanged()
            return None
        # 출고 재료는 dev 하나다. main은 출고된 커밋만 fast-forward로 따라가므로 dev에 없는 main 커밋은 없어야 한다.
        # main까지 올렸지만 게시·dev 반영 전에 멈춘 후보는 아래에서 이어서 끝낸다.
        if not self.ancestor(main, remote) and main != pending.get("candidate_head"):
            raise NightlyError(f"origin/main has commits missing from origin/{self.config['branch']}; "
                               "merge main into it first (releases are cut from that branch only)")
        branch = CANDIDATE_BRANCH
        created = datetime.fromisoformat(pending["created_at"]) if pending.get("created_at") else None
        age = (datetime.now().astimezone() - created).total_seconds() if created else float("inf")
        # main까지 올라갔는데 main CI 등으로 게시 전에 멈췄으면 sync_dev가 dev도 이미 옮겼다. 그 커밋을 끝까지 게시한다.
        promoted = main == pending.get("candidate_head")
        if (0 <= age < 23 * 3600 and pending.get("validation_context") == self.state.get("validation_context")
                and pending.get("previous_release") == latest
                and (promoted or not self.target_version or pending.get("version") == self.target_version)
                and (promoted or (pending.get("source_head") == remote and main == pending.get("base_main")))):
            candidate = pending["candidate_head"]
            if promoted or (self.ancestor(remote, candidate) and self.ancestor(main, candidate)):
                self.git("checkout", "-B", branch, candidate)
                self.update(**pending, resumed=True)
                return candidate, branch, pending["version"], pending["base_main"]
        self.git("checkout", "-B", branch, remote)
        for field in ("user.name", "user.email"):
            self.git("config", field, self.config[field])
        self.git("config", "core.hooksPath", "scripts/hooks")
        # dev가 출고 커밋을 병합 커밋으로 받았으면 조상은 아니어도 내용은 같을 수 있다.
        if self.git("rev-parse", "HEAD^{tree}") == self.git("rev-parse", f"{published}^{{tree}}"):
            skip_unchanged()
            return None
        manifest = self.work / "Cargo.toml"
        text = manifest.read_text()
        pattern = r'(?ms)(^\[workspace\.package\]\n.*?^version = ")([^"\n]+)(")'
        match = re.search(pattern, text)
        if match is None:
            raise NightlyError("workspace version is missing")
        version = bump_version(match[2], latest.removeprefix("v"), self.target_version)
        manifest.write_text(re.sub(pattern, lambda item: item[1] + version + item[3], text, count=1))
        self.run("cargo", "update", "--workspace", "--offline")
        self.run("python3", "docs/licensing/generate_notices.py", timeout=900)
        self.write_korean_notes(version, published)
        self.git("add", "Cargo.toml", "Cargo.lock", "THIRD_PARTY_NOTICES.md")
        self.git("commit", "-m", f"Release v{version}\n\nNightly-Source: {remote}\nNightly-Main: {main}\nNightly-Candidate: {datetime.now().astimezone().isoformat()}")
        sha = self.git("rev-parse", "HEAD")
        self.update(candidate_head=sha, candidate_branch=branch, version=version,
                    created_at=datetime.now().astimezone().isoformat())
        write_json(self.state_dir / "pending.json", {key: self.state.get(key) for key in (
            "source_head", "base_main", "previous_release", "candidate_head", "candidate_branch", "version", "created_at", "validation_context")})
        return sha, branch, version, main

    def sync_dev(self, sha):
        """main에 올린 출고 커밋을 dev에도 넣어 다음 후보가 dev에서 바로 나오게 한다.

        출고는 이미 main에 올라갔으므로 실패해도 게시를 막지 않고 기록만 남긴다. 다음 실행의 prepare가
        main이 dev에 없다며 멈추므로 놓치지 않는다.
        """
        branch = self.config["branch"]
        try:
            self.git_read("fetch", "origin", branch)
            dev = self.git("rev-parse", f"origin/{branch}")
            if self.ancestor(sha, dev):
                result = "already contained"
            elif self.ancestor(dev, sha):
                self.git("push", "origin", f"{sha}:refs/heads/{branch}")
                result = "fast-forwarded"
            else:
                # 검사하는 동안 dev가 움직였다. 출고 커밋은 버전 파일만 바꾸므로 병합 커밋으로 넣는다.
                self.git("checkout", "-B", "nightly-dev-sync", dev)
                try:
                    self.git("merge", "--no-edit", sha)
                    self.git("push", "origin", f"HEAD:refs/heads/{branch}")
                finally:
                    subprocess.run(["git", "merge", "--abort"], cwd=self.work, env=self.env, capture_output=True)
                    self.git("checkout", "-f", CANDIDATE_BRANCH)
                result = "merged"
        except NightlyError as error:
            result = f"failed: {error}"
        self.update(dev_sync=result)

    def publish(self):
        public_key = preflight(self.config)
        flags = {key: value for key, value in self.env.items() if key.startswith(("RUST", "CARGO_", "CC", "CXX"))
                 or key in ("SDKROOT", "MACOSX_DEPLOYMENT_TARGET", "CFLAGS", "CXXFLAGS", "LDFLAGS")}
        self.update(public_key=public_key, validation_context={"rustc": command(["rustc", "-Vv"], env=self.env),
                    "flags": flags, "public_key": public_key, "repository": self.config["repo"]})
        prepared = self.prepare()
        if prepared is None:
            return
        sha, branch, version, main = prepared
        self.update(step="start-native-builds-and-ci")
        for test in ("test_ci_evidence.py", "test_release_check.py", "test_release_verify.py", "test_nightly.py", "test_publish.py",
                     "macos/test_pipeline.py", "homebrew/test_release.py"):
            self.run("/usr/bin/python3", "packaging/" + test)
        self.run("/bin/bash", "scripts/public-surface.sh")
        # 안정된 후보 브랜치의 캐시를 다음 날에도 사용한다. main/tag에는 강제 push하지 않는다.
        remote_ref = self.git_read("ls-remote", "origin", "refs/heads/" + branch)
        previous = remote_ref.split()[0] if remote_ref else ""
        if previous != sha:
            self.git("push", f"--force-with-lease=refs/heads/{branch}:{previous}", "origin", f"HEAD:refs/heads/{branch}")
        if previous == sha:
            # 재개할 때 이미 실패한 workflow는 로컬 검사와 겹치게 지금 다시 돌린다.
            evidence = Evidence(self.config["repo"], read=self._read_gh)
            for workflow in ("ci.yml", "ci-macos.yml", "ci-windows.yml"):
                try:
                    evidence.proof(workflow, sha, branch)
                except FailedRun as failed:
                    try:
                        self.rerun_once(failed.run, workflow=workflow)
                    except EvidenceError as error:
                        print(f"Deferring rerun check for {workflow} to wait_ci after transient API error: {error}", flush=True)
                except Pending:
                    pass
                except EvidenceError as error:
                    print(f"Deferring resume probe for {workflow} to wait_ci after transient API error: {error}", flush=True)
        native_exists = False
        if previous == sha:
            try:
                Evidence(self.config["repo"], read=self._read_gh).proof("release.yml", sha, branch)
                native_exists = True
            except Pending as waiting:
                native_exists = waiting.run is not None
            except FailedRun as failed:
                try:
                    self.rerun_once(failed.run, workflow="release.yml")
                except EvidenceError as error:
                    print(f"Deferring rerun check for release.yml to wait_ci after transient API error: {error}", flush=True)
                native_exists = True
            except EvidenceError as error:
                print(f"Deferring resume probe for release.yml to wait_ci after transient API error: {error}", flush=True)
        if not native_exists:
            self.run("gh", "workflow", "run", "release.yml", "--repo", self.config["repo"], "--ref", branch,
                     "-f", f"tag=v{version}", "-f", "build_only=true", "-f", f"public_key={public_key}")
        # 원격 검사가 실행되는 동안 같은 후보의 로컬 전체·메모리·생존 검사를 진행한다.
        self.update(step="full-local-checks")
        receipt = self.root / "staging" / sha / "validation.json"
        if receipt.exists():
            self.run("/usr/bin/python3", "packaging/release_check.py", "verify", "--head", sha,
                     "--receipt", receipt, "--key-file", self.config["key_file"])
        else:
            if receipt.parent.exists():
                shutil.rmtree(receipt.parent)
            with quiet_builds():
                self.run("/usr/bin/python3", "packaging/release_check.py", "validate", "--head", sha,
                         "--directory", receipt.parent, "--key-file", self.config["key_file"],
                         "--target-dir", self.config["target_dir"], timeout=21600)
        self.update(step="wait-native-builds-and-ci", validation_receipt=str(receipt))
        results = self.wait_ci(sha, branch, {"ci.yml", "ci-macos.yml", "ci-windows.yml", "release.yml"})
        build_id = results["release.yml"]["run_id"]
        assets = self.root / "assets" / sha
        if assets.exists():
            shutil.rmtree(assets)
        from nightly_assets import download_artifact, import_assets
        attempt = results["release.yml"]["attempt"]
        artifacts = []
        for name in (f"krill-windows-{version}",):
            artifacts.append(download_artifact(self.config["repo"], build_id, attempt,
                             f"{name}-attempt-{attempt}", assets, sha))
        self.update(artifacts=artifacts)
        verified = self.root / "verified" / sha
        if verified.exists():
            shutil.rmtree(verified)
        import_assets(assets, verified, version, sha, public_key)
        self.update(step="promote-main", native_build_run=build_id)
        self.git_read("fetch", "origin", "main")
        current_main = self.git("rev-parse", "origin/main")
        if current_main not in (main, sha):
            raise NightlyError("main changed during validation; candidate retained, retry next night")
        if self.git("rev-parse", "HEAD") != sha or self.git("status", "--porcelain"):
            raise NightlyError("candidate changed after validation")
        if current_main != sha:
            self.git("push", "origin", "HEAD:refs/heads/main")
        # dev 반영은 게시 뒤에 한다. 먼저 dev로 옮기면 같은 SHA에 dev push CI(Windows 전체 약 20분)가 새로 돌아
        # 게시 가드가 "check-runs not all green"으로 막혔다(v0.4.21, v0.4.24). 게시가 실패해도 main에 올라간
        # 출고 커밋은 dev에 넣어 다음 후보가 dev에서 바로 나오게 한다.
        try:
            self.wait_ci(sha, "main", {"ci.yml", "ci-macos.yml", "ci-windows.yml"})
            self.settle_checks(sha)
            self.update(step="publish")
            self.env["KRILL_RELEASE_ASSET_DIR"] = str(verified)
            self.env["KRILL_PUBLICATION_AUDIT_DIR"] = str(self.root / "publications" / sha)
            self.env["KRILL_PUBLISH_LOCKED"] = "1"
            self.run("/bin/bash", "packaging/publish-github.sh", "--repo", self.config["repo"],
                     "--verified-release", receipt, timeout=7200)
            verification = json.loads((self.root / "publications" / sha / "public-verification.json").read_text())
            if verification.get("head") != sha or verification.get("tag") != f"v{version}" or len(verification.get("verified_assets", [])) != 11:
                raise NightlyError("publication readback is missing or does not match the complete candidate")
            self.update(publication=verification)
            (self.state_dir / "pending.json").unlink(missing_ok=True)
            self.update(status="published", step="done", tag=f"v{version}",
                        finished_at=datetime.now().astimezone().isoformat())
        finally:
            self.sync_dev(sha)


def notify(text):
    """결과를 알린다. 알림이 실패해도 배포 결과와 종료 코드는 바꾸지 않는다."""
    if not NOTIFIER.exists():
        return
    try:
        sent = subprocess.run([str(NOTIFIER), "알림-크론"], input=text, text=True, capture_output=True, timeout=60)
        if sent.returncode:
            print(f"notify failed: {sent.stderr.strip()}", flush=True)
    except (OSError, subprocess.SubprocessError) as error:
        print(f"notify failed: {error}", flush=True)


def outcome(state):
    name = "Krill 수동 릴리스" if str(state.get("trigger")).startswith("manual") else "Krill nightly"
    status = state.get("status")
    if status == "published":
        return f"{name} 배포 완료: {state.get('tag')}"
    if status == "skipped":
        return f"{name} 건너뜀: {state.get('reason')}"
    return f"{name} 실패: {state.get('error') or status}\n로그: {state.get('log')}"


@contextlib.contextmanager
def quiet_builds():
    """출고 로컬 검사 동안 이 맥의 다른 cargo 빌드가 새로 시작하지 않게 한다. 메모리 예산·GUI kill -9 생존·프레임
    예산 게이트가 다른 에이전트의 빌드 부하 때문에 코드 문제 없이 실패하던 것을 줄인다. 이미 돌고 있는 빌드는
    끝까지 돈다. 프로세스가 죽으면 잠금도 풀린다."""
    QUIET_BUILDS_LOCK.parent.mkdir(parents=True, exist_ok=True)
    with QUIET_BUILDS_LOCK.open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        yield


def start(config_path, reason, version=""):
    """수동 출고: 설치된 실행기의 `run`을 터미널·에이전트 세션과 분리된 프로세스로 띄우고 바로 돌아온다.

    예약 실행과 같은 전용 clone·후보 브랜치(캐시가 쌓인 release/nightly)·상태 파일을 쓰므로, 실패 원인을 dev에서
    고친 뒤 같은 명령을 다시 실행하면 유효한 후보·검사 결과를 이어 쓴다. 진행 상황은 status.json과 로그에 남는다.
    """
    if not reason.strip():
        raise NightlyError("--reason must state the user's release instruction (protected push audit)")
    target_version = normalize_target_version(version) if version.strip() else ""
    state_dir = config_path.parent
    runner = state_dir / "nightly.py"
    if not runner.is_file():
        raise NightlyError("nightly runner is not installed; run `python3 packaging/nightly.py install` first")
    if run_lock_held(state_dir):
        raise NightlyError(f"a release run is already in progress; see {state_dir / 'status.json'}")
    LOGS.mkdir(parents=True, exist_ok=True)
    launch_log = LOGS / (datetime.now().strftime("%Y%m%d-%H%M%S") + "-start.log")
    child_env = dict(os.environ, **{REASON_ENV: reason.strip()})
    if target_version:
        child_env[VERSION_ENV] = target_version
    else:
        child_env.pop(VERSION_ENV, None)
    with launch_log.open("ab") as output:
        child = subprocess.Popen([sys.executable, str(runner), "run", "--config", str(config_path)],
                                 cwd=state_dir, stdin=subprocess.DEVNULL, stdout=output, stderr=subprocess.STDOUT,
                                 env=child_env, start_new_session=True)
    try:
        code = child.wait(timeout=START_GRACE)
    except subprocess.TimeoutExpired:
        print(f"Release runner started (pid {child.pid}). Status: {state_dir / 'status.json'}; logs: {LOGS}")
        return child.pid
    raise NightlyError(f"release runner exited early ({code}); see {launch_log}")


def _run_release_locked(config, state_dir):
    LOGS.mkdir(parents=True, exist_ok=True)
    log = LOGS / (datetime.now().strftime("%Y%m%d-%H%M%S") + ".log")
    with log.open("a", buffering=1) as stream, contextlib.redirect_stdout(stream), contextlib.redirect_stderr(stream):
        release = Release(config, state_dir)
        release.update(log=str(log))
        try:
            release.publish()
        except BaseException as error:
            release.update(status="failed", error=str(error), finished_at=datetime.now().astimezone().isoformat())
            print(f"Nightly stopped: {error}", flush=True)
            raise
        finally:
            notify(outcome(release.state))


def run_release(config, state_dir):
    state_dir.mkdir(parents=True, exist_ok=True)
    if state_dir.resolve() in _HELD_RUN_LOCKS:
        _run_release_locked(config, state_dir)
        return
    with (state_dir / "run.lock").open("a") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            print("Another nightly release is running; skipped.", flush=True)
            return
        _run_release_locked(config, state_dir)


def run_lock_held(state_dir):
    lock_path = state_dir / "run.lock"
    if not lock_path.exists():
        return False
    with lock_path.open("a") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return True
        fcntl.flock(lock, fcntl.LOCK_UN)
    return False


def record_dispatch(config_path, action, terminal, attempt):
    write_json(config_path.parent / "dispatch.json", {
        "dispatched_at": datetime.now().astimezone().isoformat(),
        "action": action,
        "terminal": terminal,
        "attempt": attempt,
    })


def dispatch(config, config_path, preflight_only=False):
    # macOS TCC 권한은 launchd 자식에게 상속되지 않는다. 권한이 있는 Orca 호스트에서 셸을 연다.
    # AI 에이전트를 시작하지 않고 결정적인 실행기만 호출한다.
    cli = config["orca_cli"]
    action = "preflight" if preflight_only else "run"
    shell = "exec " + shlex.join(["/usr/bin/python3", str(SUPPORT / "nightly.py"), action, "--config", str(config_path)])
    last_error = None
    for attempt in range(1, DISPATCH_ATTEMPTS + 1):
        try:
            command([cli, "open", "--json"], cwd=SUPPORT)
            result = json.loads(command([cli, "terminal", "create", "--worktree", config["workspace"],
                                         "--title", "Krill nightly " + action, "--command", shell, "--json"], cwd=SUPPORT))
            if not result.get("ok"):
                raise NightlyError("Orca did not accept the nightly shell launch")
            record_dispatch(config_path, action, result["result"]["terminal"]["handle"], attempt)
            return
        except (NightlyError, json.JSONDecodeError, KeyError, TypeError) as error:
            last_error = error
            print(f"Nightly dispatch attempt {attempt}/{DISPATCH_ATTEMPTS} failed: {error}", flush=True)
            if attempt < DISPATCH_ATTEMPTS and not (action == "run" and run_lock_held(config_path.parent)):
                time.sleep(DISPATCH_RETRY_DELAY)
            if action == "run" and run_lock_held(config_path.parent):
                print("Nightly run already holds run.lock; skipping duplicate launch.", flush=True)
                record_dispatch(config_path, action, "recovered-via-run-lock", attempt)
                return
    raise last_error


def install(source, after_release=None):
    SUPPORT.mkdir(parents=True, exist_ok=True)
    with (SUPPORT / "run.lock").open("w") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as error:
            raise NightlyError("nightly is running; install after it finishes") from error
        install_locked(source, after_release)


def install_locked(source, after_release=None):
    source = source.resolve()
    origin = command(["git", "remote", "get-url", "origin"], cwd=source)
    match = re.fullmatch(r"(?:https://github\.com/|git@github\.com:)([\w.-]+/[\w.-]+?)(?:\.git)?", origin)
    if not match:
        raise NightlyError("origin must be a GitHub repository")
    config = {"branch": "dev", "repo": match[1],
              "run_root": str(VOLUME / "nightly"), "target_dir": str(TARGETS / "krill-publish"),
              "key_file": str(keychain_path(Path.home())) + ".ed25519.key",
              "key_tool": str(source / "packaging/macos/ed25519_manifest.py"),
              "mobile_cloud": str(source / "cloud/mobile")}
    cli = shutil.which("orca")
    if not cli:
        raise NightlyError("Orca CLI is required to run on the external build volume from a scheduled job")
    workspace = json.loads(command([cli, "worktree", "current", "--json"], cwd=source))
    config["orca_cli"] = cli
    config["workspace"] = "id:" + workspace["result"]["worktree"]["id"]
    previous = json.loads(CONFIG.read_text()) if CONFIG.exists() else {}
    same_repo = previous.get("repo") == config["repo"]
    if same_repo and previous.get("workspace"):
        config["workspace"] = previous["workspace"]
    if same_repo and not (source / "cloud/mobile").is_dir() and previous.get("mobile_cloud"):
        config["mobile_cloud"] = previous["mobile_cloud"]
    if after_release:
        version_tuple(after_release)
        config["after_release"] = after_release
    elif same_repo and previous.get("after_release"):
        config["after_release"] = previous["after_release"]
    for field in ("user.name", "user.email"):
        config[field] = command(["git", "config", "--get", field], cwd=source)
    preflight(config)
    SUPPORT.mkdir(parents=True, exist_ok=True)
    LOGS.mkdir(parents=True, exist_ok=True)
    for name in ("nightly.py", "nightly_assets.py", "ci_evidence.py"):
        shutil.copyfile(source / "packaging" / name, SUPPORT / name)
    shutil.copyfile(source / "packaging/macos/ed25519_manifest.py", SUPPORT / "ed25519_manifest.py")
    # nightly.py imports `macos.identity_paths`; the installed runner needs the same package layout.
    (SUPPORT / "macos").mkdir(exist_ok=True)
    shutil.copyfile(source / "packaging/macos/identity_paths.py", SUPPORT / "macos/identity_paths.py")
    config["key_tool"] = str(SUPPORT / "ed25519_manifest.py")
    write_json(CONFIG, config)
    CONFIG.chmod(0o600)
    PLIST.parent.mkdir(parents=True, exist_ok=True)
    domain = f"gui/{os.getuid()}"
    # 기존 잡이 있으면 교체한다. 설치 즉시 배포를 실행하지 않는다.
    loaded = subprocess.run(["launchctl", "print", f"{domain}/{LABEL}"], capture_output=True).returncode == 0
    if loaded:
        command(["launchctl", "bootout", f"{domain}/{LABEL}"])
    with PLIST.open("wb") as stream:
        plistlib.dump(launch_agent(SUPPORT / "nightly.py", CONFIG, LOGS), stream)
    command(["plutil", "-lint", PLIST])
    command(["launchctl", "enable", f"{domain}/{LABEL}"])
    command(["launchctl", "bootstrap", domain, PLIST])
    print(f"Installed {LABEL}: every day at 00:00 Asia/Seoul; first release runs on schedule.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("install", "preflight", "dispatch", "start", "run", "status", "uninstall"))
    parser.add_argument("--source", type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument("--config", type=Path, default=CONFIG)
    parser.add_argument("--preflight-only", action="store_true", help="dispatch a build-free background probe")
    parser.add_argument("--after-release", help="install: wait for this existing stable version to be published first")
    parser.add_argument("--reason", default="", help="start: the user's release instruction (protected push reason)")
    parser.add_argument("--version", "--release-version", dest="release_version", default="",
                        help="start: explicit target semantic version (e.g. 0.5.0)")
    args = parser.parse_args()
    signal.signal(signal.SIGTERM, lambda *_: sys.exit("nightly received SIGTERM"))
    if args.action == "install":
        install(args.source, args.after_release)
    elif args.action == "uninstall":
        command(["launchctl", "bootout", f"gui/{os.getuid()}/{LABEL}"])
        PLIST.unlink(missing_ok=True)
        print("Nightly schedule removed; logs and receipts retained.")
    elif args.action == "status":
        command(["launchctl", "print", f"gui/{os.getuid()}/{LABEL}"])
        status = args.config.parent / "status.json"
        print(status.read_text() if status.exists() else "Waiting for first scheduled run.")
    else:
        config = json.loads(args.config.read_text())
        if args.action == "preflight":
            preflight(config)
        elif args.action == "start":
            start(args.config, args.reason, args.release_version)
        elif args.action == "dispatch":
            try:
                dispatch(config, args.config, args.preflight_only)
            except BaseException as error:
                notify(f"Krill nightly 시작 실패: {error}")
                raise
        else:
            # run.lock을 먼저 확인·획득해 다른 nightly/수동 실행과 겹친 예약 실행이 PUBLISH_LOCK 오류로
            # 실패하지 않고 정상 건너뜀(exit 0)으로 끝나게 한다.
            state_dir = args.config.parent
            state_dir.mkdir(parents=True, exist_ok=True)
            with (state_dir / "run.lock").open("a") as run_lock:
                try:
                    fcntl.flock(run_lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                except BlockingIOError:
                    print("Another nightly release is running; skipped.", flush=True)
                    return
                lock_key = state_dir.resolve()
                _HELD_RUN_LOCKS.add(lock_key)
                try:
                    # BSD lockf와 같은 flock 잠금을 실행기 자신이 보유한다. 취소 시 자식 정리 뒤 해제한다.
                    with PUBLISH_LOCK.open("a") as lock:
                        try:
                            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                        except BlockingIOError as error:
                            raise NightlyError("another publisher holds the shared release lock") from error
                        run_release(config, state_dir)
                finally:
                    _HELD_RUN_LOCKS.discard(lock_key)


if __name__ == "__main__":
    main()
