//! Orchestration's task record (idea 1): one row per
//! piece of work a lead session hands to a worker, durable in baaz.db
//! ([`crate::db::tasks`]), reconciled when the app opens.
//!
//! The pure half lives here: the record, the moves its status may make,
//! generation fencing, what a reopen must do, and the typed refusals the
//! lead and worker tools answer with. Nothing here touches a session or a
//! file; the app carries out what [`reconcile`] and the outbox say.
//!
//! * **Changes go through an outbox.** A status change and the side effect
//!   it needs (start the worker, send it a message, stop it, wake the lead)
//!   are written in one transaction: the row and an [`OutboxItem`]. The app
//!   carries the item out and marks it done; an item still pending when the
//!   app opens is carried out again (each is safe to repeat: a start names
//!   its generation, a wake is one message per settle).
//! * **Generation fencing** (Orca): every attempt at a task has a number.
//!   A retry raises it; a worker's `report` names the generation its session
//!   was started for (from the bridge's session), and a report from
//!   an older attempt is refused, so a stale worker never completes a
//!   retried task.

use serde::{Deserialize, Serialize};

/// What a task's worker may do: a writer gets its own
/// worktree; a reviewer reads the writer's worktree and changes nothing; a
/// helper works in the lead's folder, read-only too.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Writer,
    Reviewer,
    Helper,
}

impl Role {
    pub fn parse(text: Option<&str>) -> Result<Self, Refusal> {
        match text.map(str::trim).unwrap_or("writer") {
            "" | "writer" | "write" => Ok(Self::Writer),
            "reviewer" | "review" => Ok(Self::Reviewer),
            "helper" | "read" | "research" => Ok(Self::Helper),
            other => Err(Refusal::new(Code::BadArgument, format!("unknown role `{other}` (writer, reviewer, helper)"))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Writer => "writer",
            Self::Reviewer => "reviewer",
            Self::Helper => "helper",
        }
    }

    /// Whether the worker may change files.
    pub fn writes(self) -> bool {
        self == Self::Writer
    }
}

/// Where a task stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Its `after` tasks have not all passed yet.
    Waiting,
    /// Ready; the worker has not started.
    Queued,
    /// The worker is working.
    Running,
    /// The worker said done (`report`); Baaz checks next.
    Reported,
    /// Baaz's check runs (14.5).
    Checking,
    /// The check passed: done.
    Passed,
    /// The check failed after the fix-up turn, or the worker gave up.
    Failed,
    /// Paused for the person: an escalation, a limit, a stall, a failed check.
    NeedsYou,
    /// Stopped by the lead or the person.
    Stopped,
    /// Merged by `task_land` (14.8).
    Landed,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Reported => "reported",
            Self::Checking => "checking",
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::NeedsYou => "needs_you",
            Self::Stopped => "stopped",
            Self::Landed => "landed",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [
            Self::Waiting,
            Self::Queued,
            Self::Running,
            Self::Reported,
            Self::Checking,
            Self::Passed,
            Self::Failed,
            Self::NeedsYou,
            Self::Stopped,
            Self::Landed,
        ]
        .into_iter()
        .find(|s| s.as_str() == text)
    }

    /// Settled: nothing more happens without the lead or the person.
    pub fn settled(self) -> bool {
        matches!(self, Self::Passed | Self::Failed | Self::NeedsYou | Self::Stopped | Self::Landed)
    }

    /// Whether an `after` link on this task is met.
    pub fn unblocks(self) -> bool {
        matches!(self, Self::Passed | Self::Landed)
    }

    /// The moves a task may make. A retry (`Failed`/`NeedsYou`/`Stopped` →
    /// `Queued`) is a new generation ([`Task::retry`]).
    pub fn can_move(self, to: Self) -> bool {
        use Status::*;
        match (self, to) {
            (a, b) if a == b => false,
            (_, Stopped) => !matches!(self, Passed | Landed),
            (_, NeedsYou) => !matches!(self, Passed | Landed | Stopped),
            (Waiting, Queued) => true,
            (Queued, Running) => true,
            (Running, Reported) => true,
            (Reported, Checking) => true,
            (Checking, Passed | Failed | Running) => true,
            (Running, Failed) => true,
            (Passed, Landed) => true,
            (Failed | NeedsYou | Stopped, Queued) => true,
            (NeedsYou, Running) => true,
            // Judged again on the wider scope its lead gave it.
            (NeedsYou, Passed) => true,
            // A fix asked for after it settled.
            (Passed | Failed, Running) => true,
            _ => false,
        }
    }
}

/// How a criterion is proven: a command check, the reviewer's verdict, a
/// capture of the screen a reviewer was given, or the person. Anything else
/// is "not proven".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Proof {
    Check,
    Reviewer,
    Screen,
    User,
    NotProven,
}

impl Proof {
    /// The word a lead gives with a criterion (plan 101 V2).
    pub fn parse(word: &str) -> Result<Self, Refusal> {
        match word.trim().to_ascii_lowercase().as_str() {
            "check" => Ok(Self::Check),
            "reviewer" => Ok(Self::Reviewer),
            "screen" => Ok(Self::Screen),
            "person" => Ok(Self::User),
            other => Err(Refusal::new(Code::BadArgument, format!("a criterion's proof is check, reviewer, screen or person, not {other}"))),
        }
    }
}

/// One acceptance criterion, frozen when the task is made.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Criterion {
    pub text: String,
    pub proof: Proof,
}

/// A task's ceiling: new tokens (input not read from the provider's cache,
/// and output) and minutes; then a few minutes to finish up, then Baaz stops
/// the task ([`budget_step`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Budget {
    pub tokens: u64,
    pub minutes: u32,
}

impl Budget {
    /// The most a lead may give one task on `billing` (docs/90 12.3: an agent
    /// names its worker's budget, the person did not): the number of tokens a
    /// goal has there and twice its minutes. Not the same allowance: a goal
    /// counts the cached input it re-reads, a task does not. Two of M3.5's phases ended at the 180
    /// minutes a goal has with finished work (plan 101 F7).
    pub fn most(billing: provider::BillingMode) -> Self {
        let goal = crate::goals::limits_for(billing);
        Self { tokens: goal.tokens, minutes: goal.minutes * 2 }
    }

    /// This, at most `most`.
    pub fn within(self, most: Self) -> Self {
        Self { tokens: self.tokens.min(most.tokens), minutes: self.minutes.min(most.minutes) }
    }
}

impl Default for Budget {
    fn default() -> Self {
        // Minutes from Acme M3.5 (plan 101 F7), where a phase ran
        // past an hour as a rule. The tokens were chosen when cached input
        // was charged too; nothing measured without it says to move them.
        Self { tokens: 2_000_000, minutes: 120 }
    }
}

/// A previous attempt keeps the provider it ran on, even if the next
/// worker runs elsewhere. Older records stored the session id alone.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PastWorker {
    Scoped { provider: String, session: String },
    Legacy(String),
}

impl PastWorker {
    pub fn key(&self) -> (Option<&str>, &str) {
        match self {
            Self::Scoped { provider, session } => (Some(provider), session),
            Self::Legacy(id) => (None, id),
        }
    }
}

/// One task.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    /// The lead: its session id and provider (the bridge's).
    pub lead_session: String,
    pub lead_provider: String,
    /// The worker, once started (or the watched session, 14.2).
    pub worker_session: Option<String>,
    pub provider: String,
    pub model: Option<String>,
    /// The task that made this one (a worker delegating), if any.
    pub parent: Option<String>,
    /// 1 for a lead's own task, 2 for a worker's (the ceiling).
    pub depth: u8,
    pub role: Role,
    /// A writer's worktree folder.
    pub worktree: Option<String>,
    pub status: Status,
    pub title: String,
    pub prompt: String,
    /// What the worker gets beyond the prompt (a previous task's report and
    /// branch, 14.6; files; notes).
    pub inputs: Vec<String>,
    pub criteria: Vec<Criterion>,
    /// The check Baaz runs (14.5): the lead's, or the detected one.
    pub check: Option<String>,
    /// Paths the diff may touch (default: the worktree).
    pub scope: Vec<String>,
    pub verdict: Option<serde_json::Value>,
    pub report: Option<serde_json::Value>,
    pub budget: Budget,
    pub used_tokens: u64,
    pub generation: u32,
    /// Tasks that must pass first.
    pub after: Vec<String>,
    /// The writer's task this reviewer reads (`delegate`'s `reviews`): it
    /// opens in that worktree, on its change, without waiting for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviews: Option<String>,
    /// What a reviewer (or helper) was given to read: a writer's work each,
    /// as it stood then.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reading: Vec<Reading>,
    /// What this reviewer concluded before it was sent more: it stands until
    /// it concludes again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filed: Option<Filed>,
    /// Commands Baaz runs in the reviewed worktree before the reviewer
    /// opens; it gets their output.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub proofs: Vec<String>,
    /// Plan 101 V4: the screens Baaz captures of a writer's work, before and
    /// after ([`crate::walks`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub walk: Vec<crate::walks::Screen>,
    /// The captures this reviewer opened (`screens_open`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub opened: Vec<crate::walks::Opened>,
    /// A watched session (`session_watch`): the task wraps a session the
    /// lead did not start.
    pub watched: bool,
    /// Workers of earlier attempts: their report is a stale generation's.
    #[serde(default)]
    pub past_workers: Vec<PastWorker>,
    /// The commit a writer's worktree was cut from (the verdict's "a
    /// commit exists" counts from here).
    #[serde(default)]
    pub base: Option<String>,
    /// What the lead asked a writer to go on from (`delegate`'s `base`): a
    /// task's id or a branch. `None`: the lead's folder as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continues: Option<String>,
    /// Where a writer that goes on from other work was cut: that work's
    /// tip. Its own commits and scope count from here, while [`Self::base`]
    /// is where the earlier work began, so a land brings both in. `None`
    /// when the two are one commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cut: Option<String>,
    /// Automatic fix-up turns spent on a failing check (one, 14.5).
    #[serde(default)]
    pub fixups: u8,
    /// The stall rules' step: 1 nudged, 2 interrupted and
    /// resent; and when that step was taken (ms).
    #[serde(default)]
    pub stall: Option<(u8, i64)>,
    /// docs/90 2.7: when Baaz last prodded the worker because its turn
    /// ended with no `report` (ms). A second idle turn after it settles the
    /// task ([`idle_step`]); a fix-up, an answer or a retry clears it.
    #[serde(default)]
    pub prodded: Option<i64>,
    /// Why the project's `setup` did not run in a writer's worktree before
    /// its worker opened: it failed, or the person did not agree to it.
    /// `None` when it ran or the project declares none. The verdict reads
    /// it: a check that fails where setup did not run is the environment's,
    /// never the worker's to fix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup_problem: Option<String>,
    /// How much of its budget the worker and the lead were last told is
    /// used, in percent ([`WARN_AT`]); 0 before the first warning.
    #[serde(default)]
    pub warned: u8,
    /// When Baaz told the worker its budget is spent and to finish up (ms);
    /// it is stopped [`GRACE_MS`] later, or once it has answered without
    /// reporting. A fix-up or more budget clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grace: Option<i64>,
    /// The question its worker waits on (`escalate`): there while the task
    /// needs an answer, gone once it runs again or ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<Question>,
    /// The `updated_at` its lead has last heard, by a wake, `task_status` or
    /// `task_wait`; 0 when it has heard of none. `None` is a task that ended
    /// before Baaz kept this, which is never news ([`Self::unheard`]).
    #[serde(default)]
    pub lead_told: Option<i64>,
    /// docs/90 5.7: the reasoning effort the lead asked for
    /// (`"xhigh"`), applied to the worker before its first send. `None` is
    /// the provider's default.
    #[serde(default)]
    pub effort: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub started_at: Option<i64>,
}

impl Task {
    /// An empty record, for a literal that names only what it sets.
    pub fn blank() -> Self {
        Self {
            id: String::new(),
            lead_session: String::new(),
            lead_provider: String::new(),
            worker_session: None,
            provider: String::new(),
            model: None,
            parent: None,
            depth: 1,
            role: Role::Writer,
            worktree: None,
            status: Status::Queued,
            title: String::new(),
            prompt: String::new(),
            inputs: Vec::new(),
            criteria: Vec::new(),
            check: None,
            scope: Vec::new(),
            verdict: None,
            report: None,
            budget: Budget::default(),
            used_tokens: 0,
            generation: 0,
            after: Vec::new(),
            reviews: None,
            reading: Vec::new(),
            filed: None,
            proofs: Vec::new(),
            walk: Vec::new(),
            opened: Vec::new(),
            watched: false,
            past_workers: Vec::new(),
            base: None,
            continues: None,
            cut: None,
            fixups: 0,
            stall: None,
            prodded: None,
            setup_problem: None,
            warned: 0,
            grace: None,
            question: None,
            lead_told: Some(0),
            effort: None,
            created_at: 0,
            updated_at: 0,
            started_at: None,
        }
    }

    /// Whether `file` is one its change may touch.
    pub fn in_scope(&self, file: &str) -> bool {
        self.scope.is_empty() || self.scope.iter().any(|allowed| file.starts_with(allowed.as_str()))
    }

    /// Plan 101 F9: the files changed outside its scope, when they are all
    /// that keeps its work from passing; of a task Baaz stopped too.
    pub fn out_of_scope(&self) -> Vec<String> {
        self.judged_files("out_of_scope")
    }

    fn judged_files(&self, key: &str) -> Vec<String> {
        let files = self.judged().filter(|_| self.status == Status::NeedsYou).and_then(|v| v.get(key)).and_then(|f| f.as_array());
        files.into_iter().flatten().filter_map(|f| f.as_str().map(str::to_owned)).collect()
    }

    /// Its lead gave work that failed on its scope alone a new one: every
    /// file its worker changed is judged on `scope`, with nothing run again.
    /// With all of them inside it passes; one Baaz stopped before it
    /// reported still takes the person's yes. The files still outside.
    pub fn rejudge_scope(&mut self, scope: Vec<String>, at: i64) -> Result<Vec<String>, Refusal> {
        let own = Some(self.judged_files("own_files")).filter(|own| !own.is_empty()).unwrap_or_else(|| self.out_of_scope());
        self.scope = scope;
        let still: Vec<String> = own.into_iter().filter(|file| !self.in_scope(file)).collect();
        if let Some(verdict) = self.judged_mut().and_then(|v| v.as_object_mut()) {
            if still.is_empty() {
                verdict.remove("out_of_scope");
                verdict.remove("own_files");
                verdict.insert("passed".into(), true.into());
                verdict.insert("failures".into(), serde_json::json!([]));
            } else {
                verdict.insert("passed".into(), false.into());
                verdict.insert("out_of_scope".into(), serde_json::json!(still));
                verdict.insert("failures".into(), serde_json::json!([outside_words(&still)]));
            }
        }
        if still.is_empty() && self.stop_reason().is_none() {
            self.move_to(Status::Passed, at)?;
        }
        self.updated_at = at;
        Ok(still)
    }

