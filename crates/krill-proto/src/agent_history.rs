//! 요청 시 Claude·Codex transcript 스캔(MK-082). control의 요청·응답 한 쌍을 재사용한다.
//! 스캔·새로고침 한 번당 디스크를 한 번 읽으며 감시·주기 작업은 없다.
use serde::{Deserialize, Serialize};

mod paths;
pub use paths::{
    is_absolute_history_path, is_claude_mem_cwd, is_claude_mem_project_dir,
    normalize_path_for_comparison, path_inside_or_equal,
};

/// 지휘자 배정. `FEAT_CONTROL`과 함께 협상해야 한다.
pub const FEAT_AGENT_HISTORY: u64 = 1 << 50;
/// AI Vault 전문 검색·재개(`Action::Search`·`Action::ResumeVault`/`Response::Searched`, MK-181·OWE-735 지휘자 배정).
pub const FEAT_AI_VAULT: u64 = 1 << 32;
/// 하이브리드 채팅 오버레이 폴링(`Action::ChatPoll`/`Response::ChatSnapshot`).
pub const FEAT_CHAT_POLL: u64 = 1 << 63;
/// 한 응답은 프레임 상한(1MiB)보다 작다. 목록이 넘치면 `truncated`로 알린다.
pub const MAX_ENTRIES: usize = 100;
pub const MAX_TEXT: usize = 4096;
pub const MAX_FILTER_ITEMS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Agent {
    Claude,
    Codex,
}

impl Agent {
    #[must_use]
    pub fn profile(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }
}

/// AI Vault 전문 검색·재개가 지원하는 에이전트 종류(MK-181).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum VaultAgent {
    Claude,
    Codex,
    Agy,
    OpenCode,
    Pi,
}

impl VaultAgent {
    pub const ALL: [Self; 5] = [
        Self::Claude,
        Self::Codex,
        Self::Agy,
        Self::OpenCode,
        Self::Pi,
    ];

    #[must_use]
    pub fn profile(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Agy => "agy",
            Self::OpenCode => "opencode",
            Self::Pi => "pi",
        }
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Codex => "Codex",
            Self::Agy => "Antigravity",
            Self::OpenCode => "OpenCode",
            Self::Pi => "Pi",
        }
    }

    #[must_use]
    pub fn parse(id: &str) -> Option<Self> {
        let trimmed = id.trim();
        if trimmed.eq_ignore_ascii_case("claude") {
            Some(Self::Claude)
        } else if trimmed.eq_ignore_ascii_case("codex") {
            Some(Self::Codex)
        } else if trimmed.eq_ignore_ascii_case("agy")
            || trimmed.eq_ignore_ascii_case("antigravity")
            || trimmed.eq_ignore_ascii_case("antigravity-cli")
        {
            Some(Self::Agy)
        } else if trimmed.eq_ignore_ascii_case("opencode")
            || trimmed.eq_ignore_ascii_case("opencode2")
            || trimmed.eq_ignore_ascii_case("open-code")
        {
            Some(Self::OpenCode)
        } else if trimmed.eq_ignore_ascii_case("pi") {
            Some(Self::Pi)
        } else {
            None
        }
    }

    /// CLI 재개 명령 문자열을 만든다.
    #[must_use]
    pub fn resume_command(self, id: &str) -> String {
        match self {
            Self::Claude => format!("claude --resume {id}"),
            Self::Codex => format!("codex resume {id}"),
            Self::Agy => format!("agy --conversation {id}"),
            Self::OpenCode => format!("opencode --session {id}"),
            Self::Pi => format!("pi --session {id}"),
        }
    }
}

impl From<Agent> for VaultAgent {
    fn from(agent: Agent) -> Self {
        match agent {
            Agent::Claude => Self::Claude,
            Agent::Codex => Self::Codex,
        }
    }
}

/// AI Vault 범위 필터(MK-181).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VaultScope {
    #[default]
    All,
    Project,
    Workspace,
}

/// transcript 본문은 전송하지 않는다. cwd와 ID로 대화를 식별한다.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub agent: Agent,
    #[serde(deserialize_with = "text")]
    pub id: String,
    #[serde(deserialize_with = "text")]
    pub cwd: String,
    /// 파일 수정 시각(epoch 초), 최신순 정렬용.
    pub modified: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    #[serde(deserialize_with = "entries")]
    pub entries: Vec<Entry>,
    /// 탐색·읽기·목록 예산에 걸려 전부 보지 못했다.
    pub truncated: bool,
    /// 읽을 수 없거나 지원하지 않는 형식인 파일·디렉터리가 있었다.
    pub skipped: bool,
}

