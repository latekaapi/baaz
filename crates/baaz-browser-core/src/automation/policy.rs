//! Which agent actions always ask the person: Send, Pay, Delete,
//! Upload, sign-in. Detected structurally, with no model in the loop, so the same
//! page always gets the same answer.

use serde_json::{json, Value};

/// Why an action needs the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Send,
    Pay,
    Delete,
    Upload,
    SignIn,
    /// A script on a page that is not this machine's: it could do any of the others.
    Script,
    /// Any action on a page, under Settings › Browser › Agents › Ask (R3).
    Act,
    /// Opening or fetching a page on another host, when a rule above asks.
    Open,
}

impl Reason {
    /// The word on the approval card's chip and in the tool's answer.
    pub fn word(self) -> &'static str {
        match self {
            Reason::Send => "Send",
            Reason::Pay => "Pay",
            Reason::Delete => "Delete",
            Reason::Upload => "Upload",
            Reason::SignIn => "Sign in",
            Reason::Script => "Run a script",
            Reason::Act => "Act",
            Reason::Open => "Open",
        }
    }
}

/// Button words, in the seven languages of English, Spanish, French,
/// German, Portuguese, Italian, Hindi. Lower case; matched on whole words.
const SEND: &[&str] = &["send", "submit", "post", "publish", "reply", "enviar", "publicar", "responder", "envoyer", "publier", "répondre", "senden", "absenden", "veröffentlichen", "antworten", "invia", "inviare", "pubblica", "rispondi", "भेजें", "प्रकाशित"];
const PAY: &[&str] = &["pay", "buy", "purchase", "checkout", "order", "subscribe", "pagar", "comprar", "pedir", "suscribirse", "payer", "acheter", "commander", "zahlen", "bezahlen", "kaufen", "bestellen", "paga", "acquista", "ordina", "भुगतान", "खरीदें"];
const DELETE: &[&str] = &["delete", "remove", "erase", "destroy", "eliminar", "borrar", "supprimer", "effacer", "löschen", "entfernen", "excluir", "apagar", "remover", "elimina", "cancella", "rimuovi", "हटाएं", "मिटाएं"];
const UPLOAD: &[&str] = &["upload", "subir", "téléverser", "hochladen", "carregar", "carica", "अपलोड"];
const SIGN_IN: &[&str] = &["login", "signin", "acceder", "connexion", "anmelden", "entrar", "accedi", "लॉगिन"];
const SIGN_IN_PHRASES: &[&str] = &["sign in", "log in", "iniciar sesión", "se connecter", "einloggen", "fazer login", "साइन इन"];