    /// What a reviewer concluded, once it reported an outcome: one that only
    /// answered a question since still says that.
    pub fn review(&self) -> Option<Review> {
        if self.role.writes() {
            return None;
        }
        let over = matches!(self.status, Status::Passed | Status::Landed);
        self.report.as_ref().and_then(review_in).or_else(|| self.filed.as_ref().filter(|_| over).and_then(|filed| review_in(&filed.report)))
    }

    /// Its worker's report. A reviewer that concludes again replaces what it
    /// had filed before.
    pub fn file_report(&mut self, report: serde_json::Value) {
        self.report = Some(report);
        if self.review().is_some() || (self.filed.as_ref().is_some_and(|filed| review_in(&filed.report).is_none()) && !claims_of(self).is_empty()) {
            self.filed = None;
        }
    }

    /// The report goes: its worker goes on, or another takes over. What a
    /// reviewer concluded in it, of the work as it then stood, is kept.
    pub fn drop_report(&mut self) {
        self.keep_review();
        self.report = None;
    }

    /// Keep what this reviewer concluded with what it had read, before
    /// either changes.
    pub fn keep_review(&mut self) {
        if self.filed.is_none() && !self.role.writes() && (self.review().is_some() || !claims_of(self).is_empty()) {
            self.filed = self.report.clone().map(|report| Filed { report, reading: self.reading.clone() });
        }
    }

    /// What this reviewer's word on the work it read is now, with the work
    /// as it read it: what it filed, else the report of a review that is
    /// over.
    fn concluded(&self) -> Option<(&serde_json::Value, &[Reading])> {
        match &self.filed {
            Some(filed) => Some((&filed.report, &filed.reading)),
            None => self.report.as_ref().filter(|_| matches!(self.status, Status::Passed | Status::Landed)).map(|report| (report, self.reading.as_slice())),
        }
    }

    /// Whether this is a review (or a helper's look) of the work of `id`: of
    /// the task it `reviews`, else of each it comes after.
    pub fn reads(&self, id: &str) -> bool {
        !self.role.writes() && self.reviews.as_deref().map_or_else(|| self.after.iter().any(|a| a == id), |reviews| reviews == id)
    }

    /// The commit this writer's own work counts from.
    pub fn own_base(&self) -> Option<&str> {
        self.cut.as_deref().or(self.base.as_deref())
    }

    /// What Baaz found when it judged the work: the verdict itself, or, for
    /// a task Baaz stopped before it reported, the judgement kept beside
    /// the stop's reason (`verdict.judged`).
    pub fn judged(&self) -> Option<&serde_json::Value> {
        self.verdict.as_ref().map(|verdict| verdict.get("judged").unwrap_or(verdict))
    }

    pub fn judged_mut(&mut self) -> Option<&mut serde_json::Value> {
        let verdict = self.verdict.as_mut()?;
        if verdict.get("judged").is_some() { verdict.get_mut("judged") } else { Some(verdict) }
    }

    /// Why Baaz stopped the task before its worker reported, when it did.
    pub fn stop_reason(&self) -> Option<&str> {
        self.verdict.as_ref()?.get("needs_you")?.as_str()
    }

    /// The task's work reached the lead's branch without `task_land` (a
    /// merge or a squash by hand): the task is over, as a landed one is.
    /// Refused while its worker is still at it.
    pub fn close_merged(&mut self, now: i64) -> Result<(), Refusal> {
        if !self.status.settled() {
            return Err(Refusal::new(Code::WrongState, format!("task {} is {}; stop it first", self.id, self.status.as_str())));
        }
        if self.status == Status::Landed {
            return Err(Refusal::new(Code::WrongState, format!("task {} is already landed", self.id)));
        }
        let mut verdict = self.verdict.take().filter(serde_json::Value::is_object).unwrap_or_else(|| serde_json::json!({}));
        verdict["merged_outside"] = serde_json::json!(true);
        self.verdict = Some(verdict);
        self.status = Status::Landed;
        self.question = None;
        self.updated_at = now;
        // The lead merged it, or the person did and the task is over.
        self.lead_told = Some(now);
        Ok(())
    }

    /// Move to `to`, or refuse a move the status does not allow.
    pub fn move_to(&mut self, to: Status, now: i64) -> Result<(), Refusal> {
        if !self.status.can_move(to) {
            return Err(Refusal::new(Code::WrongState, format!("task {} is {} and cannot become {}", self.id, self.status.as_str(), to.as_str())));
        }
        if to == Status::Running && self.started_at.is_none() {
            self.started_at = Some(now);
        }
        self.status = to;
        self.updated_at = now;
        if to != Status::NeedsYou {
            self.question = None;
        }
        // The lead lands its work itself, so it knows.
        if to == Status::Landed {
            self.lead_told = Some(now);
        } else if to.settled() && self.lead_told.is_none() {
            self.lead_told = Some(0);
        }
        Ok(())
    }

    /// Whether its lead has yet to hear how it stands: it settled since the
    /// lead last heard, Baaz is not still judging what a stopped worker
    /// left, and the question it waits on, if any, is the lead's to answer.
    pub fn unheard(&self) -> bool {
        self.status.settled() && !self.judging() && !self.asks_the_person() && self.lead_told.is_some_and(|heard| heard < self.updated_at)
    }

    /// Whether Baaz still judges what the worker it stopped had committed.
    pub fn judging(&self) -> bool {
        self.status == Status::NeedsYou && self.role.writes() && self.worktree.is_some() && self.stop_reason().is_some() && self.verdict.as_ref().is_some_and(|v| v.get("judged").is_none())
    }

    /// Whether it waits on the person's answer.
    pub fn asks_the_person(&self) -> bool {
        self.question.as_ref().is_some_and(|q| q.to == Asked::Person)
    }

    /// How it stands for a lead that is told of others, or `None` once it
    /// settled: "running", "waiting for the person's answer".
    pub fn still_going(&self) -> Option<&'static str> {
        if self.asks_the_person() {
            Some("waiting for the person's answer")
        } else if self.judging() {
            Some("stopped, its work being judged")
        } else {
            (!self.status.settled()).then(|| self.status.as_str())
        }
    }

    /// Its worker asks `question` and waits.
    pub fn ask(&mut self, question: Question, now: i64) -> Result<(), Refusal> {
        self.move_to(Status::NeedsYou, now)?;
        self.verdict = None;
        self.question = Some(question);
        Ok(())
    }

    /// The question it waits on is answered: it runs again. The question,
    /// or `None` when it waits on none.
    pub fn answered(&mut self, now: i64) -> Option<Question> {
        let question = self.question.clone().filter(|_| self.status == Status::NeedsYou)?;
        self.run_again(now).ok()?;
        Some(question)
    }

    /// A new attempt: the generation rises, the last attempt's report,
    /// verdict and worker go (a stale worker's report is fenced off).
    pub fn retry(&mut self, now: i64) -> Result<(), Refusal> {
        self.move_to(Status::Queued, now)?;
        self.generation += 1;
        self.drop_report();
        self.verdict = None;
        if let Some(old) = self.worker_session.take() {
            self.past_workers.push(PastWorker::Scoped { provider: self.provider.clone(), session: old });
        }
        self.started_at = None;
        (self.prodded, self.stall, self.grace, self.warned) = (None, None, None, 0);
        Ok(())
    }

    /// Back to work after it stood still: stopped, finished, or waiting on
    /// an answer. The time it stood is not charged, and one whose budget is
    /// spent has its few minutes to finish up again: it was given something
    /// to do.
    pub fn run_again(&mut self, at: i64) -> Result<(), Refusal> {
        let stood = at - self.updated_at;
        let started = self.started_at;
        self.move_to(Status::Running, at)?;
        self.started_at = started.or(self.started_at);
        self.uncharge(if started.is_some() { stood } else { 0 });
        (self.prodded, self.stall, self.grace) = (None, None, None);
        Ok(())
    }

    /// Baaz was closed while it ran, and its worker was last heard at
    /// `heard`: the time since is not charged, and minutes it was given to
    /// finish up start again.
    pub fn resumed(&mut self, heard: i64, at: i64) {
        self.uncharge(at - heard.max(self.updated_at));
        self.grace = None;
        self.updated_at = at;
    }

    /// Time that was not its worker's to use.
    pub fn uncharge(&mut self, ms: i64) {
        self.started_at = self.started_at.map(|started| started + ms.max(0));
    }

    /// Whether a report from the worker started for `generation` may land.
    pub fn accepts_report(&self, generation: u32) -> Result<(), Refusal> {
        if generation != self.generation {
            return Err(Refusal::new(Code::StaleGeneration, format!("this worker ran attempt {generation}; task {} is on attempt {}", self.id, self.generation)));
        }
        if self.status != Status::Running {
            return Err(Refusal::new(Code::WrongState, format!("task {} is {}, not running", self.id, self.status.as_str())));
        }
        Ok(())
    }

    /// Its `after` links, all met in `all`.
    pub fn ready(&self, all: &[Task]) -> bool {
        self.after.iter().all(|id| all.iter().any(|t| &t.id == id && t.status.unblocks()))
    }
}

/// The deepest a task may sit: a lead's worker (1) may delegate once more (2).
pub const MAX_DEPTH: u8 = 2;
/// Writers at work at once, across every lead (fixed for now).
pub const MAX_WRITERS: usize = 4;

/// The depth a new task gets when the session `caller` delegates: 1 from a
/// lead, one more from a worker, refused past [`MAX_DEPTH`].
pub fn child_depth(caller_task: Option<&Task>) -> Result<u8, Refusal> {
    let depth = caller_task.map_or(1, |task| task.depth + 1);
    if depth > MAX_DEPTH {
        return Err(Refusal::new(Code::TooDeep, format!("a worker at depth {MAX_DEPTH} cannot delegate further")));
    }
    Ok(depth)
}

/// Writers running or about to (queued, running, reported, checking).
pub fn active_writers(tasks: &[Task]) -> usize {
    tasks.iter().filter(|t| t.role.writes() && matches!(t.status, Status::Queued | Status::Running | Status::Reported | Status::Checking)).count()
}

/// Refuse a fifth writer.
pub fn room_for(role: Role, tasks: &[Task]) -> Result<(), Refusal> {
    if role.writes() && active_writers(tasks) >= MAX_WRITERS {
        return Err(Refusal::new(Code::TooManyWriters, format!("{MAX_WRITERS} writers are already at work; wait for one (task_wait) or stop one")));
    }
    Ok(())
}

/// How permitted a mode is: Full access above Auto above Ask above Read-only.
pub fn permission_rank(mode: aui_protocol::PermissionMode) -> u8 {
    use aui_protocol::PermissionMode::*;
    match mode {
        AllowAll => 3,
        OnRequest => 2,
        PromptUnmatched => 1,
        DenyUnmatched => 0,
    }
}

/// The worker's mode: never more permitted than its parent's, and
/// Read-only for a reviewer or a helper.
pub fn child_mode(parent: aui_protocol::PermissionMode, role: Role) -> aui_protocol::PermissionMode {
    let cap = if role.writes() { aui_protocol::PermissionMode::AllowAll } else { aui_protocol::PermissionMode::DenyUnmatched };
    if permission_rank(cap) < permission_rank(parent) { cap } else { parent }
}

/// A count of tokens as a person reads it: `1200`, `340k`, `2.1M`. A row has
/// no room for seven digits.
pub fn token_words(tokens: u64) -> String {
    match tokens {
        1_000_000.. => format!("{}M", (tokens / 10_000) as f64 / 100.0),
        10_000.. => format!("{}k", tokens / 1000),
        _ => tokens.to_string(),
    }
}

/// Over its ceiling: tokens used, or minutes since it started.
pub fn over_budget(task: &Task, now: i64) -> Option<String> {
    if task.used_tokens >= task.budget.tokens {
        return Some(format!("spent {} of {} tokens", token_words(task.used_tokens), token_words(task.budget.tokens)));
    }
    let minutes = task.started_at.map(|at| (now - at).max(0) / 60_000).unwrap_or(0);
    (minutes >= i64::from(task.budget.minutes)).then(|| format!("ran {minutes} minutes of its {}", task.budget.minutes))
}

/// Who a worker's question is for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Asked {
    /// Its lead, which answers with `task_send`.
    #[default]
    Lead,
    /// The person, on a card in the lead's transcript and the worker's.
    Person,
}

/// A question a worker waits on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub text: String,
    #[serde(default)]
    pub options: Vec<String>,
    pub to: Asked,
    /// The id of the person's card, which is put back when a session that
    /// shows it opens again.
    pub card: String,
}

/// The shares of a budget, in percent, the worker and its lead are told of.
pub const WARN_AT: [u8; 2] = [50, 80];

/// How long a worker whose budget is spent has to commit and report.
pub const GRACE_MS: i64 = 5 * 60_000;

/// What a running task's budget asks for now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BudgetStep {
    /// Nothing: there is budget left and no warning is due.
    Within,
    /// This much of it, in percent, is used: say so.
    Warn(u8),
    /// It is spent, for this reason: tell the worker to finish up.
    Grace(String),
    /// It is spent and the worker is finishing up.
    Finishing,
    /// It is spent and the worker had its time to finish: stop it.
    Stop(String),
}

/// `answered`: the worker has no turn in flight and was last heard at this
/// time (ms).
pub fn budget_step(task: &Task, now: i64, answered: Option<i64>) -> BudgetStep {
    if let Some(reason) = over_budget(task, now) {
        return match task.grace {
            None => BudgetStep::Grace(reason),
            Some(at) if now - at >= GRACE_MS || answered.is_some_and(|heard| heard > at) => BudgetStep::Stop(reason),
            Some(_) => BudgetStep::Finishing,
        };
    }
    let used = used_percent(task, now);
    match WARN_AT.into_iter().rev().find(|at| used >= *at) {
        Some(at) if at > task.warned => BudgetStep::Warn(at),
        _ => BudgetStep::Within,
    }
}

