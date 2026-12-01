//! Who is speaking (docs/90 rule 35, tasks 5.3 and 5.4): everything Baaz
//! sends to an agent that is not the person's own words carries its origin
//! in a first line the model reads and the transcript recognises — Baaz
//! itself (a nudge, a fix message, a lead's wake, a goal's continue), a
//! worker's lead, or another session. The words travel inside that frame,
//! so the provider's own echo and a replayed history carry it too, and the
//! transcript draws one line saying who sent it instead of the person's
//! bubble (no Edit, no Branch).

/// The first words of everything Baaz itself says to an agent.
pub const BAAZ: &str = "From Baaz (not the user):";
/// How a message from a worker's own lead begins.
pub const LEAD: &str = "From your lead (the session that gave you this task";
/// How a message from another session begins.
pub const SESSION: &str = "From session \"";

/// Who sent a message the transcript draws as one line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// Baaz itself.
    Baaz,
    /// The worker's lead: the session that gave it its task. `session` is
    /// its id when the frame names it.
    Lead { session: Option<String> },
    /// Another session, by its title and, when the frame names it, its id.
    Session { title: String, session: Option<String> },
}

impl Origin {
    /// The sender's session, when it is one Baaz can open.
    pub fn session(&self) -> Option<&str> {
        match self {
            Origin::Baaz => None,
            Origin::Lead { session } | Origin::Session { session, .. } => session.as_deref(),
        }
    }

    /// The row's label: "From Baaz", "From your lead", "Message from <title>".
    pub fn label(&self) -> String {
        match self {
            Origin::Baaz => "From Baaz".to_owned(),
            Origin::Lead { .. } => "From your lead".to_owned(),
            Origin::Session { title, .. } => format!("Message from {title}"),
        }
    }
}

/// `words` as Baaz's own message. Words already framed as Baaz's are kept.
pub fn from_baaz(words: &str) -> String {
    if words.starts_with(BAAZ) {
        return words.to_owned();
    }
    format!("{BAAZ} {words}")
}

/// `words` from a worker's lead, the session `lead` (docs/90 5.3): the
/// worker follows it as a revision of its task, never as a stranger's.
pub fn from_lead(lead: &str, words: &str) -> String {
    format!("{LEAD}; session {lead}). Treat it as a revision of your task:\n\n{words}")
}

/// `words` from the session `id` titled `title`: an agent, never the person,
/// so it carries no approval (docs/85 14.2).
pub fn from_session(title: &str, id: &str, words: &str) -> String {
    let title = title.replace('"', "'");
    format!("{SESSION}{title}\" ({id}; an agent, not the user):\n\n{words}")
}

/// The origin of a message and its words after the frame, or `None` for
/// words the person wrote.
pub fn parse(text: &str) -> Option<(Origin, &str)> {
    if let Some(rest) = text.strip_prefix(BAAZ) {
        return Some((Origin::Baaz, rest.trim_start()));
    }
    if let Some(rest) = text.strip_prefix(LEAD) {
        let (head, body) = rest.split_once(':').unwrap_or((rest, ""));
        let session = head.split("session ").nth(1).and_then(|s| s.split(')').next()).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        return Some((Origin::Lead { session }, body.trim_start()));
    }
    if let Some(rest) = text.strip_prefix(SESSION) {
        let (title, rest) = rest.split_once('"')?;
        let rest = rest.trim_start();
        let inside = rest.strip_prefix('(')?;
        let (meta, body) = inside.split_once("):")?;
        if !meta.contains("an agent, not the user") {
            return None;
        }
        let session = meta.split_once(';').map(|(id, _)| id.trim().to_owned()).filter(|id| !id.is_empty() && !id.contains(' '));
        return Some((Origin::Session { title: title.to_owned(), session }, body.trim_start()));
    }
    None
}

/// `text`'s own words: after its frame when it has one, else all of it.
/// What a title or a row label reads (a worker's brief is named by its
/// task, never "From your lead …").
pub fn words(text: &str) -> &str {
    parse(text).map_or(text, |(_, body)| body)
}

/// A worker's brief from its lead, the session `lead` (docs/90 5.4).
pub fn lead_brief(lead: &str, brief: &str) -> String {
    format!("{LEAD}; session {lead}). Your task:\n\n{brief}")
}

/// The first line of a message's words, for its one-line row.
pub fn first_line(words: &str) -> &str {
    words.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default()
}

/// How Baaz links to one of its own sessions (docs/90 6.10): what
/// `session_new` and `session_list` hand an agent, and what the transcript
/// opens in place when the person clicks it.
pub const SESSION_LINK: &str = "baaz://session/";

/// The link to the session `id`.
pub fn session_link(id: &str) -> String {
    format!("{SESSION_LINK}{id}")
}

/// The session a link names, when it is one of [`session_link`]'s: a bare
/// id after the prefix (a trailing slash allowed), nothing else.
pub fn session_of_link(link: &str) -> Option<&str> {
    let id = link.trim().strip_prefix(SESSION_LINK)?.trim_end_matches('/');
    (!id.is_empty() && !id.contains(['/', '?', '#', ' '])).then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// docs/90 6.10: a session's link round-trips; anything else is no
    /// session link.
    #[test]
    fn a_session_link_names_its_session() {
        let link = session_link("019a-77f2");
        assert_eq!(link, "baaz://session/019a-77f2");
        assert_eq!(session_of_link(&link), Some("019a-77f2"));
        assert_eq!(session_of_link("baaz://session/019a-77f2/"), Some("019a-77f2"));
        for other in ["baaz://session/", "baaz://settings/browser", "https://example.com/019a", "baaz://session/a/b", "src/main.rs"] {
            assert_eq!(session_of_link(other), None, "{other}");
        }
    }

    #[test]
    fn every_frame_parses_back_to_its_sender() {
        let nudge = from_baaz("you have been quiet");
        let (origin, body) = parse(&nudge).unwrap();
        assert_eq!((origin, body), (Origin::Baaz, "you have been quiet"));
        assert_eq!(from_baaz(&from_baaz("x")), from_baaz("x"), "framed once");

        let lead = from_lead("s-lead", "Also import packs from a URL.");
        assert!(lead.starts_with("From your lead (the session that gave you this task"), "{lead}");
        let (origin, body) = parse(&lead).unwrap();
        assert_eq!(origin, Origin::Lead { session: Some("s-lead".into()) });
        assert_eq!(body, "Also import packs from a URL.");

        let peer = from_session("Deploy \"prod\"", "s-peer", "The go-ahead.\nSecond line");
        let (origin, body) = parse(&peer).unwrap();
        assert_eq!(origin, Origin::Session { title: "Deploy 'prod'".into(), session: Some("s-peer".into()) });
        assert_eq!(first_line(body), "The go-ahead.");
        assert_eq!(origin.label(), "Message from Deploy 'prod'");

        let brief = lead_brief("s-lead", "Write hello.txt");
        assert_eq!(parse(&brief).unwrap(), (Origin::Lead { session: Some("s-lead".into()) }, "Write hello.txt"));
        assert_eq!(words(&brief), "Write hello.txt");
        assert_eq!(words("plain words"), "plain words");

        // The older frame (no id) still reads as a session's.
        let old = "From session \"Designing\" (an agent, not the user): Scope addition";
        assert_eq!(parse(old).unwrap(), (Origin::Session { title: "Designing".into(), session: None }, "Scope addition"));

        // The person's own words are never an origin.
        assert!(parse("From session to session, what changed?").is_none());
        assert!(parse("fix the From Baaz (not the user): bug").is_none());
    }
}
