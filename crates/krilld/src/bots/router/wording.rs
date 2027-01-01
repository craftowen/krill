//! What a message says, read from cue words: the evidence [`super::RuleRouter`] decides on.

use super::ActiveWork;
use crate::bots::title_gen;

/// Korean cue words, spelled as char arrays because daemon source keeps string literals English.
type Cues = &'static [&'static [char]];

/// Words that stop a work when nothing else follows, and the openings of forms that always do.
const STOP_WORDS: Cues = &[
    &['그', '만'],
    &['중', '단'],
    &['중', '지'],
    &['정', '지'],
    &['취', '소'],
];
const STOP_OPENINGS: Cues = &[
    &['멈', '춰'],
    &['스', '톱'],
    &['스', '탑'],
    &['그', '만', '해'],
    &['그', '만', '하', '고'],
    &['그', '만', '하', '자'],
    &['그', '만', '둬'],
    &['중', '단', '해'],
    &['중', '단', '하', '고'],
    &['중', '단', '시', '켜'],
    &['중', '지', '해'],
    &['취', '소', '해'],
    &['취', '소', '하', '고'],
];
/// Words that say nothing beyond "what is running", around a stop word or a progress question.
const FILLERS: Cues = &[
    &['해', '줘'],
    &['해', '주'],
    &['하', '자'],
    &['부', '탁'],
    &['그', '거'],
    &['이', '거'],
    &['그', '건'],
    &['이', '건'],
    &['그', '걸'],
    &['이', '걸'],
    &['그', '게'],
    &['이', '게'],
    &['방', '금'],
    &['지', '금'],
    &['잠', '깐'],
    &['일', '단'],
    &['아', '니'],
    &['작', '업'],
    &['조', '사'],
    &['하', '던'],
    &['전', '부'],
    &['모', '두'],
    &['진', '짜'],
    &['정', '말'],
];
const STOP_WORDS_EN: &[&str] = &["stop", "cancel", "abort", "halt"];
const FILLERS_EN: &[&str] = &[
    "please",
    "ok",
    "okay",
    "hey",
    "just",
    "now",
    "wait",
    "no",
    "it",
    "that",
    "this",
    "the",
    "task",
    "work",
    "job",
    "research",
    "everything",
    "all",
    "running",
    "current",
    "for",
    "a",
    "moment",
];

const AFTER: Cues = &[
    &['끝', '나', '면'],
    &['끝', '나', '고'],
    &['끝', '나', '는', '대', '로'],
    &['끝', '내', '고'],
    &['완', '료', '되', '면'],
    &['완', '료', '하', '면'],
    &['마', '치', '면'],
    &['하', '고', '나', '서'],
    &['되', '고', '나', '서'],
    &['다', '되', '면'],
    &['다', '하', '면'],
    &['끝', '났', '으', '면'],
    &['됐', '으', '면'],
    &['했', '으', '면'],
];
const FINISHED_EN: &[&str] = &[
    "done",
    "finish",
    "finishes",
    "finished",
    "complete",
    "completes",
    "completed",
];

const STATUS: Cues = &[
    &['어', '디', '까', '지'],
    &['얼', '마', '나', '걸'],
    &['얼', '마', '나', '남'],
    &['오', '래', '걸'],
    &['진', '행', '상', '황'],
    &['다', '됐'],
    &['다', '했'],
    &['아', '직', '도'],
    &['아', '직', '이'],
    &['언', '제', '끝'],
    &['뭐', '하', '고', '있'],
    &['뭐', '하', '는', '중'],
    &['끝', '났'],
];
const STATUS_EN: &[&str] = &[
    "how long",
    "progress",
    "are you done",
    "still working",
    "status",
    "eta",
    "almost done",
    "what are you doing",
];
/// What a progress question is made of, by the openings of its words. Any other word names
/// something else: "배송은 얼마나 걸려?" is not about the running work.
const STATUS_WORDS: Cues = &[
    &['어', '디', '까'],
    &['얼', '마', '나'],
    &['오', '래'],
    &['걸', '려'],
    &['걸', '리'],
    &['걸', '릴'],
    &['남', '았'],
    &['남', '은'],
    &['남', '아'],
    &['진', '행'],
    &['상', '황'],
    &['됐'],
    &['되', '고'],
    &['되', '가'],
    &['했'],
    &['하', '고'],
    &['하', '는'],
    &['있'],
    &['아', '직'],
    &['언', '제'],
    &['끝'],
    &['같', '아'],
    &['알', '려'],
    &['말', '해'],
];
const STATUS_WORDS_EN: &[&str] = &[
    "how", "long", "will", "take", "progress", "is", "are", "you", "done", "still", "working",
    "status", "of", "eta", "almost", "what", "what's", "doing", "going", "yet", "far", "more",
    "left", "to", "on", "any", "update", "give", "me", "tell", "much",
];

