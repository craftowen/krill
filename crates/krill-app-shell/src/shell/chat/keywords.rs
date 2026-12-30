//! Bilingual transcript and prompt classification keywords (input parsing only, never UI copy).

pub(super) const CODE_REQUEST_KEYWORDS: &[&str] = &[
    "코드 예시",
    "코드 짜",
    "코드를 짜",
    "코드 보여",
    "코드를 보여",
    "코드 작성",
    "코드를 작성",
    "소스 코드",
    "명령어 알려",
    "명령어를 알려",
    "코드로",
    "코드만",
    "예제 코드",
    "명령어 보여",
    "명령어를 보여",
    "show code",
    "show the code",
    "write code",
    "write the code",
    "show me code",
    "source code",
    "code snippet",
    "write a script",
    "give me the command",
    "show me the code",
    "code example",
];

pub(super) const SUMMARY_CAVEAT_KEYWORDS: &[&str] = &[
    "주의",
    "경고",
    "실패",
    "미확인",
    "확인 필요",
    "warning",
    "failed",
    "unverified",
];

pub(super) const METRIC_SUFFIX_UNITS: &[&str] = &[
    "%", "원", "달러", "건", "명", "개", "초", "ms", "kg", "GB", "MB",
];

pub(super) const PLAN_OR_OPTIONS_KEYWORDS: &[&str] = &[
    "## plan",
    "### plan",
    "implementation plan",
    "proposed plan",
    "## 계획",
    "이대로 진행할까요",
    "option 1",
    "option a",
    "approach 1",
    "alternatives:",
    "which option",
    "would you like me to proceed",
    "shall i proceed",
    "should i proceed",
    "ready to proceed",
];

pub(super) const FINANCE_REQUEST_KEYWORDS: &[&str] = &[
    "수익", "손익", "매출", "성과", "비용", "profit", "revenue", "earnings", "cost",
];

pub(super) const FINANCE_REPLY_KEYWORDS: &[&str] = &[
    "수익", "손익", "손실", "매출", "비용", "profit", "loss", "revenue", "cost",
];

pub(super) const LOSS_KEYWORDS: &[&str] = &["손실", "loss"];

pub(super) const NO_LOSS_KEYWORDS: &[&str] = &["손실 없", "손실이 없", "no loss"];

pub(super) const WRITING_REQUEST_KEYWORDS: &[&str] = &[
    "안내문",
    "문서",
    "문장",
    "초안",
    "공지",
    "rewrite",
    "document",
    "draft",
];

pub(super) const WRITING_REPLY_KEYWORDS: &[&str] = &[
    "수정", "다듬", "변경", "고쳤", "revised", "rewrote", "updated",
];

pub(super) const COMPARE_REQUEST_KEYWORDS: &[&str] = &["비교", "compare"];

pub(super) const COMPARE_REPLY_KEYWORDS: &[&str] = &["비교", "대비", "compared", " vs "];

pub(super) const BUILD_TEST_REQUEST_KEYWORDS: &[&str] = &["test", "테스트", "빌드", "build"];

pub(super) const TEST_FAIL_REPLY_KEYWORDS: &[&str] = &[
    "tests failed",
    "test result: failed",
    "테스트 실패",
    "테스트가 실패",
];

pub(super) const TEST_PASS_REPLY_KEYWORDS: &[&str] = &["passed", "fixed", "통과", "해결"];

/// Words right before `#N` that mark a PR or issue reference rather than a bot item number.
pub(super) const CHANGE_REFERENCE_PREFIX_WORDS: &[&str] = &[
    "pr", "prs", "pull", "request", "mr", "issue", "issues", "이슈",
];
