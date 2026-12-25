//! Structured questions: selection, previews, clarification and the
//! answer that settles one.
//!
//! Part of [`SessionRuntime`] (the model half: what it does to the
//! session) and [`SessionView`] (the drawing half: fields, menus, focus);
//! see [`crate::session`] for what each entity owns and why these are
//! their own files.

use super::*;

impl SessionView {
    /// The text fields a card can carry: why not, on an approval, and the
    /// person's own words on a question, held to its card as they type. The
    /// feedback field names whoever the session runs on: they read it.
    pub(super) fn card_fields(provider: &str, window: &mut Window, cx: &mut Context<Self>) -> (Entity<TextareaState>, Entity<TextareaState>, gpui::Subscription) {
        let mut field = |hint: String, rows: usize, label: &'static str| {
            cx.new(|cx| {
                let mut state = composer_state_rows(hint, rows, 4, window, cx);
                state.set_accessibility(gpui_kit::base::input::InputAccessibility::new(Some(gpui::Role::MultilineTextInput)).with_label(Some(label.into())));
                state
            })
        };
        let feedback = field(format!("Why not? {provider} reads this."), 2, "Why not");
        let clarify = field("Other: answer in your own words".to_owned(), 1, "Other, type your own answer");
        let typed = cx.subscribe(&clarify, |this: &mut Self, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.hold_clarify(cx);
            }
        });
        (feedback, clarify, typed)
    }

    /// Give the waiting session its unfinished answers before the registry
    /// drops this view. Widget entities, focus and subscriptions stay here.
    pub(crate) fn park_card_drafts(&mut self, cx: &mut Context<Self>) {
        let clarification = self.open_clarify(cx).map(|id| (id, self.clarify.read(cx).value().to_string()));
        if self.feedback_open.is_none() && clarification.is_none() && self.selections.is_empty() && self.previews.is_empty() {
            return;
        }
        let drafts = ParkedCardDrafts {
            feedback: self.feedback_open.take().map(|choice| (choice, self.feedback.read(cx).value().to_string())),
            clarify_open: self.clarify_open.take(),
            clarification,
            selections: std::mem::take(&mut self.selections),
            previews: std::mem::take(&mut self.previews),
        };
        self.runtime.as_mut(cx).asks.parked_card_drafts = Some(Box::new(drafts));
    }

    pub(super) fn restore_card_drafts(&mut self, drafts: ParkedCardDrafts, window: &mut Window, cx: &mut Context<Self>) {
        let (feedback_open, feedback_text) = drafts.feedback.unzip();
        self.feedback_open = feedback_open;
        self.clarify_open = drafts.clarify_open;
        self.selections = drafts.selections;
        self.previews = drafts.previews;
        // The provider could have settled a card while nobody drew it. Use
        // the fresh card list before seeding either text field.
        self.refresh_render_cache(cx);
        if let Some(text) = feedback_text.filter(|_| self.feedback_open.is_some()) {
            self.feedback.update(cx, |field, cx| field.set_value(text, window, cx));
        }
        if let Some((id, text)) = drafts.clarification {
            if self.open_clarify(cx).as_ref() == Some(&id) {
                self.clarify.update(cx, |field, cx| field.set_value(text, window, cx));
                self.hold_clarify(cx);
            }
        }
    }
}

impl SessionView {
    // ------------------------------------------------------------- questions

    /// A radio or checkbox on a pending question. In a wizard (several
    /// questions, one at a time) a single choice advances on its own; a
    /// pick-all waits for Next (docs/41 §2.6).
    ///
    /// docs/90 7.6: single or pick-all is read the way Continue
    /// reads the question ([`SessionRuntime::provider_question`]: a Muse
    /// prompt, else the folded card). A Claude or Codex card is no Muse
    /// prompt, so the Muse-only lookup read every pick-all as single and
    /// each click replaced the last: one label was sent.
    pub fn select_option(&mut self, block_id: String, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let pending = self.runtime.read(cx).provider_question(&block_id);
        let multi = pending.as_ref().is_some_and(|q| q.multi);
        let selected = self.selections.entry(block_id.clone()).or_default();
        match (multi, selected.iter().position(|i| *i == index)) {
            (true, Some(at)) => {
                selected.remove(at);
            }
            (true, None) => selected.push(index),
            (false, _) => *selected = vec![index],
        }
        if !multi && pending.is_some_and(|q| q.questions > 1) {
            self.answer_question(block_id, window, cx);
            return;
        }
        cx.notify();
    }
}

/// The title of a card that asks several questions, one at a time.
const QUESTIONS_TITLE: &str = "Questions";

