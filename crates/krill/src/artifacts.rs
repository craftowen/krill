//! `krill artifacts`: HTML·Markdown 파일을 share.krill.page에 공유·갱신·회수·조회·삭제한다.
//!
//! Orca `orca artifacts` CLI를 본뜬다. HTTP 크레이트를 늘리지 않으려고 `curl`을 자식 프로세스로 부른다.
//! 토큰이 `ps`에 보이지 않게 헤더는 0600 임시 파일(`-H @file`)로, 본문은 stdin으로 넘긴다.
//! `share`·`update`는 기기 단위 공개 게이트([`krill_proto::artifacts::sharing_enabled`], 기본 꺼짐)가
//! 켜져 있을 때만 동작한다. `--json`이면 실패도 `{"error":{"code","message"}}`로 stdout에 낸다.

mod lint;
mod scaffold;

use krill_proto::os::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs::{self, DirBuilder, OpenOptions};
#[cfg(not(windows))]
use std::io::Read as _;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};

use krill_proto::artifacts::{
    self as schema, Archetype, ArtifactTheme, ErrorDetail, ErrorOutput, LinkStatus,
    SHARING_DISABLED_CODE, SHARING_DISABLED_NEXT_STEPS,
};
use krill_proto::daemon;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const USAGE: &str =
    "usage: krill artifacts init <file> [--archetype <report|brief|explorer|variants|deck>] [--theme <paper|light>] [--title <title>] [--force] [--json]
       krill artifacts lint <file> [--strict] [--json]
       krill artifacts share <file> [--title <title>] [--expires-in <days|never>] [--strict] [--api-url <url>] [--json]
       krill artifacts update <file> [--title <title>] [--expires-in <days|never>] [--strict] [--api-url <url>] [--json]
       krill artifacts retention <slug> --expires-in <days|never> [--api-url <url>] [--json]
       krill artifacts unshare <file> [--api-url <url>] [--json]
       krill artifacts status <file> [--api-url <url>] [--json]
       krill artifacts list [--cursor <cursor>] [--api-url <url>] [--json]
       krill artifacts delete|rm <slug> [--api-url <url>] [--json]";
const DEFAULT_API_URL: &str = "https://share.krill.page";
const MAX_BYTES: u64 = schema::MAX_CONTENT_BYTES;
const TOKEN_FILE: &str = "artifact-token";
const SHARES_FILE: &str = "artifact-shares.json";
const PENDING_FILE: &str = "artifact-pending.json";
const LIST_CACHE_FILE: &str = "artifact-list-cache.json";
const LIST_CACHE_LIMIT: usize = 50;
/// krilld가 Google 로그인 뒤 저장하는 기기 세션(`crates/krilld/src/mobile/relay_auth.rs`).
const ACCOUNT_SESSION_FILE: &str = "mobile-relay-session.json";
const ACCOUNT_ORIGIN: &str = "https://krill-mobile.pages.dev";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    slug: String,
    edit_token: String,
    share_url: String,
    api_origin: String,
    #[serde(default)]
    expires_at: String,
    #[serde(default)]
    retention_days: Option<u16>,
}

type Shares = BTreeMap<String, Record>;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListCache {
    api_origin: String,
    #[serde(default)]
    artifacts: Vec<Value>,
    #[serde(default)]
    next_cursor: Option<String>,
}

struct Ctx {
    state_dir: PathBuf,
    curl: OsString,
    api_url: String,
}

#[derive(Default)]
struct Opts {
    positional: Vec<String>,
    title: Option<String>,
    api_url: Option<String>,
    cursor: Option<String>,
    retention_days: Option<u16>,
    archetype: Option<Archetype>,
    theme: Option<ArtifactTheme>,
    force: bool,
    strict: bool,
    json: bool,
}

#[derive(Debug)]
enum Error {
    Usage(String),
    Fail(String),
    /// 기계가 읽는 코드가 붙은 실패.
    Coded {
        code: String,
        message: String,
        next_steps: Option<&'static str>,
    },
}

impl Error {
    fn coded(code: &str, message: impl Into<String>) -> Self {
        Self::Coded {
            code: code.to_owned(),
            message: message.into(),
            next_steps: None,
        }
    }

