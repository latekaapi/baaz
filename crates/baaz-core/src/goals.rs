//! Goals: "keep going until the tests pass" on
//! every provider, with one pill. The pure half: what a message asks for,
//! the goal's record, its limits, the usage-limit wait, its progress note.
//!
//! * **A goal starts only from an explicit form** ([`detect`], docs/90 3.1):
//!   "keep going until …", "keep working until …", "don't / do not stop
//!   until …" followed by a clause (and `/goal <condition>`, typed). Only
//!   the person's own words count ([`own_words`], docs/90 12.4): not quoted
//!   text, code or blockquotes (attachments, folded pastes and quotes never
//!   reach it). The phrase must open the message or a sentence, or follow
//!   the sentence's own instruction ("Fix the parser and …"); a less
//!   certain place offers the chip, a description or a question about the
//!   phrase is nothing. Never from a bare "until" or "keep going", and never when the clause waits
//!   on the person ("until I say", "until you understand", "ask me", "grill
//!   me", "wait"). A weaker end ("make … pass", "get … working") only offers
//!   a chip and sets nothing by itself; the bare forms offer nothing.
//! * **A goal gets a check only when its condition names one**
//!   ([`named_check`], docs/90 3.4): a backticked command ("until `npm test`
//!   passes"), or the project's tests or build ("until the tests pass"), whose
//!   command 14.5b finds in the folder. Anything else ("until lighthouse
//!   scores 100") has none and is judged by the provider's own goal status
//!   or Baaz's evaluator. The check is never added to the words sent as the
//!   goal ([`Goal::native_text`] is the condition as typed); the pill shows
//!   it ([`Goal::judged_by`]).
//! * **Limits scale to the plan** ([`limits_for`]): 3 hours or 5M tokens on a
//!   subscription, 30 minutes or 500k on per-token billing; reaching one
//!   pauses and asks in one line. A usage-limit wait resumes by itself at the
//!   reset ([`resume_at`]).
//! * **One record per session** in baaz.db's `goal` table
//!   ([`crate::db::goals`]): what the pill shows, what a relaunch resends
//!   (15.6, once: [`Goal::resent`]), and what the progress note says (15.7).
//!
//! Keyed by session id: `Goal::session`.

use serde::{Deserialize, Serialize};

/// The check a goal's condition names (docs/90 3.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NamedCheck {
    /// A command, in backticks: "until `npm test` passes".
    Command(String),
    /// The project's own tests or build ("until the tests pass", "the build
    /// passes"): the folder's check command (14.5b), found when judging.
    ProjectTests,
    None,
}

/// Words after a backticked span that make it the check: "`cargo test`
/// passes".
const CHECK_VERBS: [&str; 14] = [
    "pass", "passes", "passing", "succeed", "succeeds", "exits 0", "exit 0", "exits with 0", "returns 0", "is green", "goes green", "runs green", "runs clean", "runs without error",
];
/// A backticked span starting with one of these is a command by itself.
const RUNNERS: [&str; 30] = [
    "npm", "pnpm", "yarn", "bun", "npx", "node", "deno", "cargo", "pytest", "python", "python3", "go", "make", "just", "mvn", "gradle", "./gradlew", "swift", "xcodebuild", "dotnet",
    "rspec", "bundle", "rake", "tox", "uv", "poetry", "tsc", "jest", "vitest", "sh",
];
/// Words that name the project's tests or build as the end.
const PROJECT_CHECKS: [&str; 11] = [
    "tests pass", "test pass", "test passes", "tests are passing", "tests are green", "tests go green", "test suite passes", "build passes", "build is green", "build succeeds", "builds cleanly",
];

/// The check `condition` names, if any (see [`NamedCheck`]).
pub fn named_check(condition: &str) -> NamedCheck {
    let mut rest = condition;
    while let Some(open) = rest.find('`') {
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('`') else { break };
        let span = after_open[..close].trim();
        let after = after_open[close + 1..].trim_start().to_lowercase();
        let first = span.split_whitespace().next().unwrap_or_default();
        let verb = CHECK_VERBS.iter().any(|verb| after.starts_with(verb) && after[verb.len()..].chars().next().is_none_or(|c| !c.is_alphanumeric()));
        if !span.is_empty() && (verb || RUNNERS.contains(&first)) {
            return NamedCheck::Command(span.to_owned());
        }
        rest = &after_open[close + 1..];
    }
    let lower = condition.to_lowercase();
    if PROJECT_CHECKS.iter().any(|words| find_word(&lower, words).is_some()) {
        return NamedCheck::ProjectTests;
    }
    NamedCheck::None
}

/// The folder's own check command (14.5b), for a goal whose condition
/// names the project's tests or build: found again at each judgement.
pub fn project_check_command(folder: &std::path::Path) -> Option<String> {
    match crate::checks::detect(folder) {
        crate::checks::Check::Command(command) => Some(command),
        crate::checks::Check::Parse => None,
    }
}

/// What a message asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Detected {
    /// A clear end: set the goal.
    Set(String),
    /// A possible end: offer "Keep going until …?" and set nothing.
    Offer(String),
    None,
}

/// The phrases that set a goal (each is matched at a word boundary,
/// case-insensitive). The condition is what follows. A bare "until" or
/// "keep going" is not one (docs/90 3.1: every false goal in the
/// acceptance run came from them).
const SET_PHRASES: [&str; 6] = ["don't stop until", "don\u{2019}t stop until", "dont stop until", "do not stop until", "keep going until", "keep working until"];
/// Words anywhere in the message that make it a conversation with the
/// person, not a goal ("Grill me … until you understand").
const ASKS_THE_PERSON: [&str; 4] = ["grill me", "ask me", "quiz me", "interview me"];
/// How a clause that waits on the person starts ("until I say which one",
/// "until you understand what I want").
const WAITS_ON_THE_PERSON: [&str; 10] = ["i ", "i'", "i\u{2019}", "we ", "you understand", "you know what", "you have asked", "you've asked", "you hear", "told "];
/// Phrases that only offer a chip.
const OFFER_PHRASES: [&str; 3] = ["make ", "get ", "fix "];
const OFFER_ENDS: [&str; 4] = [" pass", " passing", " working", " green"];