/// Corrections that only make sense against a work in progress.
const CORRECT: Cues = &[
    &['말', '고'],
    &['대', '신'],
    &['빼', '줘'],
    &['빼', '고'],
    &['빼', '서'],
    &['제', '외'],
];
const CORRECT_EN: &[&str] = &[
    "instead",
    "leave out",
    "exclude",
    "rather than",
    "do not include",
    "don't include",
];
/// Additions to a work in progress.
const EXTEND: Cues = &[
    &['도', '넣'],
    &['도', '추', '가'],
    &['도', '포', '함'],
    &['도', '같', '이'],
    &['도', '함', '께'],
];
const EXTEND_EN: &[&str] = &["also include", "also add", "include also"];
/// Changes that may just as well be a separate request.
const CHANGE: Cues = &[&['바', '꿔'], &['변', '경', '해'], &['추', '가', '해']];
const CHANGE_EN: &[&str] = &["change it", "make it", "switch to"];

/// Steps that need what an earlier work produced.
const FOLLOW_ON: Cues = &[
    &['커', '밋'],
    &['푸', '시'],
    &['머', '지'],
    &['병', '합'],
    &['배', '포'],
    &['릴', '리', '스'],
    &['롤', '백'],
    &['저', '장'],
    &['적', '용'],
    &['p', 'r'],
];
/// What follows a [`FOLLOW_ON`] noun when it is an order and not a topic.
const ORDER_ENDINGS: &[char] = &[
    '해', '하', '좀', '까', '부', '시', '올', '만', '열', '/', ',',
];
const FOLLOW_ON_EN: &[&str] = &["commit", "push", "merge", "deploy", "revert", "rollback"];

const ASK: Cues = &[
    &['얼', '마'],
    &['뭐', '야'],
    &['뭐', '가'],
    &['뭐', '지'],
    &['무', '엇'],
    &['무', '슨'],
    &['어', '떻'],
    &['어', '떤'],
    &['어', '때'],
    &['언', '제'],
    &['어', '디'],
    &['누', '가'],
    &['누', '구'],
    &['왜'],
    &['몇'],
    &['가', '능', '한'],
    &['가', '능', '해'],
    &['인', '지'],
    &['는', '지'],
    &['은', '지'],
];
/// Requests for an answer. They name no subject by themselves.
const ASK_FOR: Cues = &[
    &['확', '인'],
    &['알', '려'],
    &['찾', '아'],
    &['조', '사', '해'],
    &['비', '교'],
    &['계', '산'],
    &['검', '색'],
    &['추', '천'],
    &['설', '명', '해'],
    &['요', '약'],
    &['번', '역'],
    &['분', '석'],
    &['검', '토', '해'],
];
/// Words that say how to answer, not what about: "표로 다시 알려줘".
const MANNER: Cues = &[
    &['짧', '게'],
    &['길', '게'],
    &['쉽', '게'],
    &['자', '세'],
    &['간', '단'],
    &['다', '시'],
    &['조', '금'],
    &['한', '글', '로'],
    &['한', '국', '어'],
    &['영', '어', '로'],
    &['줄', '로'],
    &['표', '로'],
    &['결', '과'],
    &['내', '용'],
];
const MANNER_EN: &[&str] = &[
    "again", "more", "shorter", "briefly", "simply", "detail", "details", "result", "results",
    "english", "korean", "table", "in", "into", "to", "as", "me", "them", "so", "far", "can",
    "could", "you",
];
const ASK_OPENINGS_EN: &[&str] = &[
    "what", "how", "why", "when", "where", "who", "which", "is", "are", "can", "could", "does",
    "did", "will", "would", "should",
];
const ASK_FOR_EN: &[&str] = &[
    "check",
    "find",
    "look",
    "research",
    "compare",
    "calculate",
    "explain",
    "summarize",
    "estimate",
    "search",
    "tell",
    "translate",
    "analyze",
];