/// The button words by the word on the card, in [`classify`]'s order, with
/// the sign-in phrases: Baaz's desktop gate keeps a copy of them
/// (`desktop_core::consequential`), and a test keeps the two equal.
pub fn button_words() -> ([(&'static str, &'static [&'static str]); 5], &'static [&'static str]) {
    ([(Reason::Upload.word(), UPLOAD), (Reason::Pay.word(), PAY), (Reason::SignIn.word(), SIGN_IN), (Reason::Delete.word(), DELETE), (Reason::Send.word(), SEND)], SIGN_IN_PHRASES)
}

/// docs/90 6.6: what `browser_navigate` and `browser_snapshot` add
/// when the page is a login wall, so the hand-over is the obvious path.
pub const LOGIN_WALL_NEXT: &str = "call browser_ask kind=login; the person signs in here";

/// docs/90 6.6: whether a landed page is a login wall — it has a
/// password field, or sign-in words in its URL or title ("Sign in to
/// GitHub", `/login`, `accounts.example/signin`). The same words the
/// action gate's [`classify`] stops on.
pub fn is_login_wall(url: &str, title: &str, has_password_field: bool) -> bool {
    if has_password_field {
        return true;
    }
    // The address without its query: `?return_to=/login` is not a wall.
    let address = url.split(['?', '#']).next().unwrap_or(url).to_lowercase();
    let spaced = |text: &str| text.replace(['-', '_', '/', '.'], " ");
    let title = title.to_lowercase();
    for text in [&address, &title] {
        let spaced = spaced(text);
        if has_word(text, SIGN_IN) || SIGN_IN_PHRASES.iter().any(|phrase| spaced.contains(phrase)) {
            return true;
        }
    }
    false
}

/// Whether `url` is this machine's: scripts there are the person's own dev work.
pub fn is_local(url: &str) -> bool {
    let host = url.split("://").nth(1).unwrap_or("").split(['/', ':', '?', '#']).next().unwrap_or("");
    url.starts_with("file:") || matches!(host, "localhost" | "127.0.0.1" | "[") || host.ends_with(".localhost") || host.ends_with(".test")
}

/// What's known about the element an action targets.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Target {
    /// Its accessible name or visible text.
    pub name: String,
    /// `input type`, lower case, when it is an input.
    pub input_type: String,
    /// Whether it submits or belongs to a form.
    pub in_form: bool,
    /// Its form has a password field.
    pub form_has_password: bool,
    /// Its form has a card field (`autocomplete=cc-*`, `name=cardnumber`, …).
    pub form_has_card: bool,
    /// Its form posts to another origin.
    pub cross_origin_post: bool,
    /// Space presses it: a button, a link, a tick box.
    pub pressable: bool,
    /// What Enter in it presses: its form's own submit button.
    pub submits_with: String,
    /// A closed `<select>`: macOS draws its open list as a menu of its own.
    pub dropdown: bool,
}

fn has_word(text: &str, words: &[&str]) -> bool {
    text.split(|c: char| !c.is_alphanumeric() && !matches!(c, '\u{0900}'..='\u{097F}'))
        .filter(|word| !word.is_empty())
        .any(|word| words.contains(&word))
}

/// The reason `target` must ask, or `None` when the agent may go on.
pub fn classify(target: &Target) -> Option<Reason> {
    let name = target.name.to_lowercase();
    if target.input_type == "file" || has_word(&name, UPLOAD) {
        return Some(Reason::Upload);
    }
    if target.form_has_card || has_word(&name, PAY) {
        return Some(Reason::Pay);
    }
    if target.form_has_password
        || target.input_type == "password"
        || has_word(&name, SIGN_IN)
        || SIGN_IN_PHRASES.iter().any(|phrase| name.contains(phrase))
    {
        return Some(Reason::SignIn);
    }
    if has_word(&name, DELETE) {
        return Some(Reason::Delete);
    }
    if target.cross_origin_post || has_word(&name, SEND) {
        return Some(Reason::Send);
    }
    None
}

/// Run on the target element: reports what [`classify`] needs. `this` is the node.
pub const INSPECT_FUNCTION: &str = r#"function () {
  // What a click on a button's own words or picture presses is the button.
  const el = (this.closest && this.closest('button, a[href], summary, input, select, textarea, [role=button], [role=link], [role=menuitem], [role=checkbox], [role=switch]')) || this;
  const form = el.form || (el.closest && el.closest('form')) || null;
  const fields = form ? Array.from(form.elements || []) : [];
  const auto = (f) => (f.getAttribute && (f.getAttribute('autocomplete') || '')) + ' ' + (f.name || '') + ' ' + (f.id || '');
  let cross = false;
  if (form && (form.method || '').toLowerCase() === 'post' && form.action) {
    try { cross = new URL(form.action, location.href).origin !== location.origin; } catch (e) {}
  }
  const word = (b) => ((b.getAttribute && b.getAttribute('aria-label')) || b.innerText || b.value || 'Submit').slice(0, 300);
  // A text area's Enter is a new line; every other field's presses the
  // form's first submit button.
  const button = form && el.tagName !== 'TEXTAREA'
    ? fields.find((f) => (f.type === 'submit' || f.type === 'image') && !f.disabled) : null;
  return {
    pressable: !!(el.matches && el.matches('button, a[href], summary, input[type=submit], input[type=button], input[type=image], input[type=reset], input[type=checkbox], input[type=radio], [role=button], [role=link], [role=menuitem], [role=checkbox], [role=switch]')),
    submits_with: button ? word(button) : '',
    name: ((el.getAttribute && (el.getAttribute('aria-label') || el.getAttribute('value'))) || el.innerText || el.value || el.title || '').slice(0, 300),
    input_type: (el.type || '').toLowerCase(),
    in_form: !!form,
    dropdown: el.localName === 'select' && !el.multiple && !(el.size > 1),
    form_has_password: fields.some((f) => f.type === 'password'),
    form_has_card: fields.some((f) => /\bcc-|card.?num|cardnumber|cvc|cvv/i.test(auto(f))),
    cross_origin_post: cross,
  };
}"#;

/// Reads [`INSPECT_FUNCTION`]'s answer, falling back to the snapshot's name.
pub fn target_from(value: &Value, snapshot_name: &str) -> Target {
    let text = |key: &str| value.get(key).and_then(Value::as_str).unwrap_or("").to_owned();
    let flag = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
    let name = text("name");
    Target {
        name: if name.trim().is_empty() { snapshot_name.to_owned() } else { name },
        input_type: text("input_type"),
        in_form: flag("in_form"),
        form_has_password: flag("form_has_password"),
        form_has_card: flag("form_has_card"),
        cross_origin_post: flag("cross_origin_post"),
        pressable: flag("pressable"),
        submits_with: text("submits_with"),
        dropdown: flag("dropdown"),
    }
}

/// The host of `url` (`shop.example`), lower case; empty for none.
pub fn host_of(url: &str) -> String {
    url.split("://").nth(1).unwrap_or("").split(['/', '?', '#']).next().unwrap_or("").to_lowercase()
}

/// What the agent is about to do, for [`decide`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// A click, a key or a value on the page; `Some` when [`classify`] says
    /// it is one of the always-ask kinds.
    Page(Option<Reason>),
    /// Opening a URL in the tab, or a cookie-bearing fetch from it.
    Open,
}

/// What [`decide`] says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Go on.
    Go,
    /// A site rule refuses agents here.
    Refuse,
    /// Ask the person first, for this reason.
    Ask(Reason),
}