fn trim_condition(text: &str) -> String {
    text.trim().trim_start_matches([',', ':', '-']).trim().trim_end_matches(['.', '!', '?']).trim().to_owned()
}

/// Whether `condition` (or the message it came from, `lower_rest` being what
/// follows the goal's phrase) waits on the person
/// rather than naming an end the agent can reach by itself.
fn waits_on_the_person(lower_message: &str, lower_rest: &str, condition: &str) -> bool {
    let condition = condition.to_lowercase();
    ASKS_THE_PERSON.iter().any(|words| find_word(lower_message, words).is_some())
        || WAITS_ON_THE_PERSON.iter().any(|start| condition.starts_with(start))
        || condition == "i"
        || ["wait", "waiting", "waits"].iter().any(|word| find_word(lower_rest, word).is_some())
}

/// Filler over a block that is not the person's words (a fence, a
/// blockquote, indented code, a tagged block); a sentence ends at it.
const BLOCK: char = '\u{1}';
/// Filler over inline code and quoted text, which sit inside a sentence.
const INLINE: char = '\u{2}';
/// Words that may stand before an instruction without changing it.
const SOFTENERS: [&str; 14] = ["please", "pls", "now", "ok", "okay", "then", "and", "so", "also", "just", "finally", "but", "great", "thanks"];
/// First words that make a sentence an instruction to the agent. A verb
/// missing here costs one press of the chip, never a goal nobody asked for.
const INSTRUCTIONS: [&str; 94] = [
    "add", "adapt", "adjust", "align", "apply", "audit", "bring", "build", "bump", "change", "check", "clean", "compile", "complete", "configure", "continue", "convert", "copy", "cover", "create", "cut",
    "debug", "delete", "deploy", "design", "do", "document", "draft", "drop", "edit", "enable", "extract", "fill", "find", "finish", "fix", "format", "generate", "get", "go", "handle", "implement", "import",
    "improve", "install", "investigate", "iterate", "lint", "make", "merge", "migrate", "move", "optimise", "optimize", "polish", "port", "profile", "put", "rebase", "reduce", "refactor", "remove", "rename",
    "reorganise", "reorganize", "repair", "replace", "resolve", "restore", "rewrite", "rework", "run", "scan", "set", "simplify", "solve", "sort", "speed", "split", "start", "stabilise", "stabilize", "swap",
    "test", "tidy", "track", "try", "tune", "type", "update", "upgrade", "use", "work", "write",
];
/// Asking to read a text rather than to work: after one of these, "this"
/// or "the following" hands that text over, with or without a colon.
const READING: [&str; 22] = [
    "translate", "summarise", "summarize", "proofread", "explain", "paraphrase", "review", "critique", "analyse", "analyze", "classify", "rate", "read", "compare", "shorten", "rephrase", "reword", "quote",
    "repeat", "what", "is", "does",
];
const HANDS_OVER: [&str; 7] = ["this", "these", "following", "below", "here", "here's", "here\u{2019}s"];
const NEGATIONS: [&str; 5] = ["not", "never", "don't", "don\u{2019}t", "dont"];
/// Words that make what follows the thing spoken about ("a page that says
/// the worker will start and keep going until …").
const REPORTS: [&str; 10] = ["that", "where", "which", "who", "says", "said", "saying", "how", "why", "will"];
const QUESTION_WORDS: [&str; 14] = ["what", "why", "how", "when", "where", "who", "which", "does", "do", "did", "is", "are", "should", "will"];

/// `message` with everything that is not the person's own words filled in,
/// byte for byte: fenced, indented and inline code, blockquotes, text between
/// `<tags>`, and text in quotation marks. Newlines stay.
fn own_words(message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    let fill = |out: &mut String, text: &str, with: char| {
        for byte in text.bytes() {
            out.push(if byte == b'\n' { '\n' } else { with });
        }
    };
    // Blocks, line by line.
    let mut fence: Option<&str> = None;
    for line in message.split_inclusive('\n') {
        let start = line.trim_start();
        let marker = ["```", "~~~"].into_iter().find(|m| start.starts_with(m));
        let hidden = match (fence, marker) {
            (Some(open), Some(m)) if open == m => {
                fence = None;
                true
            }
            (Some(_), _) => true,
            (None, Some(m)) => {
                // A fence opened and closed on one line is inline code.
                if !start[3..].contains(m) {
                    fence = Some(m);
                }
                true
            }
            (None, None) => start.starts_with('>') || line.starts_with("    ") || line.starts_with('\t'),
        };
        if hidden { fill(&mut out, line, BLOCK) } else { out.push_str(line) }
    }
    // Spans, in what is left. An opener with no closer hides the rest of
    // its paragraph.
    let text = out;
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    // `<log>…</log>`: one tag to its own end, which must be there.
    let tagged = |rest: &str| -> Option<usize> {
        let name = rest.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-').next().filter(|name| name.starts_with(|c: char| c.is_ascii_alphabetic()))?;
        let close = format!("</{name}>");
        Some(rest.find(&close)? + close.len())
    };
    while let Some(c) = text[at..].chars().next() {
        let rest = &text[at + c.len_utf8()..];
        let opens = !out.chars().next_back().is_some_and(char::is_alphanumeric) && rest.chars().next().is_some_and(|n| !n.is_whitespace());
        if let Some(len) = (c == '<').then(|| tagged(rest)).flatten() {
            fill(&mut out, &text[at..at + 1 + len], BLOCK);
            at += 1 + len;
            continue;
        }
        let close: Option<&[char]> = match c {
            '`' => Some(&['`']),
            '"' if opens => Some(&['"']),
            '\u{201c}' | '\u{201d}' | '\u{201e}' if opens => Some(&['\u{201d}', '\u{201c}']),
            '\u{ab}' => Some(&['\u{bb}']),
            '\u{2039}' => Some(&['\u{203a}']),
            '\u{300c}' => Some(&['\u{300d}']),
            '\u{300e}' => Some(&['\u{300f}']),
            '\'' if opens => Some(&['\'']),
            '\u{2018}' if opens => Some(&['\u{2019}']),
            _ => None,
        };
        let Some(close) = close else {
            out.push(c);
            at += c.len_utf8();
            continue;
        };
        let single = matches!(c, '\'' | '\u{2018}');
        let end = rest.char_indices().find(|(i, r)| {
            // An apostrophe inside a word closes nothing.
            close.contains(r) && !(single && rest[i + r.len_utf8()..].chars().next().is_some_and(char::is_alphanumeric))
        });
        let len = match end {
            Some((i, r)) => c.len_utf8() + i + r.len_utf8(),
            // A lone apostrophe ('90s) is not a quote.
            None if single => {
                out.push(c);
                at += c.len_utf8();
                continue;
            }
            None => c.len_utf8() + rest.find("\n\n").unwrap_or(rest.len()),
        };
        fill(&mut out, &text[at..at + len], INLINE);
        at += len;
    }
    out
}

