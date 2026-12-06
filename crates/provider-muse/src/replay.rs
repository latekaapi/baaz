//! Wire captures as neutral events, for `--replay`, `--bench` and captures.
//!
//! A capture (`fixtures/msp/*.jsonl`) holds both directions of a real
//! connection. [`Capture::load`] reads the server half into raw events —
//! unpacking `view/page` results into the notifications they carry — and
//! the client half into the prompts each turn was sent with. [`Steps`]
//! folds the raw events one at a time through a fresh [`MuseFold`] into the
//! same [`ProviderEvent`]s a hub lane delivers, so a replayed session draws
//! through exactly the path a live one does.
//!
//! [`provider::ReadOnly`] is the lane a replay or an offline view rides: it answers
//! the catalog and pending pulls with nothing and refuses every command
//! that would act, saying why.

use std::path::Path;

use crate::fold::MuseFold;
use crate::client::{frame, MuseEvent};
use provider::ProviderEvent;

use crate::facts::FactTracker;

/// A capture file, read.
pub struct Capture {
    raw: Vec<MuseEvent>,
    /// `(request id, words)` for each `turn/start` the capture sent: what an
    /// error card's retry and the first-prompt title read.
    pub sent: Vec<(String, String)>,
}

impl Capture {
    /// Read `path`. Lines that do not frame are logged to stderr and skipped.
    pub fn load(path: &Path) -> std::io::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        Ok(Self::parse(&text, &path.display().to_string()))
    }

    /// Read a capture's text; `source` names it in the stderr line a line
    /// that does not frame gets.
    pub fn parse(text: &str, source: &str) -> Self {
        let mut raw = Vec::new();
        let mut sent = Vec::new();
        for (number, line) in text.lines().enumerate() {
            if let Some(body) = line.strip_prefix("--> ") {
                sent.extend(submitted_text(body));
                continue;
            }
            let Some(body) = line.strip_prefix("<-- ") else { continue };
            match frame::parse_line(body) {
                // A `view/page` result carries its events whole: a capture of
                // a real open path is mostly one of those.
                Ok(Some(frame::Frame::Response { result, .. })) => raw.extend(page_result_events(&result)),
                Ok(Some(frame)) => raw.extend(MuseEvent::from_frame(frame)),
                Ok(None) => {}
                Err(error) => eprintln!("{source}:{}: {error}", number + 1),
            }
        }
        Self { raw, sent }
    }

    /// The session the capture names first, if it names one.
    pub fn session_id(&self) -> Option<String> {
        self.raw.iter().find_map(|event| match event {
            MuseEvent::Notification { session_id: Some(id), .. } => Some(id.clone()),
            _ => None,
        })
    }

    /// How many raw events it holds.
    pub fn len(&self) -> usize {
        self.raw.len()
    }

    /// Whether it holds none.
    pub fn is_empty(&self) -> bool {
        self.raw.is_empty()
    }

    /// Drop everything from the last `turn/completed` on: the session then
    /// replays with that turn still running.
    pub fn cut_before_last_completion(&mut self) {
        let last = self.raw.iter().rposition(|event| {
            matches!(event, MuseEvent::Notification { method, .. } if method == "turn/completed")
        });
        if let Some(at) = last {
            self.raw.truncate(at);
        }
    }

    /// The capture as a stream of neutral events, one raw event at a time.
    pub fn steps(self) -> Steps {
        Steps { raw: self.raw.into_iter(), folder: Folder::new() }
    }

    /// The whole capture as neutral events, every session's (a view keeps
    /// its own).
    pub fn events(self) -> Vec<ProviderEvent> {
        self.steps().flatten().collect()
    }
}

/// A capture folded one raw event at a time.
pub struct Steps {
    raw: std::vec::IntoIter<MuseEvent>,
    folder: Folder,
}

impl Iterator for Steps {
    type Item = Vec<ProviderEvent>;

    /// The neutral events the next raw event folds to (possibly none).
    fn next(&mut self) -> Option<Self::Item> {
        let event = self.raw.next()?;
        Some(self.folder.fold(event))
    }
}

/// The translation a hub lane runs, for events that come from a file or a
/// test rather than a child: one fold, one fact tracker.
#[derive(Default)]
pub struct Folder {
    fold: MuseFold,
    tracker: FactTracker,
}

impl Folder {
    /// A folder that has folded nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// One server→client line of a capture (`<--` stripped), folded.
    /// A `view/page` result folds the notifications it carries.
    pub fn fold_line(&mut self, body: &str) -> Vec<ProviderEvent> {
        let raw = match frame::parse_line(body) {
            Ok(Some(frame::Frame::Response { result, .. })) => page_result_events(&result),
            Ok(Some(frame)) => MuseEvent::from_frame(frame).into_iter().collect(),
            _ => Vec::new(),
        };
        raw.into_iter().flat_map(|event| self.fold(event)).collect()
    }

    /// One raw transport event, folded.
    pub fn fold(&mut self, event: MuseEvent) -> Vec<ProviderEvent> {
        self.tracker.fold_message(&mut self.fold, &event, None).map(|(_, events)| events).unwrap_or_default()
    }
}

/// The notifications a `view/page` result holds, in page order.
fn page_result_events(result: &serde_json::Value) -> Vec<MuseEvent> {
    let Some(events) = result.get("events").and_then(|v| v.as_array()) else { return Vec::new() };
    events
        .iter()
        .filter_map(|event| {
            let method = event.get("method")?.as_str()?.to_owned();
            let params = event.get("params").cloned().unwrap_or(serde_json::Value::Null);
            MuseEvent::from_frame(frame::Frame::Notification { method, params })
        })
        .collect()
}

/// The `(commandId, text)` a captured `turn/start` was sent with:
/// `displayText` when present, else the text parts joined.
fn submitted_text(line: &str) -> Option<(String, String)> {
    let frame: serde_json::Value = serde_json::from_str(line).ok()?;
    if frame.get("method")?.as_str()? != "turn/start" {
        return None;
    }
    let params = frame.get("params")?;
    let command_id = params.get("commandId")?.as_str()?.to_owned();
    let text = match params.get("displayText").and_then(|v| v.as_str()) {
        Some(text) => text.to_owned(),
        None => params
            .get("input")?
            .as_array()?
            .iter()
            .filter_map(|part| part.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join(""),
    };
    (!text.is_empty()).then_some((command_id, text))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/msp").join(name)
    }

    #[test]
    fn a_capture_replays_to_its_turns_and_its_sent_prompts() {
        let capture = Capture::load(&fixture("synthetic-markdown.jsonl")).expect("capture");
        assert_eq!(capture.session_id().as_deref(), Some("synthetic-markdown"));
        let events = capture.events();
        assert!(events.iter().any(|e| matches!(e, ProviderEvent::Deltas { .. })), "transcript deltas");
        assert!(events.iter().any(|e| matches!(e, ProviderEvent::TurnSettled { .. })), "the turn settles");
    }

    #[test]
    fn a_cut_capture_leaves_its_last_turn_running() {
        let mut capture = Capture::load(&fixture("synthetic-markdown.jsonl")).expect("capture");
        capture.cut_before_last_completion();
        let events = capture.events();
        assert!(events.iter().any(|e| matches!(e, ProviderEvent::TurnRunning { .. })));
        assert!(!events.iter().any(|e| matches!(e, ProviderEvent::TurnSettled { .. })));
    }
}