/// How much of its budget `task` has used, in percent: the greater of its
/// tokens and its minutes.
fn used_percent(task: &Task, now: i64) -> u8 {
    let minutes = task.started_at.map_or(0, |at| (now - at).max(0) / 60_000);
    let share = |used: u128, of: u128| (used * 100).checked_div(of).unwrap_or(100).min(100);
    let tokens = share(task.used_tokens.into(), task.budget.tokens.into());
    let time = share(minutes.unsigned_abs().into(), task.budget.minutes.into());
    u8::try_from(tokens.max(time)).unwrap_or(100)
}

/// "340k of 2M tokens, 31 of 120 minutes".
pub fn budget_words(task: &Task, now: i64) -> String {
    let minutes = task.started_at.map_or(0, |at| (now - at).max(0) / 60_000);
    format!("{} of {} tokens, {minutes} of {} minutes", token_words(task.used_tokens), token_words(task.budget.tokens), task.budget.minutes)
}

/// What a worker is told as its budget runs down.
pub fn warning_text(task: &Task, percent: u8, now: i64) -> String {
    format!("From Baaz (not the user): you have used {percent}% of this task's budget ({}). Commit what works as you go. When it is spent you get about five minutes to commit and report, and then Baaz stops the task.", budget_words(task, now))
}

/// What a worker is told once its budget is spent (`reason`).
pub fn grace_text(reason: &str) -> String {
    format!("From Baaz (not the user): this task's budget is spent ({reason}). You have about five minutes: start nothing new, commit what works, and call report, saying what is left.")
}

/// Where a task's worker works.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    /// A writer's own new worktree, to be made.
    NewWorktree,
    /// An existing folder: a writer's worktree made already, a reviewer's
    /// writer's worktree, or the project root.
    Folder(String),
}

/// A writer works in a worktree of its own; a reviewer or helper reads
/// the worktree of the writer it reviews or follows ([`followed`]), else the
/// project root.
pub fn place_for(task: &Task, all: &[Task], root: &str) -> Place {
    if let Some(own) = &task.worktree {
        return Place::Folder(own.clone());
    }
    if task.role.writes() {
        return Place::NewWorktree;
    }
    Place::Folder(followed(task, all).and_then(|t| t.worktree.clone()).unwrap_or_else(|| root.to_owned()))
}

/// The writer whose worktree a reviewer or helper reads: the one it
/// `reviews`, else its first `after` writer, that has a worktree and has not
/// landed (a land removes the worktree and leaves the work in the root).
pub fn followed<'a>(task: &Task, all: &'a [Task]) -> Option<&'a Task> {
    if task.role.writes() {
        return None;
    }
    task.reviews.iter().chain(&task.after).filter_map(|id| all.iter().find(|t| &t.id == id)).find(|t| t.role.writes() && t.worktree.is_some() && t.status != Status::Landed)
}

/// What the worker is told: the task, its inputs, its criteria and how to
/// finish (it never says who it is; Baaz knows). The criteria are
/// the worker's to meet, not to change; its lead may revise them
/// ([`Task::amend`], docs/90 5.3), and its messages say they are the lead's.
pub fn worker_prompt(task: &Task) -> String {
    let mut out = String::new();
    out.push_str(&task.prompt);
    if !task.inputs.is_empty() {
        out.push_str("\n\nInputs:\n");
        for input in &task.inputs {
            out.push_str(&format!("- {input}\n"));
        }
    }
    if !task.criteria.is_empty() {
        out.push_str("\n\nAcceptance criteria (yours to meet, not to change; your lead may revise them):\n");
        for (i, c) in task.criteria.iter().enumerate() {
            out.push_str(&format!("{}. {}\n", i + 1, c.text));
        }
    }
    if task.reading.iter().any(|read| !read.criteria.is_empty()) {
        out.push_str("\n\nThe acceptance criteria of the work you read, which only a reviewer's word passes. In your report say of each one you looked at whether it is met, by its label; name the others in not_checked:\n");
        let several = task.reading.len() > 1;
        for (label, read, text) in work_labels(&task.reading) {
            let whose = if several { format!(" (of \"{}\", {})", read.title, read.task) } else { String::new() };
            out.push_str(&format!("{label}. {text}{whose}\n"));
        }
    }
    if let Some(check) = &task.check {
        out.push_str(&format!("\nBaaz runs `{check}` after you report; it must pass.\n"));
    }
    // Live, 25 Dec: a writer set out to prove its screen itself, and stopped
    // on a question to the person about a browser of its own.
    if task.role.writes() && (!task.walk.is_empty() || task.criteria.iter().any(|c| c.proof == Proof::Screen)) {
        out.push_str("\nYou need not prove how a screen looks: where the project says how to run it, Baaz captures its screens after you report, and a reviewer judges them. To look for yourself, use Baaz's browser tools (browser_navigate, browser_emulate, browser_measure); never install or start a browser of your own.\n");
    }
    let review = if task.role == Role::Reviewer {
        ", an outcome (accept, or hold when it must not land as it is), each finding with its severity (P0 to P3), the criterion it is about, where it is and what you saw, and what you did not check"
    } else {
        " and your findings"
    };
    let finish = if task.role.writes() {
        "When you are done, commit your work, then call the `report` tool with your result and, for each criterion, how you met it. If you are blocked or need a decision, call `escalate` with your question instead of guessing."
    } else {
        &format!("Change nothing and write no file: your findings go in your report. You can still open the running app with Baaz's browser tools, at any width, and browser_measure reads its layout; they look and never press, so what takes a press to reach is Baaz's to capture. Check on screen what you judge by its screen. When you are done, call the `report` tool with your verdict on each criterion you looked at{review}. If you are blocked, call `escalate` with your question.")
    };
    out.push_str(&format!("\n{finish}"));
    out.push_str("\nYour lead (the session that gave you this task) may steer or revise it while you work: its messages begin \"From your lead\". Follow them as part of your task.");
    out
}

/// What a lead may change of a task it gave (docs/90 5.3, D19): new
/// criteria replace the old ones, a new scope the old one. `None` keeps a
/// part as it is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Amendment {
    pub criteria: Option<Vec<Criterion>>,
    pub scope: Option<Vec<String>>,
    /// Its new budget, in all; at most [`Budget::most`].
    pub budget: Option<Budget>,
}

impl Amendment {
    pub fn is_empty(&self) -> bool {
        self.criteria.is_none() && self.scope.is_none() && self.budget.is_none()
    }

    /// How the worker hears it, after the lead's own words.
    pub fn told(&self, task: &Task) -> String {
        let mut out = String::new();
        if self.criteria.is_some() {
            out.push_str("\n\nRevised acceptance criteria (they replace the earlier ones; Baaz checks these):\n");
            for (i, c) in task.criteria.iter().enumerate() {
                out.push_str(&format!("{}. {}\n", i + 1, c.text));
            }
        }
        if let Some(scope) = &self.scope {
            if scope.is_empty() {
                out.push_str("\nYour change may now touch any file.\n");
            } else {
                out.push_str(&format!("\nYour change may now touch: {}\n", scope.join(", ")));
            }
        }
        if let Some(budget) = self.budget {
            out.push_str(&format!("\nYour budget is now {} tokens and {} minutes in all, {} tokens of it used.\n", token_words(budget.tokens), budget.minutes, token_words(task.used_tokens)));
        }
        out
    }
}

impl Task {
    /// The lead revises its task (docs/90 5.3): the row's criteria and
    /// scope change, so the worker and Baaz's check judge the same thing.
    /// Refused on a task that ended (it has nothing left to revise) and for
    /// more than five criteria.
    pub fn amend(&mut self, amendment: &Amendment, at: i64) -> Result<(), Refusal> {
        if matches!(self.status, Status::Passed | Status::Failed | Status::Stopped | Status::Landed) {
            return Err(Refusal::new(Code::WrongState, format!("task {} is {}; delegate a new task for more work", self.id, self.status.as_str())));
        }
        if let Some(criteria) = &amendment.criteria {
            if criteria.is_empty() || criteria.len() > 5 {
                return Err(Refusal::new(Code::BadArgument, "give 1-5 revised criteria"));
            }
            self.criteria = criteria.clone();
        }
        if let Some(scope) = &amendment.scope {
            self.scope = scope.clone();
        }
        if let Some(budget) = amendment.budget {
            self.give(budget, at)?;
        }
        self.stand_until(at);
        self.note_changed(at);
        Ok(())
    }

    /// Its budget is `budget` from now on, in all. A task Baaz stopped runs
    /// again: the time it stood stopped is not charged, and what the stop
    /// left on the row goes, so its work is judged anew. Refused when
    /// `budget` is spent already: it would stop again at once.
    pub fn give(&mut self, budget: Budget, at: i64) -> Result<(), Refusal> {
        let stopped = self.status == Status::NeedsYou && self.stop_reason().is_some();
        let mut given = self.clone();
        given.budget = budget;
        given.stand_until(at);
        if let Some(reason) = over_budget(&given, at) {
            return Err(Refusal::new(Code::OverBudget, format!("task {} {reason}: give it more than it has used", self.id)));
        }
        given.grace = None;
        given.warned = WARN_AT.into_iter().rev().find(|percent| used_percent(&given, at) >= *percent).unwrap_or(0);
        if stopped {
            given.run_again(at)?;
            given.verdict = None;
            given.report = None;
        }
        *self = given;
        Ok(())
    }

    /// What its lead or the person gave `row` while this copy of it was
    /// judged as it `had` been is kept when the copy is saved: its budget,
    /// its criteria, and its scope, on which work that failed on the old one
    /// alone is judged again.
    pub fn keep_given(&mut self, had: &Task, row: &Task, at: i64) {
        self.opened.clone_from(&row.opened);
        if row.budget != had.budget {
            (self.budget, self.warned) = (row.budget, row.warned);
        }
        if row.criteria != had.criteria {
            self.criteria = row.criteria.clone();
            // It was judged on the ones it had. A new one, or one to be
            // proven another way, is open; one that went is no line.
            if let Some(lines) = self.judged_mut().and_then(|v| v.get_mut("criteria")).and_then(|c| c.as_array_mut()) {
                let is = |line: &serde_json::Value, c: &Criterion| line["criterion"] == c.text.as_str() && had.criteria.contains(c);
                lines.retain(|line| row.criteria.iter().any(|c| is(line, c)));
                for new in row.criteria.iter().filter(|c| !had.criteria.contains(c)) {
                    let mut line = criterion_line(new, None, None);
                    if new.proof == Proof::Check {
                        line["by"] = "asked for while its work was judged".into();
                    }
                    lines.push(line);
                }
            }
        }
        if row.scope != had.scope {
            let passed = self.status == Status::Passed && self.role.writes();
            if !passed && self.out_of_scope().is_empty() {
                self.scope = row.scope.clone();
            } else {
                // One that passed on a wider scope is judged on this one too.
                if passed {
                    self.status = Status::NeedsYou;
                }
                let _ = self.rejudge_scope(row.scope.clone(), at);
            }
        }
        if self.status == Status::Passed {
            if let Some(verdict) = self.judged_mut().and_then(|v| v.as_object_mut()) {
                verdict.remove("own_files");
            }
        }
    }

    /// The row changed at `at`, not how it stands: a lead that heard how it
    /// stands is not told again.
    fn note_changed(&mut self, at: i64) {
        if self.lead_told.is_some_and(|heard| heard >= self.updated_at) {
            self.lead_told = Some(at);
        }
        self.updated_at = at;
    }

    /// The time a task that needs somebody has stood until `at` is not
    /// charged to it.
    fn stand_until(&mut self, at: i64) {
        if self.status == Status::NeedsYou {
            self.uncharge(at - self.updated_at);
            self.note_changed(self.updated_at.max(at));
        }
    }
}

/// One criterion as the worker reported it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub criterion: String,
    pub met: bool,
    #[serde(default)]
    pub evidence: String,
}

/// A worker's claims, checked against the frozen criteria:
/// a claim may name a criterion by its text or its number; one that names
/// no frozen criterion is an amendment, refused.
pub fn match_claims(criteria: &[Criterion], claims: &[Claim]) -> Result<Vec<Option<Claim>>, Refusal> {
    match claims.iter().find(|claim| criterion_named(&claim.criterion, criteria.iter().map(|c| c.text.as_str())).is_none()) {
        Some(claim) => Err(Refusal::new(Code::CriteriaFrozen, format!("\"{}\" is not one of this task's criteria; they are fixed (report against them as given)", claim.criterion.trim()))),
        None => Ok(matched_claims(criteria, claims)),
    }
}

/// One criterion's line in the lead's summary: met and proven, met by the
/// worker's word only (not proven), or not met. `check`: whether the
/// writer's check passed, and which command that was.
pub fn criterion_line(criterion: &Criterion, claim: Option<&Claim>, check: Option<(bool, &str)>) -> serde_json::Value {
    let (state, by) = match criterion.proof {
        Proof::Check => match check {
            Some((passed, command)) => (if passed { "met" } else { "not met" }, format!("the check, {command}")),
            None => ("not proven", "no check ran".to_owned()),
        },
        Proof::Reviewer => ("not proven", "no reviewer yet".to_owned()),
        Proof::Screen => ("not proven", "no reviewer has judged a capture of it".to_owned()),
        Proof::User => ("for you to judge", "you".to_owned()),
        Proof::NotProven => ("not proven", "nothing checks it".to_owned()),
    };
    serde_json::json!({"criterion": criterion.text, "state": state, "by": by, "proof": criterion.proof, "worker_says": claim.map(|c| if c.met { "met" } else { "not met" }), "evidence": claim.map(|c| c.evidence.clone())})
}

/// A writer's work as a reviewer was given it (plan 101 F10): the commit it
/// stood at (none when git did not say), when, and the criteria it could
/// judge, in the order its brief labels them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Reading {
    pub task: String,
    /// The writer's title, for its reviewer's brief.
    pub title: String,
    pub tip: Option<String>,
    pub at: i64,
    pub criteria: Vec<String>,
    /// What its reviewer was told stands open in the earlier work it brings
    /// in, a line each: an accept passes these too.
    pub before: Vec<String>,
}