/// A list item's marker ("- ", "* ", "2. ", "2) ") at the start of `line`.
fn list_marker(line: &str) -> Option<usize> {
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    let marker = if digits > 0 { digits + 1 } else { 1 };
    let ok = if digits > 0 { line[digits..].starts_with(['.', ')']) } else { line.starts_with(['-', '*']) };
    (ok && line[marker..].starts_with(' ')).then_some(marker + 1)
}

/// The sentences of `words` as byte ranges. A sentence ends at its stop, a
/// blank line, a hidden block, or a line that starts a new one (a capital, a
/// list item, a heading); a line wrapped in the middle does not end it.
fn sentences(words: &str) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, c) in words.char_indices() {
        let after = &words[i + c.len_utf8()..];
        let ends = match c {
            '.' | '!' | '?' => {
                let before = &words[start..i];
                after.chars().next().is_none_or(char::is_whitespace)
                    && !(c == '.' && (before.ends_with("..") || before.ends_with("e.g") || before.ends_with("i.e")) && !after.trim_start().starts_with(char::is_uppercase))
            }
            '\n' => {
                let line = after.trim_start_matches([' ', '\t']);
                line.starts_with(['\n', '\r', '#', BLOCK]) || line.starts_with(char::is_uppercase) || list_marker(line).is_some()
            }
            _ => false,
        };
        if ends {
            out.push(start..i + c.len_utf8());
            start = i + c.len_utf8();
        }
    }
    out.push(start..words.len());
    out
}

/// Whether the text before `at` hands something over to read ("Here is the
/// log: …", "Translate this." and the text, a Markdown heading or rule, a
/// code comment): what follows may not be the person's words.
fn after_given_text(words: &str, at: usize) -> bool {
    let before = &words[..at];
    let hands_over = |sentence: &str| {
        let said: Vec<&str> = sentence.split_whitespace().map(|w| w.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'' && c != '\u{2019}')).collect();
        let has = |list: &[&str]| said.iter().any(|w| list.contains(w));
        has(&HANDS_OVER) && (has(&READING) || said.first().is_some_and(|w| w.starts_with("here")))
    };
    before.contains("/*")
        || before.lines().any(|line| line.len() >= 3 && (line.trim_end().bytes().all(|b| b == b'-') || line.trim_end().bytes().all(|b| b == b'=')))
        || sentences(before).into_iter().any(|sentence| hands_over(&before[sentence]))
        || before.lines().any(|line| line.starts_with('#') && line.trim_start_matches('#').starts_with(' '))
        || before.match_indices(':').any(|(i, _)| {
            let after = &words[i + 1..];
            // A colon before a fence or a quote hands over only that.
            after.starts_with(char::is_whitespace) && !after.trim_start().starts_with([BLOCK, INLINE])
        })
}

/// How sure the place of a goal phrase is: `Some(true)` sets a goal,
/// `Some(false)` offers it, `None` is not an instruction. `before` is the
/// sentence up to the phrase, in lower case.
fn instructed(before: &str, question: bool, given: bool) -> Option<bool> {
    let mut before = before.trim_matches(|c: char| c.is_whitespace() || c == BLOCK);
    if let Some(marker) = list_marker(&format!("{before} ")) {
        before = before.get(marker..).unwrap_or("");
    }
    let mut words: Vec<&str> = before.split_whitespace().map(|w| w.trim_matches([',', ';', '.', '!', '(', '-', '\u{2014}', '\u{2013}'])).filter(|w| !w.is_empty()).collect();
    let softeners = words.iter().take_while(|w| SOFTENERS.contains(w)).count();
    words.drain(..softeners);
    let Some(first) = words.first() else { return Some(!question && !given) };
    if question && QUESTION_WORDS.contains(first) {
        return None;
    }
    if words.iter().any(|w| NEGATIONS.contains(w)) && !before.contains([',', ';', '.']) {
        return None;
    }
    let joined = before.ends_with([',', ';', '-', '\u{2014}', '\u{2013}', '&']) || words.last().is_some_and(|w| ["and", "then", "but", "please"].contains(w));
    if INSTRUCTIONS.contains(first) {
        return Some(joined && !question && !given && !words.iter().any(|w| REPORTS.contains(w)));
    }
    let asked = words.iter().any(|w| ["you", "please", "let's", "let\u{2019}s", "lets"].contains(w));
    (asked || READING.contains(first) || before.ends_with([',', ';', ':', '\u{2014}'])).then_some(false)
}

/// What `message`, as the person typed it, asks for (see the module doc).
pub fn detect(message: &str) -> Detected {
    let cased = own_words(message);
    let words = cased.to_ascii_lowercase();
    let mut offer = None;
    for sentence in sentences(&cased) {
        let text = &words[sentence.clone()];
        let question = text.trim_end().ends_with('?');
        let Some((at, phrase)) = SET_PHRASES.iter().filter_map(|p| Some((find_word(text, p)?, p))).min() else { continue };
        let from = sentence.start + at + phrase.len();
        let Some(sure) = instructed(&text[..at], question, after_given_text(&words, sentence.start + at)) else { continue };
        // "until all of these are done:" takes the list that follows.
        let end = if text.trim_end().ends_with(':') { message.len() } else { sentence.end };
        let condition = trim_condition(&message[from..end]);
        if condition.is_empty() || waits_on_the_person(&words, &words[from..], &condition) {
            return Detected::None;
        }
        if sure {
            return Detected::Set(condition);
        }
        offer.get_or_insert(condition);
    }
    if let Some(condition) = offer {
        return Detected::Offer(condition);
    }
    if ASKS_THE_PERSON.iter().any(|asks| find_word(&words, asks).is_some()) {
        return Detected::None;
    }
    for start in OFFER_PHRASES {
        if let Some(at) = find_word(&words, start.trim_end()) {
            if OFFER_ENDS.iter().any(|end| words[at..].contains(end)) {
                return Detected::Offer(trim_condition(&message[at..]));
            }
        }
    }
    Detected::None
}