const WRITE: Cues = &[
    &['만', '들', '어'],
    &['고', '쳐'],
    &['수', '정', '해'],
    &['삭', '제', '해'],
    &['지', '워'],
    &['설', '치', '해'],
    &['업', '데', '이', '트', '해'],
];
/// Noun-form Korean write verbs that only mean a write when followed by an order/request ending.
const WRITE_NOUNS: Cues = &[
    &['리', '팩', '터', '링'],
    &['리', '팩', '터'],
    &['구', '현'],
    &['작', '성'],
];
const WRITE_EN: &[&str] = &[
    "create",
    "write",
    "build",
    "implement",
    "fix",
    "add",
    "update",
    "delete",
    "remove",
    "refactor",
    "install",
    "rename",
    "generate",
    "edit",
];
/// Status words that turn an opening English write-like word ("build is broken?") into a report.
const STATUS_AFTER_WRITE_EN: &[&str] = &[
    "is", "are", "was", "were", "failed", "failing", "broken", "status", "error", "errors", "log",
    "logs", "result", "results", "time", "ready", "green", "red", "done",
];

/// Openings of words that only answer or react to the running conversation.
const REPLIES: Cues = &[
    &['ㅇ'],
    &['ㄱ'],
    &['ㅋ'],
    &['ㅎ'],
    &['ㅠ'],
    &['넵'],
    &['번'],
    &['그', '래'],
    &['그', '렇'],
    &['좋', '아'],
    &['좋', '네'],
    &['오', '케'],
    &['계', '속'],
    &['진', '행', '해'],
    &['고', '마'],
    &['감', '사'],
    &['수', '고'],
    &['알', '겠'],
    &['알', '았'],
    &['맞', '아'],
    &['확', '인', '했'],
];
const REPLIES_EN: &[&str] = &[
    "yes", "yeah", "yep", "sure", "thanks", "thank", "you", "go", "ahead", "continue", "proceed",
    "sounds", "good", "great", "nice", "fine", "nope", "right", "correct", "do", "why", "really",
];

/// Openings that link a message to the one before it and say nothing by themselves.
const CONNECTIVES: Cues = &[
    &['그', '리', '고'],
    &['그', '러', '면'],
    &['그', '럼'],
    &['그', '런', '데'],
    &['근', '데'],
    &['또'],
    &['아', '참'],
];
const CONNECTIVES_EN: &[&str] = &["and", "also", "then", "so", "but", "oh"];
const POINTER_FIRST: &[char] = &['그', '이', '저', '요'];
const POINTER_SECOND: &[char] = &['거', '것', '건', '걸', '게'];
const POINTER_PARTICLES: &[char] = &['은', '는', '이', '가', '을', '를', '의', '도', '로', '만'];
const JUST_NOW: Cues = &[&['방', '금'], &['아', '까']];

/// Words too common to say what a message is about (Korean ones by their first two letters).
const COMMON: Cues = &[
    &['그', '리'],
    &['그', '러'],
    &['그', '거'],
    &['이', '거'],
    &['해', '줘'],
    &['해', '봐'],
    &['알', '려'],
    &['확', '인'],
    &['얼', '마'],
    &['어', '떻'],
    &['어', '떤'],
    &['가', '능'],
    &['기', '준'],
    &['지', '금'],
    &['방', '금'],
    &['가', '장'],
    &['바', '로'],
    &['있', '는'],
    &['하', '는'],
    &['넣', '어'],
];
const COMMON_EN: &[&str] = &[
    "the", "and", "for", "with", "what", "how", "is", "are", "can", "you", "it", "that", "this",
    "to", "of", "on", "in", "me", "my", "please", "also", "do", "does", "not", "be", "an", "or",
    "at", "by", "from", "make", "use",
];