impl SessionRuntime {
    /// The wizard steps of every pending several-question prompt (D4), by
    /// block id: which question it is, of how many, and whether it is the
    /// one showing — the first whose answer is not yet gathered.
    pub(crate) fn wizards(&self) -> HashMap<String, (aui::transcript::Wizard, bool)> {
        let mut out = HashMap::new();
        let side = self.store.side();
        let agent = self.provider_kind().label();
        for (input_id, request) in side.pending_prompts.iter() {
            let total = request.questions.len();
            if total < 2 {
                continue;
            }
            let gathered = self.asks.answers.get(input_id);
            let current = request.questions.iter().position(|q| !gathered.is_some_and(|g| g.contains_key(&q.id)));
            // The wire names no topic for a prompt, and each question shows
            // its own header under this title.
            let why = format!("{agent} needs {total} answers");
            for (index, question) in request.questions.iter().enumerate() {
                let wizard = aui::transcript::Wizard { topic: QUESTIONS_TITLE.into(), why: why.clone().into(), index, total };
                out.insert(format!("{input_id}:{}", question.id), (wizard, current == Some(index)));
            }
        }
        // A provider that asks in cards alone (Claude Code) reports no
        // prompt beside the transcript: its cards are the prompt.
        let cards = self.carded_questions();
        let total = cards.len();
        if total > 1 {
            // Any prompt's gathered answers: as the sent ones settle one by
            // one the first card, their key, is already gone.
            let current = cards.iter().position(|(id, _)| !self.asks.answers.values().any(|gathered| gathered.contains_key(*id)));
            let why = format!("{agent} needs {total} answers");
            for (index, (id, _)) in cards.iter().enumerate() {
                let wizard = aui::transcript::Wizard { topic: QUESTIONS_TITLE.into(), why: why.clone().into(), index, total };
                out.insert((*id).to_owned(), (wizard, current == Some(index)));
            }
        }
        out
    }

    /// The question cards the running turn waits on, or the newest one ended
    /// on ([`Self::ended_on_questions`]), that are no prompt the
    /// provider reports beside the transcript and no worker's escalation:
    /// each card's id and header, in order. Only the newest turns are read:
    /// an older one waits for nothing.
    pub(super) fn carded_questions(&self) -> Vec<(&str, &str)> {
        let Some(session) = self.session() else { return Vec::new() };
        if self.turn.running.is_none() && !session.turns.last().is_some_and(|turn| self.ended_on_questions(turn)) {
            return Vec::new();
        }
        let mut found = Vec::new();
        for turn in session.turns.iter().rev().take(3).rev() {
            let Turn::Assistant { blocks, .. } = turn else { continue };
            for block in blocks {
                if let Block::Question { id, header, answer: None, .. } = block {
                    if self.question(id).is_none() && self.asks.escalation_of(id).is_none() {
                        found.push((id.as_str(), header.as_str()));
                    }
                }
            }
        }
        found
    }

    /// The question whose card carries the text field from the start: the
    /// one showing that takes the person's own words, else the first
    /// worker's question.
    pub(super) fn typed_question(&self) -> Option<String> {
        let blocks = || self.session().into_iter().flat_map(|session| session.turns.iter()).filter_map(|turn| match turn {
            Turn::Assistant { blocks, .. } => Some(blocks),
            Turn::User { .. } => None,
        }).flatten();
        let cards = self.carded_questions();
        let current = cards.iter().find(|(id, _)| !self.asks.answers.values().any(|gathered| gathered.contains_key(*id))).map(|(id, _)| *id);
        blocks().find_map(|block| match block {
            Block::Question { id, options, allow_other, answer: None, .. } if Some(id.as_str()) == current && (*allow_other || options.is_empty()) => Some(id.clone()),
            _ => None,
        }).or_else(|| blocks().find_map(|block| match block {
            Block::Question { id, answer: None, .. } if self.asks.escalation_of(id).is_some() => Some(id.clone()),
            _ => None,
        }))
    }

    /// The prompt `block_id` belongs to: the key its answers gather under,
    /// and its questions in order, as their answers are keyed.
    fn prompt_of(&self, block_id: &str) -> Option<(String, Vec<String>)> {
        if let Some((input_id, request)) = block_id.split_once(':').and_then(|(input_id, _)| Some((input_id, self.store.side().pending_prompts.get(input_id)?))) {
            return Some((input_id.to_owned(), request.questions.iter().map(|q| q.id.clone()).collect()));
        }
        let cards: Vec<String> = self.carded_questions().into_iter().map(|(id, _)| id.to_owned()).collect();
        Some((cards.first()?.clone(), cards))
    }
}