    fn detail(self) -> ErrorDetail {
        let (code, message, next_steps) = match self {
            Self::Usage(m) => ("invalid_argument".to_owned(), m, None),
            Self::Fail(m) => ("failed".to_owned(), m, None),
            Self::Coded {
                code,
                message,
                next_steps,
            } => (code, message, next_steps.map(str::to_owned)),
        };
        ErrorDetail {
            code,
            message,
            next_steps,
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Fail(e.to_string())
    }
}

pub fn run(raw: &[OsString]) -> ExitCode {
    let Some(state_dir) = daemon::state_dir() else {
        eprintln!("krill artifacts: cannot resolve state dir (set HOME or KRILL_STATE_DIR)");
        return ExitCode::FAILURE;
    };
    let ctx = Ctx {
        state_dir,
        curl: std::env::var_os("KRILL_CURL_BIN").unwrap_or_else(default_curl),
        api_url: std::env::var("KRILL_ARTIFACTS_API_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_API_URL.to_owned()),
    };
    let as_json = raw.iter().any(|a| a == "--json");
    match execute(&ctx, raw) {
        Ok(out) => {
            println!("{out}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            let code = if matches!(e, Error::Usage(_)) {
                ExitCode::from(2)
            } else {
                ExitCode::FAILURE
            };
            if as_json {
                println!("{}", error_json(e));
            } else {
                match e {
                    Error::Usage(msg) => eprintln!("{msg}"),
                    e => {
                        let d = e.detail();
                        eprintln!("krill artifacts: {}", d.message);
                        if let Some(next) = d.next_steps {
                            eprintln!("{next}");
                        }
                    }
                }
            }
            code
        }
    }
}

fn error_json(e: Error) -> String {
    serde_json::to_string(&ErrorOutput { error: e.detail() })
        .unwrap_or_else(|_| r#"{"error":{"code":"failed","message":"serialize"}}"#.to_owned())
}

fn default_curl() -> OsString {
    if Path::new("/usr/bin/curl").exists() {
        "/usr/bin/curl".into()
    } else {
        "curl".into()
    }
}

fn execute(ctx: &Ctx, raw: &[OsString]) -> Result<String, Error> {
    let args = raw
        .iter()
        .map(|s| s.to_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| Error::Usage("arguments must be UTF-8".into()))?;
    // 서브커맨드 자리만 도움말로 본다. `--title help` 같은 옵션값은 제목이다.
    let help_here = matches!(
        args.first().map(String::as_str),
        Some("-h" | "--help" | "help")
    ) || matches!(args.get(1), Some(s) if matches!(s.as_str(), "-h" | "--help"));
    if help_here {
        return Ok(USAGE.into());
    }
    let Some((cmd, rest)) = args.split_first() else {
        return Err(Error::Usage(USAGE.into()));
    };
    let opts = parse(rest)?;
    let api = opts
        .api_url
        .as_deref()
        .unwrap_or(&ctx.api_url)
        .trim_end_matches('/')
        .to_owned();
    if !valid_api_origin(&api) {
        return Err(Error::Usage(format!(
            "invalid --api-url: {api} (https origin, or http://127.0.0.1 / http://localhost)"
        )));
    }
    let one = |what: &str| match opts.positional.as_slice() {
        [v] => Ok(v.clone()),
        _ => Err(Error::Usage(format!("missing or extra <{what}>\n{USAGE}"))),
    };
    if opts.retention_days.is_some() && !matches!(cmd.as_str(), "share" | "update" | "retention") {
        return Err(Error::Usage(
            "--expires-in is only valid for share, update, or retention".into(),
        ));
    }
    if (opts.archetype.is_some() || opts.theme.is_some() || opts.force) && cmd != "init" {
        return Err(Error::Usage(
            "--archetype, --theme, and --force are only valid for init".into(),
        ));
    }
    if opts.strict && !matches!(cmd.as_str(), "lint" | "share" | "update") {
        return Err(Error::Usage(
            "--strict is only valid for lint, share, or update".into(),
        ));
    }
    match cmd.as_str() {
        "init" => return scaffold::init(&one("file")?, &opts),
        "lint" => return lint::lint_file(&one("file")?, opts.strict, opts.json),
        "list" | "ls" if opts.positional.is_empty() => return list(ctx, &api, &opts),
        _ => {}
    }
    // Hold the lock through the HTTP operation and the following read/modify/write.
    // A per-write lock would still lose another process's newly received edit token.
    let _lock = artifact_lock(&ctx.state_dir, "artifact-shares.lock")?;
    match cmd.as_str() {
        "retention" => retention(ctx, &api, &one("slug")?, &opts),
        "share" => share(ctx, &api, &one("file")?, &opts, false),
        "update" => share(ctx, &api, &one("file")?, &opts, true),
        "unshare" => unshare(ctx, &api, &one("file")?, &opts),
        "status" => status(ctx, &api, &one("file")?, &opts),
        "delete" | "rm" => delete(ctx, &api, &one("slug")?, &opts),
        _ => Err(Error::Usage(USAGE.into())),
    }
}

fn parse(rest: &[String]) -> Result<Opts, Error> {
    let mut opts = Opts::default();
    let mut it = rest.iter();
    while let Some(arg) = it.next() {
        let mut value = |name: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| Error::Usage(format!("{name} needs a value\n{USAGE}")))
        };
        match arg.as_str() {
            "--json" => opts.json = true,
            "--force" => opts.force = true,
            "--strict" => opts.strict = true,
            "--title" => opts.title = Some(value("--title")?),
            "--api-url" => opts.api_url = Some(value("--api-url")?),
            "--archetype" => {
                let raw = value("--archetype")?;
                opts.archetype = Some(Archetype::parse(&raw).ok_or_else(|| {
                    Error::Usage(
                        "--archetype must be report, brief, explorer, variants, or deck".into(),
                    )
                })?);
            }
            "--theme" => {
                let raw = value("--theme")?;
                opts.theme = Some(
                    ArtifactTheme::parse(&raw)
                        .ok_or_else(|| Error::Usage("--theme must be paper or light".into()))?,
                );
            }
            "--expires-in" => {
                let raw = value("--expires-in")?;
                opts.retention_days =
                    Some(schema::parse_retention_days(&raw).ok_or_else(|| {
                        Error::Usage("--expires-in must be 1..3650 days or never".into())
                    })?);
            }
            "--cursor" => opts.cursor = Some(value("--cursor")?),
            s if s.starts_with("--") => {
                return Err(Error::Usage(format!("unknown flag {s}\n{USAGE}")));
            }
            s => opts.positional.push(s.to_owned()),
        }
    }
    Ok(opts)
}

/// 토큰이 평문으로 새지 않게 https origin만, 개발용으로 루프백 http만 허용한다. 경로·자격증명·쿼리는 거부.
fn valid_api_origin(api: &str) -> bool {
    let (rest, loopback_only) = if let Some(r) = api.strip_prefix("https://") {
        (r, false)
    } else if let Some(r) = api.strip_prefix("http://") {
        (r, true)
    } else {
        return false;
    };
    if rest.is_empty() || rest.contains(['/', '@', '?', '#', ' ']) {
        return false;
    }
    let host = rest
        .rsplit_once(':')
        .filter(|(_, port)| port.bytes().all(|b| b.is_ascii_digit()))
        .map_or(rest, |(h, _)| h);
    !loopback_only
        || host.eq_ignore_ascii_case("localhost")
        || matches!(host, "127.0.0.1" | "[::1]")
}

fn share(
    ctx: &Ctx,
    api: &str,
    file: &str,
    opts: &Opts,
    update_only: bool,
) -> Result<String, Error> {
    if !schema::sharing_enabled(&ctx.state_dir) {
        return Err(Error::Coded {
            code: SHARING_DISABLED_CODE.to_owned(),
            message: "artifact sharing is disabled on this device".to_owned(),
            next_steps: Some(SHARING_DISABLED_NEXT_STEPS),
        });
    }
    let (key, mut body) = read_artifact(file, opts.title.as_deref())?;
    let warnings = lint::preflight_share(
        &key,
        body["content"].as_str().unwrap_or_default(),
        opts.strict,
    )?;
    if let Some(days) = opts.retention_days {
        body["retentionDays"] = json!(days);
    }
    let token = owner_token(&ctx.state_dir)?;
    let mut shares = load_shares(&ctx.state_dir)?;
    let existing = shares.get(&key).filter(|r| r.api_origin == api).cloned();
    if update_only && existing.is_none() {
        return Err(Error::coded(
            "not_shared",
            format!("{file} has not been shared to {api}; run `krill artifacts share` first"),
        ));
    }
    if let Some(rec) = existing {
        let url = format!("{api}/v1/artifacts/{}", rec.slug);
        let (status, resp) = request(
            ctx,
            "PUT",
            &url,
            &token,
            Some(&rec.edit_token),
            Some(&body.to_string()),
        )?;
        if status != 404 || update_only {
            let v = expect_ok(status, &resp)?;
            let requested_retention = opts.retention_days.or(rec.retention_days);
            let retention_days = returned_retention(&v, None)?;
            let rec = Record {
                share_url: str_field(&v, "shareUrl").unwrap_or(rec.share_url),
                expires_at: v["artifact"]["expiresAt"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                retention_days: Some(retention_days),
                ..rec
            };
            shares.insert(key, rec.clone());
            save_shares(&ctx.state_dir, &shares)?;
            upsert_list_cache_item(&ctx.state_dir, api, &v);
            returned_retention(&v, requested_retention)?;
            return Ok(share_output(&rec, "updated", &warnings, opts.json));
        }
        // 서버에서 만료·삭제됐다. 새로 만든다.
    }
    if opts.retention_days.is_none() {
        body["retentionDays"] = json!(schema::default_retention_days(&ctx.state_dir)?);
    }
    // Persist before sending: a lost POST response must be recoverable on the next
    // invocation. The server scopes this key to the owner and returns a fresh edit
    // token for the same artifact on retry.
    let intent = serde_json::to_string(&(api, &key)).map_err(|e| Error::Fail(e.to_string()))?;
    let mut pending: BTreeMap<String, String> = match fs::read(ctx.state_dir.join(PENDING_FILE)) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|e| Error::Fail(format!("{PENDING_FILE} is corrupt: {e}")))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
        Err(e) => return Err(e.into()),
    };
    let recovering = pending.contains_key(&intent);
    let idempotency = if let Some(key) = pending.get(&intent) {
        key.clone()
    } else {
        let key = random_token()?;
        pending.insert(intent.clone(), key.clone());
        save_json(&ctx.state_dir, PENDING_FILE, &pending)?;
        key
    };
    let (status, resp) = request_with_idempotency(
        ctx,
        "POST",
        &format!("{api}/v1/artifacts"),
        &token,
        None,
        Some(&body.to_string()),
        Some(&idempotency),
    )?;
    let v = expect_ok(status, &resp)?;
    let retention_days = returned_retention(&v, None)?;
    let (Some(slug), Some(edit_token), Some(share_url)) = (
        v["artifact"]["slug"].as_str(),
        str_field(&v, "editToken"),
        str_field(&v, "shareUrl"),
    ) else {
        return Err(Error::Fail(format!("unexpected server response: {resp}")));
    };
    let rec = Record {
        slug: slug.to_owned(),
        edit_token,
        share_url,
        api_origin: api.to_owned(),
        retention_days: Some(retention_days),
        expires_at: v["artifact"]["expiresAt"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    };
    shares.insert(key, rec.clone());
    save_shares(&ctx.state_dir, &shares)?;
    pending.remove(&intent);
    save_json(&ctx.state_dir, PENDING_FILE, &pending)?;
    if recovering {
        // The server may have accepted an earlier version before losing its reply.
        // Now that its edit token is recovered, apply the current file explicitly.
        return share(ctx, api, file, opts, true);
    }
    returned_retention(
        &v,
        body["retentionDays"]
            .as_u64()
            .and_then(|days| u16::try_from(days).ok()),
    )?;
    upsert_list_cache_item(&ctx.state_dir, api, &v);
    Ok(share_output(&rec, "created", &warnings, opts.json))
}

fn unshare(ctx: &Ctx, api: &str, file: &str, opts: &Opts) -> Result<String, Error> {
    let key = canonical(file)?;
    let mut shares = load_shares(&ctx.state_dir)?;
    let Some(rec) = shares.get(&key).filter(|r| r.api_origin == api).cloned() else {
        return Err(Error::coded(
            "not_shared",
            format!("{file} has not been shared to {api}"),
        ));
    };
    let token = owner_token(&ctx.state_dir)?;
    let url = format!("{api}/v1/artifacts/{}", rec.slug);
    let (status, resp) = request(ctx, "DELETE", &url, &token, Some(&rec.edit_token), None)?;
    // 404면 이미 서버에 없다. 로컬 기록만 지운다.
    if status != 404 {
        expect_ok(status, &resp)?;
    }
    shares.remove(&key);
    save_shares(&ctx.state_dir, &shares)?;
    remove_list_cache_item(&ctx.state_dir, api, &rec.slug);
    Ok(deleted_output(&rec.slug, opts.json))
}

/// 본문을 재업로드하지 않고 기존 링크의 보존 기간만 바꾼다.
fn retention(ctx: &Ctx, api: &str, slug: &str, opts: &Opts) -> Result<String, Error> {
    if !schema::sharing_enabled(&ctx.state_dir) {
        return Err(Error::Coded {
            code: SHARING_DISABLED_CODE.to_owned(),
            message: "artifact sharing is disabled on this device".into(),
            next_steps: Some(SHARING_DISABLED_NEXT_STEPS),
        });
    }
    if slug.is_empty()
        || !slug
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(Error::Usage("invalid artifact slug".into()));
    }
    let days = opts
        .retention_days
        .ok_or_else(|| Error::Usage("retention requires --expires-in <days|never>".into()))?;
    let mut shares = load_shares(&ctx.state_dir)?;
    let edit = shares
        .values()
        .find(|r| r.slug == slug && r.api_origin == api)
        .map(|r| r.edit_token.as_str());
    let token = owner_token(&ctx.state_dir)?;
    let (status, resp) = request(
        ctx,
        "PATCH",
        &format!("{api}/v1/artifacts/{slug}"),
        &token,
        edit,
        Some(&json!({"retentionDays": days}).to_string()),
    )?;
    let result = expect_ok(status, &resp)?;
    for rec in shares
        .values_mut()
        .filter(|r| r.slug == slug && r.api_origin == api)
    {
        result["artifact"]["expiresAt"]
            .as_str()
            .unwrap_or_default()
            .clone_into(&mut rec.expires_at);
        rec.retention_days = Some(days);
    }
    save_shares(&ctx.state_dir, &shares)?;
    upsert_list_cache_item(&ctx.state_dir, api, &result);
    if opts.json {
        Ok(result.to_string())
    } else {
        Ok(result["shareUrl"].as_str().unwrap_or_default().to_owned())
    }
}

