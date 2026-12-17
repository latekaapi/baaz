//! The line protocol between Baaz and its `baaz-desktop` child: one JSON
//! object per line each way over the child's stdin and stdout. There is no
//! socket to secure.
//!
//! ```text
//! → {"id":7,"session":"…","tool":"desktop_read","params":{…}}
//! ← {"id":7,"ok":{…}}      or      {"id":7,"err":"…"}
//! ```
//!
//! Besides the eight `desktop_*` tools the child takes [`END_SESSION`]: Stop,
//! turn end and forget send it to cancel a session's work and drop its locks.
//! When the child dies the caller answers [`STOPPED`].

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{BufRead, Write};

/// What a call answers when the child exited or its pipe broke.
pub const STOPPED: &str = "the desktop driver stopped";

/// Ends one session's driver work: queued steps, snapshots, the apps it held.
pub const END_SESSION: &str = "end_session";

/// Stops one session's act between steps, at once: the child reads it on
/// its own thread while a call runs, and answers nothing. The
/// [`END_SESSION`] that follows clears it.
pub const STOP: &str = "desktop_stop";

/// Sessions whose acts stop at their next step: set by [`STOP`], cleared
/// by [`END_SESSION`].
#[derive(Debug, Default)]
pub struct Stops(std::sync::Mutex<std::collections::HashSet<String>>);

impl Stops {
    pub fn stop(&self, session: &str) {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(session.to_owned());
    }

    pub fn stopped(&self, session: &str) -> bool {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).contains(session)
    }

    pub fn clear(&self, session: &str) {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(session);
    }
}

/// The [`STOP`] line for `session`.
pub fn stop_line(session: &str) -> String {
    let mut line = serde_json::json!({"id": 0, "session": session, "tool": STOP, "params": {}}).to_string();
    line.push('\n');
    line
}

/// One call, Baaz to child.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    pub session: String,
    pub tool: String,
    #[serde(default)]
    pub params: Value,
    /// What the person allowed for this call. Baaz always sends it, so an
    /// app it does not cover answers an [`Ask`] and nothing is done. A
    /// request without it is refused: no answer never means unchecked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow: Option<Allow>,
}

/// What a call may do without asking the person (Baaz's card answers).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Allow {
    /// Bundle ids of the apps the person said this session may use.
    #[serde(default)]
    pub apps: Vec<String>,
    /// This call may press a control that sends, pays, deletes, uploads or
    /// signs in ([`crate::consequential`]); asked about every time.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub press: bool,
    /// Bundle ids of the apps the person let the agent bring to the front.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub front: Vec<String>,
}

/// What an error that asks the person starts with; [`Ask::of`] reads it.
pub const ASK: &str = "ask: ";

/// A question the call waits on, put by the driver and answered on Baaz's
/// card. Its answer comes back as the same call with a wider [`Allow`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "ask", rename_all = "snake_case")]
pub enum Ask {
    /// The first use of an app in a session.
    App { app: String, bundle_id: String, tier: crate::safety::Tier },
    /// A control titled `title` that `word`s (Delete, Send, Pay, …).
    Press { app: String, bundle_id: String, title: String, word: String },
    /// A step that lands only with the app in front.
    Front { app: String, bundle_id: String },
    /// Starting the `.app` at `path`, outside the session's project. Baaz
    /// asks this itself, before the call reaches the driver. `args` are
    /// the launch arguments, shown on the card and part of what a yes
    /// covers; `inside` is an app built in the session's project.
    Launch {
        app: String,
        path: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        inside: bool,
    },
}

impl Ask {
    /// The error a call answers with while this waits on the person.
    pub fn to_error(&self) -> String {
        format!("{ASK}{}", serde_json::to_string(self).unwrap_or_default())
    }

    /// The question in `error`, if it is one.
    pub fn of(error: &str) -> Option<Ask> {
        serde_json::from_str(error.strip_prefix(ASK)?).ok()
    }
}

/// One answer, child to Baaz: exactly one of `ok` and `err`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ok: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub err: Option<String>,
}

impl Response {
    pub fn from_result(id: u64, result: Result<Value, String>) -> Response {
        match result {
            Ok(v) => Response { id, ok: Some(v), err: None },
            Err(e) => Response { id, ok: None, err: Some(e) },
        }
    }

    pub fn into_result(self) -> Result<Value, String> {
        match (self.ok, self.err) {
            (_, Some(e)) => Err(e),
            (Some(v), None) => Ok(v),
            (None, None) => Ok(Value::Null),
        }
    }
}

/// Writes one request line; a broken pipe answers [`STOPPED`].
pub fn write_request(out: &mut impl Write, request: &Request) -> Result<(), String> {
    let mut line = serde_json::to_string(request).map_err(|e| e.to_string())?;
    line.push('\n');
    out.write_all(line.as_bytes()).and_then(|()| out.flush()).map_err(|_| STOPPED.to_owned())
}

/// Reads lines until the answer to `id`. End of input or a read error (the
/// child exited mid-call) answers [`STOPPED`]; answers to other ids and
/// unparseable lines are skipped.
pub fn read_reply(input: &mut impl BufRead, id: u64) -> Result<Value, String> {
    let mut line = String::new();
    loop {
        line.clear();
        match input.read_line(&mut line) {
            Ok(0) | Err(_) => return Err(STOPPED.to_owned()),
            Ok(_) => {}
        }
        if let Ok(response) = serde_json::from_str::<Response>(line.trim_end()) {
            if response.id == id {
                return response.into_result();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_request_is_one_line_of_json() {
        let mut out = Vec::new();
        let request = Request { id: 7, session: "s".into(), tool: "desktop_apps".into(), params: json!({}), allow: Some(Allow::default()) };
        write_request(&mut out, &request).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(text.matches('\n').count(), 1);
        assert!(text.ends_with('\n'));
        assert_eq!(serde_json::from_str::<Request>(text.trim()).unwrap(), request);
    }

    #[test]
    fn the_reply_with_our_id_wins() {
        let input = "junk\n{\"id\":6,\"ok\":1}\n{\"id\":7,\"err\":\"no\"}\n";
        assert_eq!(read_reply(&mut input.as_bytes(), 7), Err("no".into()));
        let input = "{\"id\":7,\"ok\":{\"a\":1}}\n";
        assert_eq!(read_reply(&mut input.as_bytes(), 7), Ok(json!({"a": 1})));
    }

    #[test]
    fn a_child_that_dies_mid_call_answers_stopped() {
        let input = "{\"id\":6,\"ok\":1}\n";
        assert_eq!(read_reply(&mut input.as_bytes(), 7), Err(STOPPED.into()));
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let request = Request { id: 1, session: "s".into(), tool: "desktop_apps".into(), params: json!({}), allow: None };
        assert_eq!(write_request(&mut Broken, &request), Err(STOPPED.into()));
    }
}