/// AI Vault 전문 검색 요청(MK-181).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchQuery {
    #[serde(deserialize_with = "text")]
    pub query: String,
    /// 비어 있으면 모든 지원 에이전트(Claude·Codex·Agy·OpenCode)를 스캔한다.
    #[serde(deserialize_with = "vault_agents")]
    pub agents: Vec<VaultAgent>,
    /// 비어 있지 않으면 해당 경로(또는 하위 디렉터리)와 일치하는 cwd만 남긴다.
    #[serde(deserialize_with = "filter_paths")]
    pub paths: Vec<String>,
    /// 최대 반환 개수(0이면 `MAX_ENTRIES`).
    pub limit: u16,
}

/// AI Vault 검색 결과 한 건(MK-181).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultHit {
    pub agent: VaultAgent,
    #[serde(deserialize_with = "text")]
    pub id: String,
    #[serde(deserialize_with = "text")]
    pub cwd: String,
    pub modified: u64,
    #[serde(deserialize_with = "text")]
    pub title: String,
    #[serde(deserialize_with = "text")]
    pub summary: String,
    #[serde(deserialize_with = "text")]
    pub snippet: String,
    #[serde(deserialize_with = "text")]
    pub role: String,
    pub score: u32,
}

impl VaultHit {
    #[must_use]
    pub fn target(&self) -> VaultTarget {
        VaultTarget {
            agent: self.agent,
            id: self.id.clone(),
            cwd: self.cwd.clone(),
            modified: self.modified,
        }
    }
}

impl From<&Entry> for VaultHit {
    fn from(entry: &Entry) -> Self {
        Self {
            agent: entry.agent.into(),
            id: entry.id.clone(),
            cwd: entry.cwd.clone(),
            modified: entry.modified,
            title: String::new(),
            summary: String::new(),
            snippet: String::new(),
            role: String::new(),
            score: 0,
        }
    }
}

/// AI Vault 검색 응답(MK-181).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchSnapshot {
    #[serde(deserialize_with = "hits")]
    pub hits: Vec<VaultHit>,
    pub truncated: bool,
    pub skipped: bool,
}

/// AI Vault 멀티 에이전트 재개 대상(MK-181).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultTarget {
    pub agent: VaultAgent,
    #[serde(deserialize_with = "text")]
    pub id: String,
    #[serde(deserialize_with = "text")]
    pub cwd: String,
    pub modified: u64,
}

impl From<&Entry> for VaultTarget {
    fn from(entry: &Entry) -> Self {
        Self {
            agent: entry.agent.into(),
            id: entry.id.clone(),
            cwd: entry.cwd.clone(),
            modified: entry.modified,
        }
    }
}

/// Hybrid Chat 일반 페이지 목표 항목 수. 단일 JSONL 레코드는 유실 방지를 위해 초과할 수 있다.
pub const MAX_CHAT_ITEMS: usize = 128;
/// Hybrid Chat 개별 카드 본문 바이트 상한.
pub const MAX_CHAT_TEXT: usize = 16_384;
/// Hybrid Chat 개별 카드 번역 본문 바이트 상한(한국어 UTF-8 3바이트 팽창 여유 포함).
pub const MAX_TRANSLATED_CHAT_TEXT: usize = MAX_CHAT_TEXT.saturating_mul(3);
/// 질문 카드 한 건의 최대 선택지 수.
pub const MAX_QUESTION_OPTIONS: usize = 16;

/// 정규화된 Hybrid Chat 아이템 종류(OWE-945 / MK-242).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatItemKind {
    #[default]
    User,
    Assistant,
    Reasoning,
    ToolCall,
    ToolResult,
    Question,
    Permission,
}

/// `ChatItemKind::Question` 선택지 한 칸(OWE-945·OWE-946).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatQuestionOption {
    #[serde(deserialize_with = "text")]
    pub label: String,
    #[serde(default, deserialize_with = "text")]
    pub description: String,
}