/// 네트워크 없이 로컬 공유 기록만 본다(에이전트·스크립트가 링크 유무와 게이트 상태를 확인할 때 쓴다).
fn status(ctx: &Ctx, api: &str, file: &str, opts: &Opts) -> Result<String, Error> {
    let key = canonical(file)?;
    let shares = load_shares(&ctx.state_dir)?;
    let rec = shares.get(&key).filter(|r| r.api_origin == api);
    let st = LinkStatus {
        retention_days: rec.and_then(|r| r.retention_days),
        shared: rec.is_some(),
        sharing_enabled: schema::sharing_enabled(&ctx.state_dir),
        slug: rec.map(|r| r.slug.clone()),
        share_url: rec.map(|r| r.share_url.clone()),
        expires_at: rec.map(|r| r.expires_at.clone()).filter(|s| !s.is_empty()),
    };
    if opts.json {
        return serde_json::to_string(&st).map_err(|e| Error::Fail(e.to_string()));
    }
    Ok(match (&st.share_url, st.sharing_enabled) {
        (Some(url), _) => url.clone(),
        (None, true) => "not shared".to_owned(),
        (None, false) => "not shared (sharing disabled)".to_owned(),
    })
}

fn list(ctx: &Ctx, api: &str, opts: &Opts) -> Result<String, Error> {
    let token = owner_token(&ctx.state_dir)?;
    let mut url = format!("{api}/v1/artifacts");
    if let Some(cursor) = &opts.cursor {
        url.push_str("?cursor=");
        url.push_str(&percent_encode(cursor));
    }
    let (status, resp) = request(ctx, "GET", &url, &token, None, None)?;
    let v = expect_ok(status, &resp)?;
    if opts.cursor.is_none() {
        update_list_cache_on_list(&ctx.state_dir, api, &v);
    }
    if opts.json {
        return Ok(v.to_string());
    }
    let items = v["artifacts"].as_array().cloned().unwrap_or_default();
    if items.is_empty() {
        return Ok("no artifacts".into());
    }
    let mut out: Vec<String> = items
        .iter()
        .map(|it| {
            let a = &it["artifact"];
            let name = a["title"]
                .as_str()
                .or_else(|| a["originalFileName"].as_str())
                .unwrap_or("Untitled");
            let expires = if a["retentionDays"].as_u64() == Some(0) {
                "never"
            } else {
                a["expiresAt"].as_str().unwrap_or("?")
            };
            format!(
                "{}  {}  {}  expires {}",
                a["slug"].as_str().unwrap_or("?"),
                name,
                it["shareUrl"].as_str().unwrap_or(""),
                expires,
            )
        })
        .collect();
    if let Some(next) = v["nextCursor"].as_str() {
        out.push(format!("next: krill artifacts list --cursor {next}"));
    }
    Ok(out.join("\n"))
}

fn delete(ctx: &Ctx, api: &str, slug: &str, opts: &Opts) -> Result<String, Error> {
    if slug.is_empty()
        || !slug
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(Error::Usage(format!("invalid slug: {slug}")));
    }
    let token = owner_token(&ctx.state_dir)?;
    let mut shares = load_shares(&ctx.state_dir)?;
    let edit = shares
        .values()
        .find(|r| r.slug == slug && r.api_origin == api)
        .map(|r| r.edit_token.clone());
    let url = format!("{api}/v1/artifacts/{}", percent_encode(slug));
    let (status, resp) = request(ctx, "DELETE", &url, &token, edit.as_deref(), None)?;
    expect_ok(status, &resp)?;
    let before = shares.len();
    shares.retain(|_, r| !(r.slug == slug && r.api_origin == api));
    if shares.len() != before {
        save_shares(&ctx.state_dir, &shares)?;
    }
    remove_list_cache_item(&ctx.state_dir, api, slug);
    Ok(deleted_output(slug, opts.json))
}

fn share_output(rec: &Record, change: &str, warnings: &[String], as_json: bool) -> String {
    if as_json {
        let mut out = json!({
            "change": change,
            "slug": rec.slug,
            "shareUrl": rec.share_url,
            "expiresAt": rec.expires_at,
            "retentionDays": rec.retention_days,
        });
        if !warnings.is_empty() {
            out["warnings"] = json!(warnings);
        }
        out.to_string()
    } else {
        for w in warnings {
            eprintln!("krill artifacts: warning: {w}");
        }
        rec.share_url.clone()
    }
}

fn deleted_output(slug: &str, as_json: bool) -> String {
    if as_json {
        json!({ "deleted": true, "slug": slug }).to_string()
    } else {
        format!("deleted {slug}")
    }
}

fn str_field(v: &Value, key: &str) -> Option<String> {
    v[key].as_str().map(str::to_owned)
}

/// 구 서버가 기한 옵션을 무시한 경우 무기한 등으로 잘못 보고하지 않는다.
fn returned_retention(value: &Value, requested: Option<u16>) -> Result<u16, Error> {
    let actual = value["artifact"]["retentionDays"]
        .as_u64()
        .and_then(|days| u16::try_from(days).ok())
        .unwrap_or(schema::DEFAULT_RETENTION_DAYS);
    if requested.is_some_and(|days| days != actual) {
        return Err(Error::coded(
            "retention_unsupported",
            "the server did not apply the requested sharing period; update the sharing server before retrying",
        ));
    }
    Ok(actual)
}

fn canonical(file: &str) -> Result<String, Error> {
    let path = krill_proto::os::canonicalize(Path::new(file))
        .map_err(|e| Error::Fail(format!("{file}: {e}")))?;
    path.into_os_string()
        .into_string()
        .map_err(|_| Error::Fail(format!("{file}: path must be UTF-8")))
}