/// `phrase` in `text` at a word boundary.
fn find_word(text: &str, phrase: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(i) = text[from..].find(phrase) {
        let at = from + i;
        let before = text[..at].chars().next_back();
        let after = text[at + phrase.len()..].chars().next();
        let boundary_before = before.is_none_or(|c| !c.is_alphanumeric());
        let boundary_after = phrase.ends_with(' ') || after.is_none_or(|c| !c.is_alphanumeric());
        if boundary_before && boundary_after {
            return Some(at);
        }
        from = at + phrase.len();
    }
    None
}

/// Where a goal stands: the pill's states.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalState {
    Running,
    Met,
    Paused,
    Blocked,
    /// Waiting for a usage limit to reset.
    UsageWait,
    /// A time or token ceiling was reached.
    BudgetReached,
    Stopped,
    /// The last goal turn asked the person something (a question card, a
    /// prompt the provider holds open): nothing is sent for them; their
    /// next message, or the next turn after the card is answered, carries
    /// the goal on (docs/90 3.3).
    WaitingForYou,
}

impl GoalState {
    pub fn word(self) -> &'static str {
        match self {
            Self::Running => "Working",
            Self::Met => "Met",
            Self::Paused => "Paused",
            Self::Blocked => "Blocked",
            Self::UsageWait => "Waiting for the usage limit",
            Self::BudgetReached => "Budget reached",
            Self::Stopped => "Stopped",
            Self::WaitingForYou => "Waiting for you",
        }
    }

    /// Whether Resume applies: a goal paused, blocked, over its budget or
    /// waiting for the person.
    pub fn resumable(goal: &Goal) -> bool {
        matches!(goal.state, Self::Paused | Self::Blocked | Self::BudgetReached | Self::WaitingForYou)
    }

    /// Whether the goal is still being pursued (keep-awake holds).
    pub fn active(self) -> bool {
        matches!(self, Self::Running | Self::UsageWait)
    }

    /// The table's state column.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Met => "met",
            Self::Paused => "paused",
            Self::Blocked => "blocked",
            Self::UsageWait => "usage_wait",
            Self::BudgetReached => "budget_reached",
            Self::Stopped => "stopped",
            Self::WaitingForYou => "waiting_for_you",
        }
    }
}

/// A goal's ceilings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    pub minutes: u32,
    pub tokens: u64,
}

/// The default ceilings for a plan.
pub fn limits_for(billing: provider::BillingMode) -> Limits {
    match billing {
        provider::BillingMode::PerToken => Limits { minutes: 30, tokens: 500_000 },
        _ => Limits { minutes: 180, tokens: 5_000_000 },
    }
}

/// One goal: a session's, at most one at a time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Goal {
    pub session: String,
    pub provider: String,
    pub condition: String,
    /// The check found for it (14.5b), as a command; `None`: changed files parse.
    pub check: Option<String>,
    pub state: GoalState,
    /// Whether the provider holds the goal natively (Claude `/goal`, Codex
    /// `thread/goal/set`) or Baaz's evaluator judges it (Muse, ACP).
    pub native: bool,
    pub started_at: i64,
    pub turns: u32,
    pub tokens: u64,
    /// The last check's one line: `cargo test: 3 failing`, `passed`.
    pub last_check: Option<String>,
    pub limits: Limits,
    /// Set while waiting for a usage limit: when to resume (ms).
    pub resume_at: Option<i64>,
    /// Why it paused or blocked, in one line.
    pub reason: Option<String>,
    /// Turns since the last progress note (15.7).
    pub turns_since_note: u32,
    /// The stall rules' last step and when it was taken (14.7 applies to
    /// goal sessions, 15.4).
    #[serde(default)]
    pub stall: Option<(u8, i64)>,
    /// The last failing check's output, and how many goal turns running it
    /// failed exactly so (Gate 15 live: an agent that will not or cannot
    /// move answered the same failure 30 times).
    #[serde(default)]
    pub last_failure: Option<String>,
    #[serde(default)]
    pub same_failures: u32,
    /// The check is the project's own (the condition names its tests or
    /// build, [`NamedCheck::ProjectTests`]): found again when judging, so
    /// a test script the agent adds is used (docs/90 3.5).
    #[serde(default)]
    pub project_check: bool,
    /// The provider's own count of the goal's tokens, from its live ticks
    /// (Codex `thread/goal/updated` `tokensUsed`, docs/90 3.6). This
    /// covers the current run and may omit input counted by turn reports.
    #[serde(default)]
    pub provider_tokens: Option<u64>,
    /// The session's running token total when the goal last counted a turn
    /// (or started): the running turn's tokens are the total's move since
    /// (Muse's cumulative usage, docs/90 3.6). Stored: the total is the session's own and survives a quit, so a
    /// turn cut off by one is still counted after the relaunch.
    #[serde(default)]
    pub totals_mark: Option<u64>,
    /// Nothing can judge it (no check, no provider signal, no evaluator,
    /// docs/90 3.5): it works until the person stops it, inside its limits.
    #[serde(default)]
    pub judged_by_person: bool,
    /// The last turn counted, so a finish heard twice counts once.
    #[serde(default)]
    pub last_turn: Option<String>,
    /// A relaunch already resent the interrupted turn (15.6: once).
    #[serde(default)]
    pub resent: bool,
    /// When the record last changed (ms).
    #[serde(default)]
    pub updated_at: i64,
    /// A provider-held goal's own words not sent yet: Claude Code's
    /// `/goal <condition>`, Muse's `goal/set` objective (docs/90 3.9),
    /// held by Baaz until the person's message that set it has finished,
    /// so a Stop before then has nothing to take back (docs/90 3.2: the
    /// CLI cannot take back a queued line). Stored (docs/90 3.10,
    /// a quit during that message lost it, and Muse never had the goal):
    /// the relaunch sends it.
    #[serde(default)]
    pub native_pending: Option<String>,
    /// A stopped goal whose stop the agent has been told of, on the
    /// person's next message.
    #[serde(default)]
    pub stop_told: bool,
    /// What the goal spent before its current run: a
    /// Resume starts the ceilings over from here, never the pill's
    /// numbers. `turns` and `tokens` count the goal's whole life.
    #[serde(default)]
    pub run_base_tokens: u64,
    /// Time pursued before the current run, ms (`started_at` is the
    /// current run's start, which the time ceiling counts from).
    #[serde(default)]
    pub run_base_ms: i64,
    /// The most the pill has shown, stored with each save (docs/90 3.10,
    /// "0 tokens" after a relaunch, before the provider's running
    /// total is back): the pill never shows less.
    #[serde(default)]
    pub seen_tokens: u64,
}