/// 4대 에이전트(`claude`·`codex`·`agy`·`opencode`) 트랜스크립트를 단일 스키마로 정규화한 카드 항목(OWE-945 / MK-242).
///
/// JSON(`is_human_readable`)에서는 `translated_text`를 `skip_serializing_if = "Option::is_none"`으로
/// 직렬화한다. 바이너리 postcard(`Reply::AgentHistory(Response::ChatPolled(_))`)에서는 N-1 호환을
/// 위해 기존 9필드 레이아웃을 고정하고 `translated_text`를 옵션 꼬리 테이블로 실어 보낸다.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChatItem {
    pub kind: ChatItemKind,
    pub text: String,
    pub title: String,
    pub tool_name: String,
    pub tool_id: String,
    pub file_path: String,
    pub is_error: bool,
    pub multi_select: bool,
    pub options: Vec<ChatQuestionOption>,
    /// 원본 레코드 시각(RFC 3339 문자열 또는 epoch 밀리초). 모바일 JSON에만 따로 싣는다 —
    /// postcard 와이어는 바뀌지 않아 버전이 다른 앱·데몬 사이에서도 그대로 읽힌다.
    pub at: String,
    /// Optional Korean translation of non-Korean `Reasoning` text (Item #59).
    pub translated_text: Option<String>,
}

impl Serialize for ChatItem {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct WireV0528<'a> {
            kind: ChatItemKind,
            text: &'a str,
            title: &'a str,
            tool_name: &'a str,
            tool_id: &'a str,
            file_path: &'a str,
            is_error: bool,
            multi_select: bool,
            options: &'a [ChatQuestionOption],
        }
        #[derive(Serialize)]
        struct Human<'a> {
            kind: ChatItemKind,
            text: &'a str,
            title: &'a str,
            tool_name: &'a str,
            tool_id: &'a str,
            file_path: &'a str,
            is_error: bool,
            multi_select: bool,
            options: &'a [ChatQuestionOption],
            #[serde(default, skip_serializing_if = "Option::is_none")]
            translated_text: &'a Option<String>,
        }
        if serializer.is_human_readable() {
            Human {
                kind: self.kind,
                text: &self.text,
                title: &self.title,
                tool_name: &self.tool_name,
                tool_id: &self.tool_id,
                file_path: &self.file_path,
                is_error: self.is_error,
                multi_select: self.multi_select,
                options: &self.options,
                translated_text: &self.translated_text,
            }
            .serialize(serializer)
        } else {
            WireV0528 {
                kind: self.kind,
                text: &self.text,
                title: &self.title,
                tool_name: &self.tool_name,
                tool_id: &self.tool_id,
                file_path: &self.file_path,
                is_error: self.is_error,
                multi_select: self.multi_select,
                options: &self.options,
            }
            .serialize(serializer)
        }
    }
}

impl<'de> Deserialize<'de> for ChatItem {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct WireV0528 {
            kind: ChatItemKind,
            #[serde(deserialize_with = "chat_text")]
            text: String,
            #[serde(default, deserialize_with = "text")]
            title: String,
            #[serde(default, deserialize_with = "text")]
            tool_name: String,
            #[serde(default, deserialize_with = "text")]
            tool_id: String,
            #[serde(default, deserialize_with = "text")]
            file_path: String,
            #[serde(default)]
            is_error: bool,
            #[serde(default)]
            multi_select: bool,
            #[serde(default, deserialize_with = "question_options")]
            options: Vec<ChatQuestionOption>,
        }
        #[derive(Deserialize)]
        struct Human {
            kind: ChatItemKind,
            #[serde(deserialize_with = "chat_text")]
            text: String,
            #[serde(default, deserialize_with = "text")]
            title: String,
            #[serde(default, deserialize_with = "text")]
            tool_name: String,
            #[serde(default, deserialize_with = "text")]
            tool_id: String,
            #[serde(default, deserialize_with = "text")]
            file_path: String,
            #[serde(default)]
            is_error: bool,
            #[serde(default)]
            multi_select: bool,
            #[serde(default, deserialize_with = "question_options")]
            options: Vec<ChatQuestionOption>,
            #[serde(default, deserialize_with = "optional_translated_chat_text")]
            translated_text: Option<String>,
        }
        if deserializer.is_human_readable() {
            let h = Human::deserialize(deserializer)?;
            Ok(Self {
                kind: h.kind,
                text: h.text,
                title: h.title,
                tool_name: h.tool_name,
                tool_id: h.tool_id,
                file_path: h.file_path,
                is_error: h.is_error,
                multi_select: h.multi_select,
                options: h.options,
                at: String::new(),
                translated_text: h.translated_text,
            })
        } else {
            let w = WireV0528::deserialize(deserializer)?;
            Ok(Self {
                kind: w.kind,
                text: w.text,
                title: w.title,
                tool_name: w.tool_name,
                tool_id: w.tool_id,
                file_path: w.file_path,
                is_error: w.is_error,
                multi_select: w.multi_select,
                options: w.options,
                at: String::new(),
                translated_text: None,
            })
        }
    }
}