impl SessionView {
    /// "Back" in a wizard: the previous question's gathered answer is taken
    /// back, so it shows again with its pick.
    pub fn wizard_back(&mut self, block_id: String, cx: &mut Context<Self>) {
        let Some((input_id, questions)) = self.runtime.read(cx).prompt_of(&block_id) else { return };
        let Some(at) = questions.iter().position(|id| *id == block_id || block_id.strip_prefix(&format!("{input_id}:")) == Some(id)) else { return };
        let Some(previous) = at.checked_sub(1).and_then(|i| questions.get(i)) else { return };
        // The borrow notifies the runtime as it drops, which this view
        // observes: the card redraws with the pick shown again.
        if let Some(gathered) = self.runtime.as_mut(cx).asks.answers.get_mut(&input_id) {
            gathered.remove(previous);
        }
    }

    /// An option's "Preview" chevron.
    pub fn toggle_preview(&mut self, block_id: String, index: usize, cx: &mut Context<Self>) {
        let open = self.previews.entry(block_id).or_default();
        match open.iter().position(|i| *i == index) {
            Some(at) => {
                open.remove(at);
            }
            None => open.push(index),
        }
        cx.notify();
    }
}

impl SessionRuntime {
    /// The pending question a block id names.
    ///
    /// The fold names a question block `"<userInputId>:<questionId>"`, because
    /// one MSP request may carry several questions and each is its own card.
    pub(super) fn question(&self, block_id: &str) -> Option<Pending> {
        let (input_id, question_id) = block_id.split_once(':')?;
        let request = self.store.side().pending_prompts.get(input_id)?;
        let question = request.questions.iter().find(|q| q.id == question_id)?;
        Some(Pending {
            input_id: input_id.to_owned(),
            question_id: question_id.to_owned(),
            multi: question.multi,
            labels: question.labels.clone(),
            questions: request.questions.len(),
        })
    }

    /// The pending provider-lane question a block id names, read off the
    /// folded transcript: the full prompt arrived as a delta, so its
    /// options and labels are what the card drew. Matches the block's own
    /// id, or a `turn:block` key suffixing it.
    pub(super) fn provider_question(&self, block_id: &str) -> Option<Pending> {
        // A prompt the provider reports beside the transcript (several
        // questions, one card each) is answered as the whole prompt.
        if let Some(pending) = self.question(block_id) {
            return Some(pending);
        }
        let cards = self.carded_questions();
        let session = self.session()?;
        for turn in session.turns.iter() {
            let Turn::Assistant { blocks, .. } = turn else { continue };
            for block in blocks {
                if let Block::Question { id, multi, options, .. } = block {
                    if id == block_id || block_id.split(':').next_back() == Some(id.as_str()) {
                        // One of several cards gathers with the others.
                        let of = if cards.iter().any(|(card, _)| card == id) { cards.len() } else { 1 };
                        let first = cards.first().filter(|_| of > 1).map_or(id.as_str(), |(card, _)| *card);
                        return Some(Pending {
                            input_id: first.to_owned(),
                            question_id: id.clone(),
                            multi: *multi,
                            labels: options.iter().map(|o| o.label.clone()).collect(),
                            questions: of,
                        });
                    }
                }
            }
        }
        None
    }

    /// Whether the question lane may be attempted here: `Unavailable`
    /// refuses with the registry's own reason, so a stray press banners
    /// instead of sending a command the seam refuses.
    fn check_questions_gate(&mut self, cx: &mut Context<Self>) -> bool {
        if crate::providers::capability_state(self.provider_kind(), provider::Capability::Questions)
            .allows_attempt()
        {
            return true;
        }
        let reason =
            self.questions_gate().unwrap_or_else(|| "Questions are not available on this provider.".into());
        self.set_banner(Some(Banner::plain(reason)), cx);
        false
    }
}

impl SessionView {
    /// "Continue" on a question: the options picked on its card and the
    /// words typed in its field go to [`SessionRuntime::answer_question`].
    /// Words alone on a provider's question go the way it takes them
    /// ([`Self::send_clarification`]).
    pub fn answer_question(&mut self, block_id: String, window: &mut Window, cx: &mut Context<Self>) {
        // A refused answer leaves the words in the field.
        if self.runtime.read(cx).asks.escalation_of(&block_id).is_none() && !self.runtime.update(cx, |rt, cx| rt.check_questions_gate(cx)) {
            return;
        }
        let selected = self.selections.get(&block_id).cloned().unwrap_or_default();
        let typed = self.take_typed(&block_id, window, cx);
        let (Some(words), true, None) = (&typed, selected.is_empty(), self.runtime.read(cx).asks.escalation_of(&block_id)) else {
            self.runtime.update(cx, |rt, cx| rt.answer_question(&block_id, selected, typed, cx));
            return;
        };
        self.send_words(&block_id, words.clone(), cx);
    }

