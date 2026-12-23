//! Localized UI strings scoped to `krill-bots-ui` (`D-01`, `D-05`).

use crate::i18n::Language;

#[derive(Clone, Copy)]
pub(super) struct BotCopy {
    ko: &'static str,
    en: &'static str,
}

impl BotCopy {
    pub(super) fn get(self) -> &'static str {
        if crate::i18n::language() == Language::Ko {
            self.ko
        } else {
            self.en
        }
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

pub(super) const RUNTIME_APPLY_RESTART_BTN: BotCopy = BotCopy {
    ko: "세션 재시작 (대화 유지)",
    en: "Restart session (keep chat)",
};

pub(super) const RUNTIME_RESTART_SESSION_BTN: BotCopy = BotCopy {
    ko: "세션 재시작",
    en: "Restart session",
};

pub(super) const RUNTIME_MODEL_RESTART_NOTICE: BotCopy = BotCopy {
    ko: "현재 홈 채팅이 응답을 생성 중입니다. 턴을 끊지 않고 반영하려면 끝난 뒤 세션을 재시작하세요(대화는 유지됩니다).",
    en: "Home chat is currently working. Restart the session after it finishes to apply the updated model/effort while keeping chat history.",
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