/// Real-time context window usage captured from the latest transcript turn (Orca parity).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextUsageSnapshot {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub cache_creation_input_tokens: u64,
    #[serde(default)]
    pub cache_read_input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    /// Context window capacity in tokens for the active model (`0` if unknown).
    #[serde(default)]
    pub context_window_tokens: u64,
    #[serde(default, deserialize_with = "text")]
    pub model: String,
    /// Epoch milliseconds when this turn usage was captured (`0` if unknown).
    #[serde(default)]
    pub captured_at_ms: u64,
}

impl ContextUsageSnapshot {
    /// Everything the model read on that request, which is what fills the context window.
    /// Matches Orca's `contextTokensFromUsage`.
    #[must_use]
    pub const fn used_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.cache_creation_input_tokens)
            .saturating_add(self.cache_read_input_tokens)
    }

    /// Rounded context window usage percentage (`0..=100`), or `None` when the window size is unknown.
    #[must_use]
    pub fn percent(&self) -> Option<u8> {
        if self.context_window_tokens == 0 {
            return None;
        }
        let used = u128::from(self.used_tokens());
        let window = u128::from(self.context_window_tokens);
        let half = window >> 1;
        let pct = used
            .saturating_mul(100)
            .saturating_add(half)
            .checked_div(window)?;
        Some(u8::try_from(pct.min(100)).unwrap_or(100))
    }

    /// Whether this snapshot carries any observed token counts.
    #[must_use]
    pub const fn has_usage(&self) -> bool {
        self.used_tokens() > 0 || self.output_tokens > 0
    }
}

/// Zero-State 증분 트랜스크립트 리더 응답(OWE-945 / MK-242).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatPollSnapshot {
    #[serde(default, deserialize_with = "text")]
    pub agent: String,
    #[serde(default, deserialize_with = "text")]
    pub session_id: String,
    #[serde(default, deserialize_with = "text")]
    pub transcript_path: String,
    pub next_offset: u64,
    /// 파일이 회전·절단되어 0바이트부터 다시 읽었으면 `true`(클라이언트는 기존 목록을 교체).
    pub reset: bool,
    /// 활성 세션에 바인딩된 에이전트 트랜스크립트를 찾았는지 여부.
    pub bound: bool,
    #[serde(default, deserialize_with = "chat_items")]
    pub items: Vec<ChatItem>,
    /// Latest turn context window usage parsed from the transcript, when available.
    #[serde(default)]
    pub context_usage: Option<ContextUsageSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    Scan,
    /// 기존 프로세스에는 손대지 않고 기본 프로필·현재 전역 권한으로 새 세션을 만든다.
    Resume(Entry),
    /// 멀티 에이전트 트랜스크립트 제목·요약·본문 전문 검색(MK-181).
    Search(SearchQuery),
    /// 멀티 에이전트 볼트 항목 재개(MK-181).
    ResumeVault(VaultTarget),
    /// 활성 세션의 트랜스크립트를 `offset` 바이트부터 증분 정규화해 읽는다(OWE-945 / MK-242).
    ChatPoll {
        session: crate::SessionId,
        offset: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Response {
    Scanned(Snapshot),
    Resumed { session: crate::SessionId },
    Searched(SearchSnapshot),
    ChatPolled(ChatPollSnapshot),
}

fn text<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    bounded_string::<D, MAX_TEXT>(d)
}

fn chat_text<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    bounded_string::<D, MAX_CHAT_TEXT>(d)
}

fn translated_chat_text<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    bounded_string::<D, MAX_TRANSLATED_CHAT_TEXT>(d)
}

fn optional_translated_chat_text<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<String>, D::Error> {
    struct Optional;
    impl<'de> serde::de::Visitor<'de> for Optional {
        type Value = Option<String>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("optional bounded translated chat text")
        }
        fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_some<D2: serde::Deserializer<'de>>(
            self,
            d2: D2,
        ) -> Result<Self::Value, D2::Error> {
            translated_chat_text(d2).map(Some)
        }
    }
    d.deserialize_option(Optional)
}

#[derive(Serialize)]
struct TranslatedChatEntryRef<'a> {
    index: u32,
    text: &'a str,
}

#[derive(Deserialize)]
struct TranslatedChatEntry {
    index: u32,
    #[serde(deserialize_with = "translated_chat_text")]
    text: String,
}

#[derive(Deserialize)]
struct TranslatedChatEntries(
    #[serde(deserialize_with = "translated_chat_entries")] Vec<TranslatedChatEntry>,
);

