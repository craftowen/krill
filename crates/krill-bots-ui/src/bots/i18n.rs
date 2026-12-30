//! Localized UI strings scoped to `krill-bots-ui` (`D-01`, `D-05`).

use crate::i18n::Language;

#[derive(Clone, Copy, Debug)]
pub struct BotCopy {
    ko: &'static str,
    en: &'static str,
}

impl BotCopy {
    pub fn get(self) -> &'static str {
        if crate::i18n::language() == Language::Ko {
            self.ko
        } else {
            self.en
        }
    }

    /// Both languages, for reading back text another run or device may have written in either.
    #[must_use]
    pub const fn variants(self) -> [&'static str; 2] {
        [self.ko, self.en]
    }
}

pub(super) const SCHEDULE_TZ_PLACEHOLDER: BotCopy = BotCopy {
    ko: "시간대 (선택, 예: Asia/Seoul)",
    en: "Timezone (optional, e.g. Asia/Seoul)",
};

pub(super) const SCHEDULE_TZ_LOCAL: BotCopy = BotCopy {
    ko: "로컬 시간대",
    en: "Local",
};

pub(super) const SCHEDULE_EDIT_HEADING: BotCopy = BotCopy {
    ko: "스케줄 편집",
    en: "Edit schedule",
};

pub(super) const RUNTIME_RESTART_SESSION_BTN: BotCopy = BotCopy {
    ko: "세션 재시작",
    en: "Restart session",
};

pub(super) const RUNTIME_SESSION_RESTARTED_NOTICE: BotCopy = BotCopy {
    ko: "변경한 모델과 추론 설정으로 세션을 재시작했습니다(대화 유지).",
    en: "Session restarted with updated model and effort (chat history preserved).",
};

pub(super) const RUNTIME_LIVE_UPDATED_NOTICE: BotCopy = BotCopy {
    ko: "변경한 모델과 추론 설정을 대화에 바로 반영했습니다.",
    en: "Updated model and effort applied directly to the chat.",
};

pub(super) const RUNTIME_AGENT_SWITCHED_NOTICE: BotCopy = BotCopy {
    ko: "에이전트 변경을 반영했습니다. 기존 대화 기록은 그대로 유지됩니다.",
    en: "Agent updated in place. Existing chat history is preserved.",
};

pub(super) const RUNTIME_SWITCH_STAGED_NOTICE: BotCopy = BotCopy {
    ko: "현재 턴이 끝나면 변경한 설정이 자동으로 반영됩니다.",
    en: "Updated settings will apply automatically after the current turn finishes.",
};

pub(super) const RUNTIME_SESSION_RESET_NOTICE: BotCopy = BotCopy {
    ko: "연결된 프로젝트가 변경되어 활성 봇 세션이 초기화되었습니다. 다음 메시지부터 새 설정으로 시작합니다.",
    en: "Linked project changed; the active bot session was reset and will start with the new settings on the next message.",
};

/// The open item's workroom card, before its worker changed anything.
pub const WORKROOM_NO_CHANGES: BotCopy = BotCopy {
    ko: "변경된 파일 없음",
    en: "No files changed",
};

pub const WORKROOM_MORE_FILES: BotCopy = BotCopy {
    ko: "파일 {n}개 더",
    en: "{n} more files",
};

pub const ARCHIVE_CHATS_HEADING: BotCopy = BotCopy {
    ko: "지난 채팅 아카이브",
    en: "Past chat archive",
};

pub const ARCHIVE_READ_ONLY_BADGE: BotCopy = BotCopy {
    ko: "읽기 전용",
    en: "Read-only",
};

pub const ARCHIVE_BACK_BTN: BotCopy = BotCopy {
    ko: "목록으로",
    en: "Back",
};

pub const ARCHIVE_EMPTY: BotCopy = BotCopy {
    ko: "아카이브된 지난 채팅이 없습니다",
    en: "No archived past chats",
};

pub const ARCHIVE_LOADING: BotCopy = BotCopy {
    ko: "대화 기록을 불러오는 중…",
    en: "Loading transcript…",
};

pub const ARCHIVE_NO_MESSAGES: BotCopy = BotCopy {
    ko: "표시할 대화 내용이 없습니다",
    en: "No messages to display",
};

pub const ARCHIVE_LOAD_FAILED: BotCopy = BotCopy {
    ko: "대화 기록을 불러오지 못했습니다",
    en: "Could not load transcript",
};

pub const ARCHIVE_OPEN_READ_ONLY: BotCopy = BotCopy {
    ko: "읽기 전용 아카이브 열기",
    en: "Open read-only archive",
};

pub const ARCHIVE_YOU_LABEL: BotCopy = BotCopy {
    ko: "나",
    en: "You",
};

pub const DIVIDER_CONTEXT_ROLLOVER: BotCopy = BotCopy {
    ko: "대화를 이어가기 위해 컨텍스트를 정리했습니다",
    en: "Context rolled over to continue",
};

pub const DIVIDER_ROLLOVER_SHOW_DETAILS: BotCopy = BotCopy {
    ko: "요약 보기",
    en: "Show summary",
};

pub const DIVIDER_ROLLOVER_HIDE_DETAILS: BotCopy = BotCopy {
    ko: "요약 접기",
    en: "Hide summary",
};

pub const BOT_HEADER_AT_REST: BotCopy = BotCopy {
    ko: "대기 중",
    en: "Ready",
};

pub const BOT_HEADER_WORKING: BotCopy = BotCopy {
    ko: "응답 중",
    en: "Replying",
};

pub const BOT_HEADER_WAITING: BotCopy = BotCopy {
    ko: "확인 필요",
    en: "Needs you",
};

pub const BOT_HEADER_PAUSED: BotCopy = BotCopy {
    ko: "일시정지",
    en: "Paused",
};

pub const BOT_HEADER_TASKS: BotCopy = BotCopy {
    ko: "작업",
    en: "Tasks",
};

pub const BOT_HEADER_TASKS_NEEDS_YOU: BotCopy = BotCopy {
    ko: "확인",
    en: "Needs you",
};

pub const BOT_ITEM_BACK_TO_LIST: BotCopy = BotCopy {
    ko: "목록",
    en: "List",
};

pub const BOT_ITEM_CLOSE_DRAWER: BotCopy = BotCopy {
    ko: "작업실 닫기",
    en: "Close workroom",
};

pub const CHAT_REPLY_ACTION: BotCopy = BotCopy {
    ko: "답글",
    en: "Reply",
};

pub const CHAT_REPLY_TO_TASK: BotCopy = BotCopy {
    ko: "이 작업에 답글",
    en: "Reply to this task",
};

pub const CHAT_REPLY_BANNER_DISMISS: BotCopy = BotCopy {
    ko: "답글 취소",
    en: "Cancel reply",
};

pub const CHAT_REPLY_PREFIX_TAG: BotCopy = BotCopy {
    ko: "답글",
    en: "Reply",
};

pub const CHAT_REPLY_PLACEHOLDER: BotCopy = BotCopy {
    ko: "선택한 내용에 이어서 지시…",
    en: "Follow up on the quoted message…",
};