/// A message prepared for cue matching.
pub(super) struct Wording {
    /// Lower-case letters without spaces, so "하고 나서" and "하고나서" read the same.
    compact: Vec<char>,
    /// Lower-case words; Latin and Hangul runs are split so "QB2로" yields "qb2".
    words: Vec<String>,
    /// Same words joined by single spaces.
    line: String,
    question_mark: bool,
    /// Has a word like "그거" or "이것".
    pointer: bool,
}

impl Wording {
    pub fn new(message: &str) -> Self {
        let typed: Vec<&str> = message.split_whitespace().filter(|w| !is_path(w)).collect();
        // Next to an attachment or a link, "이거" means that.
        let alone = typed.len() == message.split_whitespace().count();
        let pointer = alone && typed.iter().any(|word| after_pointer(word).is_some());
        let text = typed.join(" ").to_lowercase();
        let words = words(&text);
        Self {
            compact: text.chars().filter(|c| !c.is_whitespace()).collect(),
            line: format!(" {} ", words.join(" ")),
            words,
            question_mark: text.contains(['?', '？']),
            pointer,
        }
    }

    fn has(&self, cues: Cues) -> bool {
        cues.iter()
            .any(|cue| self.compact.windows(cue.len()).any(|w| w == *cue))
    }

    fn has_phrase(&self, phrases: &[&str]) -> bool {
        phrases
            .iter()
            .any(|phrase| self.line.contains(&format!(" {phrase} ")))
    }

    fn has_word(&self, list: &[&str]) -> bool {
        self.words.iter().any(|w| list.contains(&w.as_str()))
    }

    fn opens_with(&self, list: &[&str]) -> bool {
        self.words
            .iter()
            .find(|w| !CONNECTIVES_EN.contains(&w.as_str()) && w.as_str() != "please")
            .is_some_and(|w| list.contains(&w.as_str()))
    }

    /// "ok", "1번으로", "왜?": nothing in it stands on its own.
    pub fn only_replies(&self) -> bool {
        self.words.iter().all(|word| {
            is_filler(word, &[])
                || REPLIES_EN.contains(&word.as_str())
                || REPLIES.iter().any(|cue| opens_word(word, cue))
        })
    }

    /// "짧게 요약해줘", "explain it again": asks for something about what was said last.
    pub fn names_nothing(&self) -> bool {
        self.words.iter().all(|word| {
            is_filler(word, &[])
                || ASK_FOR_EN.contains(&word.as_str())
                || MANNER_EN.contains(&word.as_str())
                || [ASK_FOR, MANNER]
                    .iter()
                    .any(|cues| cues.iter().any(|cue| opens_word(word, cue)))
        })
    }

    /// "2번 안은 얼마야?", "첫 번째 거": a list that only the chat it stands in has in full.
    pub fn picks_from_a_list(&self) -> bool {
        self.compact
            .windows(2)
            .any(|w| matches!(w, ['번', '째'] | ['0'..='9', '번']))
    }

    /// Words this message shares with what a work is about.
    pub fn overlap(&self, work: &ActiveWork) -> usize {
        let about = words(&work.about);
        self.words.iter().filter(|w| mentions(&about, w)).count()
    }

    /// `Some(true)` for a question about how far the running work is, `Some(false)` when it also
    /// names something no running work is about, `None` for any other message.
    pub fn asks_for_progress(&self, active: &[ActiveWork]) -> Option<bool> {
        if !(self.has(STATUS) || self.has_phrase(STATUS_EN)) {
            return None;
        }
        let about = subjects(active);
        Some(self.words.iter().all(|word| {
            is_filler(word, &about)
                || STATUS_WORDS_EN.contains(&word.as_str())
                || STATUS_WORDS.iter().any(|cue| opens_word(word, cue))
        }))
    }