impl Reading {
    /// `writer`'s work at `tip`, for `reviewer`: every criterion but the
    /// person's own, and those the reviewer was given as its own.
    pub fn of(writer: &Task, tip: Option<String>, reviewer: &Task, at: i64) -> Self {
        let own = |text: &str| reviewer.criteria.iter().any(|c| c.text.eq_ignore_ascii_case(text));
        let criteria = writer.criteria.iter().filter(|c| c.proof != Proof::User && !own(&c.text)).map(|c| c.text.clone()).collect();
        Self { task: writer.id.clone(), title: writer.title.clone(), tip, at, criteria, before: Vec::new() }
    }
}

/// A reviewer's word as it filed it, and the work it had read for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filed {
    pub report: serde_json::Value,
    pub reading: Vec<Reading>,
}

/// The criteria of the work a reviewer reads, by the label its brief gives
/// each ("W1"): apart from its own numbers, which its lead may revise.
fn work_labels(reading: &[Reading]) -> Vec<(String, &Reading, &str)> {
    reading.iter().flat_map(|read| read.criteria.iter().map(move |text| (read, text))).enumerate().map(|(i, (read, text))| (format!("W{}", i + 1), read, text.as_str())).collect()
}

/// How a verdict says that `files` are outside a task's scope.
pub fn outside_words(files: &[String]) -> String {
    format!("files outside the task's scope changed: {}", files.join(", "))
}

/// Plan 101 V1: what a reviewer concluded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Accept,
    Hold,
}

/// One thing a reviewer found: how bad, which criterion it is about (its
/// text or number, when one), where, and what was seen.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Finding {
    pub severity: String,
    pub criterion: String,
    #[serde(rename = "where")]
    pub place: String,
    pub evidence: String,
}

impl Finding {
    /// "P0 · /trip: commands at the bottom as links".
    pub fn words(&self) -> String {
        let said = [self.place.trim(), self.evidence.trim()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(": ");
        [self.level(), said].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ")
    }

    fn level(&self) -> String {
        self.severity.trim().to_uppercase()
    }
}

/// A reviewer's result, as its `report` gave it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Review {
    pub outcome: Outcome,
    #[serde(default)]
    pub findings: Vec<Finding>,
    /// What it did not look at, in its words.
    #[serde(default)]
    pub not_checked: Vec<String>,
}

impl Review {
    /// The result and its findings by severity: "hold · 2 P0 · 7 P1".
    pub fn words(&self) -> String {
        [if self.outcome == Outcome::Hold { "hold".to_owned() } else { "accepted".to_owned() }].into_iter().chain(self.counts()).collect::<Vec<_>>().join(" · ")
    }

    /// "2 P0", "7 P1": the worst first.
    pub fn counts(&self) -> Vec<String> {
        let mut levels: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
        for finding in &self.findings {
            *levels.entry(Some(finding.level()).filter(|l| !l.is_empty()).unwrap_or_else(|| "finding".into())).or_default() += 1;
        }
        levels.into_iter().map(|(level, n)| format!("{n} {level}")).collect()
    }
}

/// The reviewer's own lines: each of its criteria by its word on it, else by
/// its outcome. Nothing is met because a report came (plan 101 V1).
pub fn review_lines(task: &Task, review: Option<&Review>) -> Vec<serde_json::Value> {
    let claims = claims_of(task);
    let matched = matched_claims(&task.criteria, &claims);
    task.criteria
        .iter()
        .zip(matched)
        .map(|(criterion, claim)| {
            let mut line = criterion_line(criterion, claim.as_ref(), None);
            let said = claim.as_ref().map(|c| c.met).or_else(|| review.map(|r| r.outcome == Outcome::Accept));
            if let Some(met) = said.filter(|_| criterion.proof != Proof::User) {
                line["state"] = serde_json::json!(if met { "met" } else { "not met" });
                line["by"] = serde_json::json!("the reviewer");
            }
            line
        })
        .collect()
}

/// The criteria claims in a task's report.
fn claims_of(task: &Task) -> Vec<Claim> {
    task.report.as_ref().map(claims_in).unwrap_or_default()
}

fn claims_in(report: &serde_json::Value) -> Vec<Claim> {
    report.get("criteria").and_then(|c| serde_json::from_value(c.clone()).ok()).unwrap_or_default()
}

/// What a reviewer concluded in `report`, when it said an outcome.
fn review_in(report: &serde_json::Value) -> Option<Review> {
    report.get("outcome")?;
    serde_json::from_value(report.clone()).ok()
}

/// The claim about each criterion, when `claims` has one; the rest of them
/// are about something else.
fn matched_claims(criteria: &[Criterion], claims: &[Claim]) -> Vec<Option<Claim>> {
    let mut out: Vec<Option<Claim>> = vec![None; criteria.len()];
    for claim in claims {
        if let Some(i) = criterion_named(&claim.criterion, criteria.iter().map(|c| c.text.as_str())) {
            out[i] = Some(claim.clone());
        }
    }
    out
}

/// Which of `criteria` a report means by `key`: its number, or its text.
fn criterion_named<'a>(key: &str, criteria: impl Iterator<Item = &'a str> + Clone) -> Option<usize> {
    let key = key.trim();
    let count = criteria.clone().count();
    let by_number = key.trim_start_matches('#').trim_end_matches('.').parse::<usize>().ok().filter(|n| *n >= 1 && *n <= count).map(|n| n - 1);
    by_number.or_else(|| criteria.clone().position(|text| text.eq_ignore_ascii_case(key) || (!text.is_empty() && key.to_lowercase().contains(&text.to_lowercase()))))
}

/// The criterion of `lines` (`writer`'s) that a review by `reviewer`, which
/// had read `reading`, means by `key`: a label from its brief, a number, or
/// the text. A label is one task's: another's criterion may read the same.
fn line_named(reviewer: &Task, reading: &[Reading], writer: &str, key: &str, lines: &[String]) -> Option<usize> {
    let key = key.trim().trim_end_matches('.');
    let at = |text: &str| lines.iter().position(|line| line.eq_ignore_ascii_case(text));
    let labels = work_labels(reading);
    let of_label = |label: &(String, &Reading, &str)| if label.1.task == writer { at(label.2) } else { None };
    if let Some(named) = labels.iter().find(|(label, ..)| label.eq_ignore_ascii_case(key)) {
        return of_label(named);
    }
    if let Some(own) = criterion_named(key, reviewer.criteria.iter().map(|c| c.text.as_str())) {
        return at(&reviewer.criteria[own].text);
    }
    // A bare number is its own criterion's; with none of its own, the
    // work's, as its brief (or, before briefs had them, its lead) counts them.
    if let Ok(number) = key.trim_start_matches('#').parse::<usize>() {
        if !reviewer.criteria.is_empty() {
            return None;
        }
        if !labels.is_empty() {
            return labels.get(number.checked_sub(1)?).and_then(of_label);
        }
    }
    criterion_named(key, lines.iter().map(String::as_str))
}

/// Plan 101 V1: the criteria of `task` (a writer's) as its check left them,
/// and then as every review of it says, worked out anew each time one of
/// them settles: a verdict made again keeps the reviews, whichever came
/// first. Answers whether a line changed.
///
/// A review stands until another reads a later commit. While it stands, what
/// it holds, says is not met, or found a P0 or P1 on reads "not met", over a
/// check that passed and over another's accept; a hold about none of the
/// criteria is a line of its own. A line is met only by a reviewer's word on
/// that very line, for the commit judged here, and not where it says it did
/// not look. A `screen` line takes a capture that reviewer opened
/// and names (plan 101 V2). A reviewer that
/// was sent more has said what it filed until it files again.
pub fn settle_reviews(task: &mut Task, all: &[Task]) -> bool {
    if !task.role.writes() {
        return false;
    }
    struct Said<'a> {
        by: &'a Task,
        reading: &'a [Reading],
        read: Option<&'a Reading>,
        review: Option<Review>,
        claims: Vec<Claim>,
        marked: bool,
    }
    let mut said: Vec<Said> = all
        .iter()
        .filter(|r| r.reads(&task.id))
        .filter_map(|r| r.concluded().map(|(report, reading)| Said { by: r, reading, read: reading.iter().find(|read| read.task == task.id), review: review_in(report), claims: claims_in(report), marked: false }))
        .filter(|r| r.review.is_some() || !r.claims.is_empty())
        .collect();
    let when = |r: &Said| r.read.map_or(0, |read| read.at);
    let tip = |r: &Said| r.read.and_then(|read| read.tip.clone());
    said.sort_by_key(|r| (when(r), r.by.created_at));
    let past: Vec<bool> = said.iter().map(|r| said.iter().any(|later| later.review.is_some() && when(later) > when(r) && tip(later).is_some() && tip(later) != tip(r))).collect();
    let mut past = past.into_iter();
    said.retain(|_| !past.next().unwrap_or(false));

    let id = task.id.clone();
    let Some(verdict) = task.judged_mut() else { return false };
    let judged = verdict["tip"].as_str().map(str::to_owned);
    let Some(lines) = verdict.get_mut("criteria").and_then(|c| c.as_array_mut()) else { return false };
    let before = lines.clone();
    // As the check left them.
    lines.retain(|line| line.get("review").is_none());
    for line in lines.iter_mut() {
        if let Some(was) = line.as_object_mut().and_then(|l| l.remove("was")) {
            line["state"] = was["state"].clone();
            line["by"] = was["by"].clone();
        }
    }
    let texts: Vec<String> = lines.iter().map(|l| l["criterion"].as_str().unwrap_or_default().to_owned()).collect();
    for (i, line) in lines.iter_mut().enumerate() {
        let proof: Option<Proof> = serde_json::from_value(line["proof"].clone()).ok();
        if proof == Some(Proof::User) || line["state"] == "for you to judge" {
            continue;
        }
        let screen = proof == Some(Proof::Screen);
        let reviewers = proof == Some(Proof::Reviewer) || line["by"] == "no reviewer yet";
        let open = reviewers || screen || proof == Some(Proof::NotProven);
        let (mut not_met, mut met, mut left): (Option<String>, Option<String>, Option<String>) = (None, None, None);
        for r in &mut said {
            let means = |key: &str| line_named(r.by, r.reading, &id, key, &texts) == Some(i);
            let by = format!("the reviewer ({})", r.by.title);
            let claim = r.claims.iter().rev().find(|c| means(&c.criterion));
            let word = claim.map(|c| c.met);
            // A screen is met by a capture its reviewer opened, no less.
            let shown = !screen || claim.is_some_and(|c| crate::walks::cites(r.by, &id, judged.as_deref(), &c.evidence));
            // A row from before tips were kept is taken at its word.
            let same_work = judged.is_none() || r.read.and_then(|read| read.tip.as_ref()) == judged.as_ref();
            let hold = r.review.as_ref().is_some_and(|review| review.outcome == Outcome::Hold);
            let cited = r.review.as_ref().and_then(|review| review.findings.iter().find(|f| (hold || matches!(f.level().as_str(), "P0" | "P1")) && means(&f.criterion)));
            let unseen = r.review.as_ref().is_some_and(|review| review.not_checked.iter().any(|key| means(key)));
            if cited.is_some() || (word == Some(false) && (open || r.review.is_some())) || (hold && reviewers && word.is_none()) {
                r.marked = true;
                if let Some(finding) = cited {
                    not_met = Some(format!("{by}: {}", finding.words()));
                } else {
                    not_met.get_or_insert(by);
                }
            } else if same_work && open && word == Some(true) && !unseen && shown {
                met = Some(by);
            } else if same_work && screen && word == Some(true) {
                left = Some(format!("{by} says it is met, and names no capture it opened of the commit judged"));
            } else if same_work && reviewers && r.review.is_some() {
                left = Some(format!("{by} did not say it is met"));
            }
        }
        let Some((state, by)) = not_met.map(|by| ("not met", by)).or_else(|| met.map(|by| ("met", by))).or_else(|| left.map(|by| ("not proven", by))) else { continue };
        line["was"] = serde_json::json!({"state": line["state"], "by": line["by"]});
        line["state"] = serde_json::json!(state);
        line["by"] = serde_json::json!(by);
    }
    for r in said.iter().filter(|r| !r.marked) {
        let name = format!("the review \"{}\"", r.by.title);
        // One a land took anyway keeps its line. Another review may well
        // have the same title.
        let shown = lines.iter().any(|line| line["criterion"] == name.as_str() && line.get("review").is_none());
        if let Some(review) = r.review.as_ref().filter(|review| review.outcome == Outcome::Hold && !shown) {
            let worst = review.findings.iter().min_by_key(|f| (f.level().is_empty(), f.level())).map(|f| format!(" · {}", f.words())).unwrap_or_default();
            lines.push(serde_json::json!({"criterion": name, "state": "not met", "by": format!("the reviewer ({}): {}{worst}", r.by.title, review.words()), "proof": Proof::Reviewer, "review": r.by.id}));
        }
    }
    *lines != before
}

/// How a landed task's line about a review that still went on ends.
const NOT_OVER: &str = ", not over when this landed";

/// The lead landed `task` with criteria nobody passed: its `reason` stands on
/// each of their lines, where the person reads them, on one more for each
/// review of it in `all` that was not over, and on one for each line of
/// `brought`, other work that came in with it. Only on what the lead had
/// `seen` when it said so: a review may have come since.
pub fn take_unreviewed(task: &mut Task, all: &[Task], reason: &str, brought: &[String], seen: impl Fn(&Open) -> bool) {
    settle_reviews(task, all);
    let going: Vec<serde_json::Value> = not_over(task, all)
        .filter(|r| seen(&Open::going(r)))
        .map(|r| serde_json::json!({"criterion": format!("the review \"{}\"{NOT_OVER}", r.title), "state": "not proven", "by": format!("it was {}", r.status.as_str())}))
        .collect();
    if let Some(lines) = task.judged_mut().and_then(|v| v.get_mut("criteria")).and_then(|c| c.as_array_mut()) {
        lines.extend(going);
        lines.extend(brought.iter().map(|line| serde_json::json!({"criterion": line.trim_start_matches("- "), "state": "not proven", "by": "it came in with this"})));
    }
    let lines = task.judged_mut().and_then(|v| v.get_mut("criteria")).and_then(|c| c.as_array_mut());
    for line in lines.into_iter().flatten().filter(|l| open_line(l)) {
        let ours = line["criterion"].as_str().is_some_and(|what| what.ends_with(NOT_OVER) || brought.iter().any(|b| b.trim_start_matches("- ") == what));
        if !ours && !seen(&Open::of(line)) {
            continue;
        }
        // From here on this is how the line stands: a later review adds to
        // it. A review's own line is no criterion that one could prove.
        if let Some(line) = line.as_object_mut() {
            line.remove("was");
            if line.remove("review").is_some() {
                line.remove("proof");
            }
        }
        line["by"] = serde_json::json!(format!("{}; landed anyway, its lead says: {reason}", line["by"].as_str().unwrap_or_default()));
    }
}