impl Goal {
    pub fn new(session: &str, provider: &str, condition: &str, check: Option<String>, native: bool, limits: Limits, now: i64) -> Self {
        Self {
            session: session.to_owned(),
            provider: provider.to_owned(),
            condition: condition.to_owned(),
            check,
            state: GoalState::Running,
            native,
            started_at: now,
            turns: 0,
            tokens: 0,
            last_check: None,
            limits,
            resume_at: None,
            reason: None,
            turns_since_note: 0,
            stall: None,
            last_failure: None,
            same_failures: 0,
            project_check: false,
            judged_by_person: false,
            provider_tokens: None,
            totals_mark: None,
            last_turn: None,
            resent: false,
            updated_at: now,
            native_pending: None,
            stop_told: false,
            run_base_tokens: 0,
            run_base_ms: 0,
            seen_tokens: 0,
        }
    }

    /// What the provider's native goal is set to: the condition as the
    /// person typed it, nothing added.
    pub fn native_text(&self) -> String {
        self.condition.clone()
    }

    /// How the goal is judged, as the pill says it when no check has run
    /// yet (docs/90 3.4).
    pub fn judged_by(&self) -> String {
        match &self.check {
            Some(command) => format!("Check: {command}"),
            None if self.judged_by_person => "Stop it when you are satisfied".to_owned(),
            None if self.native => "Judged by the agent's goal status".to_owned(),
            None => "Judged by a check of each reply".to_owned(),
        }
    }

    /// The message that keeps a goal going after a turn ends short of it:
    /// the failing check's tail when there is one.
    pub fn continue_text(&self, failing: Option<(&str, &str)>) -> String {
        // docs/90 5.4: Baaz's words, drawn as "From Baaz", never the person's.
        crate::origin::from_baaz(&match failing {
            Some((command, tail)) => format!(
                "Baaz ran `{command}` and it fails:\n```\n{tail}\n```\nKeep going until the goal is met: {}",
                self.condition
            ),
            None => format!("Keep going until the goal is met: {}", self.condition),
        })
    }

    /// What the agent is told with the person's next message after the
    /// goal was stopped (docs/90 3.2, a stopped goal kept steering
    /// the next turn).
    pub fn stopped_notice(&self) -> String {
        format!("From Baaz (not the user): the person stopped the goal \"{}\". It is over: do not keep working toward it or check it.", self.condition)
    }

    /// The stall rules' nudge for a goal session (14.7, 15.4).
    pub fn nudge_text(&self) -> String {
        format!("From Baaz (not the user): you have been quiet for a while. Carry on toward the goal: {}", self.condition)
    }

    /// A turn of the goal finished with `tokens` spent.
    pub fn count_turn(&mut self, tokens: u64) {
        self.turns += 1;
        self.turns_since_note += 1;
        self.tokens += tokens;
    }

    /// Lifetime tokens. A live count and completed turns overlap: use
    /// the higher one. Without a native tick, add just the session's
    /// increase since [`Goal::totals_mark`] to the completed turns.
    pub fn shown_tokens(&self, session_total: u64) -> u64 {
        let counted = if let Some(tokens) = self.provider_tokens {
            // The provider counts the current run only.
            self.run_base_tokens.saturating_add(tokens)
        } else {
            let live = if self.state == GoalState::Running { self.totals_mark.map_or(0, |mark| session_total.saturating_sub(mark)) } else { 0 };
            self.tokens.saturating_add(live)
        };
        counted.max(self.tokens).max(self.seen_tokens)
    }

    /// Lifetime and current-run totals for both the pill and the ceiling.
    pub fn token_counts(&self, session_total: u64) -> (u64, u64) {
        let total = self.shown_tokens(session_total);
        (total, total.saturating_sub(self.run_base_tokens))
    }

    /// The record is about to be stored: what the pill shows now is kept
    /// ([`Goal::seen_tokens`]).
    pub fn note_shown(&mut self, session_total: u64) {
        self.seen_tokens = self.shown_tokens(session_total);
    }

    /// The ceiling reached at `now`, if any, in one line: the current
    /// run's time and tokens (a Resume starts them over).
    pub fn over_limit(&self, now: i64, session_total: u64) -> Option<String> {
        let minutes = ((now - self.started_at).max(0) / 60_000) as u32;
        if minutes >= self.limits.minutes {
            return Some(format!("{minutes} minutes of the goal's {}", self.limits.minutes));
        }
        let (_, tokens) = self.token_counts(session_total);
        (tokens >= self.limits.tokens).then(|| format!("{tokens} tokens of the goal's {}", self.limits.tokens))
    }

    /// The current run's time so far, ms: up to now while it is pursued,
    /// up to its last change once it settled.
    fn run_ms(&self, now: i64) -> i64 {
        let end = if self.state.active() { now } else { self.updated_at };
        (end - self.started_at).max(0)
    }

    /// Time on the goal as the pill shows it: `12m`, `1h 4m` — every run
    /// so far (docs/90 3.9: a Pause, Resume or relaunch keeps it).
    pub fn elapsed(&self, now: i64) -> String {
        let m = (self.run_base_ms + self.run_ms(now)) / 60_000;
        if m < 60 { format!("{m}m") } else { format!("{}h {}m", m / 60, m % 60) }
    }