    pub fn extends(&self) -> bool {
        self.has(EXTEND) || self.has_phrase(EXTEND_EN)
    }

    pub fn corrects(&self) -> bool {
        self.has(CORRECT) || self.has_phrase(CORRECT_EN)
    }

    pub fn changes(&self) -> bool {
        self.has(CHANGE) || self.has_phrase(CHANGE_EN)
    }

    /// Points at something said or done before without naming it.
    pub fn points_back(&self) -> bool {
        self.pointer || self.has(JUST_NOW)
    }

    pub fn asks(&self) -> bool {
        self.question_mark
            || self.has(ASK)
            || self.has(ASK_FOR)
            || self.opens_with(ASK_OPENINGS_EN)
            || self.has_word(ASK_FOR_EN)
    }

    pub fn writes(&self) -> bool {
        self.has(WRITE) || self.has_write_noun_order() || self.has_write_en()
    }

    fn has_write_noun_order(&self) -> bool {
        WRITE_NOUNS.iter().any(|noun| {
            self.compact.windows(noun.len()).enumerate().any(|(at, w)| {
                if w != *noun {
                    return false;
                }
                let Some(after) = self.compact.get(at + noun.len()..) else {
                    return false;
                };
                match after {
                    // Exclude queries and passive forms like "구현 안 된", "구현된", "구현 현황".
                    ['하', next, ..] => !matches!(next, '는' | '나' | '기'),
                    ['할', next, ..] => !matches!(
                        next,
                        '거' | '것' | '게' | '목' | '기' | '일' | '항' | '분' | '내' | '작'
                    ),
                    ['진', '행', '하', next, ..] => !matches!(next, '는' | '나' | '기'),
                    ['해' | '좀' | '줘', ..]
                    | ['부', '탁', ..]
                    | ['시', '작' | '켜', ..]
                    | ['주', '세' | '라' | '시' | '겠' | '실' | '셔', ..]
                    | ['진', '행', '해' | '줘' | '좀', ..]
                    | ['진', '행', '부', '탁', ..]
                    | ['되', '게', ..]
                    | ['할'] => true,
                    _ => false,
                }
            })
        })
    }

    fn opens_with_write_verb_en(&self) -> bool {
        let mut iter = self
            .words
            .iter()
            .skip_while(|w| CONNECTIVES_EN.contains(&w.as_str()) || w.as_str() == "please");
        let Some(first) = iter.next() else {
            return false;
        };
        if !WRITE_EN.contains(&first.as_str()) {
            return false;
        }
        iter.next()
            .is_none_or(|next| !STATUS_AFTER_WRITE_EN.contains(&next.as_str()))
    }

    fn requests_write_en(&self) -> bool {
        for (i, word) in self.words.iter().enumerate() {
            let word = word.as_str();
            let mut j = if matches!(word, "can" | "could" | "would" | "will")
                && self.words.get(i + 1).map(String::as_str) == Some("you")
            {
                i + 2
            } else if word == "please" {
                i + 1
            } else {
                continue;
            };
            while let Some(mid) = self.words.get(j).map(String::as_str) {
                if matches!(mid, "please" | "just" | "also" | "quickly" | "help" | "me") {
                    j += 1;
                } else {
                    break;
                }
            }
            if let Some(verb) = self.words.get(j).map(String::as_str)
                && WRITE_EN.contains(&verb)
            {
                return true;
            }
        }
        false
    }

    fn has_write_en(&self) -> bool {
        if self.opens_with_write_verb_en() || self.requests_write_en() {
            return true;
        }
        if self.asks() {
            return false;
        }
        // In declarative statements, skip status reports like "the build failed".
        let Some(pos) = self
            .words
            .iter()
            .position(|w| WRITE_EN.contains(&w.as_str()))
        else {
            return false;
        };
        let prev = pos.checked_sub(1).and_then(|i| self.words.get(i));
        let next = self.words.get(pos + 1);
        let is_status_subject = prev.is_none_or(|w| matches!(w.as_str(), "the" | "this" | "a"))
            && next.is_some_and(|w| STATUS_AFTER_WRITE_EN.contains(&w.as_str()));
        !is_status_subject
    }