/// A criterion nobody passed, that is not the person's to judge.
fn open_line(line: &serde_json::Value) -> bool {
    matches!(line["state"].as_str(), Some("not proven" | "not met"))
}

/// The reviews of `task` in `all` that still go on, or have yet to start.
fn not_over<'a>(task: &'a Task, all: &'a [Task]) -> impl Iterator<Item = &'a Task> {
    let reading = |r: &&Task| r.role == Role::Reviewer && r.reads(&task.id) && (r.reading.is_empty() || r.reading.iter().any(|read| read.task == task.id));
    all.iter().filter(reading).filter(|r| !matches!(r.status, Status::Passed | Status::Failed | Status::Stopped | Status::Landed))
}

/// Something of a task nobody passed: a criterion, or a review not over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Open {
    pub what: String,
    /// "not proven", "not met", or "not over".
    pub state: String,
    pub by: String,
}

impl Open {
    fn of(line: &serde_json::Value) -> Self {
        let said = |key: &str| line[key].as_str().unwrap_or_default().to_owned();
        Self { what: said("criterion"), state: said("state"), by: said("by") }
    }

    /// The review `r`, still going on.
    fn going(r: &Task) -> Self {
        Self { what: format!("the review \"{}\"", r.title), state: "not over".into(), by: format!("it is {}", r.status.as_str()) }
    }

    /// Whether this stands as `was` did, whoever says so now: a review not
    /// over then may have started since, or accepted without a word on it.
    /// Not what a review holds against it: that may be something else now.
    pub fn stands_as(&self, was: &Self) -> bool {
        self == was || (self.what == was.what && self.state == was.state && self.state != "not met")
    }
}

impl std::fmt::Display for Open {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({}: {})", self.what, self.state, self.by)
    }
}

/// Plan 101 V1: the criteria of `task` that nobody judged, or that a
/// reviewer did not pass, and the reviews of it that are not over, as `all`
/// stands now: a land needs the lead's reason to take them. What is the
/// person's to judge is theirs, and is not among them.
pub fn unreviewed(task: &Task, all: &[Task]) -> Vec<Open> {
    // A review may be over and its word not on the row yet.
    let mut now = task.clone();
    settle_reviews(&mut now, all);
    let lines = now.judged().and_then(|v| v.get("criteria")).and_then(|c| c.as_array());
    let open = lines.into_iter().flatten().filter(|l| open_line(l)).map(Open::of);
    let going = not_over(task, all).map(Open::going);
    open.chain(going).collect()
}

/// What the reviews in `all` hold against `task`, whatever became of it: work
/// sent back for a fix has no verdict, and its hold still stands.
pub fn held_against(task: &Task, all: &[Task]) -> Vec<Open> {
    let mut now = task.clone();
    if now.judged().and_then(|v| v.get("criteria")).is_none() {
        let lines: Vec<serde_json::Value> = task.criteria.iter().map(|c| criterion_line(c, None, None)).collect();
        now.verdict = Some(serde_json::json!({"criteria": lines}));
    }
    settle_reviews(&mut now, all);
    let lines = now.judged().and_then(|v| v.get("criteria")).and_then(|c| c.as_array());
    lines.into_iter().flatten().filter(|l| l["state"] == "not met" && (l.get("was").is_some() || l.get("review").is_some())).map(Open::of).collect()
}

/// What stood open in the work `task` goes on from and a review in `all`
/// that accepts `task` as it was judged passed with it: the lines its
/// reviewer was told of ([`Reading::before`]), and no later one.
pub fn passed_before(task: &Task, all: &[Task]) -> Vec<String> {
    let judged = task.judged().and_then(|v| v["tip"].as_str());
    let accepts = all.iter().filter(|r| r.role == Role::Reviewer && r.reads(&task.id)).filter_map(Task::concluded).filter(|(report, _)| review_in(report).is_some_and(|review| review.outcome == Outcome::Accept));
    accepts.flat_map(|(_, reading)| reading).filter(|read| read.task == task.id && read.tip.is_some() && read.tip.as_deref() == judged).flat_map(|read| read.before.iter().cloned()).collect()
}

/// Quiet before the first nudge (Synara's rule).
pub const STALL_NUDGE_MS: i64 = 10 * 60_000;
/// Quiet after a nudge before the interrupt and resend, and after that
/// before "needs you".
pub const STALL_STEP_MS: i64 = 5 * 60_000;

/// What the stall rules do now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StallStep {
    Wait,
    /// Activity since the last step: the rules start over.
    Reset,
    Nudge,
    Interrupt,
    NeedsYou,
}

/// The stall rules for a running worker last heard from at `last_event`
/// (ms), given the step already taken: nudge after 10 quiet minutes,
/// interrupt and resend after 5 more, then needs you. Activity after a
/// step starts the rules over.
pub fn stall_step(now: i64, last_event: i64, stall: Option<(u8, i64)>) -> StallStep {
    match stall {
        Some((_, at)) if last_event > at => StallStep::Reset,
        None if now - last_event >= STALL_NUDGE_MS => StallStep::Nudge,
        Some((1, at)) if now - at >= STALL_STEP_MS => StallStep::Interrupt,
        Some((2, at)) if now - at >= STALL_STEP_MS => StallStep::NeedsYou,
        _ => StallStep::Wait,
    }
}

/// The prod a running worker with no turn in flight gets for ending its
/// turn without `report` (docs/90 2.7, D6).
pub const UNREPORTED_TEXT: &str = "From Baaz (not the user): your turn ended without calling report. If your task is done, call report now with your result and, for each criterion, how you met it; if you are blocked, call escalate. If your next turn ends without report too, Baaz takes your last reply as your report.";

/// What Baaz does about a running worker whose turn has ended with no
/// `report` (docs/90 2.7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdleStep {
    /// Prod it once, at once ([`UNREPORTED_TEXT`]).
    Prod,
    /// The prod is not answered yet.
    Wait,
    /// It answered the prod and stopped again without reporting: its last
    /// reply is its report (a writer with no commit stops instead).
    Settle,
}

/// [`IdleStep`] for a worker last heard from at `last_event` (ms), last
/// prodded at `prodded`: the first idle tick prods; an idle tick after the
/// worker was heard from again settles. One prod, never a loop (the stall
/// rules' reset re-prompted such workers every ten minutes for ever).
pub fn idle_step(prodded: Option<i64>, last_event: i64) -> IdleStep {
    match prodded {
        None => IdleStep::Prod,
        Some(at) if last_event > at => IdleStep::Settle,
        Some(_) => IdleStep::Wait,
    }
}

/// A side effect a status change needs, carried out by the app.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Effect {
    /// Start (or restart) the worker for `generation`.
    Start { generation: u32 },
    /// Send the worker a message.
    Send { text: String },
    /// Stop the worker's turn.
    Stop,
    /// Run the check (14.5).
    Check,
    /// Wake the lead. Older builds queued it; the task's own row says now
    /// what its lead has not heard ([`Task::unheard`]).
    WakeLead { lead_session: String },
}

/// One outbox row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutboxItem {
    pub id: i64,
    pub task_id: String,
    pub effect: Effect,
}

/// What reopening the app must do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reconcile {
    /// Carry out an outbox item that never finished.
    Replay(OutboxItem),
    /// A running task whose worker session is not live: resume it from the
    /// provider's own files with "Continue from where you
    /// stopped", same generation.
    Resume { task_id: String },
    /// A waiting task whose `after` tasks all passed meanwhile.
    Release { task_id: String },
}

/// The reconcile on open: pending outbox items first, then running tasks
/// with no live worker, then waiting tasks now ready. `live` says whether a
/// session's provider child is up.
pub fn reconcile(tasks: &[Task], pending: &[OutboxItem], live: &dyn Fn(&str) -> bool) -> Vec<Reconcile> {
    let mut out: Vec<Reconcile> = pending.iter().cloned().map(Reconcile::Replay).collect();
    let replayed = |id: &str| pending.iter().any(|item| item.task_id == id && matches!(item.effect, Effect::Start { .. }));
    for task in tasks {
        match task.status {
            Status::Running if !replayed(&task.id) && task.worker_session.as_deref().is_none_or(|s| !live(s)) => {
                out.push(Reconcile::Resume { task_id: task.id.clone() });
            }
            Status::Waiting if task.ready(tasks) => out.push(Reconcile::Release { task_id: task.id.clone() }),
            _ => {}
        }
    }
    out
}

/// A refusal's typed code: the tools answer with it so a
/// lead can act on the kind, not parse words.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    BadArgument,
    NotFound,
    NotYours,
    WrongState,
    StaleGeneration,
    TooDeep,
    TooManyWriters,
    MorePermitted,
    ProviderUnavailable,
    CriteriaFrozen,
    OverBudget,
}

/// A refusal: its code and plain words.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    pub code: Code,
    pub message: String,
}