/// 파일을 검증하고 (정규 경로, 요청 본문 JSON)을 돌려준다.
fn read_artifact(file: &str, title: Option<&str>) -> Result<(String, Value), Error> {
    let key = canonical(file)?;
    let path = Path::new(&key);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let content_type = match ext.as_str() {
        "html" | "htm" => "text/html",
        "md" | "markdown" => "text/markdown",
        _ => {
            return Err(Error::coded(
                "unsupported",
                format!("{file}: only .html, .htm, .md, .markdown files can be shared"),
            ));
        }
    };
    let meta = fs::metadata(path)?;
    if !meta.is_file() {
        return Err(Error::Fail(format!("{file}: not a regular file")));
    }
    if meta.len() > MAX_BYTES {
        return Err(Error::coded(
            "too_large",
            format!("{file}: larger than 10 MiB"),
        ));
    }
    let content =
        fs::read_to_string(path).map_err(|e| Error::coded("unreadable", format!("{file}: {e}")))?;
    if u64::try_from(content.len()).unwrap_or(u64::MAX) > MAX_BYTES {
        return Err(Error::coded(
            "too_large",
            format!("{file}: larger than 10 MiB"),
        ));
    }
    if content.trim().is_empty() {
        return Err(Error::coded("empty", format!("{file}: file is empty")));
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("artifact");
    let mut body =
        json!({ "content": content, "contentType": content_type, "fileName": file_name });
    if let Some(t) = title {
        body["title"] = json!(t);
    }
    Ok((key, body))
}

/// 상태 디렉터리의 영구 소유자 토큰. 없으면 OS CSPRNG 32바이트로 만든다(0600).
fn owner_token(dir: &Path) -> Result<String, Error> {
    let _lock = artifact_lock(dir, "artifact-token.lock")?;
    let path = dir.join(TOKEN_FILE);
    match fs::read_to_string(&path) {
        Ok(t) if !t.trim().is_empty() => return Ok(t.trim().to_owned()),
        Ok(_) => fs::remove_file(&path)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let token = random_token()?;
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)?;
    f.write_all(token.as_bytes())?;
    f.sync_all()?;
    Ok(token)
}

/// 로그인한 Krill 계정의 기기 세션. 있으면 서버가 아티팩트를 기기 토큰 대신 계정에 묶는다.
/// 이 세션은 릴레이 인증에도 쓰이므로 공식 공유 서버로만 보낸다.
fn account_session(dir: &Path, url: &str) -> Option<String> {
    if !url.starts_with(&format!("{DEFAULT_API_URL}/")) {
        return None;
    }
    let value: Value =
        serde_json::from_slice(&fs::read(dir.join(ACCOUNT_SESSION_FILE)).ok()?).ok()?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_millis();
    let token = value["token"].as_str()?;
    (value["origin"] == ACCOUNT_ORIGIN
        && value["expires_at_ms"]
            .as_u64()
            .is_some_and(|t| u128::from(t) > now)
        && !token.is_empty()
        && token.len() <= 4096
        && token.bytes().all(|b| b.is_ascii_graphic()))
    .then(|| token.to_owned())
}

fn random_token() -> Result<String, Error> {
    let mut bytes = [0u8; 32];
    #[cfg(not(windows))]
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    #[cfg(windows)]
    {
        use ring::rand::SecureRandom as _;
        ring::rand::SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| io::Error::other("OS random source unavailable"))?;
    }
    let token = bytes.iter().fold(String::new(), |mut t, b| {
        write!(t, "{b:02x}").ok();
        t
    });
    Ok(token)
}

fn load_shares(dir: &Path) -> Result<Shares, Error> {
    match fs::read_to_string(dir.join(SHARES_FILE)) {
        Ok(text) => serde_json::from_str(&text)
            .map_err(|e| Error::Fail(format!("{SHARES_FILE} is corrupt: {e}"))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Shares::new()),
        Err(e) => Err(e.into()),
    }
}

/// OS advisory locks are released even when the CLI is killed. Never unlink the
/// lock file: waiting processes must continue locking the same file identity.
fn artifact_lock(dir: &Path, name: &str) -> io::Result<fs::File> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(dir.join(name))?;
    file.lock()?;
    Ok(file)
}

// Caller holds artifact-shares.lock across the entire transaction.
fn save_shares(dir: &Path, shares: &Shares) -> Result<(), Error> {
    save_json(dir, SHARES_FILE, shares)
}

fn cache_item_from_response(value: &Value) -> Option<Value> {
    let artifact = value.get("artifact")?.clone();
    artifact.get("slug")?.as_str()?;
    Some(json!({
        "artifact": artifact,
        "shareUrl": value.get("shareUrl").cloned().unwrap_or(Value::Null),
    }))
}

fn mutate_list_cache(dir: &Path, api: &str, edit: impl FnOnce(&mut ListCache)) {
    let Ok(_lock) = artifact_lock(dir, "artifact-list-cache.lock") else {
        return;
    };
    let mut cache = match fs::read(dir.join(LIST_CACHE_FILE)) {
        Ok(bytes) => serde_json::from_slice::<ListCache>(&bytes)
            .ok()
            .filter(|existing| existing.api_origin == api)
            .unwrap_or_else(|| ListCache {
                api_origin: api.to_owned(),
                ..ListCache::default()
            }),
        Err(_) => ListCache {
            api_origin: api.to_owned(),
            ..ListCache::default()
        },
    };
    edit(&mut cache);
    cache.artifacts.truncate(LIST_CACHE_LIMIT);
    save_json(dir, LIST_CACHE_FILE, &cache).ok();
}