    /// "Skip": what was typed goes with it.
    pub fn skip_question(&mut self, block_id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.take_typed(&block_id, window, cx);
        self.runtime.update(cx, |rt, cx| rt.skip_question(block_id, cx));
    }

    /// The person typed in the question field: it stays on the card they
    /// type on, whatever is asked next.
    pub(super) fn hold_clarify(&mut self, cx: &gpui::App) {
        if self.clarify_open.is_none() && !self.clarify.read(cx).value().is_empty() {
            self.clarify_open = self.open_clarify(cx);
        }
    }

    /// Words whose card was settled elsewhere go with it, not to the next
    /// one: typing holds the field to its card ([`Self::hold_clarify`]), and
    /// only the card's end lets go of it. Run before each draw.
    pub(super) fn drop_orphaned_words(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.clarify_open.is_none() && !self.clarify.read(cx).value().is_empty() {
            self.clarify.update(cx, |state, cx| state.set_value("", window, cx));
        }
    }

    /// The words in `block_id`'s field, taken out of it; `None` when it has
    /// no field or nothing is typed.
    fn take_typed(&mut self, block_id: &str, window: &mut Window, cx: &mut Context<Self>) -> Option<String> {
        if self.open_clarify(cx).as_deref() != Some(block_id) {
            return None;
        }
        let words = self.clarify.read(cx).value().trim().to_string();
        self.clarify_open = None;
        self.clarify.update(cx, |state, cx| state.set_value("", window, cx));
        Some(words).filter(|words| !words.is_empty())
    }
}

impl SessionRuntime {
    /// Answer a question card with the options picked (indexes into its
    /// options) and what the person typed beside them, with or without a
    /// view (a phone answers through this too). A worker's question goes to
    /// its worker; a provider's question is gathered with its prompt's
    /// others.
    ///
    /// MSP settles the whole prompt at once and keys answers on option
    /// **labels**, so a request with several questions gathers its answers here
    /// and sends one `userInput/answer` when the last one is answered.
    pub(crate) fn answer_question(&mut self, block_id: &str, selected: Vec<usize>, typed: Option<String>, cx: &mut Context<Self>) {
        if self.asks.escalation_of(block_id).is_some() {
            if !selected.is_empty() || typed.is_some() {
                self.answer_escalation(block_id, aui_protocol::Answer { selected, other: typed }, cx);
            }
            return;
        }
        self.answer_provider_question(block_id, selected, typed, cx);
    }

    /// A provider-lane question: one `AnswerQuestion` per answered card,
    /// keyed on the options' labels. The card settles only when the
    /// provider's delta answers it back — never on this call.
    fn answer_provider_question(&mut self, block_id: &str, selected: Vec<usize>, note: Option<String>, cx: &mut Context<Self>) {
        if !self.check_questions_gate(cx) {
            return;
        }
        let Some(pending) = self.provider_question(block_id) else { return };
        if selected.is_empty() {
            return;
        }
        let chosen: Vec<String> = selected.iter().filter_map(|i| pending.labels.get(*i).cloned()).collect();
        let answer = provider::QuestionAnswer {
            question_id: pending.question_id.clone(),
            selected_label: (!pending.multi).then(|| chosen.first().cloned()).flatten(),
            selected_labels: pending.multi.then(|| chosen.clone()),
            free_text: None,
            note,
        };
        let (input_id, questions) = (pending.input_id.clone(), pending.questions);
        self.gather_answer(input_id, questions, answer, cx);
    }
}

impl SessionRuntime {
    /// One answered question of a provider prompt. A prompt of several
    /// questions (a wizard) settles once: answers wait here until its last
    /// question is answered, then go as one `AnswerQuestion`.
    fn gather_answer(&mut self, input_id: String, questions: usize, answer: provider::QuestionAnswer, cx: &mut Context<Self>) {
        let gathered = self.asks.answers.entry(input_id.clone()).or_default();
        gathered.insert(answer.question_id.clone(), answer);
        if gathered.len() < questions {
            cx.emit(RuntimeEvent::Changed);
            return;
        }
        // Kept until the cards settle: with every question answered none
        // shows, where forgetting them here drew the first one again.
        let mut answers: Vec<provider::QuestionAnswer> = gathered.values().cloned().collect();
        let order = self.prompt_of(&format!("{input_id}:")).map(|(_, questions)| questions).unwrap_or_default();
        answers.sort_by_key(|answer| order.iter().position(|id| *id == answer.question_id));
        let command = ProviderCommand::AnswerQuestion {
            request_id: provider::new_request_id(),
            session_id: self.session_id.clone(),
            question: input_id.clone(),
            answers,
        };
        self.provider_send(command, cx, move |this, result, cx| {
            if let Err(error) = result {
                this.settle_provider_failed(&input_id, &error, cx);
            }
        });
        cx.emit(RuntimeEvent::Changed);
    }
}