/// The one gate every agent action passes, with no model in
/// the loop:
///
/// 1. A site's Never refuses and its Always goes on.
/// 2. The always-ask kinds (Send, Pay, Delete, Upload, Sign in) ask.
/// 3. Under **Ask** every page action asks, and opening another page asks.
///
/// The person's own tabs ask nothing for being used (a
/// browser chat works in the tab you are on; Read only is refused before
/// any job starts). Opening this machine's own pages (`localhost`,
/// `file:`) skips 2–3.
pub fn decide(prefs: &baaz_core::browser_prefs::agents::AgentsPrefs, host: &str, local: bool, action: Action) -> Decision {
    use baaz_core::browser_prefs::agents::{ActMode, SiteRule};
    match prefs.site(host) {
        Some(SiteRule::Never) => return Decision::Refuse,
        Some(SiteRule::Always) => return Decision::Go,
        None => {}
    }
    if action == Action::Open && local {
        return Decision::Go;
    }
    match action {
        Action::Page(Some(reason)) => Decision::Ask(reason),
        Action::Page(None) if prefs.act == ActMode::Ask => Decision::Ask(Reason::Act),
        Action::Open if prefs.act == ActMode::Ask => Decision::Ask(Reason::Open),
        _ => Decision::Go,
    }
}

/// The tool's answer when a site rule refuses agents (Never here).
pub fn refused_answer(host: &str) -> Value {
    json!({
        "stopped": "site_refused",
        "message": format!("The person does not let agents act on {host} (Settings › Browser › Agents › Sites). Nothing was done."),
    })
}