fn update_list_cache_on_list(dir: &Path, api: &str, response: &Value) {
    let items: Vec<Value> = response["artifacts"]
        .as_array()
        .map(|arr| arr.iter().filter_map(cache_item_from_response).collect())
        .unwrap_or_default();
    let next_cursor = response["nextCursor"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    mutate_list_cache(dir, api, |cache| {
        cache.artifacts = items;
        cache.next_cursor = next_cursor;
    });
}

fn upsert_list_cache_item(dir: &Path, api: &str, response: &Value) {
    let Some(entry) = cache_item_from_response(response) else {
        return;
    };
    let Some(slug) = entry["artifact"]["slug"].as_str().map(str::to_owned) else {
        return;
    };
    mutate_list_cache(dir, api, |cache| {
        if let Some(existing) = cache
            .artifacts
            .iter_mut()
            .find(|it| it["artifact"]["slug"].as_str() == Some(slug.as_str()))
        {
            *existing = entry;
        } else {
            cache.artifacts.insert(0, entry);
        }
    });
}

fn remove_list_cache_item(dir: &Path, api: &str, slug: &str) {
    mutate_list_cache(dir, api, |cache| {
        cache
            .artifacts
            .retain(|it| it["artifact"]["slug"].as_str() != Some(slug));
    });
}

fn save_json(dir: &Path, name: &str, value: &impl Serialize) -> Result<(), Error> {
    let text = serde_json::to_string_pretty(value).map_err(|e| Error::Fail(e.to_string()))?;
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let tmp = dir.join(format!("{name}.{}.tmp", std::process::id()));
    let result = (|| {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_data()?;
        fs::rename(&tmp, dir.join(name))
    })();
    if result.is_err() {
        fs::remove_file(&tmp).ok();
    }
    Ok(result?)
}

/// curl로 요청하고 (HTTP 상태, 응답 본문)을 돌려준다.
fn request(
    ctx: &Ctx,
    method: &str,
    url: &str,
    token: &str,
    edit_token: Option<&str>,
    body: Option<&str>,
) -> Result<(u16, String), Error> {
    request_with_idempotency(ctx, method, url, token, edit_token, body, None)
}

fn request_with_idempotency(
    ctx: &Ctx,
    method: &str,
    url: &str,
    token: &str,
    edit_token: Option<&str>,
    body: Option<&str>,
    idempotency: Option<&str>,
) -> Result<(u16, String), Error> {
    let mut headers = format!("Authorization: Bearer {token}\n");
    if let Some(session) = account_session(&ctx.state_dir, url) {
        writeln!(headers, "x-krill-session: {session}").ok();
    }
    if let Some(key) = idempotency {
        writeln!(headers, "Idempotency-Key: {key}").ok();
    }
    if let Some(edit) = edit_token {
        writeln!(headers, "x-krill-edit-token: {edit}").ok();
    }
    if body.is_some() {
        headers.push_str("Content-Type: application/json\n");
    }
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&ctx.state_dir)?;
    let header_file = ctx
        .state_dir
        .join(format!("artifact-curl-{}.headers", std::process::id()));
    let result = (|| {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&header_file)?;
        f.write_all(headers.as_bytes())?;
        drop(f);
        let mut cmd = krill_proto::os::background_command(&ctx.curl);
        cmd.args([
            "-sS",
            "--max-time",
            if method == "GET" { "15" } else { "120" },
            "-X",
            method,
            "-w",
            "\\n%{http_code}",
            "-H",
        ])
        .arg(format!("@{}", header_file.display()));
        if body.is_some() {
            cmd.args(["--data-binary", "@-"]);
        }
        cmd.arg(url)
            .stdin(if body.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn()?;
        if let (Some(b), Some(mut stdin)) = (body, child.stdin.take()) {
            // curl이 본문을 다 읽기 전에 끝나면(연결 거부 등) EPIPE다. 진짜 원인은 curl의 종료 코드와 stderr에 있다.
            if let Err(e) = stdin.write_all(b.as_bytes())
                && e.kind() != std::io::ErrorKind::BrokenPipe
            {
                return Err(e);
            }
        }
        child.wait_with_output()
    })();
    fs::remove_file(&header_file).ok();
    let out = result.map_err(|e| {
        Error::Fail(format!(
            "cannot run curl ({}): {e}",
            ctx.curl.to_string_lossy()
        ))
    })?;
    if !out.status.success() {
        return Err(Error::Fail(format!(
            "{method} {url} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let (resp, code) = text.rsplit_once('\n').unwrap_or(("", &text));
    let status = code
        .trim()
        .parse()
        .map_err(|_| Error::Fail(format!("{method} {url}: unexpected curl output")))?;
    Ok((status, resp.to_owned()))
}

/// 2xx면 JSON(빈 본문은 null)을, 아니면 서버 오류 코드를 담은 오류를 돌려준다.
fn expect_ok(status: u16, resp: &str) -> Result<Value, Error> {
    let v: Value = if resp.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(resp).unwrap_or_else(|_| Value::String(resp.to_owned()))
    };
    if (200..300).contains(&status) {
        return Ok(v);
    }
    let code = v["code"].as_str().unwrap_or(resp.trim());
    let machine = v["code"]
        .as_str()
        .map_or_else(|| format!("http_{status}"), str::to_owned);
    Err(Error::coded(
        &machine,
        format!("server returned HTTP {status}: {code}"),
    ))
}

fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    /// 요청을 `log`에 남기고 메서드·URL별로 정해진 응답을 내는 가짜 curl.
    const MOCK: &str = r#"#!/bin/sh
dir=$(dirname "$0")
method=GET; url=; hdr=
while [ $# -gt 0 ]; do
  case "$1" in
    -X) method=$2; shift ;;
    -H) hdr=${2#@}; shift ;;
    -w|--max-time|--data-binary) shift ;;
    -*) ;;
    *) url=$1 ;;
  esac
  shift
done
{ echo "$method $url"; cat "$hdr"; } >> "$dir/log"
[ "$method" = POST ] || [ "$method" = PUT ] || [ "$method" = PATCH ] && cat > "$dir/body"
period=$(sed -n 's/.*"retentionDays":\([0-9]*\).*/\1/p' "$dir/body" 2>/dev/null)
[ -z "$period" ] || echo "$period" > "$dir/period"
period=$(cat "$dir/period" 2>/dev/null)
period=${period:-30}
case "$method $url" in
  "POST http://localhost/v1/artifacts")
    printf '{"artifact":{"slug":"s1","expiresAt":"2026-11-01","retentionDays":%s},"shareUrl":"http://localhost/a/s1","editToken":"e1"}\n201' "$period" ;;
  "PUT http://localhost/v1/artifacts/s1")
    printf '{"artifact":{"slug":"s1","expiresAt":"2026-11-02","retentionDays":%s},"shareUrl":"http://localhost/a/s1"}\n200' "$period" ;;
  "PUT http://localhost/v1/artifacts/gone")
    printf '{"code":"not_found"}\n404' ;;
  "PATCH http://localhost/v1/artifacts/s1")
    printf '{"artifact":{"slug":"s1","expiresAt":null,"retentionDays":0},"shareUrl":"http://localhost/a/s1"}\n200' ;;
  "DELETE http://localhost/v1/artifacts/"*)
    printf '\n204' ;;
  "GET http://localhost/v1/artifacts"*)
    printf '{"artifacts":[{"artifact":{"slug":"s1","title":"T","expiresAt":"x"},"shareUrl":"http://localhost/a/s1"}],"nextCursor":"c2"}\n200' ;;
  *) printf '{"code":"not_found"}\n404' ;;