impl SessionRuntime {
    /// put an escalation card up — the worker's question to
    /// the person, as a question card of Baaz's own (its answer goes to the
    /// task, never to this session's provider).
    ///
    /// One the transcript already shows (this session opened again) only
    /// learns whose it is, so it can be answered.
    pub(crate) fn post_escalation(&mut self, card_id: &str, task_id: &str, header: &str, question: &str, options: Vec<String>, cx: &mut Context<Self>) {
        if self.asks.escalation_of(card_id).is_some() {
            return;
        }
        let block = Block::Question {
            id: card_id.to_owned(),
            header: header.to_owned(),
            prompt: question.to_owned(),
            subtitle: "A worker is waiting for your answer.".to_owned(),
            options: options.iter().enumerate().map(|(i, label)| aui_protocol::QuestionOption { label: label.clone(), description: String::new(), key: (i + 1).to_string(), preview: None }).collect(),
            multi: false,
            allow_other: true,
            answer: None,
            timeout_ms: None,
        };
        self.asks.escalations.insert(card_id.to_owned(), (task_id.to_owned(), options));
        if self.client_block(card_id).is_some() {
            self.replace_client_block(card_id, block);
        } else {
            self.append_client_block(card_id, block);
        }
        cx.emit(RuntimeEvent::EntriesAppended);
        // docs/90 6.9: the row stands on the card while it waits.
        cx.emit(SessionEvent::ProviderApprovalsChanged { session_id: self.session_id.clone() });
    }

    /// The person answered the escalation card: it settles here, and the
    /// window hears it ([`SessionEvent::EscalationAnswered`]).
    pub(crate) fn answer_escalation(&mut self, card_id: &str, answer: aui_protocol::Answer, cx: &mut Context<Self>) {
        let Some((task_id, options)) = self.asks.escalations.remove(card_id) else { return };
        let picked = answer.selected.first().and_then(|i| options.get(*i));
        let words = match (picked, &answer.other) {
            (Some(label), Some(text)) => format!("{label}. {text}"),
            (Some(words), None) | (None, Some(words)) => words.clone(),
            (None, None) => return,
        };
        self.settle_escalation_card(card_id, answer, cx);
        cx.emit(SessionEvent::ProviderApprovalsChanged { session_id: self.session_id.clone() });
        cx.emit(SessionEvent::EscalationAnswered { task_id, card_id: card_id.to_owned(), answer: Some(words) });
    }

    /// The person skipped the worker's question on `card_id`: it settles,
    /// and the worker hears that it decides.
    fn skip_escalation(&mut self, card_id: &str, cx: &mut Context<Self>) {
        let Some((task_id, _)) = self.asks.escalations.remove(card_id) else { return };
        self.settle_escalation_card(card_id, aui_protocol::Answer { selected: Vec::new(), other: Some("Skipped.".to_owned()) }, cx);
        cx.emit(SessionEvent::ProviderApprovalsChanged { session_id: self.session_id.clone() });
        cx.emit(SessionEvent::EscalationAnswered { task_id, card_id: card_id.to_owned(), answer: None });
    }

    /// docs/90 5.5 (residue): the task `task_id` stopped, or its question was
    /// answered elsewhere, so its escalation cards here wait for nothing:
    /// each settles saying `why`. How many there were.
    pub(crate) fn withdraw_escalations_of(&mut self, task_id: &str, why: &str, cx: &mut Context<Self>) -> usize {
        let cards: Vec<String> = self.asks.escalations.iter().filter(|(_, (task, _))| task == task_id).map(|(card, _)| card.clone()).collect();
        for card in &cards {
            self.settle_escalation_card(card, aui_protocol::Answer { selected: Vec::new(), other: Some(why.to_owned()) }, cx);
        }
        if !cards.is_empty() {
            cx.emit(SessionEvent::ProviderApprovalsChanged { session_id: self.session_id.clone() });
        }
        cards.len()
    }

    /// Show the escalation card `card_id` answered (here, or in the other
    /// transcript that carries the same card).
    pub(crate) fn settle_escalation_card(&mut self, card_id: &str, answer: aui_protocol::Answer, cx: &mut Context<Self>) {
        self.asks.escalations.remove(card_id);
        let Some(Block::Question { header, prompt, subtitle, options, multi, allow_other, .. }) = self.client_block(card_id) else { return };
        let block = Block::Question { id: card_id.to_owned(), header, prompt, subtitle, options, multi, allow_other, answer: Some(answer), timeout_ms: None };
        self.replace_client_block(card_id, block);
        // The view draws cards from its cache: a plain redraw shows it open.
        cx.emit(RuntimeEvent::CardsChanged);
    }
}