    pub fn waits_for_the_end(&self) -> bool {
        let finish = self
            .words
            .iter()
            .position(|w| FINISHED_EN.contains(&w.as_str()));
        self.has(AFTER)
            || self.has_phrase(&["after that", "after this"])
            || finish.is_some_and(|end| {
                self.words
                    .iter()
                    .take(end)
                    .skip(end.saturating_sub(4))
                    .any(|w| matches!(w.as_str(), "when" | "once" | "after"))
            })
    }

    pub fn orders_follow_on(&self) -> bool {
        let korean = FOLLOW_ON.iter().any(|noun| {
            self.compact.windows(noun.len()).enumerate().any(|(at, w)| {
                w == *noun
                    && self
                        .compact
                        .get(at + noun.len())
                        .is_none_or(|next| ORDER_ENDINGS.contains(next))
            })
        });
        korean
            || (!self.opens_with(WRITE_EN)
                && (self.has_word(FOLLOW_ON_EN) || self.has_phrase(&["pull request"])))
    }

    /// `Some(true)` for a plain order to stop what is running, `Some(false)` when it goes on
    /// ("그만하고 지금까지 결과만 알려줘"), `None` when nothing running is stopped.
    pub fn stops(&self, active: &[ActiveWork]) -> Option<bool> {
        let about = subjects(active);
        let mut rest = self.words.iter().skip_while(|word| is_filler(word, &about));
        let order = rest.next()?;
        let letters: Vec<char> = order.chars().collect();
        let english = STOP_WORDS_EN.contains(&order.as_str());
        let opens = STOP_OPENINGS.iter().any(|cue| opens_word(order, cue));
        if !(english || opens || STOP_WORDS.contains(&letters.as_slice())) {
            return None;
        }
        let goes_on = opens || (english && rest.clone().next().is_some_and(|w| w == "and"));
        if rest.all(|word| is_filler(word, &about)) {
            Some(true)
        } else {
            goes_on.then_some(false)
        }
    }
}

fn subjects(active: &[ActiveWork]) -> Vec<Vec<String>> {
    active.iter().map(|work| words(&work.about)).collect()
}

fn opens_word(word: &str, cue: &[char]) -> bool {
    let mut letters = word.chars();
    cue.iter().all(|c| letters.next() == Some(*c))
}

/// `true` for a word that adds nothing to "the running work", or names what one is about.
fn is_filler(word: &str, about: &[Vec<String>]) -> bool {
    word.chars().nth(1).is_none()
        || word.chars().all(|c| c.is_ascii_digit())
        || FILLERS.iter().any(|cue| opens_word(word, cue))
        || FILLERS_EN.contains(&word)
        || about.iter().any(|about| mentions(about, word))
}

/// Attachments arrive as quoted absolute paths in front of the text.
fn is_path(word: &str) -> bool {
    let bare = word.trim_matches(['\'', '"']);
    (bare.starts_with('/') && bare.len() > 1) || bare.contains(":\\") || bare.contains("://")
}

fn words(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut last_ascii = None;
    for c in text.to_lowercase().chars() {
        if !(c.is_alphanumeric() || c == '\'') {
            last_ascii = None;
            continue;
        }
        match out.last_mut() {
            Some(word) if last_ascii == Some(c.is_ascii()) => word.push(c),
            _ => out.push(c.to_string()),
        }
        last_ascii = Some(c.is_ascii());
    }
    out
}

/// Korean particles hang on the end of a word, so Hangul words match on their first two letters.
fn mentions(about: &[String], word: &str) -> bool {
    let start = |w: &str| w.chars().take(2).collect::<Vec<char>>();
    let head = start(word);
    if head.len() < 2 || COMMON.contains(&head.as_slice()) || COMMON_EN.contains(&word) {
        return false;
    }
    about
        .iter()
        .any(|w| w == word || (!word.is_ascii() && start(w) == head))
}