fn translated_chat_entries<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<TranslatedChatEntry>, D::Error> {
    crate::control::bounded::<D, TranslatedChatEntry, { crate::ipc::MAX_FRAME }>(d)
}

pub(crate) fn chat_poll_has_translations(snap: &ChatPollSnapshot) -> bool {
    snap.items.iter().any(|item| item.translated_text.is_some())
}

pub(crate) fn append_chat_poll_translations(
    body: &mut Vec<u8>,
    snap: &ChatPollSnapshot,
) -> Result<(), crate::ipc::Error> {
    let entries: Vec<TranslatedChatEntryRef<'_>> = snap
        .items
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| {
            let text = item.translated_text.as_deref()?;
            let index = u32::try_from(idx).ok()?;
            Some(TranslatedChatEntryRef { index, text })
        })
        .collect();
    body.extend(postcard::to_stdvec(&entries).map_err(crate::ipc::Error::Codec)?);
    Ok(())
}

pub(crate) fn decode_chat_poll_translations<'a>(
    tail: &'a [u8],
    snap: &mut ChatPollSnapshot,
) -> Result<&'a [u8], crate::ipc::Error> {
    let (TranslatedChatEntries(entries), next) =
        postcard::take_from_bytes::<TranslatedChatEntries>(tail)
            .map_err(crate::ipc::Error::Codec)?;
    for entry in entries {
        let Ok(idx) = usize::try_from(entry.index) else {
            return Err(crate::ipc::Error::Codec(
                postcard::Error::DeserializeBadEncoding,
            ));
        };
        let Some(item) = snap.items.get_mut(idx) else {
            return Err(crate::ipc::Error::Codec(
                postcard::Error::DeserializeBadEncoding,
            ));
        };
        item.translated_text = Some(entry.text);
    }
    Ok(next)
}

fn bounded_string<'de, D: serde::Deserializer<'de>, const LIMIT: usize>(
    d: D,
) -> Result<String, D::Error> {
    struct Text<const N: usize>;
    impl<const N: usize> serde::de::Visitor<'_> for Text<N> {
        type Value = String;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("bounded history text")
        }
        fn visit_str<E: serde::de::Error>(self, s: &str) -> Result<String, E> {
            if s.len() > N {
                return Err(E::custom("history text exceeds limit"));
            }
            Ok(s.to_owned())
        }
    }
    d.deserialize_str(Text::<LIMIT>)
}

fn entries<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Entry>, D::Error> {
    crate::control::bounded::<D, Entry, MAX_ENTRIES>(d)
}

fn hits<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<VaultHit>, D::Error> {
    crate::control::bounded::<D, VaultHit, MAX_ENTRIES>(d)
}

fn vault_agents<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<VaultAgent>, D::Error> {
    crate::control::bounded::<D, VaultAgent, MAX_FILTER_ITEMS>(d)
}

fn chat_items<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<ChatItem>, D::Error> {
    // A record is indivisible: 128 is the page target, not a wire rejection limit.
    // The IPC frame still bounds bytes; at least one byte is needed per encoded item.
    crate::control::bounded::<D, ChatItem, { crate::ipc::MAX_FRAME }>(d)
}

fn question_options<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<ChatQuestionOption>, D::Error> {
    crate::control::bounded::<D, ChatQuestionOption, MAX_QUESTION_OPTIONS>(d)
}

fn filter_paths<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    struct BoundedPath(String);
    impl<'de> serde::Deserialize<'de> for BoundedPath {
        fn deserialize<D2: serde::Deserializer<'de>>(d2: D2) -> Result<Self, D2::Error> {
            text(d2).map(Self)
        }
    }
    Ok(
        crate::control::bounded::<D, BoundedPath, MAX_FILTER_ITEMS>(d)?
            .into_iter()
            .map(|p| p.0)
            .collect(),
    )
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod chat_record_tests {
    use super::*;
    use crate::screen::Msg as _;
    #[test]
    fn oversized_single_chat_record_roundtrips_through_control() {
        let snapshot = ChatPollSnapshot {
            bound: true,
            items: vec![
                ChatItem {
                    text: "record part".into(),
                    ..ChatItem::default()
                };
                140
            ],
            ..ChatPollSnapshot::default()
        };
        let reply = crate::control::Reply::AgentHistory(Response::ChatPolled(snapshot));
        let encoded = reply.encode().unwrap();
        let (kind, body) = crate::ipc::read_frame(&mut encoded.as_slice())
            .unwrap()
            .unwrap();
        assert_eq!(crate::control::Reply::decode(kind, &body).unwrap(), reply);
    }
}