impl SessionRuntime {
    /// "Skip": a worker's question is Baaz's own; a provider's is cancelled
    /// (`userInput/cancel`).
    pub fn skip_question(&mut self, block_id: String, cx: &mut Context<Self>) {
        if self.asks.escalation_of(&block_id).is_some() {
            return self.skip_escalation(&block_id, cx);
        }
        if !self.check_questions_gate(cx) {
            return;
        }
        let Some(pending) = self.provider_question(&block_id) else { return };
        let question = if self.question(&block_id).is_some() { pending.input_id.clone() } else { pending.question_id.clone() };
        let command = ProviderCommand::DismissQuestion {
            request_id: provider::new_request_id(),
            session_id: self.session_id.clone(),
            question,
            reason: Some("The person declined to answer.".to_owned()),
        };
        self.asks.answers.remove(&pending.input_id);
        let input_id = pending.input_id.clone();
        self.provider_send(command, cx, move |this, result, cx| {
            if let Err(error) = result {
                this.settle_provider_failed(&input_id, &error, cx);
            }
        });
        cx.emit(RuntimeEvent::Changed);
    }
}

impl SessionView {
    /// The question whose text field shows: the one the person opened, else
    /// the one that carries it from the start.
    pub(crate) fn open_clarify(&self, cx: &gpui::App) -> Option<String> {
        self.clarify_open.clone().or_else(|| self.runtime.read(cx).typed_question())
    }

    /// "Explain instead": send what is in the card's field, or go to it.
    pub fn clarify_question(&mut self, block_id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.open_clarify(cx).as_deref() != Some(block_id.as_str()) {
            self.clarify_open = Some(block_id);
            self.clarify.update(cx, |state, cx| state.set_value("", window, cx));
        } else if !self.clarify.read(cx).value().trim().is_empty() {
            return self.send_clarification(&block_id, window, cx);
        }
        window.focus(&self.clarify.focus_handle(cx), cx);
        cx.notify();
    }

    /// The words in `block_id`'s field are its answer.
    pub(super) fn send_clarification(&mut self, block_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(words) = self.take_typed(block_id, window, cx) else { return };
        if self.runtime.read(cx).asks.escalation_of(block_id).is_some() {
            // The answer's `Changed` redraws the view.
            self.runtime.update(cx, |rt, cx| rt.answer_question(block_id, Vec::new(), Some(words), cx));
            return;
        }
        self.send_words(block_id, words, cx);
    }

    /// Answer a provider's question with the person's own words.
    fn send_words(&mut self, block_id: &str, content: String, cx: &mut Context<Self>) {
        // The provider lane clarifies with free text instead of the offered
        // options — the "let me explain" path — gated like every question
        // command.
        if !self.runtime.update(cx, |rt, cx| rt.check_questions_gate(cx)) {
            return;
        }
        let Some(pending) = self.runtime.read(cx).provider_question(block_id) else { return };
        // One of several cards: the person's own words are its answer, and
        // the next question shows.
        if pending.questions > 1 && self.runtime.read(cx).question(block_id).is_none() {
            let answer = provider::QuestionAnswer { question_id: pending.question_id.clone(), selected_label: None, selected_labels: None, free_text: Some(content), note: None };
            self.runtime.update(cx, |rt, cx| rt.gather_answer(pending.input_id.clone(), pending.questions, answer, cx));
            return;
        }
        let command = ProviderCommand::ClarifyQuestion {
            request_id: provider::new_request_id(),
            session_id: self.runtime.read(cx).session_id.clone(),
            question: pending.input_id.clone(),
            text: content,
        };
        let input_id = pending.input_id.clone();
        self.runtime.update(cx, |rt, cx| rt.provider_send(command, cx, move |this, result, cx| {
            if let Err(error) = result {
                this.settle_provider_failed(&input_id, &error, cx);
            }
        }));
        cx.notify();
    }
}

impl SessionRuntime {
    /// The ways a question's settlement can lose, by the provider's hint:
    /// someone already settled it (the settlement is on its way), or the
    /// answer was refused (pick again).
    fn settle_provider_failed(&mut self, input_id: &str, error: &provider::ProviderError, cx: &mut Context<Self>) {
        match error.hint() {
            provider::RefusalHint::AlreadySettled => {}
            provider::RefusalHint::InvalidChoice => {
                self.asks.answers.remove(input_id);
                let agent = self.provider_kind().label();
                self.set_banner(Some(Banner::plain(format!("{agent} refused that answer; pick again."))), cx);
            }
            _ => {
                // The answers never arrived: the cards ask again.
                self.asks.answers.remove(input_id);
                self.report_provider_error(error, cx);
            }
        }
    }
}