// ---------- what a pointer word stands for ----------

/// Rest of a pointing word after "그거", "이것", "저건"…; `None` for any other word.
fn after_pointer(word: &str) -> Option<&str> {
    let mut chars = word.chars();
    if !POINTER_FIRST.contains(&chars.next()?) || !POINTER_SECOND.contains(&chars.next()?) {
        return None;
    }
    let rest = chars.as_str();
    let ending: String = rest.chars().filter(|c| c.is_alphanumeric()).collect();
    let mut letters = ending.chars();
    match (letters.next(), letters.next()) {
        (None, _) => Some(rest),
        (Some(particle), None) if POINTER_PARTICLES.contains(&particle) => Some(rest),
        _ => None,
    }
}

/// The newest product or project name in the conversation ("QB2", "`DeepSeek`"), which is what a
/// message without a subject is about.
pub(super) fn topic(recent: &[(bool, String)]) -> Option<String> {
    let newest_first = || recent.iter().rev();
    newest_first()
        .filter(|(owner, _)| *owner)
        .chain(newest_first().filter(|(owner, _)| !*owner))
        .find_map(|(_, text)| topic_in(text))
}

fn topic_in(text: &str) -> Option<String> {
    let korean = text.chars().any(|c| matches!(c, '가'..='힣'));
    text.split_whitespace()
        .filter(|word| !is_path(word))
        .flat_map(|word| {
            word.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '.')))
        })
        .map(|word| word.trim_matches(['-', '.']))
        .rfind(|word| {
            let upper = word.chars().filter(char::is_ascii_uppercase).count();
            let digit = word.contains(|c: char| c.is_ascii_digit());
            let opens_upper = word.starts_with(|c: char| c.is_ascii_uppercase());
            (2..=40).contains(&word.len())
                && word.contains(|c: char| c.is_ascii_alphabetic())
                && (digit || upper >= 2 || (korean && opens_upper))
        })
        .map(str::to_owned)
}

/// Title and self-contained wording of a message. A pointing word becomes `topic`; a message that
/// names nothing gets it in front, but not in the title, because it may be about something new.
pub(crate) fn resolve_brief(message: &str, topic: Option<&str>) -> (String, String) {
    let message = message.trim();
    // An attachment or a link is what "이거" means then.
    let topic = topic.filter(|_| !message.split_whitespace().any(is_path));
    let named = topic.is_none_or(|t| message.to_lowercase().contains(&t.to_lowercase()));
    let pointed = topic.filter(|_| !named).and_then(|topic| {
        let word = message
            .split_whitespace()
            .find(|word| after_pointer(word).is_some())?;
        let rest = after_pointer(word)?;
        Some(message.replacen(word, &format!("{topic}{rest}"), 1))
    });
    let prefix = match topic {
        Some(topic) if !named && pointed.is_none() && topic_in(message).is_none() => {
            format!("{topic}: ")
        }
        _ => String::new(),
    };
    let resolved = pointed.as_deref().unwrap_or(message);
    let first_line = resolved
        .lines()
        .map(|line| {
            let text: Vec<&str> = line.split_whitespace().filter(|w| !is_path(w)).collect();
            text.join(" ")
        })
        .find(|line| !line.is_empty())
        .unwrap_or_else(|| resolved.to_owned());
    let sentence = first_line
        .split_inclusive(['?', '!', '。'])
        .next()
        .unwrap_or(&first_line);
    let title = without_connective(sentence);
    let title = title_gen::fallback_title_from_prompt(title).unwrap_or_else(|| title.to_owned());
    (title, format!("{prefix}{resolved}"))
}

fn without_connective(sentence: &str) -> &str {
    let sentence = sentence.trim();
    let Some((first, rest)) = sentence.split_once(' ') else {
        return sentence;
    };
    let word = first.trim_end_matches(',').to_lowercase();
    let letters: Vec<char> = word.chars().collect();
    if CONNECTIVES.contains(&letters.as_slice()) || CONNECTIVES_EN.contains(&word.as_str()) {
        rest.trim_start()
    } else {
        sentence
    }
}
