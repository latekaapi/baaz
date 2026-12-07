use super::*;

#[derive(Default)]
pub(super) struct Attachments {
    /// The spans sent quotes were taken from, by (source turn, words): what
    /// a click on the sent quote flashes. This session's quotes only — a
    /// reopened session scrolls back without the flash.
    pub(super) sent_quote_spans: HashMap<(String, String), (String, aui::transcript::MessageSelection)>,
    /// docs/90 10.4: what each `!` line Baaz ran since the last message
    /// printed, for the next message to carry
    /// ([`SessionRuntime::take_shell_notes`]). Rule 10: per session, held by this
    /// runtime only — dropped with it (delete, archive), never copied to a
    /// fork or a hand-off.
    pub(super) shell_notes: Vec<String>,
    /// Images waiting to go out with the next turn.
    pub(super) images: Vec<images::Image>,
    /// Files waiting to go out with the next turn, as extracted text.
    pub(super) files: Vec<attachments::AttachedFile>,
    /// Attachments that could not be read (D4): a failed chip each, the
    /// reason as its meta, until ✕ removes it. `(chip id, name, reason)`.
    pub(super) failed_chips: Vec<(String, String, String)>,
    /// Quotations waiting to go out with the next turn (D4): the words and
    /// the turn they were quoted from.
    pub(super) quotes: Vec<QuoteDraft>,
    /// Shared sequence for locally added chips.
    seq: u64,
    /// A Browse annotation batch waiting to go out with the next turn.
    pub(super) annotation_draft: Vec<crate::sent::SentAnnotations>,
    /// What each sent turn carried (D4, `crate::sent`), in send order.
    pub(super) sent_items: Vec<crate::sent::SentItem>,
    /// The turn count when created files were last recorded: the next
    /// settle scans from there (`None`: never, so it sweeps everything).
    created_files_through: Option<usize>,
}

impl Attachments {
    pub(super) fn next_id(&mut self, prefix: &str) -> String {
        self.seq += 1;
        format!("{prefix}-{}", self.seq)
    }

    pub(super) fn movable_draft_is_empty(&self) -> bool {
        self.images.is_empty() && self.files.is_empty() && self.quotes.is_empty()
    }

    pub(super) fn take(&mut self, text: String) -> Draft {
        Draft {
            text,
            images: std::mem::take(&mut self.images),
            files: std::mem::take(&mut self.files),
            quotes: std::mem::take(&mut self.quotes),
        }
    }

    pub(super) fn put(&mut self, mut draft: Draft) -> String {
        // The new runtime may have a lower sequence than the source.
        // Keep the incoming image/file ids for outstanding chip work.
        for id in draft.images.iter().map(|image| image.id.as_str()).chain(draft.files.iter().map(|file| file.id.as_str())) {
            if let Some(number) = id.rsplit_once('-').and_then(|(_, value)| value.parse::<u64>().ok()) {
                self.seq = self.seq.max(number);
            }
        }
        for quote in &mut draft.quotes {
            quote.id = self.next_id("quote");
        }
        self.quotes = draft.quotes;
        self.images = draft.images;
        self.files = draft.files;
        draft.text
    }

    pub(super) fn restore(&mut self, draft: Draft, annotations: Vec<crate::sent::SentAnnotations>) -> String {
        self.images.splice(..0, draft.images);
        self.files.splice(..0, draft.files);
        self.quotes.splice(..0, draft.quotes);
        self.annotation_draft.splice(..0, annotations);
        draft.text
    }

    pub(super) fn remove_chip(&mut self, id: &str) {
        self.images.retain(|image| image.id != id);
        self.files.retain(|file| file.id != id);
        self.quotes.retain(|quote| quote.id != id);
        self.failed_chips.retain(|(chip, _, _)| chip != id);
    }

    pub(super) fn pending(&self) -> bool {
        self.images.iter().any(|image| image.pending)
    }

    pub(super) fn created_file_start(&mut self, len: usize) -> usize {
        self.created_files_through.replace(len).map_or(0, |through| through.saturating_sub(1).min(len))
    }
}