esac
"#;

    struct Env {
        dir: PathBuf,
        ctx: Ctx,
    }

    impl Env {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("krill-artifacts-{name}-{}", std::process::id()));
            fs::remove_dir_all(&dir).ok();
            fs::create_dir_all(&dir).unwrap();
            let curl = dir.join("curl");
            fs::write(&curl, MOCK).unwrap();
            fs::set_permissions(&curl, fs::Permissions::from_mode(0o755)).unwrap();
            let ctx = Ctx {
                state_dir: dir.join("state"),
                curl: curl.into_os_string(),
                api_url: "http://localhost/".into(),
            };
            schema::enable_sharing(&ctx.state_dir).unwrap();
            Self { dir, ctx }
        }

        fn run(&self, args: &[&str]) -> Result<String, Error> {
            let raw: Vec<OsString> = args.iter().map(OsString::from).collect();
            execute(&self.ctx, &raw)
        }

        fn file(&self, name: &str, text: &str) -> String {
            let p = self.dir.join(name);
            fs::write(&p, text).unwrap();
            p.to_str().unwrap().to_owned()
        }

        fn log(&self) -> String {
            fs::read_to_string(self.dir.join("log")).unwrap_or_default()
        }

        fn shares(&self) -> Shares {
            load_shares(&self.ctx.state_dir).unwrap()
        }
    }

    impl Drop for Env {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.dir).ok();
        }
    }

    #[test]
    fn curl_exiting_early_reports_its_own_error_not_epipe() {
        let env = Env::new("epipe");
        let curl = env.dir.join("curl");
        fs::write(&curl, "#!/bin/sh\necho 'curl: (7) refused' >&2\nexit 7\n").unwrap();
        let big = "x".repeat(1 << 20);
        let err = request(
            &env.ctx,
            "POST",
            "http://localhost/v1/artifacts",
            "t",
            None,
            Some(&big),
        )
        .unwrap_err();
        let text = format!("{err:?}");
        assert!(text.contains("refused"), "{text}");
        assert!(!text.contains("Broken pipe"), "{text}");
    }

    fn mode(p: &Path) -> u32 {
        fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn concurrent_shares_preserve_both_edit_tokens() {
        let env = Env::new("concurrent-shares");
        let first = env.file("first.md", "first");
        let second = env.file("second.md", "second");
        std::thread::scope(|scope| {
            let a = scope.spawn(|| env.run(&["share", &first]));
            let b = scope.spawn(|| env.run(&["share", &second]));
            a.join().unwrap().unwrap();
            b.join().unwrap().unwrap();
        });
        let shares = env.shares();
        assert_eq!(shares.len(), 2);
        assert!(shares.values().all(|record| record.edit_token == "e1"));
    }

    #[test]
    fn lost_create_response_reuses_durable_intent_and_applies_current_file() {
        let env = Env::new("lost-response");
        let file = env.file("lost.md", "old");
        let failing = MOCK.replace(
            "case \"$method $url\" in",
            "[ \"$method\" != POST ] || exit 7\ncase \"$method $url\" in",
        );
        fs::write(&env.ctx.curl, failing).unwrap();
        assert!(env.run(&["share", &file]).is_err());
        assert!(env.shares().is_empty());
        let first_key = env
            .log()
            .lines()
            .find_map(|line| line.strip_prefix("Idempotency-Key: ").map(str::to_owned))
            .unwrap();
        assert_eq!(first_key.len(), 64);
        fs::write(&file, "new").unwrap();
        fs::write(&env.ctx.curl, MOCK).unwrap();
        env.run(&["share", &file]).unwrap();
        let log = env.log();
        let keys: Vec<_> = log
            .lines()
            .filter_map(|line| line.strip_prefix("Idempotency-Key: "))
            .collect();
        assert_eq!(keys, [first_key.as_str(), first_key.as_str()]);
        assert!(log.contains("PUT http://localhost/v1/artifacts/s1"));
        let body: Value = serde_json::from_slice(&fs::read(env.dir.join("body")).unwrap()).unwrap();
        assert_eq!(body["content"], "new");
        assert_eq!(env.shares().len(), 1);
    }

    #[test]
    fn periods_follow_defaults_allow_overrides_and_patch_without_source_file() {
        let env = Env::new("retention");
        let file = env.file("r.md", "# test");
        schema::set_default_retention_days(&env.ctx.state_dir, 90).unwrap();
        env.run(&["share", &file]).unwrap();
        let body = || {
            serde_json::from_str::<Value>(&fs::read_to_string(env.dir.join("body")).unwrap())
                .unwrap()
        };
        assert_eq!(body()["retentionDays"], 90);
        // Omitting the flag on an update preserves the server-side policy.
        schema::set_default_retention_days(&env.ctx.state_dir, 7).unwrap();
        env.run(&["update", &file]).unwrap();
        assert!(body().get("retentionDays").is_none());
        env.run(&["update", &file, "--expires-in", "365"]).unwrap();
        assert_eq!(body()["retentionDays"], 365);
        fs::remove_file(&file).unwrap();
        env.run(&["retention", "s1", "--expires-in", "never", "--json"])
            .unwrap();
        assert_eq!(body(), json!({"retentionDays": 0}));
        let record = env.shares().into_values().next().unwrap();
        assert_eq!(record.retention_days, Some(0));
        assert!(record.expires_at.is_empty());
        assert!(env.log().contains("PATCH http://localhost/v1/artifacts/s1"));
        assert!(env.log().contains("x-krill-edit-token: e1"));
    }

    #[test]
    fn rejects_invalid_periods_and_disabled_retention_without_network() {
        let env = Env::new("retention-invalid");
        let file = env.file("r.md", "# test");
        for raw in ["0", "-1", "3651", "1.5", "invalid", ""] {
            assert!(matches!(
                env.run(&["share", &file, "--expires-in", raw]),
                Err(Error::Usage(_))
            ));
        }
        assert!(matches!(
            env.run(&["list", "--expires-in", "7"]),
            Err(Error::Usage(_))
        ));
        assert!(matches!(
            env.run(&["retention", "s1"]),
            Err(Error::Usage(_))
        ));
        assert!(matches!(
            env.run(&["retention", "../s1", "--expires-in", "7"]),
            Err(Error::Usage(_))
        ));
        schema::disable_sharing(&env.ctx.state_dir).unwrap();
        assert!(
            matches!(env.run(&["retention", "s1", "--expires-in", "never"]), Err(Error::Coded { code, .. }) if code == SHARING_DISABLED_CODE)
        );
        assert!(env.log().is_empty());
    }

    #[test]
    fn a_legacy_server_cannot_silently_claim_no_expiry_and_the_link_stays_manageable() {
        let env = Env::new("legacy-retention");
        fs::write(&env.ctx.curl, r#"#!/bin/sh
cat >/dev/null
printf '{"artifact":{"slug":"s1","expiresAt":"2026-11-01"},"shareUrl":"http://localhost/a/s1","editToken":"e1"}\n201'
"#).unwrap();
        let file = env.file("r.md", "# test");
        assert!(
            matches!(env.run(&["share", &file, "--expires-in", "never"]),
            Err(Error::Coded { code, .. }) if code == "retention_unsupported")
        );
        let status: LinkStatus =
            serde_json::from_str(&env.run(&["status", &file, "--json"]).unwrap()).unwrap();
        assert_eq!(status.retention_days, Some(30));
        assert_eq!(status.share_url.as_deref(), Some("http://localhost/a/s1"));
    }

    #[test]
    fn ten_mib_utf8_files_are_allowed_and_the_next_byte_is_rejected() {
        let env = Env::new("ten-mib");
        let file = env.file(
            "big.html",
            &"\"".repeat(usize::try_from(MAX_BYTES).unwrap()),
        );
        let (_, body) = read_artifact(&file, None).unwrap();
        assert_eq!(
            body["content"].as_str().unwrap().len(),
            usize::try_from(MAX_BYTES).unwrap()
        );
        fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .unwrap()
            .write_all(b"x")
            .unwrap();
        assert!(
            matches!(read_artifact(&file, None), Err(Error::Coded { code, .. }) if code == "too_large")
        );
    }

    #[test]
    fn share_creates_then_reuses_record_and_update_puts() {
        let env = Env::new("share");
        let f = env.file("r.md", "# hi");
        assert_eq!(
            env.run(&["share", &f, "--title", "Report"]).unwrap(),
            "http://localhost/a/s1"
        );
        let body: Value =
            serde_json::from_str(&fs::read_to_string(env.dir.join("body")).unwrap()).unwrap();
        assert_eq!(body["contentType"], "text/markdown");
        assert_eq!(body["fileName"], "r.md");
        assert_eq!(body["title"], "Report");
        assert_eq!(body["content"], "# hi");
        let token = fs::read_to_string(env.ctx.state_dir.join(TOKEN_FILE)).unwrap();
        assert_eq!(token.len(), 64);
        assert_eq!(mode(&env.ctx.state_dir.join(TOKEN_FILE)), 0o600);
        assert_eq!(mode(&env.ctx.state_dir.join(SHARES_FILE)), 0o600);
        let key = canonical(&f).unwrap();
        let rec = env.shares()[&key].clone();
        assert_eq!(
            (
                rec.slug.as_str(),
                rec.edit_token.as_str(),
                rec.api_origin.as_str()
            ),
            ("s1", "e1", "http://localhost")
        );
        assert!(
            env.log()
                .contains(&format!("Authorization: Bearer {token}"))
        );

        // 다시 share하면 기록된 slug에 PUT한다.
        let out = env.run(&["share", &f, "--json"]).unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["change"], "updated");
        assert_eq!(v["expiresAt"], "2026-11-02");
        assert!(env.log().contains("PUT http://localhost/v1/artifacts/s1\n"));
        assert!(env.log().contains("x-krill-edit-token: e1"));

        let out = env.run(&["update", &f, "--json"]).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&out).unwrap()["slug"], "s1");
        assert_eq!(env.log().matches("POST ").count(), 1);
        // 헤더 임시 파일은 남지 않는다.
        assert!(!fs::read_dir(&env.ctx.state_dir).unwrap().any(|e| {
            e.unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".headers")
        }));
    }

    #[test]
    fn share_recreates_when_server_lost_artifact() {
        let env = Env::new("recreate");
        let f = env.file("r.html", "<p>x</p>");
        let key = canonical(&f).unwrap();
        let stale = Record {
            slug: "gone".into(),
            edit_token: "old".into(),
            share_url: "http://localhost/a/gone".into(),
            api_origin: "http://localhost".into(),
            expires_at: String::new(),
            retention_days: None,
        };
        save_shares(&env.ctx.state_dir, &Shares::from([(key.clone(), stale)])).unwrap();
        assert_eq!(env.run(&["share", &f]).unwrap(), "http://localhost/a/s1");
        assert!(env.log().contains("PUT http://localhost/v1/artifacts/gone"));
        assert!(env.log().contains("POST http://localhost/v1/artifacts"));
        assert_eq!(env.shares()[&key].slug, "s1");
    }

    #[test]
    fn update_and_unshare_require_record_for_same_origin() {
        let env = Env::new("norecord");
        let f = env.file("r.md", "x");
        assert!(
            matches!(env.run(&["update", &f]), Err(Error::Coded { code, .. }) if code == "not_shared")
        );
        env.run(&["share", &f]).unwrap();
        assert!(matches!(
            env.run(&["update", &f, "--api-url", "http://127.0.0.1"]),
            Err(Error::Coded { code, .. }) if code == "not_shared"
        ));
        assert!(matches!(
            env.run(&["unshare", &f, "--api-url", "http://127.0.0.1"]),
            Err(Error::Coded { code, .. }) if code == "not_shared"
        ));
    }

    #[test]
    fn unshare_deletes_with_edit_token_and_forgets_record() {
        let env = Env::new("unshare");
        let f = env.file("r.md", "x");
        env.run(&["share", &f]).unwrap();
        let out = env.run(&["unshare", &f, "--json"]).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&out).unwrap(),
            json!({"deleted": true, "slug": "s1"})
        );
        assert!(
            env.log()
                .contains("DELETE http://localhost/v1/artifacts/s1\nAuthorization: Bearer ")
        );
        assert!(env.log().ends_with("x-krill-edit-token: e1\n"));
        assert!(env.shares().is_empty());
    }

    #[test]
    fn list_formats_and_passes_cursor() {
        let env = Env::new("list");
        let out = env.run(&["list", "--cursor", "a b="]).unwrap();
        assert!(
            env.log()
                .contains("GET http://localhost/v1/artifacts?cursor=a%20b%3D")
        );
        assert_eq!(
            out,
            "s1  T  http://localhost/a/s1  expires x\nnext: krill artifacts list --cursor c2"
        );
        let v: Value = serde_json::from_str(&env.run(&["list", "--json"]).unwrap()).unwrap();
        assert_eq!(v["nextCursor"], "c2");
    }

    #[test]
    fn delete_by_slug_removes_matching_record() {
        let env = Env::new("delete");
        let f = env.file("r.md", "x");
        env.run(&["share", &f]).unwrap();
        assert_eq!(env.run(&["rm", "s1"]).unwrap(), "deleted s1");
        let log = env.log();
        let last = log.rsplit("DELETE").next().unwrap();
        assert!(last.starts_with(" http://localhost/v1/artifacts/s1\nAuthorization: Bearer "));
        assert!(last.ends_with("x-krill-edit-token: e1\n"));
        assert!(env.shares().is_empty());
        let out = env.run(&["delete", "other", "--json"]).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&out).unwrap()["slug"],
            "other"
        );
    }

    #[test]
    fn help_returns_usage_string() {
        let env = Env::new("help");
        assert!(
            env.run(&["--help"])
                .unwrap()
                .contains("krill artifacts share")
        );
        assert!(
            env.run(&["share", "--help"])
                .unwrap()
                .contains("krill artifacts share")
        );
        assert!(
            env.run(&["list", "-h"])
                .unwrap()
                .contains("krill artifacts share")
        );
    }

    #[test]
    fn rejects_bad_input() {
        let env = Env::new("bad");
        let txt = env.file("r.txt", "x");
        assert!(
            matches!(env.run(&["share", &txt]), Err(Error::Coded { code, .. }) if code == "unsupported")
        );
        let empty = env.file("e.md", " \n");
        assert!(
            matches!(env.run(&["share", &empty]), Err(Error::Coded { code, .. }) if code == "empty")
        );
        for bad in [
            "http://example.com",
            "https://share.krill.page/v1",
            "https://u:p@share.krill.page",
            "https://x?y",
            "https://",
        ] {
            assert!(
                matches!(env.run(&["list", "--api-url", bad]), Err(Error::Usage(_))),
                "{bad}"
            );
        }
        for ok in [
            "https://share.krill.page",
            "http://127.0.0.1:8787",
            "http://localhost",
            "http://LOCALHOST:1",
            "http://[::1]:9",
        ] {
            assert!(valid_api_origin(ok), "{ok}");
        }
        assert!(matches!(env.run(&[]), Err(Error::Usage(_))));
        assert!(matches!(env.run(&["share"]), Err(Error::Usage(_))));
        assert!(matches!(
            env.run(&["share", "--bogus"]),
            Err(Error::Usage(_))
        ));
        assert!(matches!(
            env.run(&["list", "--cursor"]),
            Err(Error::Usage(_))
        ));
        assert!(matches!(
            env.run(&["list", "--api-url", "ftp://x"]),
            Err(Error::Usage(_))
        ));
        assert!(matches!(env.run(&["delete", ".."]), Err(Error::Usage(_))));
        let big = env.dir.join("big.html");
        fs::File::create(&big)
            .unwrap()
            .set_len(MAX_BYTES + 1)
            .unwrap();
        assert!(matches!(
            env.run(&["share", big.to_str().unwrap()]),
            Err(Error::Coded { code, .. }) if code == "too_large"
        ));
        assert!(env.log().is_empty());
        assert!(
            env.run(&["--help"])
                .unwrap()
                .contains("krill artifacts share")
        );
    }

    #[test]
    fn sharing_gate_blocks_share_and_update_but_not_cleanup() {
        let env = Env::new("gate");
        let f = env.file("r.md", "x");
        env.run(&["share", &f]).unwrap();
        schema::disable_sharing(&env.ctx.state_dir).unwrap();
        for cmd in ["share", "update"] {
            let Err(e) = env.run(&[cmd, &f, "--json"]) else {
                panic!("{cmd} must be blocked");
            };
            let v: Value = serde_json::from_str(&error_json(e)).unwrap();
            assert_eq!(v["error"]["code"], SHARING_DISABLED_CODE);
            assert!(
                v["error"]["nextSteps"]
                    .as_str()
                    .unwrap()
                    .contains("Do not retry")
            );
        }
        assert_eq!(env.log().matches("POST ").count(), 1);
        assert_eq!(env.log().matches("PUT ").count(), 0);
        env.run(&["list"]).unwrap();
        let st: LinkStatus =
            serde_json::from_str(&env.run(&["status", &f, "--json"]).unwrap()).unwrap();
        assert!(st.shared && !st.sharing_enabled);
        env.run(&["unshare", &f]).unwrap();
        assert!(env.shares().is_empty());
    }

    #[test]
    fn status_reads_local_record_without_network() {
        let env = Env::new("status");
        let f = env.file("r.html", "<p>x</p>");
        let st: LinkStatus =
            serde_json::from_str(&env.run(&["status", &f, "--json"]).unwrap()).unwrap();
        assert_eq!(
            st,
            LinkStatus {
                sharing_enabled: true,
                ..LinkStatus::default()
            }
        );
        assert_eq!(env.run(&["status", &f]).unwrap(), "not shared");
        assert!(env.log().is_empty());
        env.run(&["share", &f]).unwrap();
        let st: LinkStatus =
            serde_json::from_str(&env.run(&["status", &f, "--json"]).unwrap()).unwrap();
        assert_eq!(st.slug.as_deref(), Some("s1"));
        assert_eq!(st.share_url.as_deref(), Some("http://localhost/a/s1"));
        assert_eq!(st.expires_at.as_deref(), Some("2026-11-01"));
        // 다른 서버 기록은 공유 안 됨으로 본다.
        let other: LinkStatus = serde_json::from_str(
            &env.run(&["status", &f, "--json", "--api-url", "http://127.0.0.1"])
                .unwrap(),
        )
        .unwrap();
        assert!(!other.shared);
    }

    #[test]
    fn server_errors_carry_machine_code() {
        let env = Env::new("servererr");
        let f = env.file("r.md", "x");
        let key = canonical(&f).unwrap();
        let rec = Record {
            slug: "gone".into(),
            edit_token: "old".into(),
            share_url: String::new(),
            api_origin: "http://localhost".into(),
            expires_at: String::new(),
            retention_days: None,
        };
        save_shares(&env.ctx.state_dir, &Shares::from([(key, rec)])).unwrap();
        let Err(e) = env.run(&["update", &f]) else {
            panic!("update of lost artifact must fail");
        };
        assert_eq!(e.detail().code, "not_found");
        let Err(e) = env.run(&["share", "--bogus"]) else {
            panic!("bad flag");
        };
        assert_eq!(e.detail().code, "invalid_argument");
    }

    #[test]
    fn init_scaffolds_all_archetypes_passes_strict_lint_and_guards_overwrite() {
        let env = Env::new("init-scaffold");
        schema::disable_sharing(&env.ctx.state_dir).unwrap();

        for (arch, expected_theme) in [
            ("report", "paper"),
            ("brief", "paper"),
            ("explorer", "light"),
            ("variants", "light"),
            ("deck", "paper"),
        ] {
            let path = env.dir.join(format!("{arch}.html"));
            let path_str = path.to_str().unwrap();
            let out = env
                .run(&[
                    "init",
                    path_str,
                    "--archetype",
                    arch,
                    "--title",
                    "A & B <2026>",
                    "--json",
                ])
                .unwrap();
            let v: Value = serde_json::from_str(&out).unwrap();
            assert_eq!(v["archetype"], arch);
            assert_eq!(v["theme"], expected_theme);
            let html = fs::read_to_string(&path).unwrap();
            assert!(html.contains("A &amp; B &lt;2026&gt;"));
            let lint_out = env.run(&["lint", path_str, "--strict", "--json"]).unwrap();
            let lint_json: Value = serde_json::from_str(&lint_out).unwrap();
            assert_eq!(lint_json["ok"], true);
            assert_eq!(lint_json["errors"], 0);
            assert_eq!(lint_json["warnings"], 0);
        }

        let target = env.dir.join("report.html");
        let target_str = target.to_str().unwrap();
        assert!(
            matches!(env.run(&["init", target_str]), Err(Error::Coded { code, .. }) if code == "already_exists")
        );
        env.run(&["init", target_str, "--theme", "light", "--force"])
            .unwrap();
        assert!(
            fs::read_to_string(&target)
                .unwrap()
                .contains("data-ka-theme=\"light\"")
        );

        let md = env.dir.join("notes.md");
        let md_str = md.to_str().unwrap();
        env.run(&["init", md_str, "--archetype", "brief"]).unwrap();
        assert_eq!(env.run(&["lint", md_str, "--strict"]).unwrap(), "ok");
        assert!(env.log().is_empty());
    }

    #[test]
    fn lint_catches_sandbox_storage_relative_assets_and_strict_share_gate() {
        let env = Env::new("lint-hazards");

        let unguarded = env.file(
            "bad-storage.html",
            "<!doctype html><html><head><meta name=\"viewport\" content=\"width=device-width\"><title>T</title></head>\
             <body><script>const x = localStorage.getItem('theme');</script></body></html>",
        );
        assert!(matches!(
            env.run(&["lint", &unguarded]),
            Err(Error::Coded { code, message, .. })
                if code == "lint_failed" && message.contains("sandbox_storage")
        ));

        let guarded = env.file(
            "ok-storage.html",
            "<!doctype html><html><head><meta name=\"viewport\" content=\"width=device-width\"><title>T</title></head>\
             <body><script type=\"application/json\">{\"localStorage\":true}</script>\
             <script>try { localStorage.getItem('k'); } catch (e) {}</script></body></html>",
        );
        assert_eq!(env.run(&["lint", &guarded, "--strict"]).unwrap(), "ok");

        let rel_html = env.file(
            "rel.html",
            "<!doctype html><html><head><meta name=\"viewport\" content=\"width=device-width\"><title>T</title></head>\
             <body><img src=\"./chart.png\"></body></html>",
        );
        assert!(matches!(
            env.run(&["lint", &rel_html]),
            Err(Error::Coded { code, message, .. })
                if code == "lint_failed" && message.contains("relative_asset")
        ));

        let rel_md = env.file("rel.md", "# Title\n\n![diagram](assets/flow.svg)\n");
        assert!(matches!(
            env.run(&["lint", &rel_md]),
            Err(Error::Coded { code, message, .. })
                if code == "lint_failed" && message.contains("relative_asset")
        ));

        let fenced_md = env.file("ok.md", "# Title\n\n```md\n![example](./local.png)\n```\n");
        assert_eq!(env.run(&["lint", &fenced_md, "--strict"]).unwrap(), "ok");

        let warn_only = env.file(
            "slop.html",
            "<!doctype html><html><head><title>T</title><style>body{background:#f4f1ea;color:#d97757}</style></head><body>Hi</body></html>",
        );
        let soft: Value =
            serde_json::from_str(&env.run(&["lint", &warn_only, "--json"]).unwrap()).unwrap();
        assert_eq!(soft["ok"], true);
        assert_eq!(soft["errors"], 0);
        assert!(soft["warnings"].as_u64().unwrap() >= 2);
        assert!(
            matches!(env.run(&["lint", &warn_only, "--strict"]), Err(Error::Coded { code, .. }) if code == "lint_failed")
        );
        assert!(
            matches!(env.run(&["share", &warn_only, "--strict"]), Err(Error::Coded { code, .. }) if code == "lint_failed")
        );
        assert!(env.log().is_empty());

        let shared: Value =
            serde_json::from_str(&env.run(&["share", &unguarded, "--json"]).unwrap()).unwrap();
        assert_eq!(shared["change"], "created");
        assert!(
            shared["warnings"][0]
                .as_str()
                .unwrap()
                .contains("sandbox_storage")
        );
    }

    #[test]
    fn account_session_only_goes_to_the_official_server() {
        let env = Env::new("acctsession");
        let dir = &env.ctx.state_dir;
        let official = "https://share.krill.page/v1/artifacts";
        assert_eq!(account_session(dir, official), None);
        let write = |origin: &str, expires: u64| {
            let body =
                json!({"token": "tok", "expires_at_ms": expires, "email": "a@b", "origin": origin});
            fs::write(dir.join(ACCOUNT_SESSION_FILE), body.to_string()).unwrap();
        };
        write(ACCOUNT_ORIGIN, u64::MAX);
        assert_eq!(account_session(dir, official).as_deref(), Some("tok"));
        assert_eq!(
            account_session(dir, "https://share.krill.page.evil/v1/artifacts"),
            None
        );
        assert_eq!(
            account_session(dir, "http://127.0.0.1:9/v1/artifacts"),
            None
        );
        write(ACCOUNT_ORIGIN, 1);
        assert_eq!(account_session(dir, official), None);
        write("http://127.0.0.1:9", u64::MAX);
        assert_eq!(account_session(dir, official), None);
    }

    #[test]
    fn list_and_mutations_maintain_local_list_cache_with_0600_mode() {
        let env = Env::new("list-cache");
        let file = env.file("cached.md", "# cached");
        env.run(&["share", &file]).unwrap();
        let cache_path = env.ctx.state_dir.join(LIST_CACHE_FILE);
        assert_eq!(mode(&cache_path), 0o600);
        let after_share: Value = serde_json::from_slice(&fs::read(&cache_path).unwrap()).unwrap();
        assert_eq!(after_share["apiOrigin"], "http://localhost");
        assert_eq!(after_share["artifacts"][0]["artifact"]["slug"], "s1");
        assert!(after_share["artifacts"][0].get("editToken").is_none());

        env.run(&["list", "--json"]).unwrap();
        let after_list: Value = serde_json::from_slice(&fs::read(&cache_path).unwrap()).unwrap();
        assert_eq!(after_list["artifacts"][0]["artifact"]["title"], "T");
        assert_eq!(after_list["nextCursor"], "c2");

        env.run(&["retention", "s1", "--expires-in", "never"])
            .unwrap();
        let after_retention: Value =
            serde_json::from_slice(&fs::read(&cache_path).unwrap()).unwrap();
        assert_eq!(
            after_retention["artifacts"][0]["artifact"]["retentionDays"],
            0
        );

        env.run(&["delete", "s1"]).unwrap();
        let after_delete: Value = serde_json::from_slice(&fs::read(&cache_path).unwrap()).unwrap();
        assert_eq!(after_delete["artifacts"].as_array().unwrap().len(), 0);
    }
}

#[cfg(test)]
mod windows_random_tests {
    #[test]
    fn artifact_owner_token_uses_os_random_and_is_reused() {
        let dir = std::env::temp_dir().join(format!("owe917-token-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let token = super::owner_token(&dir).unwrap();
        assert_eq!(token.len(), 64);
        assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(super::owner_token(&dir).unwrap(), token);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn concurrent_first_owner_token_is_never_empty_or_changed() {
        let dir = std::env::temp_dir().join(format!("artifact-token-race-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let barrier = std::sync::Barrier::new(12);
        let tokens = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..12)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        super::owner_token(&dir).unwrap()
                    })
                })
                .collect();
            threads
                .into_iter()
                .map(|thread| thread.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert_eq!(tokens[0].len(), 64);
        assert!(tokens.iter().all(|token| token == &tokens[0]));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