impl Refusal {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

#[cfg(test)]
pub(crate) fn sample(id: &str, status: Status) -> Task {
    Task {
        id: id.into(),
        lead_session: "lead".into(),
        lead_provider: "claude-code".into(),
        provider: "codex".into(),
        status,
        title: format!("task {id}"),
        prompt: "do it".into(),
        criteria: vec![Criterion { text: "tests pass".into(), proof: Proof::Check }],
        check: Some("cargo test".into()),
        created_at: 1,
        updated_at: 1,
        ..Task::blank()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_move_only_along_the_flow() {
        let mut t = sample("t", Status::Queued);
        assert!(t.move_to(Status::Passed, 2).is_err(), "no skipping the check");
        t.move_to(Status::Running, 2).unwrap();
        assert_eq!(t.started_at, Some(2));
        t.move_to(Status::Reported, 3).unwrap();
        t.move_to(Status::Checking, 4).unwrap();
        t.move_to(Status::Passed, 5).unwrap();
        assert!(t.move_to(Status::Stopped, 6).is_err(), "a passed task is not stopped");
        t.move_to(Status::Landed, 6).unwrap();
        assert_eq!(t.move_to(Status::Running, 7).unwrap_err().code, Code::WrongState);
        for s in ["waiting", "needs_you", "landed"] {
            assert_eq!(Status::parse(s).unwrap().as_str(), s);
        }
    }

    /// Orca's generation fencing: a retried task refuses the old worker's
    /// report and takes the new one's.
    #[test]
    fn a_stale_worker_cannot_complete_a_retried_task() {
        let mut t = sample("t", Status::Queued);
        t.move_to(Status::Running, 1).unwrap();
        t.worker_session = Some("w-1".into());
        t.move_to(Status::NeedsYou, 2).unwrap();
        t.retry(3).unwrap();
        assert_eq!((t.generation, t.worker_session.clone(), t.status), (1, None, Status::Queued));
        t.move_to(Status::Running, 4).unwrap();
        assert_eq!(t.accepts_report(0).unwrap_err().code, Code::StaleGeneration);
        assert!(t.accepts_report(1).is_ok());
    }

    /// A restart mid-task: the pending start replays; a running task with
    /// no live worker resumes; a waiting task whose link passed while the
    /// app was closed is released; settled and live ones are left.
    #[test]
    fn reopening_replays_the_outbox_resumes_and_releases() {
        let mut running = sample("run", Status::Running);
        running.worker_session = Some("w-dead".into());
        let mut live = sample("live", Status::Running);
        live.worker_session = Some("w-live".into());
        let mut started = sample("started", Status::Running);
        started.worker_session = Some("w-2".into());
        let passed = sample("first", Status::Passed);
        let mut waiting = sample("second", Status::Waiting);
        waiting.after = vec!["first".into()];
        let mut blocked = sample("third", Status::Waiting);
        blocked.after = vec!["second".into()];
        let tasks = vec![running, live, started, passed, waiting, blocked];
        let pending = vec![OutboxItem { id: 7, task_id: "started".into(), effect: Effect::Start { generation: 0 } }];
        let out = reconcile(&tasks, &pending, &|s| s == "w-live");
        assert_eq!(
            out,
            vec![
                Reconcile::Replay(pending[0].clone()),
                Reconcile::Resume { task_id: "run".into() },
                Reconcile::Release { task_id: "second".into() },
            ]
        );
    }

    /// 's limits: depth 2, four writers, a child never more
    /// permitted than its parent, the ceiling.
    #[test]
    fn the_limits_hold() {
        use aui_protocol::PermissionMode::*;
        assert_eq!(child_depth(None).unwrap(), 1);
        let mut worker = sample("w", Status::Running);
        assert_eq!(child_depth(Some(&worker)).unwrap(), 2);
        worker.depth = 2;
        assert_eq!(child_depth(Some(&worker)).unwrap_err().code, Code::TooDeep);
        let tasks: Vec<Task> = (0..4).map(|i| sample(&format!("t{i}"), Status::Running)).collect();
        assert_eq!(room_for(Role::Writer, &tasks).unwrap_err().code, Code::TooManyWriters);
        assert!(room_for(Role::Reviewer, &tasks).is_ok(), "readers are not counted");
        assert!(room_for(Role::Writer, &tasks[..3]).is_ok());
        assert_eq!(child_mode(OnRequest, Role::Writer), OnRequest);
        assert_eq!(child_mode(PromptUnmatched, Role::Writer), PromptUnmatched, "never more permitted than the parent");
        assert_eq!(child_mode(AllowAll, Role::Reviewer), DenyUnmatched, "a reviewer reads");
        assert_eq!(child_mode(DenyUnmatched, Role::Writer), DenyUnmatched);
        let mut t = sample("b", Status::Running);
        t.started_at = Some(0);
        assert!(over_budget(&t, 119 * 60_000).is_none());
        assert!(over_budget(&t, 120 * 60_000).unwrap().contains("120 minutes"));
        t.used_tokens = 2_000_000;
        assert!(over_budget(&t, 0).unwrap().contains("tokens"));
    }

    /// roles decide where a worker works.
    #[test]
    fn writers_get_a_worktree_and_reviewers_read_the_writers() {
        let mut writer = sample("w", Status::Passed);
        let fresh = sample("w2", Status::Queued);
        assert_eq!(place_for(&fresh, &[], "/repo"), Place::NewWorktree);
        writer.worktree = Some("/state/worktrees/repo/w".into());
        assert_eq!(place_for(&writer, &[], "/repo"), Place::Folder("/state/worktrees/repo/w".into()), "a made worktree is kept on a retry");
        let mut reviewer = sample("r", Status::Queued);
        reviewer.role = Role::Reviewer;
        reviewer.after = vec!["w".into()];
        assert_eq!(place_for(&reviewer, &[writer.clone()], "/repo"), Place::Folder("/state/worktrees/repo/w".into()));
        let landed = Task { status: Status::Landed, ..writer.clone() };
        assert_eq!(place_for(&reviewer, &[landed], "/repo"), Place::Folder("/repo".into()), "a landed writer's worktree is gone; its work is in the root");
        reviewer.after.clear();
        assert_eq!(place_for(&reviewer, &[writer], "/repo"), Place::Folder("/repo".into()), "no writer followed: the root, read-only");
    }

    #[test]
    fn the_worker_is_told_its_criteria_check_and_how_to_finish() {
        let mut t = sample("p", Status::Queued);
        t.inputs = vec!["branch baaz/q-1".into()];
        let text = worker_prompt(&t);
        assert!(!text.contains("a browser of your own"), "no screen, no words about one: {text}");
        let screen = Criterion { proof: Proof::Screen, ..t.criteria[0].clone() };
        let shown = Task { criteria: vec![screen], ..t.clone() };
        assert!(worker_prompt(&shown).contains("Baaz captures its screens after you report") && worker_prompt(&shown).contains("never install or start a browser of your own"));
        assert!(text.starts_with("do it"));
        assert!(text.contains("1. tests pass") && text.contains("`cargo test`") && text.contains("commit your work") && text.contains("branch baaz/q-1"));
        t.role = Role::Reviewer;
        assert!(worker_prompt(&t).contains("Change nothing"));
    }

    /// a worker reports against the frozen criteria, by text
    /// or number; anything else is an amendment, refused.
    #[test]
    fn a_worker_cannot_amend_the_criteria() {
        let criteria = vec![Criterion { text: "tests pass".into(), proof: Proof::Check }, Criterion { text: "README updated".into(), proof: Proof::NotProven }];
        let claims = vec![Claim { criterion: "2".into(), met: true, evidence: "added a section".into() }, Claim { criterion: "Tests pass".into(), met: true, evidence: String::new() }];
        let matched = match_claims(&criteria, &claims).unwrap();
        assert!(matched.iter().all(Option::is_some));
        let amended = vec![Claim { criterion: "it compiles, which is enough".into(), met: true, evidence: String::new() }];
        assert_eq!(match_claims(&criteria, &amended).unwrap_err().code, Code::CriteriaFrozen);
        assert_eq!(criterion_line(&criteria[0], None, Some((true, "`npm test` exits 0")))["by"], "the check, `npm test` exits 0", "the line names the command");
        assert_eq!(criterion_line(&criteria[1], matched[0].as_ref(), Some((true, "`npm test` exits 0")))["state"], "not proven", "a worker's word alone proves nothing");
    }

    /// docs/90 5.3: the lead may revise its task — the criteria in
    /// the row change, so a claim against a new one matches and one against
    /// the old wording does not; the brief says the lead may revise; an
    /// ended task takes no amendment.
    #[test]
    fn a_lead_amends_its_tasks_criteria_in_the_row() {
        let mut task = sample("t-1", Status::Running);
        task.criteria = vec![Criterion { text: "eleven tests pass".into(), proof: Proof::Check }];
        let brief = worker_prompt(&task);
        assert!(brief.contains("your lead may revise them") && brief.contains("begin \"From your lead\""), "{brief}");
        assert!(!brief.contains("you cannot change them"), "{brief}");
        let amendment = Amendment { criteria: Some(["eleven tests pass", "packs import from a URL"].map(|text| Criterion { text: text.into(), proof: Proof::NotProven }).to_vec()), scope: Some(vec!["src/".into()]), budget: None };
        task.amend(&amendment, 7).unwrap();
        assert_eq!(task.criteria.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), ["eleven tests pass", "packs import from a URL"]);
        assert_eq!(task.scope, ["src/"]);
        let claims = vec![Claim { criterion: "packs import from a URL".into(), met: true, evidence: String::new() }];
        assert!(match_claims(&task.criteria, &claims).unwrap()[1].is_some(), "a claim against the revised criterion counts");
        assert!(amendment.told(&task).contains("2. packs import from a URL"));
        assert_eq!(task.amend(&Amendment { criteria: Some(Vec::new()), scope: None, budget: None }, 8).unwrap_err().code, Code::BadArgument);
        task.status = Status::Passed;
        assert_eq!(task.amend(&amendment, 9).unwrap_err().code, Code::WrongState);
    }

    ///  on a frozen clock.
    #[test]
    fn the_stall_rules_nudge_then_interrupt_then_need_you() {
        let m = 60_000;
        assert_eq!(stall_step(9 * m, 0, None), StallStep::Wait);
        assert_eq!(stall_step(10 * m, 0, None), StallStep::Nudge);
        assert_eq!(stall_step(14 * m, 0, Some((1, 10 * m))), StallStep::Wait);
        assert_eq!(stall_step(15 * m, 0, Some((1, 10 * m))), StallStep::Interrupt);
        assert_eq!(stall_step(19 * m, 0, Some((2, 15 * m))), StallStep::Wait);
        assert_eq!(stall_step(20 * m, 0, Some((2, 15 * m))), StallStep::NeedsYou);
        assert_eq!(stall_step(12 * m, 11 * m, Some((1, 10 * m))), StallStep::Reset, "the worker answered the nudge");
    }

    /// docs/90 2.7: a worker whose turn ended with no report is prodded
    /// once; it is waited on until it is heard from again; then it settles.
    /// A retry starts the count over.
    #[test]
    fn an_idle_worker_is_prodded_once_then_settled() {
        assert_eq!(idle_step(None, 5), IdleStep::Prod, "at once, not after ten quiet minutes");
        assert_eq!(idle_step(Some(10), 5), IdleStep::Wait);
        assert_eq!(idle_step(Some(10), 10), IdleStep::Wait, "nothing heard since the prod");
        assert_eq!(idle_step(Some(10), 11), IdleStep::Settle, "it answered the prod and stopped again");
        let mut task = Task { prodded: Some(10), ..sample("t-1", Status::Failed) };
        task.retry(20).unwrap();
        assert_eq!(task.prodded, None);
    }

    #[test]
    fn roles_parse_and_say_whether_they_write() {
        assert_eq!(Role::parse(None).unwrap(), Role::Writer);
        assert!(!Role::parse(Some("reviewer")).unwrap().writes());
        assert_eq!(Role::parse(Some("boss")).unwrap_err().code, Code::BadArgument);
    }

    /// Gate 14 live: a passed reviewer settles the reviewed task's
    /// reviewer-proven lines; a check-proven line is left alone.
    #[test]
    fn a_passed_reviewer_settles_the_reviewed_tasks_reviewer_lines() {
        let mut writer = sample("w", Status::Passed);
        writer.verdict = Some(serde_json::json!({"criteria": [
            {"criterion": "answers are correct", "state": "not proven", "by": "no reviewer yet"},
            {"criterion": "tests pass", "state": "met", "by": "the check"},
        ]}));
        let mut reviewer = sample("r", Status::Running);
        reviewer.role = Role::Reviewer;
        reviewer.title = "Review it".into();
        reviewer.after = vec!["w".into()];
        // With criteria of its own, a bare number would be one of those.
        reviewer.criteria.clear();
        reviewer.report = Some(serde_json::json!({"criteria": [{"criterion": "1", "met": true}, {"criterion": "2", "met": true}]}));
        assert!(!settle_reviews(&mut writer, &[reviewer.clone()]), "only once the review passed");
        reviewer.status = Status::Passed;
        assert!(settle_reviews(&mut writer, &[reviewer.clone()]));
        let lines = &writer.verdict.as_ref().unwrap()["criteria"];
        assert_eq!(lines[0]["state"], "met");
        assert_eq!(lines[0]["by"], "the reviewer (Review it)");
        assert_eq!(lines[1]["by"], "the check");
        // A review with any criterion not met marks the lines not met.
        reviewer.report = Some(serde_json::json!({"criteria": [{"criterion": "1", "met": false}]}));
        settle_reviews(&mut writer, &[reviewer]);
        assert_eq!(writer.verdict.as_ref().unwrap()["criteria"][0]["state"], "not met");
    }

    /// Plan 101 F9: a criterion sent while the work was judged was not judged
    /// with it: it is open, never passed unseen.
    #[test]
    fn a_criterion_sent_during_the_check_is_open() {
        let of = |text: &str, proof: Proof| Criterion { text: text.into(), proof };
        let had = Task { criteria: vec![of("tests pass", Proof::Check), of("old", Proof::Check)], ..sample("t", Status::Reported) };
        let row = Task { criteria: vec![of("tests pass", Proof::Check), of("the lint passes", Proof::Check)], ..had.clone() };
        let mut judged = Task { status: Status::Passed, ..had.clone() };
        judged.verdict = Some(serde_json::json!({"passed": true, "criteria": [{"criterion": "tests pass", "state": "met", "by": "the check"}, {"criterion": "old", "state": "met", "by": "the check"}]}));
        judged.keep_given(&had, &row, 9);
        let lines = judged.verdict.as_ref().unwrap()["criteria"].as_array().unwrap().clone();
        assert_eq!(lines.iter().map(|l| (l["criterion"].as_str().unwrap(), l["state"].as_str().unwrap())).collect::<Vec<_>>(), [("tests pass", "met"), ("the lint passes", "not proven")]);
        assert_eq!(unreviewed(&judged, &[]).len(), 1, "a land names it");
        // So is a narrower scope judged, on what it changed.
        let mut judged = Task { status: Status::Passed, ..had.clone() };
        judged.verdict = Some(serde_json::json!({"passed": true, "own_files": ["src/a.rs", "docs/b.md"]}));
        let mut other = judged.clone();
        judged.keep_given(&had, &Task { scope: vec!["src/".into()], ..had.clone() }, 9);
        assert_eq!((judged.status, judged.out_of_scope(), judged.verdict.unwrap()["passed"].as_bool()), (Status::NeedsYou, vec!["docs/b.md".to_owned()], Some(false)));
        other.keep_given(&had, &Task { scope: vec!["src/".into(), "docs/".into()], ..had.clone() }, 9);
        assert_eq!((other.status, other.verdict.unwrap().get("own_files")), (Status::Passed, None));
    }

    /// Plan 101 F9: work that is only outside its scope passes on a wider
    /// one, with what the check said of each criterion as it was.
    #[test]
    fn a_wider_scope_judges_the_work_again() {
        let line = serde_json::json!([{"criterion": "tests pass", "state": "met", "by": "the check, `npm test` exits 0"}]);
        let mut task = Task { scope: vec!["docs/".into()], ..sample("t", Status::NeedsYou) };
        task.verdict = Some(serde_json::json!({"passed": false, "failures": ["x"], "out_of_scope": ["config.php", "lang/en.php"], "criteria": line}));
        assert_eq!(task.rejudge_scope(vec!["docs/".into(), "config.php".into()], 7).unwrap(), ["lang/en.php"]);
        assert_eq!((task.status, task.out_of_scope()), (Status::NeedsYou, vec!["lang/en.php".to_owned()]));
        assert!(task.rejudge_scope(Vec::new(), 8).unwrap().is_empty(), "no scope is every file");
        assert_eq!(task.status, Status::Passed);
        let verdict = task.verdict.clone().unwrap();
        // The new list is the whole list: what the old one held counts too.
        let mut all = Task { scope: vec!["docs/".into()], ..sample("t", Status::NeedsYou) };
        all.verdict = Some(serde_json::json!({"passed": false, "out_of_scope": ["config.php"], "own_files": ["docs/plan.md", "config.php"]}));
        assert_eq!(all.clone().rejudge_scope(vec!["config.php".into()], 7).unwrap(), ["docs/plan.md"]);
        // A scope sent while the check ran judges what the check found.
        let row = Task { scope: vec!["docs/".into(), "config.php".into()], ..sample("t", Status::Reported) };
        let had = Task { scope: vec!["docs/".into()], ..sample("t", Status::Reported) };
        all.keep_given(&had, &row, 9);
        assert_eq!((all.status, all.scope.len()), (Status::Passed, 2));
        // Stopped before it reported: clean now, and still the person's yes.
        let mut stopped = Task { scope: vec!["docs/".into()], ..sample("t", Status::NeedsYou) };
        stopped.verdict = Some(serde_json::json!({"needs_you": "spent 9 of 1 tokens", "judged": {"passed": false, "out_of_scope": ["config.php"], "own_files": ["config.php"]}}));
        assert_eq!(stopped.out_of_scope(), ["config.php"]);
        assert!(stopped.rejudge_scope(vec!["config.php".into()], 7).unwrap().is_empty());
        assert_eq!((stopped.status, stopped.judged().unwrap()["passed"].as_bool()), (Status::NeedsYou, Some(true)));
        assert_eq!((&verdict["passed"], &verdict["criteria"], verdict.get("out_of_scope")), (&serde_json::json!(true), &line, None));
    }

    /// A writer judged with one line of each proof, at `tip`.
    fn judged_writer(tip: &str) -> Task {
        let line = |text: &str, proof: Proof| {
            let criterion = Criterion { text: text.into(), proof };
            criterion_line(&criterion, None, Some((true, "`npm test` exits 0")))
        };
        let criteria = [line("the tests pass", Proof::Check), line("one primary button per screen", Proof::Reviewer), line("no box inside a box", Proof::Screen), line("it reads calmly", Proof::User), line("three widths render", Proof::NotProven)];
        Task { verdict: Some(serde_json::json!({"passed": true, "tip": tip, "criteria": criteria})), ..sample("w", Status::Passed) }
    }

    /// A review of [`judged_writer`]'s work, read at `tip` at time `at`,
    /// with the criteria its brief gave it, and one of its own.
    fn review_of(id: &str, tip: &str, at: i64, report: serde_json::Value) -> Task {
        let criteria = ["the tests pass", "one primary button per screen", "no box inside a box", "three widths render"].map(str::to_owned).to_vec();
        Task {
            role: Role::Reviewer,
            title: "Review it".into(),
            criteria: vec![Criterion { text: "every screen opened".into(), proof: Proof::NotProven }],
            reviews: Some("w".into()),
            reading: vec![Reading { task: "w".into(), title: "Write it".into(), tip: Some(tip.into()), at, criteria, before: Vec::new() }],
            report: Some(report),
            ..sample(id, Status::Passed)
        }
    }

    fn lines_of(task: &Task) -> Vec<(String, String)> {
        task.judged().unwrap()["criteria"].as_array().unwrap().iter().map(|l| (l["state"].as_str().unwrap().to_owned(), l["by"].as_str().unwrap().to_owned())).collect()
    }

    /// Plan 101 V4: a screen is met by a capture its reviewer opened, of the
    /// commit judged, and named; by nothing less.
    #[test]
    fn a_screen_is_met_only_by_a_capture_its_reviewer_opened() {
        let by = |evidence: &str, opened: Option<(&str, &str)>| {
            let mut writer = judged_writer("tip");
            let claims = serde_json::json!({"result": "calm", "outcome": "accept", "criteria": [{"criterion": "no box inside a box", "met": true, "evidence": evidence}]});
            let mut review = review_of("r", "tip", 9, claims);
            review.opened = opened.map(|(shot, commit)| crate::walks::Opened { task: "w".into(), shot: shot.into(), commit: Some(commit.into()) }).into_iter().collect();
            let all = [writer.clone(), review];
            settle_reviews(&mut writer, &all);
            lines_of(&writer)[2].clone()
        };
        let opened = Some(("trip-390", "tip"));
        assert_eq!(by("trip-390 has one border", opened).0, "met");
        for (evidence, opened) in [("I looked", opened), ("trip-390 has one border", None), ("trip-390 has one border", Some(("trip-390", "older"))), ("trip-1280 has one border", opened)] {
            let (state, why) = by(evidence, opened);
            assert!(state == "not proven" && why.contains("names no capture it opened"), "{evidence}: {state}, {why}");
        }
    }

    fn reviewed(reviews: &[Task]) -> Vec<(String, String)> {
        let mut writer = judged_writer("aaa");
        settle_reviews(&mut writer, reviews);
        lines_of(&writer)
    }

    fn states(lines: &[(String, String)]) -> Vec<&str> {
        lines.iter().map(|(state, _)| state.as_str()).collect()
    }

    /// Plan 101 V1: Acme's "hold, 2 P0" left the work green.
    #[test]
    fn a_hold_marks_the_reviewed_criteria_not_met() {
        let hold = |findings: serde_json::Value| review_of("r", "aaa", 1, serde_json::json!({"result": "hold", "outcome": "hold", "findings": findings}));
        let lines = reviewed(&[hold(serde_json::json!([
            {"severity": "p0", "criterion": "W1", "where": "/trip", "evidence": "a test is skipped"},
            {"severity": "P1", "criterion": "three widths render", "evidence": "768 overflows"},
        ]))]);
        assert_eq!(states(&lines), ["not met", "not met", "not proven", "for you to judge", "not met"], "{lines:?}");
        assert_eq!(lines[0].1, "the reviewer (Review it): P0 · /trip: a test is skipped", "a defect somebody saw outweighs the check");
        assert_eq!(lines[1].1, "the reviewer (Review it)");

        // A number is the reviewer's own criterion, not the work's.
        let lines = reviewed(&[hold(serde_json::json!([{"severity": "P0", "criterion": "1", "evidence": "/trip never opened"}]))]);
        assert_eq!(lines[0].0, "met", "{lines:?}");

        // Work whose every line the check proves: the hold is its own line.
        let mut writer = judged_writer("aaa");
        writer.verdict.as_mut().unwrap()["criteria"].as_array_mut().unwrap().truncate(1);
        let held = hold(serde_json::json!([{"severity": "P2", "evidence": "a long name"}, {"severity": "P0", "criterion": "C3", "evidence": "commands at the bottom"}]));
        for _ in 0..2 {
            settle_reviews(&mut writer, std::slice::from_ref(&held));
            let lines = lines_of(&writer);
            assert_eq!(states(&lines), ["met", "not met"], "{lines:?}");
            assert_eq!(lines[1].1, "the reviewer (Review it): hold · 1 P0 · 1 P2 · P0 · commands at the bottom");
            assert_eq!(unreviewed(&writer, std::slice::from_ref(&held)).len(), 1, "a land names it");
        }
        // Another that holds, under the same title, is a line of its own.
        let twice = [held.clone(), Task { id: "r2".into(), ..held.clone() }];
        assert_eq!(unreviewed(&writer, &twice).len(), 2);
        take_unreviewed(&mut writer, std::slice::from_ref(&held), "a copy fix", &[], |_| true);
        settle_reviews(&mut writer, &[held]);
        assert!(lines_of(&writer).len() == 2 && lines_of(&writer)[1].1.contains("a copy fix"), "{:?}", lines_of(&writer));
    }

    /// An accept passes the lines the reviewer says it saw met, and nothing
    /// a P0 finding is against, that it did not look at, or did not name;
    /// how a page looks it proves only with a capture.
    #[test]
    fn an_accept_passes_only_what_the_reviewer_read() {
        let accept = |report: serde_json::Value| reviewed(&[review_of("r", "aaa", 1, report)]);
        let lines = accept(serde_json::json!({"outcome": "accept", "findings": [{"severity": "P0", "criterion": "W1", "evidence": "a test is skipped"}, {"severity": "P3", "criterion": "W2", "evidence": "a long name"}],
            "criteria": [{"criterion": "W2", "met": true}, {"criterion": "Three widths render", "met": true, "evidence": "read the CSS"}, {"criterion": "no box inside a box", "met": true, "evidence": "looks calm"}]}));
        assert_eq!(states(&lines), ["not met", "met", "not proven", "for you to judge", "met"], "{lines:?}");
        assert!(lines[2].1.contains("capture"), "{lines:?}");

        let lines = accept(serde_json::json!({"outcome": "accept"}));
        assert_eq!((lines[1].0.as_str(), lines[1].1.as_str()), ("not proven", "the reviewer (Review it) did not say it is met"));
        let lines = accept(serde_json::json!({"outcome": "accept", "criteria": [{"criterion": "W2", "met": true}, {"criterion": "W4", "met": true}], "not_checked": ["W4"]}));
        assert_eq!((lines[1].0.as_str(), lines[4].0.as_str()), ("met", "not proven"), "{lines:?}");
    }

    /// The word of several reviews: a hold outweighs another's accept of the
    /// same commit, and stands through a new verdict until a review reads a
    /// later one; an accept counts for the commit it read only.
    #[test]
    fn a_hold_stands_until_a_later_commit_is_read() {
        let met = serde_json::json!({"outcome": "accept", "criteria": [{"criterion": "W2", "met": true}]});
        let hold = review_of("r1", "aaa", 1, serde_json::json!({"outcome": "hold"}));
        let accept = review_of("r2", "aaa", 2, met.clone());
        assert_eq!(reviewed(&[hold.clone(), accept.clone()])[1].0, "not met", "both read the same commit");
        assert_eq!(reviewed(std::slice::from_ref(&accept))[1].0, "met");

        // The writer went on and was judged again.
        let mut again = judged_writer("bbb");
        settle_reviews(&mut again, std::slice::from_ref(&accept));
        assert_eq!(lines_of(&again)[1].0, "not proven", "it read an earlier commit");
        settle_reviews(&mut again, &[hold.clone(), accept.clone()]);
        assert_eq!(lines_of(&again)[1].0, "not met", "nobody has read the newer one");
        settle_reviews(&mut again, &[hold, accept, review_of("r3", "bbb", 3, met)]);
        assert_eq!(lines_of(&again)[1].0, "met");

        // A helper that only came after it changes nothing; one asked to
        // review another task says nothing of this one.
        let helper = Task { role: Role::Helper, after: vec!["w".into()], report: Some(serde_json::json!({"result": "notes"})), ..sample("h", Status::Passed) };
        let other = Task { reviews: Some("x".into()), after: vec!["w".into()], reading: Vec::new(), ..review_of("r4", "bbb", 4, serde_json::json!({"outcome": "hold"})) };
        assert!(!settle_reviews(&mut again, &[helper, other, review_of("r3", "bbb", 3, serde_json::json!({"outcome": "accept", "criteria": [{"criterion": "W2", "met": true}]}))]));
    }

    /// A reviewer's brief carries the criteria of the work it reads, but the
    /// person's own; a review that is not over is named to a land.
    #[test]
    fn a_reviewer_is_told_the_works_criteria() {
        let criterion = |text: &str, proof| Criterion { text: text.into(), proof };
        let writer = Task { criteria: vec![criterion("one primary button per screen", Proof::Reviewer), criterion("it reads calmly", Proof::User)], ..judged_writer("aaa") };
        let mut reviewer = Task { report: None, ..review_of("r", "aaa", 1, serde_json::Value::Null) };
        reviewer.reading = vec![Reading::of(&writer, Some("aaa".into()), &reviewer, 1)];
        let brief = worker_prompt(&reviewer);
        assert!(brief.contains("\n1. every screen opened") && brief.contains("\nW1. one primary button per screen") && !brief.contains("calmly"), "{brief}");
        let open = |status| unreviewed(&writer, &[Task { status, ..reviewer.clone() }]).iter().any(|line| line.state == "not over");
        assert!(open(Status::Running) && open(Status::NeedsYou) && !open(Status::Stopped) && !open(Status::Passed));
        // One that has yet to start (it waits on another task too), and what
        // a land that did not wait for it leaves for the person to read.
        let waits = Task { reviews: None, after: vec!["w".into(), "x".into()], reading: Vec::new(), status: Status::Waiting, ..reviewer.clone() };
        assert!(unreviewed(&writer, std::slice::from_ref(&waits)).iter().any(|line| line.state == "not over"));
        let mut landed = writer.clone();
        take_unreviewed(&mut landed, &[waits], "a colour token only", &[], |_| true);
        let last = lines_of(&landed).pop().unwrap();
        assert!(last.0 == "not proven" && last.1.contains("waiting") && last.1.contains("a colour token only"), "{last:?}");
        // Work of two tasks whose criteria read the same: a label is one's.
        let other = Task { id: "x".into(), title: "Other".into(), ..writer.clone() };
        reviewer.reviews = None;
        reviewer.after = vec!["x".into(), "w".into()];
        reviewer.reading = vec![Reading::of(&other, Some("aaa".into()), &reviewer, 1), Reading::of(&writer, Some("aaa".into()), &reviewer, 1)];
        assert!(worker_prompt(&reviewer).contains("\nW1. one primary button per screen (of \"Other\", x)"), "{}", worker_prompt(&reviewer));
        reviewer.report = Some(serde_json::json!({"outcome": "accept", "criteria": [{"criterion": "W1", "met": false}, {"criterion": "W2", "met": true}]}));
        for (mut work, state) in [(other, "not met"), (writer, "met")] {
            settle_reviews(&mut work, std::slice::from_ref(&reviewer));
            assert_eq!(lines_of(&work)[1].0, state, "{}", work.id);
        }
    }

    /// A reviewer that is sent more has said what it filed, about the work
    /// it had read, until it files again: asked "which file?", its answer in
    /// words takes no hold back, and neither does stopping it.
    #[test]
    fn a_hold_stands_while_its_reviewer_is_asked_more() {
        let mut reviewer = review_of("r", "aaa", 1, serde_json::json!({"outcome": "hold", "findings": [{"severity": "P0", "criterion": "W2"}]}));
        let state = |reviewer: &Task| {
            let mut writer = judged_writer("aaa");
            settle_reviews(&mut writer, std::slice::from_ref(reviewer));
            lines_of(&writer)[1].0.clone()
        };
        assert_eq!(state(&reviewer), "not met");
        reviewer.keep_review();
        reviewer.reading[0].tip = Some("bbb".into());
        reviewer.reading[0].at = 5;
        reviewer.run_again(5).unwrap();
        reviewer.drop_report();
        assert_eq!((state(&reviewer).as_str(), reviewer.review()), ("not met", None), "while it runs");
        let stopped = Task { status: Status::Stopped, ..reviewer.clone() };
        assert_eq!(state(&stopped), "not met");
        let answered = Task { status: Status::Passed, report: Some(serde_json::json!({"result": "hero.css", "criteria": [], "taken_from_reply": true})), ..reviewer.clone() };
        assert_eq!((state(&answered).as_str(), answered.review().map(|r| r.words())), ("not met", Some("hold · 1 P0".into())), "nor does it read as passed");
        assert_eq!(answered.filed.as_ref().unwrap().reading[0].tip.as_deref(), Some("aaa"), "about the commit it had read");
        // It files again.
        reviewer.file_report(serde_json::json!({"outcome": "accept", "criteria": [{"criterion": "W2", "met": true}]}));
        reviewer.reading[0].tip = Some("aaa".into());
        reviewer.status = Status::Passed;
        assert_eq!((state(&reviewer).as_str(), reviewer.filed.is_none()), ("met", true));
        // Work sent back for a fix has no verdict; what holds it still does.
        let sent_back = Task { verdict: None, status: Status::Running, ..judged_writer("aaa") };
        assert!(held_against(&sent_back, std::slice::from_ref(&answered)).iter().any(|open| open.by.contains("1 P0")));
        assert!(held_against(&sent_back, std::slice::from_ref(&reviewer)).is_empty());
        let found = Task { report: Some(serde_json::json!({"outcome": "accept", "findings": [{"severity": "P0", "criterion": "W2", "evidence": "two primaries"}]})), ..reviewer.clone() };
        let sent_back = Task { criteria: vec![Criterion { text: "one primary button per screen".into(), proof: Proof::Reviewer }], ..sent_back };
        assert!(held_against(&sent_back, &[found]).iter().any(|open| open.by.contains("two primaries")), "nor is a P0 lost with an accept");
        let open = |state: &str, by: &str| Open { what: "one primary".into(), state: state.into(), by: by.into() };
        assert!(open("not proven", "the reviewer (R) did not say it is met").stands_as(&open("not proven", "no reviewer yet")));
        assert!(!open("not met", "the reviewer (R): P0").stands_as(&open("not proven", "no reviewer yet")) && !open("not met", "b").stands_as(&open("not met", "a")));
        // A land's reason goes on what its lead had seen, and on nothing later.
        let mut landed = judged_writer("aaa");
        take_unreviewed(&mut landed, &[answered], "a copy fix", &["- first: two primaries".into()], |_| false);
        let said: Vec<String> = lines_of(&landed).into_iter().filter(|line| line.1.contains("a copy fix")).map(|line| line.1).collect();
        assert_eq!(said, ["it came in with this; landed anyway, its lead says: a copy fix"]);
        reviewer.reading[0].before = vec!["- first: the tests".into()];
        assert_eq!((passed_before(&judged_writer("aaa"), std::slice::from_ref(&reviewer)), passed_before(&judged_writer("bbb"), &[reviewer])), (vec!["- first: the tests".to_owned()], Vec::new()));
    }

    /// Plan 101 V1: what a reviewer found is counted by severity, and its own
    /// criteria are met by its word, not by a report having come.
    #[test]
    fn a_review_reads_by_its_outcome() {
        let mut task = Task { role: Role::Reviewer, criteria: vec![Criterion { text: "every screen opened".into(), proof: Proof::NotProven }], ..sample("r", Status::Passed) };
        task.report = Some(serde_json::json!({"outcome": "hold", "findings": [{"severity": "P1"}, {"severity": "p0"}, {"severity": "P1"}, {"severity": "P0"}]}));
        let review = task.review().unwrap();
        assert_eq!(review.words(), "hold · 2 P0 · 2 P1");
        assert_eq!(review_lines(&task, Some(&review))[0]["state"], "not met");
        task.report = Some(serde_json::json!({"outcome": "hold", "criteria": [{"criterion": "1", "met": true}]}));
        assert_eq!(review_lines(&task, task.review().as_ref())[0]["state"], "met", "its word on that one");
        task.report = Some(serde_json::json!({"result": "looks fine"}));
        assert_eq!(task.review(), None);
        assert_eq!(review_lines(&task, None)[0]["state"], "not proven", "a report alone proves nothing");
    }

    /// Plan 101 V1: a land names what nobody passed, keeps the lead's
    /// reason on those lines, and leaves the person's own to them.
    #[test]
    fn criteria_nobody_passed_keep_the_leads_reason() {
        let mut task = judged_writer("aaa");
        let open = unreviewed(&task, &[]);
        assert_eq!(open.len(), 3, "{open:?}");
        assert!(open[0].to_string().starts_with("one primary button per screen (not proven") && !open.iter().any(|l| l.what.contains("calmly")), "{open:?}");
        take_unreviewed(&mut task, &[], "a one-line copy fix", &[], |_| true);
        let lines = task.judged().unwrap()["criteria"].as_array().unwrap().clone();
        assert_eq!(lines.iter().filter(|l| l["by"].as_str().unwrap().contains("a one-line copy fix")).count(), 3);
        assert_eq!(lines[1]["state"], "not proven", "a reason proves nothing");
    }

    /// Plan 101 F8: work merged by hand closes a settled task whatever it
    /// settled as; a running one, or one that landed, is left as it is.
    #[test]
    fn a_task_merged_by_hand_closes_as_landed() {
        for status in [Status::NeedsYou, Status::Stopped, Status::Failed, Status::Passed] {
            let mut task = Task { verdict: Some(serde_json::json!({"needs_you": "spent 9 of 1 tokens"})), ..sample("t", status) };
            task.close_merged(9).unwrap();
            assert_eq!((task.status, task.updated_at), (Status::Landed, 9), "{status:?}");
            assert_eq!(task.verdict.as_ref().unwrap()["merged_outside"], true);
            assert_eq!(task.stop_reason(), Some("spent 9 of 1 tokens"), "what it settled with stays");
            assert!(task.status.unblocks(), "what was chained after it may start");
        }
        for status in [Status::Running, Status::Queued, Status::Landed] {
            let mut task = sample("t", status);
            assert_eq!(task.close_merged(9).unwrap_err().code, Code::WrongState);
            assert_eq!(task.status, status);
        }
    }

    /// Plan 101 F8: a review settles the lines of a stopped task too, which
    /// Baaz keeps beside the stop's reason.
    #[test]
    fn a_review_settles_a_stopped_tasks_judged_lines() {
        let mut writer = sample("w", Status::NeedsYou);
        writer.verdict = Some(serde_json::json!({"needs_you": "ran 60 minutes of its 60", "judged": {"criteria": [{"criterion": "answers are correct", "state": "not proven", "by": "no reviewer yet"}]}}));
        let reviewer = Task { role: Role::Reviewer, criteria: Vec::new(), after: vec!["w".into()], report: Some(serde_json::json!({"criteria": [{"criterion": "1", "met": true}]})), ..sample("r", Status::Passed) };
        assert!(settle_reviews(&mut writer, &[reviewer]));
        assert_eq!(writer.judged().unwrap()["criteria"][0]["state"], "met");
    }

    /// Plan 101 F7: a warning at half and at four fifths, each once; at the
    /// limit time to finish up, and the stop after it or once the worker
    /// has answered without reporting.
    #[test]
    fn a_budget_warns_twice_then_gives_time_to_finish_then_stops() {
        let m = 60_000;
        let mut t = Task { started_at: Some(0), budget: Budget { tokens: 1_000, minutes: 100 }, ..sample("t", Status::Running) };
        assert_eq!(budget_step(&t, 49 * m, None), BudgetStep::Within);
        assert_eq!(budget_step(&t, 50 * m, None), BudgetStep::Warn(50));
        t.warned = 50;
        assert_eq!(budget_step(&t, 60 * m, None), BudgetStep::Within, "said once");
        t.used_tokens = 850;
        assert_eq!(budget_step(&t, 60 * m, None), BudgetStep::Warn(80), "the greater of the two");
        t.warned = 80;
        t.used_tokens = 1_000;
        assert_eq!(budget_step(&t, 60 * m, None), BudgetStep::Grace("spent 1000 of 1000 tokens".into()));
        t.grace = Some(60 * m);
        assert_eq!(budget_step(&t, 61 * m, None), BudgetStep::Finishing, "its turn runs");
        assert_eq!(budget_step(&t, 61 * m, Some(59 * m)), BudgetStep::Finishing, "not heard since it was told");
        assert!(matches!(budget_step(&t, 61 * m, Some(60 * m + 1)), BudgetStep::Stop(_)), "it answered, with no report");
        assert!(matches!(budget_step(&t, 65 * m, None), BudgetStep::Stop(_)));
        let words = |used, tokens| over_budget(&Task { used_tokens: used, budget: Budget { tokens, minutes: 100 }, ..t.clone() }, 0).unwrap();
        assert_eq!(words(2_104_000, 2_000_000), "spent 2.1M of 2M tokens", "a row has no room for the digits");
        assert_eq!(words(345_678, 10_000), "spent 345k of 10k tokens");
        t.budget.tokens = 0;
        assert!(matches!(budget_step(&t, 65 * m, None), BudgetStep::Stop(_)), "a zero budget divides nothing");
    }

    /// Plan 101 F7: a lead may give a task a goal's tokens and twice its
    /// minutes: six hours on a subscription, one where each token is paid for.
    #[test]
    fn a_lead_may_give_a_task_twice_a_goals_minutes() {
        for (billing, tokens, minutes) in [(provider::BillingMode::Subscription, 5_000_000, 360), (provider::BillingMode::PerToken, 500_000, 60)] {
            assert_eq!(Budget::most(billing), Budget { tokens, minutes }, "{billing:?}");
        }
        let named = Budget { tokens: 9_000_000, minutes: 300 }.within(Budget::most(provider::BillingMode::Subscription));
        assert_eq!(named, Budget { tokens: 5_000_000, minutes: 300 }, "a phase of five hours fits, more tokens than a goal's do not");
    }

    /// Plan 101 F7: more budget starts a stopped task again without charging
    /// it for the time it stood, and is refused when it is spent already.
    #[test]
    fn more_budget_runs_a_stopped_task_again() {
        let m = 60_000;
        let mut t = Task { started_at: Some(0), budget: Budget { tokens: 1_000, minutes: 100 }, used_tokens: 1_200, grace: Some(5), prodded: Some(1), ..sample("t", Status::NeedsYou) };
        t.verdict = Some(serde_json::json!({"needs_you": "spent 1200 of 1000 tokens", "judged": {"commits": 1}}));
        t.report = Some(serde_json::json!({"result": "half", "taken_from_reply": true}));
        t.updated_at = 30 * m;
        let spent = t.give(Budget { tokens: 1_200, minutes: 100 }, 300 * m).unwrap_err();
        assert_eq!((spent.code, t.status), (Code::OverBudget, Status::NeedsYou));
        t.give(Budget { tokens: 2_000, minutes: 100 }, 300 * m).unwrap();
        assert_eq!((t.status, t.started_at, t.grace, t.warned), (Status::Running, Some(270 * m), None, 50), "60% of its tokens is known");
        assert!(t.verdict.is_none() && t.report.is_none() && t.prodded.is_none());
        assert_eq!(budget_step(&t, 301 * m, None), BudgetStep::Within);
        // One that needs the person for something else keeps waiting.
        let mut asked = Task { started_at: Some(0), ..sample("a", Status::NeedsYou) };
        asked.give(Budget { tokens: 9, minutes: 900 }, m).unwrap();
        assert_eq!(asked.status, Status::NeedsYou);
    }

    /// Plan 101 F7: the time a task stood still, for whatever reason, is
    /// not charged, and one that was given something to do has its time to
    /// finish up again.
    #[test]
    fn a_task_that_runs_again_has_time_to() {
        let m = 60_000;
        let spent = Task { started_at: Some(0), budget: Budget { tokens: 1_000, minutes: 100 }, used_tokens: 1_200, warned: 80, grace: Some(25 * m), ..sample("t", Status::NeedsYou) };
        let mut t = Task { updated_at: 30 * m, ..spent.clone() };
        t.run_again(300 * m).unwrap();
        assert_eq!((t.status, t.started_at, t.grace), (Status::Running, Some(270 * m), None));
        assert!(matches!(budget_step(&t, 301 * m, None), BudgetStep::Grace(_)), "told to finish up, not stopped");
        // An answer that took hours, and a scope changed while it stood.
        let mut asked = Task { updated_at: 10 * m, used_tokens: 0, warned: 0, grace: None, ..spent.clone() };
        asked.amend(&Amendment { scope: Some(vec!["src".into()]), ..Amendment::default() }, 100 * m).unwrap();
        asked.run_again(300 * m).unwrap();
        assert_eq!(budget_step(&asked, 301 * m, None), BudgetStep::Within, "11 minutes of its 100");
        // A new attempt starts with nothing said.
        let mut again = spent;
        again.status = Status::Failed;
        again.retry(m).unwrap();
        assert_eq!((again.warned, again.grace), (0, None));
        // Baaz closed for the night while it ran: it goes on with the time
        // it had, and one finishing up has its minutes again.
        let mut open = Task { started_at: Some(0), updated_at: 10 * m, grace: Some(29 * m), warned: 0, used_tokens: 0, status: Status::Running, ..again.clone() };
        open.budget = Budget { tokens: 1_000, minutes: 100 };
        open.resumed(30 * m, 500 * m);
        assert_eq!((open.grace, budget_step(&open, 501 * m, None)), (None, BudgetStep::Within), "31 of its 100 minutes");
        // More, given while its report was checked, is not lost with the check.
        let more = Budget { tokens: 5_000, minutes: 100 };
        let had = Task { budget: Budget { tokens: 1_000, minutes: 100 }, ..sample("j", Status::Passed) };
        let mut judged = had.clone();
        judged.keep_given(&had, &Task { budget: more, warned: 50, ..had.clone() }, m);
        assert_eq!((judged.budget, judged.warned), (more, 50));
    }

    /// Plan 101 F4: a settled task is news until its lead heard of it, once
    /// per settling; one that ended before Baaz kept this never is.
    #[test]
    fn a_settled_task_is_news_until_its_lead_heard() {
        let mut t = sample("t", Status::Checking);
        assert!(!t.unheard());
        t.move_to(Status::Failed, 5).unwrap();
        assert!(t.unheard());
        t.lead_told = Some(t.updated_at);
        assert!(!t.unheard());
        t.move_to(Status::Running, 6).unwrap();
        t.move_to(Status::NeedsYou, 7).unwrap();
        assert!(t.unheard(), "it settled again");
        t.verdict = Some(serde_json::json!({"needs_you": "spent 2 of 1 tokens"}));
        t.worktree = Some("/tree".into());
        assert!(!t.unheard(), "its work is still being judged");
        t.verdict = Some(serde_json::json!({"needs_you": "spent 2 of 1 tokens", "judged": {}}));
        assert!(t.unheard());
        let mut record = serde_json::to_value(sample("old", Status::Passed)).unwrap();
        record.as_object_mut().unwrap().remove("lead_told");
        let old: Task = serde_json::from_value(record).unwrap();
        assert!(!old.unheard(), "it ended before Baaz kept this");
        let mut landed = sample("l", Status::Passed);
        landed.move_to(Status::Landed, 9).unwrap();
        assert!(!landed.unheard(), "its lead landed it");
        let mut merged = Task { lead_told: Some(0), ..sample("m", Status::Passed) };
        merged.close_merged(9).unwrap();
        assert!(!merged.unheard(), "it was merged by hand, and is over");
        // What the lead itself changes is no news to it.
        let mut stands = Task { lead_told: Some(5), updated_at: 5, started_at: Some(0), ..sample("s", Status::NeedsYou) };
        stands.amend(&Amendment { scope: Some(vec!["src".into()]), ..Amendment::default() }, 9).unwrap();
        assert!(!stands.unheard());
    }

    /// Plan 101 F6: a question goes to whom it is for, and is gone once it
    /// is answered or the task ends.
    #[test]
    fn a_question_waits_for_the_one_it_is_for() {
        let ask = |to| Question { text: "In scope?".into(), options: vec![], to, card: "c".into() };
        let mut t = sample("t", Status::Running);
        t.ask(ask(Asked::Person), 3).unwrap();
        assert_eq!((t.status, t.unheard()), (Status::NeedsYou, false), "the person has the card");
        assert_eq!(t.answered(4).unwrap().text, "In scope?");
        assert_eq!((t.status, t.question.is_none(), t.answered(5).is_none()), (Status::Running, true, true));
        t.ask(ask(Asked::Lead), 6).unwrap();
        assert!(t.unheard());
        t.move_to(Status::Stopped, 7).unwrap();
        assert!(t.question.is_none());
        // Its work merged by hand while the question stood.
        let mut merged = Task { question: Some(ask(Asked::Person)), ..sample("m", Status::NeedsYou) };
        merged.close_merged(8).unwrap();
        assert_eq!((merged.asks_the_person(), merged.still_going()), (false, None));
    }
}