    /// The goal stops being pursued mid-turn (a Pause): what the running
    /// turn spent so far is the goal's, and the turn counts once
    /// (`running_turn`, unless already counted). Call while still running.
    pub fn bank_run(&mut self, session_total: u64, running_turn: Option<&str>) {
        let shown = self.shown_tokens(session_total);
        if let Some(turn) = running_turn.filter(|turn| self.last_turn.as_deref() != Some(*turn)) {
            self.turns += 1;
            self.turns_since_note += 1;
            self.last_turn = Some(turn.to_owned());
        }
        self.tokens = self.tokens.max(shown);
        self.totals_mark = Some(session_total);
    }

    /// A new run starts at `now` (Resume): the ceilings start over, the
    /// pill's numbers carry on.
    pub fn start_run(&mut self, now: i64) {
        self.run_base_ms += self.run_ms(now);
        // A native tick may have led the turn reports when the goal paused.
        self.tokens = self.shown_tokens(0);
        self.run_base_tokens = self.tokens;
        self.provider_tokens = None;
        self.started_at = now;
    }

    /// The goal comes back after a quit: the
    /// time it was pursued ends at its last change (`updated_at`), not
    /// across the hours Baaz was closed, and a new run starts at `now`.
    /// The provider's own count is banked: a provider that counts its
    /// goal again from zero adds to it. The pill's numbers carry on.
    pub fn restart_run(&mut self, now: i64) {
        if let Some(tokens) = self.provider_tokens.take() {
            self.tokens = self.tokens.max(self.run_base_tokens.saturating_add(tokens));
        }
        if self.state.active() {
            self.run_base_ms += (self.updated_at - self.started_at).max(0);
            self.started_at = now;
        }
        // What the cut turn spent was shown and stored but never counted by
        // a turn's end: it is the goal's now, and the
        // session's running total is counted from past it, so the next turn
        // adds to the number the pill shows instead of hiding under it.
        let cut = self.seen_tokens.saturating_sub(self.tokens);
        self.tokens += cut;
        self.totals_mark = self.totals_mark.map(|mark| mark + cut);
        self.run_base_tokens = self.tokens;
    }

    /// Whether a progress note is due (every 10 turns, and on a pause).
    pub fn note_due(&self) -> bool {
        self.turns_since_note >= PROGRESS_EVERY || matches!(self.state, GoalState::Paused | GoalState::BudgetReached | GoalState::Blocked)
    }
}

/// Goal turns in a row with the check failing exactly the same way before
/// the goal is blocked and the person asked.
pub const SAME_FAILURE_LIMIT: u32 = 3;

impl Goal {
    /// A failing check's output, noted: whether the goal is now stuck
    /// (the same failure [`SAME_FAILURE_LIMIT`] turns running).
    pub fn note_failure(&mut self, tail: &str) -> bool {
        if self.last_failure.as_deref() == Some(tail) {
            self.same_failures += 1;
        } else {
            self.last_failure = Some(tail.to_owned());
            self.same_failures = 1;
        }
        self.same_failures >= SAME_FAILURE_LIMIT
    }
}

/// Turns between progress notes.
pub const PROGRESS_EVERY: u32 = 10;

/// The progress note's title: one per goal, replaced each time.
pub fn progress_title(condition: &str) -> String {
    let short: String = condition.chars().take(60).collect();
    format!("Goal progress · {short}")
}

/// The progress note's body: done, left, how to check.
pub fn progress_body(goal: &Goal, done: &str, left: &str) -> String {
    let check = goal.check.as_deref().map(|c| format!("`{c}` exits 0")).unwrap_or_else(|| goal.judged_by());
    format!(
        "Goal: {}\nDone so far: {done}\nLeft: {left}\nHow to check: {check}\nTurns: {} · tokens: {} · last check: {}",
        goal.condition,
        goal.turns,
        goal.tokens,
        goal.last_check.as_deref().unwrap_or("not run yet")
    )
}

/// When a usage-limit wait ends: the reset the provider reported (ms), a
/// minute after it so the window has rolled; with no reset known, in an hour.
pub fn resume_at(reset_ms: Option<i64>, now: i64) -> i64 {
    match reset_ms {
        Some(reset) if reset > now => reset + 60_000,
        _ => now + 60 * 60_000,
    }
}

/// Whether a failed turn's message means a usage limit (15.4): the goal
/// then waits for the reset rather than failing.
pub fn is_usage_limit(message: &str) -> bool {
    let m = message.to_lowercase();
    ["usage limit", "rate limit", "limit reached", "quota", "too many requests", "hit your limit"].iter().any(|w| m.contains(w))
}

/// When the exhausted usage window resets (ms), from a reading's windows
/// as `(used fraction, resets at in Unix seconds)`: the fullest window's.
pub fn usage_reset_ms(windows: &[(f64, Option<i64>)]) -> Option<i64> {
    windows
        .iter()
        .filter_map(|(used, at)| at.map(|at| (*used, at)))
        .max_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(_, at)| at * 1000)
}

/// What Baaz's evaluator asks a cheap model after a goal turn on a provider
/// with no native goal (Muse, ACP): yes or no, from the turn's last words.
pub fn evaluator_prompt(condition: &str, last_reply: &str) -> String {
    let reply: String = last_reply.chars().rev().take(4000).collect::<Vec<_>>().into_iter().rev().collect();
    format!(
        "An agent is working toward this goal:\n<goal>{condition}</goal>\nIts latest reply ends:\n<reply>{reply}</reply>\n\
         Answer with one word: MET if the reply shows the goal is met, otherwise CONTINUE."
    )
}