/// The tool's answer when an action is stopped for the person.
pub fn stopped_answer(reason: Reason, target: &Target) -> Value {
    json!({
        "stopped": "needs_approval",
        "reason": reason.word(),
        "target": target.name,
        "message": match reason {
            Reason::Act => "The person asked to approve actions on this page and declined this one. Nothing was done.".to_owned(),
            Reason::Open => "The person did not allow opening this page. Nothing was done.".to_owned(),
            _ => format!("{} always asks the person. Nothing was done.", reason.word()),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// docs/90 6.6: fixture pages — GitHub's sign-in and its
    /// look-alikes are walls; a pull request, a page whose query names a
    /// login return, and a page that merely links "Sign in" in its body are
    /// not (the title and address are what is read).
    #[test]
    fn a_login_wall_is_told_by_its_password_field_url_or_title() {
        assert!(is_login_wall("https://github.com/login?return_to=%2Fsettings", "Sign in to GitHub · GitHub", true));
        assert!(is_login_wall("https://github.com/login", "GitHub", false), "the address");
        assert!(is_login_wall("https://example.com/account", "Sign in to Example", false), "the title");
        assert!(is_login_wall("https://accounts.example.com/sign-in", "Example", false), "sign-in in the path");
        assert!(is_login_wall("https://example.com/x", "Welcome", true), "a password field");
        assert!(is_login_wall("https://example.com/u/log_in", "Example", false));
        assert!(!is_login_wall("https://github.com/latekaapi/baaz/pull/7", "Fix the export · Pull Request #7 · latekaapi/baaz", false));
        assert!(!is_login_wall("https://news.ycombinator.com/item?id=1&goto=login", "Hacker News", false), "the query is not read");
        assert!(!is_login_wall("https://example.com/blog/signing-off", "Signing off", false));
        assert!(!is_login_wall("about:blank", "", false));
    }

    fn named(name: &str) -> Target {
        Target { name: name.into(), ..Target::default() }
    }

    #[test]
    fn the_four_and_sign_in_ask_by_their_words() {
        assert_eq!(classify(&named("Pay €97")), Some(Reason::Pay));
        assert_eq!(classify(&named("Place your order")), Some(Reason::Pay));
        assert_eq!(classify(&named("Send")), Some(Reason::Send));
        assert_eq!(classify(&named("Delete account")), Some(Reason::Delete));
        assert_eq!(classify(&named("Upload file")), Some(Reason::Upload));
        assert_eq!(classify(&named("Sign in")), Some(Reason::SignIn));
    }

    #[test]
    fn the_seven_languages_ask_too() {
        for (name, reason) in [
            ("Pagar ahora", Reason::Pay),
            ("Acheter", Reason::Pay),
            ("Jetzt kaufen", Reason::Pay),
            ("Enviar", Reason::Send),
            ("Supprimer", Reason::Delete),
            ("Löschen", Reason::Delete),
            ("Iniciar sesión", Reason::SignIn),
            ("Paga ora", Reason::Pay),
            ("भुगतान करें", Reason::Pay),
        ] {
            assert_eq!(classify(&named(name)), Some(reason), "{name}");
        }
    }

    #[test]
    fn whole_words_only_and_ordinary_buttons_go_on() {
        for name in ["Next", "Add to cart", "Payload inspector", "Sender details", "Show more", "Removed items", ""] {
            assert_eq!(classify(&named(name)), None, "{name}");
        }
    }

    #[test]
    fn structure_asks_with_no_word_at_all() {
        let target = |change: fn(&mut Target)| {
            let mut target = named("Continue");
            change(&mut target);
            target
        };
        assert_eq!(classify(&target(|t| t.form_has_password = true)), Some(Reason::SignIn));
        assert_eq!(classify(&target(|t| t.form_has_card = true)), Some(Reason::Pay));
        assert_eq!(classify(&target(|t| t.input_type = "file".into())), Some(Reason::Upload));
        assert_eq!(classify(&target(|t| t.cross_origin_post = true)), Some(Reason::Send));
    }

    /// Owner 2026-11-29: the person's tabs ask nothing for being used,
    /// whatever "Your own tabs" said before; the always-ask kinds still ask.
    #[test]
    fn using_the_persons_tab_asks_nothing_but_the_always_ask_kinds_do() {
        use baaz_core::browser_prefs::agents::{AgentsPrefs, YourTabs};
        for tabs in [YourTabs::Yes, YourTabs::ReadOnly] {
            let prefs = AgentsPrefs { your_tabs: tabs, ..AgentsPrefs::default() };
            assert_eq!(decide(&prefs, "shop.example", false, Action::Page(None)), Decision::Go);
            assert_eq!(decide(&prefs, "other.example", false, Action::Open), Decision::Go);
            assert_eq!(decide(&prefs, "shop.example", false, Action::Page(Some(Reason::Send))), Decision::Ask(Reason::Send));
        }
    }

    #[test]
    fn site_rules_and_ask_mode_cover_opening_pages_too() {
        use baaz_core::browser_prefs::agents::{ActMode, AgentsPrefs, SiteRule};
        let mut prefs = AgentsPrefs::default();
        prefs.set_site("bank.example", Some(SiteRule::Never));
        prefs.set_site("docs.example", Some(SiteRule::Always));
        assert_eq!(decide(&prefs, "bank.example", false, Action::Open), Decision::Refuse);
        assert_eq!(decide(&prefs, "docs.example", false, Action::Page(Some(Reason::Pay))), Decision::Go);
        // Auto: opening a page in the agent's own tab goes on; Ask asks.
        assert_eq!(decide(&prefs, "news.example", false, Action::Open), Decision::Go);
        prefs.act = ActMode::Ask;
        assert_eq!(decide(&prefs, "news.example", false, Action::Open), Decision::Ask(Reason::Open));
        // This machine's own pages are the person's dev work: never asked.
        assert_eq!(decide(&prefs, "localhost:5173", true, Action::Open), Decision::Go);
        // The always-ask kinds still ask once the tab is allowed.
        prefs.act = ActMode::Auto;
        assert_eq!(decide(&prefs, "shop.example", false, Action::Page(Some(Reason::Pay))), Decision::Ask(Reason::Pay));
    }

    #[test]
    fn only_this_machine_counts_as_local() {
        for url in ["http://localhost:5173/", "http://127.0.0.1:8080/x", "file:///tmp/a.html", "https://app.localhost/", "http://shop.test/"] {
            assert!(is_local(url), "{url}");
        }
        for url in ["https://localhost.evil.com/", "https://example.com/localhost", "about:blank"] {
            assert!(!is_local(url), "{url}");
        }
    }

    #[test]
    fn the_inspector_answer_reads_back_and_falls_back_to_the_snapshot() {
        let value = json!({"name":"  ","form_has_card":true,"input_type":"submit"});
        let target = target_from(&value, "Continue");
        assert_eq!(target.name, "Continue");
        assert!(target.form_has_card);
        assert_eq!(classify(&target), Some(Reason::Pay));
    }
}