impl SessionRuntime {
    /// the Workers block's rows and the delegated work's
    /// summary, from orchestration. A changed list redraws the band.
    pub(crate) fn set_workers(&mut self, rows: Vec<aui::transcript::WorkerRow>, delegated: Vec<aui::transcript::CriteriaTask>, cx: &mut Context<Self>) {
        if self.delegation.workers == rows && self.delegation.delegated == delegated {
            return;
        }
        // A new worker unfolds the block, and the summary, again.
        if rows.len() > self.delegation.workers.len() {
            self.delegation.workers_open = None;
            self.delegation.summary_folded = false;
        }
        self.delegation.workers = rows;
        self.delegation.delegated = delegated;
        cx.emit(RuntimeEvent::Changed);
    }

    /// The task this session works on, and its lead.
    pub(crate) fn set_own_task(&mut self, lead: String, task: aui::transcript::OwnTask, cx: &mut Context<Self>) {
        let own = Some((lead, task));
        if self.delegation.own_task != own {
            self.delegation.own_task = own;
            cx.emit(RuntimeEvent::Changed);
        }
    }

    /// The workers' combined spend, re-read after each finished worker turn
    /// ([`crate::orchestra`]'s `refresh_workers`).
    pub(crate) fn set_workers_cost(&mut self, cost: Option<String>, cx: &mut Context<Self>) {
        if self.delegation.workers_cost != cost {
            self.delegation.workers_cost = cost;
            cx.emit(RuntimeEvent::Changed);
        }
    }

    /// The person has moved on from work that settled: the summary folds
    /// into the block's one line, which opens both again (it took a
    /// fifth of the chat for the rest of the session).
    pub(super) fn fold_settled_workers(&mut self, cx: &mut Context<Self>) {
        if !self.delegation.workers.is_empty() && self.delegation.workers_open.is_none() && self.delegation.workers.iter().all(|w| w.state.settled()) {
            self.delegation.workers_open = Some(false);
            cx.emit(RuntimeEvent::Changed);
        }
    }
}

/// How much of the window the Workers block and the delegated work's summary
/// may take over the composer: the transcript above stays readable.
const WORKERS_MAX_SHARE: f32 = 0.4;
/// Or, while a card waits for the person, this many rows: what is opened
/// there scrolls, and the card keeps the room.
const FOOT_ROWS_WAITING: f32 = 6.0;

/// How many worker rows a window `height` tall shows at once: its share,
/// less the block's own header, in whole rows and never fewer than three.
fn workers_shown(height: f32) -> usize {
    ((height * WORKERS_MAX_SHARE / aui_tokens::scale::H_MD) as usize).saturating_sub(2).max(3)
}

impl SessionView {
    /// The task this session works on: at the foot of its own screen with
    /// the way back to its lead (`to_lead`), and over it beside its lead.
    pub(crate) fn own_task_card(&self, to_lead: bool, cx: &Context<Self>) -> Option<aui::transcript::OwnTaskCard> {
        let delegation = &self.runtime.read(cx).delegation;
        let (lead, task) = delegation.own_task.clone()?;
        let (runtime, open, view) = (self.runtime.clone(), delegation.own_task_open, cx.entity().downgrade());
        let card = aui::transcript::own_task_card("own-task", task, open).on_toggle(move |_, cx| {
            runtime.update(cx, |rt, cx| {
                rt.delegation.own_task_open = !open;
                cx.emit(RuntimeEvent::Changed);
            })
        });
        Some(match to_lead {
            true => card.on_lead(move |_, cx| {
                let _ = view.update(cx, |_, cx| cx.emit(SessionEvent::HandoffOpenSession { destination: lead.clone() }));
            }),
            false => card,
        })
    }