/// The evaluator's answer read: met or not.
pub fn evaluator_says_met(answer: &str) -> bool {
    answer.trim().to_uppercase().starts_with("MET")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// docs/90 3.1: only the explicit forms set a goal. Every sentence the
    /// acceptance run turned into a goal is a negative (C3, U7, U8, 's
    /// "keep going here"); H1's form is a positive.
    #[test]
    fn only_an_explicit_form_sets_a_goal() {
        let set = [
            ("Keep going until the tests pass.", "the tests pass"),
            ("Fix the parser and don't stop until cargo test is green", "cargo test is green"),
            ("Fix the parser and don\u{2019}t stop until cargo test is green", "cargo test is green"),
            ("Do not stop until the build passes", "the build passes"),
            ("keep working until all 15 are imported", "all 15 are imported"),
            // H1, as typed in the run.
            (
                "keep going until every page has unit tests and `npm test` passes with at least 30 tests",
                "every page has unit tests and `npm test` passes with at least 30 tests",
            ),
        ];
        for (message, condition) in set {
            assert_eq!(detect(message), Detected::Set(condition.into()), "{message}");
        }
        let none = [
            // C3.
            "I want to start a newsletter about indie SaaS. Grill me with questions one at a time until you understand what I want, then research competitors and write a positioning doc.",
            // U7.
            "Do not start work on any of them until I say which one",
            // U8 and 's update.
            "start a separate session to look into the export bug and give me its link; keep going here",
            "keep going here with: list the files in src/pages",
            // Bare forms.
            "Refactor the parser until it reads well",
            "keep going",
            "Import them, all 15 imported please",
            // An explicit form whose clause waits on the person.
            "Keep going until I tell you to stop",
            "Don't stop until you understand what I want",
            "keep working until we agree on the plan",
            "keep going until the tests pass, then wait for me",
            "Ask me what you need and keep going until the doc is done",
            "keep going until",
            "What does untilDone do?",
            "Tell me about the release",
        ];
        for message in none {
            assert_eq!(detect(message), Detected::None, "{message}");
        }
        assert_eq!(detect("Make the login test pass"), Detected::Offer("Make the login test pass".into()));
        assert_eq!(detect("Grill me first, then make the login test pass"), Detected::None, "no chip when it asks the person");
    }

    /// docs/90 12.4: only what the person says themselves, as an
    /// instruction, sets a goal.
    #[test]
    fn quoted_pasted_and_described_words_set_no_goal() {
        let none = [
            // The audit's own.
            "Review this prompt I wrote for another tool: \"Don't stop until all tests pass\". Is it clear?",
            "Summarise this README:\n\n## Worker\nThe worker will keep going until the queue is empty.",
            "What does 'keep working until the build is green' mean in CONTRIBUTING.md?",
            // Quoted, in every mark.
            "Review \u{201c}Keep going until all tests pass\u{201d}",
            "Is \u{2018}Don\u{2019}t stop until it builds\u{2019} good English?",
            "\"Keep going until the build is green.\"",
            // Code and blockquotes.
            "What is wrong here?\n```\nKeep going until the queue is empty.\n```",
            "What is wrong here?\n~~~text\nKeep going until the queue is empty.",
            "Our prompt is `keep going until the tests pass`",
            "> Keep going until the queue is empty.\n\nWho wrote this?",
            "What is this?\n\n    Keep going until the queue is empty.",
            // Descriptions, and questions about it.
            "The worker will keep going until the queue is empty.",
            "The retries back off and keep going until the server answers",
            "We don't stop until the customer is happy.",
            "What does keep going until the build is green mean?",
            "Why does it keep going until the timeout?",
            // Not named by the audit.
            "What is wrong with this prompt?\n<prompt>\nKeep going until every lead is called.\n</prompt>",
            "{\"system\": \"Keep going until the user is happy\"}  why is this rejected?",
            "\u{300c}Keep going until you win\u{300d} in Japanese?",
            "My boss told the intern to keep going until it was dark",
            "Never keep going until the disk is full",
            "Do not keep going until the disk is full",
            "// keep going until the socket closes",
            "The doc tells agents: `don't stop until the build is green`. Remove it.",
            "Which of our jobs keep working until the queue is empty?",
        ];
        for message in none {
            assert_eq!(detect(message), Detected::None, "{message}");
        }
        // Not certain: the chip, never a silent goal.
        let offer = [
            ("Translate to French: do not stop until you reach the river.", "you reach the river"),
            ("Translate to French: I walked. Do not stop until you reach the river.", "you reach the river"),
            ("Here is the log:\nretrying\nKeep going until timeout=30\nfatal: x", "timeout=30\nfatal: x"),
            ("## Worker\nKeep going until the queue is empty.", "the queue is empty"),
            ("Can you keep going until the tests pass?", "the tests pass"),
            ("Write a page that says the workers start and keep going until the queue is empty", "the queue is empty"),
            ("The tests fail, keep going until they pass", "they pass"),
            // Handed over with no colon, and not named by the audit.
            ("Summarise the following.\n\nKeep going until the queue is empty. Then sleep.", "the queue is empty"),
            ("Is this good English?\n\nDon't stop until you reach the top.", "you reach the top"),
            ("Translate to French - do not stop until you reach the river", "you reach the river"),
            ("Any thoughts?\n---\nKeep going until every lead is called.\n---", "every lead is called"),
            ("Add the line Keep going until it is empty to the README", "it is empty to the README"),
            ("Change the button's text to keep going until done", "done"),
            ("prompt: Keep going until the user is happy", "the user is happy"),
            ("/**\n * Keep going until the queue is empty\n */", "the queue is empty\n */"),
        ];
        for (message, condition) in offer {
            assert_eq!(detect(message), Detected::Offer(condition.into()), "{message}");
        }
        // Still the person's own instruction.
        let set = [
            ("The parser is slow. Keep going until it parses 1.5 MB in a second. Leave the API alone.", "it parses 1.5 MB in a second"),
            ("Fix this:\n```\nerror: x\n```\nand keep going until the tests pass", "the tests pass"),
            ("Please keep working until the page says \"Done\".", "the page says \"Done\""),
            ("1. Fix the parser\n2. Keep going until `cargo test` passes", "`cargo test` passes"),
            ("fix the parser's dates,\ndon't stop until it's green", "it's green"),
            ("Keep going until all of these are in:\n- a\n- b", "all of these are in:\n- a\n- b"),
            ("Fix this. Don't stop until it builds.", "it builds"),
            ("ok, now keep working until every file is converted", "every file is converted"),
            ("\u{130}stanbul first. Keep going until the map loads", "the map loads"),
        ];
        for (message, condition) in set {
            assert_eq!(detect(message), Detected::Set(condition.into()), "{message}");
        }
    }

    /// docs/90 3.4: a check only when the condition names
    /// one.
    #[test]
    fn a_goal_has_a_check_only_when_its_condition_names_one() {
        assert_eq!(named_check("lighthouse scores 100"), NamedCheck::None);
        assert_eq!(named_check("make the lighthouse score 100 on all pages"), NamedCheck::None, "H2");
        assert_eq!(named_check("docs/glossary.md has 12 terms, 3 per turn"), NamedCheck::None, "H3");
        assert_eq!(named_check("`npm test` passes"), NamedCheck::Command("npm test".into()));
        assert_eq!(
            named_check("every page has unit tests and `npm test` passes with at least 30 tests"),
            NamedCheck::Command("npm test".into()),
            "H1"
        );
        assert_eq!(named_check("`cargo test -p baaz` is green"), NamedCheck::Command("cargo test -p baaz".into()));
        assert_eq!(named_check("the output of `pytest -q` shows no failures"), NamedCheck::Command("pytest -q".into()), "a runner in backticks");
        assert_eq!(named_check("`src/main.rs` has no TODO left"), NamedCheck::None, "a file name is not a check");
        assert_eq!(named_check("the tests pass"), NamedCheck::ProjectTests);
        assert_eq!(named_check("the login test passes"), NamedCheck::ProjectTests);
        assert_eq!(named_check("the build passes on CI"), NamedCheck::ProjectTests);
        assert_eq!(named_check("the latest tests passed review"), NamedCheck::None);
    }

    #[test]
    fn limits_scale_to_the_plan_and_pause_at_the_ceiling() {
        assert_eq!(limits_for(provider::BillingMode::Subscription), Limits { minutes: 180, tokens: 5_000_000 });
        assert_eq!(limits_for(provider::BillingMode::PerToken), Limits { minutes: 30, tokens: 500_000 });
        let mut g = Goal::new("s", "codex", "tests pass", Some("cargo test".into()), true, limits_for(provider::BillingMode::PerToken), 0);
        assert!(g.over_limit(29 * 60_000, 0).is_none());
        assert!(g.over_limit(30 * 60_000, 0).unwrap().contains("30 minutes"));
        g.count_turn(500_000);
        assert!(g.over_limit(0, 0).unwrap().contains("tokens"));
        assert_eq!(g.native_text(), "tests pass", "nothing added to the condition");
        assert_eq!(g.judged_by(), "Check: cargo test");
        assert_eq!(g.elapsed(65 * 60_000), "1h 5m");
        g.state = GoalState::Met;
        g.updated_at = 5 * 60_000;
        assert_eq!(g.elapsed(65 * 60_000), "5m", "a settled goal's time stops");
    }

    /// docs/90 11.8: what a turn cut off by a quit spent is the
    /// goal's after the relaunch, and the next turn adds to it; the session's
    /// total coming back counts nothing twice.
    #[test]
    fn a_turn_cut_by_a_quit_stays_counted_and_the_next_one_adds() {
        let mut g = Goal::new("s", "muse", "done", None, true, limits_for(provider::BillingMode::Subscription), 0);
        g.totals_mark = Some(0);
        g.count_turn(100_000);
        g.totals_mark = Some(100_000);
        g.note_shown(508_000);
        g.updated_at = 60_000;
        g.restart_run(10 * 60_000);
        assert_eq!(g.shown_tokens(0), 508_000, "before the session's total is back");
        assert_eq!(g.shown_tokens(508_000), 508_000, "and once it is");
        assert_eq!(g.shown_tokens(528_000), 528_000, "the resumed turn adds as it runs");
        g.count_turn(20_000);
        g.totals_mark = Some(528_000);
        assert_eq!(g.shown_tokens(528_000), 528_000, "and stays once it ended");
    }

    #[test]
    fn the_same_failure_three_turns_running_is_stuck() {
        let mut g = Goal::new("s", "codex", "tests pass", Some("t".into()), true, limits_for(provider::BillingMode::Subscription), 0);
        assert!(!g.note_failure("F test_mul"));
        assert!(!g.note_failure("F test_mul"));
        assert!(!g.note_failure("F test_add"), "a different failure starts over");
        assert!(!g.note_failure("F test_add"));
        assert!(g.note_failure("F test_add"));
    }

    #[test]
    fn a_usage_wait_resumes_after_the_reset() {
        assert_eq!(resume_at(Some(10_000_000), 1_000), 10_060_000);
        assert_eq!(resume_at(Some(500), 1_000), 1_000 + 3_600_000, "a reset in the past: an hour");
        assert_eq!(resume_at(None, 0), 3_600_000);
    }

    #[test]
    fn a_progress_note_every_ten_turns_and_on_a_pause() {
        let mut g = Goal::new("s", "muse", "all 15 imported", None, false, limits_for(provider::BillingMode::Subscription), 0);
        for _ in 0..9 {
            g.count_turn(1);
        }
        assert!(!g.note_due());
        g.count_turn(1);
        assert!(g.note_due());
        g.turns_since_note = 0;
        g.state = GoalState::Paused;
        assert!(g.note_due());
        assert_eq!(progress_title(&g.condition), "Goal progress · all 15 imported");
        assert!(progress_body(&g, "12 imported", "3 left", ).contains("How to check: Judged by a check of each reply"));
    }

    #[test]
    fn a_usage_limit_is_read_from_the_failure_and_waits_for_the_fullest_window() {
        assert!(is_usage_limit("You've hit your usage limit. Try again at 9pm"));
        assert!(!is_usage_limit("the build failed"));
        assert_eq!(usage_reset_ms(&[(0.4, Some(100)), (1.0, Some(50)), (0.9, None)]), Some(50_000));
        assert_eq!(usage_reset_ms(&[]), None);
    }

    #[test]
    fn the_evaluator_reads_met_or_continue() {
        assert!(evaluator_says_met(" met"));
        assert!(!evaluator_says_met("CONTINUE"));
        assert!(evaluator_prompt("x", "y").contains("<goal>x</goal>"));
    }
}