    /// the Workers block pinned at the foot of the transcript
    /// (on the composer band), with the per-criterion summary above it once
    /// every worker has settled (the rows fold then; the summary stays until
    /// the next message).
    /// A worker's session has its own task's card there instead (or too,
    /// when it delegates in turn). `None` with neither. Past [`WORKERS_MAX_SHARE`] of the
    /// window's height the list scrolls under its header, a whole number of
    /// rows at a time, so no row is ever cut.
    pub(crate) fn render_workers_block(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let rt = self.runtime.read(cx);
        if rt.delegation.workers.is_empty() && rt.delegation.own_task.is_none() {
            return None;
        }
        let own = self.own_task_card(true, cx);
        let settled = rt.delegation.workers.iter().all(|w| w.state.settled());
        // A card that waits for the person needs the room: the block is its
        // one line then, or opened by hand its fewest rows.
        let card_waits = rt.cards_for_you().is_some();
        let open = rt.delegation.workers_open.unwrap_or(!settled && !card_waits);
        let runtime = self.runtime.clone();
        let height = if card_waits { 0.0 } else { f32::from(window.viewport_size().height) };
        let mut block = aui::transcript::workers_block("workers-block", rt.delegation.workers.clone(), open).preview().max_rows(workers_shown(height));
        if let Some(cost) = rt.delegation.workers_cost.clone() {
            block = block.cost(cost);
        }
        let block = (!rt.delegation.workers.is_empty()).then(|| block.on_action(move |action, _, cx| match action {
            aui::transcript::WorkersAction::Toggle => runtime.update(cx, |rt, cx| {
                rt.delegation.workers_open = Some(!open);
                cx.emit(RuntimeEvent::Changed);
            }),
            aui::transcript::WorkersAction::OpenBeside(worker) => runtime.update(cx, |_, cx| cx.emit(SessionEvent::OpenWorker { worker: worker.to_string() })),
        }));
        // At the end the summary shows by itself, until the person folds the
        // block or moves on ([`SessionRuntime::fold_settled_workers`]).
        // Its header folds it to the one line that keeps the count of
        // criteria met, and opens it again (owner, 20 Dec 2026).
        let summary_runtime = self.runtime.clone();
        let screens_runtime = self.runtime.clone();
        let summary_open = !rt.delegation.summary_folded;
        let summary = (settled && !card_waits && rt.delegation.workers_open != Some(false) && !rt.delegation.delegated.is_empty()).then(|| {
            aui::transcript::criteria_card("workers-summary", rt.delegation.delegated.clone()).open(summary_open).on_toggle(move |_, cx| {
                summary_runtime.update(cx, |rt, cx| {
                    rt.delegation.summary_folded = summary_open;
                    cx.emit(RuntimeEvent::Changed);
                })
            })
            .on_screens(move |task, _, cx| screens_runtime.update(cx, |_, cx| cx.emit(SessionEvent::ShowScreens { task: task.to_string() })))
        });
        // On the transcript's measure, like the composer under it.
        Some(
            gpui::div()
                .id("workers-foot")
                .debug_selector(|| "workers-foot".into())
                .w_full()
                .min_h_0()
                .max_h(if card_waits { gpui::px(FOOT_ROWS_WAITING * aui_tokens::scale::H_MD) } else { window.viewport_size().height * WORKERS_MAX_SHARE })
                .overflow_y_scroll()
                .px(gpui::px(TRANSCRIPT_PAD_X))
                .pb(gpui::px(aui_tokens::scale::SP_2))
                .child(
                    gpui_kit::base::v_flex()
                        .w_full()
                        .max_w(gpui::px(TRANSCRIPT_MEASURE))
                        .mx_auto()
                        .gap(gpui::px(aui_tokens::scale::SP_2))
                        .children(own)
                        .children(summary)
                        .children(block),
                )
                .into_any_element(),
        )
    }
}

impl super::runtime_parts::Asks {
    /// The task and options of the escalation card `block_id`, if it is one
    /// still waiting.
    pub(crate) fn escalation_of(&self, block_id: &str) -> Option<&(String, Vec<String>)> {
        self.escalations.get(block_id)
    }

    /// The escalation card still waiting here, if any (tests).
    #[cfg(feature = "probe")]
    #[cfg(test)]
    pub(crate) fn escalation_of_any(&self) -> Option<String> {
        self.escalations.keys().next().cloned()
    }

    /// Forget them, as a runtime opened again knows none (tests).
    #[cfg(feature = "probe")]
    #[cfg(test)]
    pub(crate) fn forget_escalations(&mut self) {
        self.escalations.clear();
    }

    /// Every escalation card still waiting here (tests).
    #[cfg(feature = "probe")]
    #[cfg(test)]
    pub(crate) fn escalation_cards(&self) -> Vec<String> {
        self.escalations.keys().cloned().collect()
    }
}

/// Whole rows within the window's share, and three in the smallest.
#[cfg(test)]
#[test]
fn the_workers_list_shows_the_rows_its_window_holds() {
    let rows = |tall: f32| tall / WORKERS_MAX_SHARE * aui_tokens::scale::H_MD;
    assert_eq!([0.0, 4.0, 5.9, 12.1].map(|tall| workers_shown(rows(tall))), [3, 3, 3, 10]);
}
