//! Which apps an agent may touch, and how far.
//!
//! Two layers. A **tier** says what a granted app allows: `read` (browsers:
//! read and screenshot only), `click` (terminals and IDEs: left click and
//! scroll only), `full` (everything else). A **hard refusal** is an `Err`
//! that no card can lift: Baaz itself, the system's security and settings
//! surfaces, password managers, secure text fields, quit/switch/lock key
//! chords and menu items. Callers check the app first ([`check_app`]), then
//! each step ([`check_step`]).

use crate::tools::{Step, StepAction};

/// What a granted app allows an agent to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    /// Read and screenshot only (browsers: Baaz has its own).
    Read,
    /// Left click and scroll only (terminals and IDEs: Baaz has terminal tools).
    Click,
    /// Every step.
    Full,
    /// Never: a hard refusal.
    Refused,
}

/// Why a call was refused. `Hard` refusals no card can lift; `Tier` ones are
/// what the app's tier does not allow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    Hard(String),
    Tier(String),
}

impl Refusal {
    /// The sentence the agent reads.
    pub fn message(&self) -> &str {
        match self {
            Refusal::Hard(m) | Refusal::Tier(m) => m,
        }
    }
}

/// What the caller knows about the app a call targets.
#[derive(Clone, Debug, Default)]
pub struct AppFacts<'a> {
    pub bundle_id: &'a str,
    pub pid: i32,
    /// The app's `CFBundleURLTypes` claim `http` (it is a browser).
    pub claims_http: bool,
    /// The pid owns a system security prompt right now.
    pub security_prompt: bool,
}

/// Browsers: read and screenshot only. Entries ending in `*` are prefixes.
const READ_TIER: &[&str] = &[
    "com.apple.safari",
    "com.apple.safaritechnologypreview",
    "com.google.chrome*",
    "org.mozilla.firefox*",
    "company.thebrowser.*",
    "com.microsoft.edgemac*",
    "com.brave.browser*",
];

/// Terminals and editors: left click and scroll only (typing there runs
/// commands or writes code; the terminal tools do that, in the open).
const CLICK_TIER: &[&str] = &[
    // Terminals.
    "com.apple.terminal",
    "com.googlecode.iterm2",
    "com.mitchellh.ghostty",
    "dev.warp.*",
    "net.kovidgoyal.kitty",
    "org.alacritty",
    "io.alacritty",
    "com.github.wez.wezterm",
    "co.zeit.hyper",
    "org.tabby",
    "com.raphaelamorim.rio",
    "dev.commandline.waveterm",
    "com.termius*",
    // Editors and IDEs.
    "com.microsoft.vscode*",
    "com.vscodium*",
    "com.todesktop.*",
    "com.exafunction.windsurf",
    "dev.zed.zed*",
    "com.apple.dt.xcode",
    "com.jetbrains.*",
    "com.google.android.studio*",
    "com.sublimetext.*",
    "com.sublimehq.*",
    "com.panic.nova",
    "com.barebones.bbedit",
    "com.barebones.textwrangler",
    "com.macromates.textmate*",
    "com.coteditor.coteditor",
    "org.gnu.emacs",
    "org.vim.macvim",
    "com.neovide.neovide",
];

/// Never driven or read: the login and security agents, notifications,
/// System Settings, the keychain, password managers, and what runs scripts
/// or anything by name (script editors, automation, launchers).
const REFUSED_APPS: &[&str] = &[
    "com.apple.loginwindow",
    "com.apple.securityagent",
    "com.apple.coreautha",
    "com.apple.usernotificationcenter",
    "com.apple.notificationcenterui",
    "com.apple.systempreferences*",
    "com.apple.settings*",
    "com.apple.keychainaccess",
    // Password managers.
    "com.apple.passwords*",
    "com.1password.*",
    "com.agilebits.*",
    "com.bitwarden.*",
    "com.lastpass.*",
    "com.dashlane.*",
    "com.callpod.*",
    "com.keepersecurity.*",
    "org.keepassxc.*",
    "me.proton.pass*",
    "ch.protonmail.pass*",
    "in.sinew.*",
    "com.markmcguill.strongbox*",
    "com.hicknhacksoftware.macpass",
    // What runs scripts, workflows, installers and macros.
    "com.apple.scripteditor*",
    "com.apple.automator*",
    "com.apple.shortcuts*",
    "com.latenightsw.scriptdebugger*",
    "com.apple.installer",
    "com.stairways.keyboardmaestro*",
    "org.hammerspoon.hammerspoon",
    "com.hegenberg.bettertouchtool*",
    // The Dock: one click starts any app in it or in its folders.
    "com.apple.dock",
    // Launchers: they open or run anything by name.
    "com.apple.spotlight",
    "com.raycast.*",
    "com.runningwithcrayons.alfred*",
    "at.obdev.launchbar",
];

/// Every Baaz build is refused (owner default for v1) except the fixture,
/// which is the app the desktop tools are tested against.
const BAAZ_PREFIX: &str = "sh.baaz.";
const FIXTURE: &str = "sh.baaz.fixture";

fn listed(table: &[&str], bundle: &str) -> bool {
    table.iter().any(|entry| match entry.strip_suffix('*') {
        Some(prefix) => bundle.starts_with(prefix),
        None => bundle == *entry,
    })
}

/// The tier of an app by its bundle id alone (compared without case, as
/// Launch Services does).
pub fn tier_of(bundle_id: &str) -> Tier {
    let bundle = bundle_id.to_ascii_lowercase();
    if listed(REFUSED_APPS, &bundle) || (bundle.starts_with(BAAZ_PREFIX) && bundle != FIXTURE) {
        Tier::Refused
    } else if listed(READ_TIER, &bundle) {
        Tier::Read
    } else if listed(CLICK_TIER, &bundle) {
        Tier::Click
    } else {
        Tier::Full
    }
}

/// The app's tier, or the hard refusal that keeps it out. `baaz_pids` are
/// Baaz's own pid and its descendants.
pub fn check_app(app: &AppFacts, baaz_pids: &[i32]) -> Result<Tier, Refusal> {
    let bundle = app.bundle_id.to_ascii_lowercase();
    if baaz_pids.contains(&app.pid) || (bundle.starts_with(BAAZ_PREFIX) && bundle != FIXTURE) {
        return Err(Refusal::Hard("Baaz cannot drive or read its own windows.".into()));
    }
    if app.security_prompt {
        return Err(Refusal::Hard("This app is showing a system security prompt; only the person can answer it.".into()));
    }
    match tier_of(app.bundle_id) {
        Tier::Refused => Err(Refusal::Hard(format!(
            "{} is a system security, settings, password, scripting or launcher app; desktop tools never touch it.",
            app.bundle_id
        ))),
        Tier::Full if app.claims_http => Ok(Tier::Read),
        tier => Ok(tier),
    }
}

/// What the caller knows when one step is about to run.
#[derive(Clone, Copy, Debug)]
pub struct StepContext<'a> {
    pub tier: Tier,
    /// The person allowed this app to be brought to the front.
    pub foreground_granted: bool,
    /// The accessibility role (or subrole) of the step's target, when known.
    /// For `type` with no ref of its own, the caller passes the role of the
    /// element an earlier step in the same act targeted.
    pub target_role: Option<&'a str>,
    /// The target's title, when known (a menu item clicked by ref).
    pub target_title: Option<&'a str>,
}

/// `Ok` when the step may run on this app.
pub fn check_step(ctx: &StepContext, step: &Step) -> Result<(), Refusal> {
    match ctx.tier {
        Tier::Refused => return Err(Refusal::Hard("Desktop tools never touch this app.".into())),
        Tier::Read => {
            return Err(Refusal::Tier("This is a browser: read it or take a screenshot, and use Baaz's browser to act on pages.".into()))
        }
        Tier::Click => {
            let plain = matches!(step.action, StepAction::Click | StepAction::DoubleClick) && step.keys.is_none();
            if !(plain || matches!(step.action, StepAction::Scroll | StepAction::Wait)) {
                return Err(Refusal::Tier(
                    "This is a terminal or an editor: only clicks and scrolling here; use the terminal tools to type or run commands.".into(),
                ));
            }
        }
        Tier::Full => {}
    }
    let typing = matches!(step.action, StepAction::Type | StepAction::SetValue);
    if typing {
        // Typing must land in a field whose role is known, or a password
        // field could be reached by a point or by focus alone.
        match ctx.target_role {
            None => {
                return Err(Refusal::Hard(
                    "Type into a field named by a ref (from desktop_read), or click it by ref in an earlier step of the same act.".into(),
                ))
            }
            Some(role) if role.eq_ignore_ascii_case("AXSecureTextField") => {
                return Err(Refusal::Hard("That is a password field; desktop tools never type into one.".into()))
            }
            Some(_) => {}
        }
    }
    let menu_item = ctx.target_role.is_some_and(|role| role.eq_ignore_ascii_case("AXMenuItem") || role.eq_ignore_ascii_case("AXMenuBarItem"));
    if menu_item && ctx.target_title.is_some_and(refused_menu_title) {
        let title = ctx.target_title.unwrap_or_default();
        return Err(Refusal::Hard(format!("The menu item \"{title}\" quits, logs out, locks or powers off; desktop tools never choose it.")));
    }
    if step.action == StepAction::Key {
        if let Some(chord) = step.keys.as_deref() {
            check_chord(chord, ctx.foreground_granted)?;
        }
    }
    let button = ctx.target_role.is_some_and(|role| role.eq_ignore_ascii_case("AXButton"));
    if (menu_item || button) && ctx.target_title.is_some_and(pastes) {
        return Err(Refusal::Hard(PASTE.into()));
    }
    if step.action == StepAction::Menu {
        if let Some(title) = step.menu.as_ref().and_then(|path| path.last()) {
            if pastes(title) {
                return Err(Refusal::Hard(PASTE.into()));
            }
            if refused_menu_title(title) {
                return Err(Refusal::Hard(format!("The menu item \"{title}\" quits, logs out, locks or powers off; desktop tools never choose it.")));
            }
        }
    }
    Ok(())
}

/// A chord as its sorted modifiers and its one key, spelled the way the
/// driver reads key names: lower case, and in names of two or more
/// characters spaces, `_` and `-` dropped (`Page_Down` is `pagedown`, `s_pace`
/// is `space`). Aliases fold (`command`/`meta`/`super`/`win` are `cmd`,
/// `alt`/`option` are `opt`, `escape` is `esc`). A chord with two keys is
/// refused: the driver would press only the last one.
pub fn chord_parts(chord: &str) -> Result<(Vec<&'static str>, String), Refusal> {
    let mut mods = Vec::new();
    let mut keys: Vec<String> = Vec::new();
    for raw in chord.split('+') {
        let lower = raw.trim().to_lowercase();
        let part = if lower.chars().count() < 2 {
            lower
        } else {
            lower.chars().filter(|c| !matches!(c, ' ' | '_' | '-')).collect()
        };
        match part.as_str() {
            "" => {}
            "cmd" | "command" | "meta" | "super" | "win" | "windows" | "\u{2318}" => mods.push("cmd"),
            "opt" | "option" | "alt" | "\u{2325}" => mods.push("opt"),
            "ctrl" | "control" | "ctl" | "\u{2303}" => mods.push("ctrl"),
            "shift" | "\u{21e7}" => mods.push("shift"),
            "fn" => mods.push("fn"),
            "escape" => keys.push("esc".into()),
            "spacebar" => keys.push("space".into()),
            other => keys.push(other.to_owned()),
        }
    }
    if keys.len() > 1 {
        return Err(Refusal::Hard(format!("`{chord}` names more than one key; press one chord per step.")));
    }
    mods.sort_unstable();
    mods.dedup();
    Ok((mods, keys.pop().unwrap_or_default()))
}

/// Chords that quit, switch apps, open Spotlight or force-quit, as sorted
/// modifiers and key. Any chord on the power or eject key is refused too.
const REFUSED_CHORDS: &[(&[&str], &str)] = &[
    (&["cmd"], "q"),
    (&["cmd", "opt"], "q"),
    (&["cmd", "shift"], "q"),
    (&["cmd", "ctrl"], "q"),
    (&["cmd", "opt", "shift"], "q"),
    (&["cmd", "opt"], "esc"),
    (&["cmd"], "tab"),
    (&["cmd", "shift"], "tab"),
    (&["cmd"], "space"),
    (&["cmd", "opt"], "space"),
    (&["ctrl"], "space"),
];

fn check_chord(chord: &str, foreground_granted: bool) -> Result<(), Refusal> {
    let (mods, key) = chord_parts(chord)?;
    if matches!(key.as_str(), "power" | "eject") {
        return Err(Refusal::Hard("Desktop tools never press the power or eject key.".into()));
    }
    if REFUSED_CHORDS.iter().any(|(m, k)| *m == mods.as_slice() && *k == key) {
        return Err(Refusal::Hard(format!("{chord} quits or switches apps; desktop tools never press it.")));
    }
    if mods.contains(&"cmd") && key == "v" {
        return Err(Refusal::Hard(PASTE.into()));
    }
    if mods == ["cmd", "ctrl"] && key == "f" && !foreground_granted {
        return Err(Refusal::Hard("Full screen takes over the person's screen; it needs the bring-to-front permission first.".into()));
    }
    Ok(())
}

/// Menu titles refused by their first words (English titles in v1):
/// `Quit Baaz Fixture`, `Log Out Someone…`, `Restart…`.
const REFUSED_MENU_TITLES: &[&str] = &["quit", "force quit", "log out", "lock screen", "restart", "shut down", "sleep"];

/// Why a paste is refused: the clipboard is the person's (a password they
/// copied, say), and a field the agent can read back would hand it over.
pub const PASTE: &str = "Pasting puts the person's clipboard into the app; desktop tools never paste. Type the text instead.";

/// Paste menu items in the languages of the shared word lists.
const PASTE_TITLES: &[&str] = &["paste", "coller", "einsetzen", "einfügen", "pegar", "incolla", "colar", "चिपकाएं"];

/// Whether a menu item's title pastes ("Paste", "Paste and Match Style").
pub fn pastes(title: &str) -> bool {
    let title = title.trim().to_lowercase();
    PASTE_TITLES.iter().any(|paste| title == *paste || title.strip_prefix(paste).is_some_and(|rest| rest.starts_with(' ')))
}

/// The checks a step gets against where keys land right now ([`Keyboard`](crate::backend::Keyboard),
/// read just before it runs): no typed text and no character key into a
/// password field, whatever the step named before.
pub fn check_keyboard(keyboard: &crate::backend::Keyboard, step: &Step, named_role: Option<&str>) -> Result<(), Refusal> {
    const SECURE: &str = "That is a password field; desktop tools never type into one.";
    const TEXT_ROLES: &[&str] = &["AXTextField", "AXTextArea", "AXComboBox", "AXSearchField"];
    match step.action {
        // Typing with a ref clicks that element, then types where the focus
        // lands with no read between: only a text field keeps it. A button
        // may move the focus anywhere (a password field among them), so
        // typing with one is refused.
        StepAction::Type if step.target.is_some() && named_role.is_some_and(|role| !TEXT_ROLES.iter().any(|t| role.eq_ignore_ascii_case(t))) => Err(Refusal::Hard(format!(
            "type with a ref needs a text field, and that is a {}: click it by ref, then type without a ref in the same act.",
            named_role.unwrap_or_default()
        ))),
        // Without a ref, the text goes to the focus as read just before the
        // step, whatever an earlier step named.
        StepAction::Type if step.target.is_none() && keyboard.secure() => Err(Refusal::Hard(SECURE.into())),
        StepAction::Key if keyboard.secure() => {
            let (mods, key) = chord_parts(step.keys.as_deref().unwrap_or_default())?;
            let character = key.chars().count() == 1 || key == "space";
            if character && !mods.iter().any(|m| matches!(*m, "cmd" | "ctrl")) {
                Err(Refusal::Hard(SECURE.into()))
            } else {
                Ok(())
            }
        }
        _ => Ok(()),
    }
}

fn refused_menu_title(title: &str) -> bool {
    let title = title.trim().trim_end_matches(['…', '.']).trim().to_lowercase();
    REFUSED_MENU_TITLES.iter().any(|refused| {
        title == *refused || title.strip_prefix(refused).is_some_and(|rest| rest.starts_with(' '))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(action: StepAction) -> Step {
        Step { action, ..Step::default() }
    }

    fn keys(chord: &str) -> Step {
        Step { action: StepAction::Key, keys: Some(chord.into()), ..Step::default() }
    }

    fn menu(path: &[&str]) -> Step {
        Step { action: StepAction::Menu, menu: Some(path.iter().map(|s| s.to_string()).collect()), ..Step::default() }
    }

    fn full() -> StepContext<'static> {
        StepContext { tier: Tier::Full, foreground_granted: false, target_role: None, target_title: None }
    }

    fn app(bundle_id: &str) -> AppFacts<'_> {
        AppFacts { bundle_id, pid: 4242, ..AppFacts::default() }
    }

    #[test]
    fn tier_of_names_browsers_terminals_and_the_rest() {
        let table = [
            ("com.apple.Safari", Tier::Read),
            ("com.google.Chrome", Tier::Read),
            ("com.google.Chrome.canary", Tier::Read),
            ("org.mozilla.firefox", Tier::Read),
            ("company.thebrowser.Browser", Tier::Read),
            ("com.microsoft.edgemac", Tier::Read),
            ("com.brave.Browser", Tier::Read),
            ("com.apple.Terminal", Tier::Click),
            ("com.googlecode.iterm2", Tier::Click),
            ("com.mitchellh.ghostty", Tier::Click),
            ("dev.warp.Warp-Stable", Tier::Click),
            ("com.microsoft.VSCode", Tier::Click),
            ("com.todesktop.230313mzl4w4u92", Tier::Click),
            ("dev.zed.Zed", Tier::Click),
            ("dev.zed.Zed-Preview", Tier::Click),
            ("com.apple.dt.Xcode", Tier::Click),
            ("com.jetbrains.intellij", Tier::Click),
            ("net.kovidgoyal.kitty", Tier::Click),
            ("org.alacritty", Tier::Click),
            ("com.github.wez.wezterm", Tier::Click),
            ("co.zeit.hyper", Tier::Click),
            ("com.sublimetext.4", Tier::Click),
            ("com.panic.Nova", Tier::Click),
            ("com.barebones.bbedit", Tier::Click),
            ("com.google.android.studio", Tier::Click),
            ("com.exafunction.windsurf", Tier::Click),
            ("com.macromates.TextMate", Tier::Click),
            ("org.gnu.Emacs", Tier::Click),
            ("org.vim.MacVim", Tier::Click),
            ("sh.baaz.fixture", Tier::Full),
            ("com.apple.TextEdit", Tier::Full),
            ("com.example.MyApp", Tier::Full),
            // Bundle ids compare without case, as Launch Services does.
            ("COM.APPLE.SAFARI", Tier::Read),
        ];
        for (bundle, want) in table {
            assert_eq!(tier_of(bundle), want, "{bundle}");
        }
    }

    #[test]
    fn an_app_that_claims_http_is_a_browser() {
        let facts = AppFacts { bundle_id: "com.example.NewBrowser", claims_http: true, ..AppFacts::default() };
        assert_eq!(check_app(&facts, &[]), Ok(Tier::Read));
    }

    #[test]
    fn system_security_surfaces_are_refused() {
        for bundle in [
            "com.apple.loginwindow",
            "com.apple.SecurityAgent",
            "com.apple.coreautha",
            "com.apple.UserNotificationCenter",
            "com.apple.systempreferences",
            "com.apple.keychainaccess",
            "com.apple.Passwords",
            "com.1password.1password",
            "com.agilebits.onepassword7",
            "com.bitwarden.desktop",
            "com.apple.notificationcenterui",
            "com.lastpass.LastPass",
            "com.dashlane.dashlanephonefinal",
            "com.callpod.keepermac.lite",
            "com.keepersecurity.passwordmanager",
            "org.keepassxc.keepassxc",
            "me.proton.pass.electron",
            "in.sinew.Enpass-Desktop",
            "com.apple.ScriptEditor2",
            "com.apple.Automator",
            "com.apple.shortcuts",
            "com.apple.Spotlight",
            "com.raycast.macos",
            "com.runningwithcrayons.Alfred",
            "at.obdev.LaunchBar",
            "com.markmcguill.strongbox.mac",
            "com.hicknhacksoftware.MacPass",
            "com.stairways.keyboardmaestro.editor",
            "com.stairways.keyboardmaestro.engine",
            "org.hammerspoon.Hammerspoon",
            "com.latenightsw.ScriptDebugger8",
            "com.apple.installer",
            "com.hegenberg.BetterTouchTool",
            "com.apple.dock",
        ] {
            assert!(matches!(check_app(&app(bundle), &[]), Err(Refusal::Hard(_))), "{bundle}");
            assert_eq!(tier_of(bundle), Tier::Refused, "{bundle}");
        }
    }

    #[test]
    fn baaz_itself_is_refused_by_bundle_and_by_pid() {
        for bundle in ["sh.baaz.app", "sh.baaz.check", "sh.baaz.anything"] {
            assert!(matches!(check_app(&app(bundle), &[]), Err(Refusal::Hard(_))), "{bundle}");
        }
        // The test fixture is the one sh.baaz.* app that may be driven.
        assert_eq!(check_app(&app("sh.baaz.fixture"), &[]), Ok(Tier::Full));
        // Baaz's own pid and its CEF helpers, whatever their bundle id says.
        let helper = AppFacts { bundle_id: "org.chromium.helper", pid: 77, ..AppFacts::default() };
        assert!(matches!(check_app(&helper, &[10, 77]), Err(Refusal::Hard(_))));
    }

    #[test]
    fn a_pid_showing_a_security_prompt_is_refused() {
        let facts = AppFacts { bundle_id: "com.example.MyApp", security_prompt: true, ..AppFacts::default() };
        assert!(matches!(check_app(&facts, &[]), Err(Refusal::Hard(_))));
    }

    #[test]
    fn a_secure_field_takes_no_typing() {
        let ctx = StepContext { target_role: Some("AXSecureTextField"), ..full() };
        assert!(matches!(check_step(&ctx, &step(StepAction::Type)), Err(Refusal::Hard(_))));
        assert!(matches!(check_step(&ctx, &step(StepAction::SetValue)), Err(Refusal::Hard(_))));
        // Clicking into it is not typing.
        assert_eq!(check_step(&ctx, &step(StepAction::Click)), Ok(()));
    }

    #[test]
    fn quit_switch_and_power_chords_are_refused() {
        for chord in [
            "cmd+q", "Cmd+Q", "command+q", "cmd+opt+q", "cmd+alt+q", "shift+cmd+q", "ctrl+cmd+q", "cmd+opt+esc",
            "cmd+option+escape", "cmd+tab", "cmd+shift+tab", "cmd+space", "ctrl+eject", "ctrl+cmd+power", "power",
        ] {
            assert!(matches!(check_step(&full(), &keys(chord)), Err(Refusal::Hard(_))), "{chord}");
        }
        for chord in ["cmd+s", "cmd+a", "q", "shift+q", "ctrl+q", "tab", "space"] {
            assert_eq!(check_step(&full(), &keys(chord)), Ok(()), "{chord}");
        }
    }

    #[test]
    fn typing_needs_a_field_whose_role_is_known() {
        // No ref and no earlier target: focus alone could be a password field.
        assert!(matches!(check_step(&full(), &step(StepAction::Type)), Err(Refusal::Hard(_))));
        let at_point = Step { action: StepAction::Type, x: Some(10.0), y: Some(10.0), ..Step::default() };
        assert!(matches!(check_step(&full(), &at_point), Err(Refusal::Hard(_))));
        let field = StepContext { target_role: Some("AXTextField"), ..full() };
        assert_eq!(check_step(&field, &step(StepAction::Type)), Ok(()));
        assert_eq!(check_step(&field, &step(StepAction::SetValue)), Ok(()));
    }

    #[test]
    fn refused_chords_cannot_be_respelled() {
        // The driver drops spaces, `_` and `-` from key names, reads `win` as
        // cmd and presses only the last key of a chord.
        for chord in [
            "cmd+q+win", "win+q", "cmd+s_pace", "cmd+t-a-b", "cmd+opt+e-s-c", "CMD + Q", "cmd+SPACE BAR", "super+q",
            "cmd+spacebar", "c_m_d+q", "cmd+a+q", "\u{2318}+q",
        ] {
            assert!(matches!(check_step(&full(), &keys(chord)), Err(Refusal::Hard(_))), "{chord}");
        }
        assert_eq!(chord_parts("Page_Down").map(|(m, k)| (m.len(), k)), Ok((0, "pagedown".to_owned())));
        assert_eq!(chord_parts("cmd+-"), Ok((vec!["cmd"], "-".to_owned())));
    }

    #[test]
    fn a_quit_menu_item_is_refused_when_clicked_by_ref() {
        for role in ["AXMenuItem", "AXMenuBarItem"] {
            let ctx = StepContext { target_role: Some(role), target_title: Some("Quit Baaz Fixture"), ..full() };
            assert!(matches!(check_step(&ctx, &step(StepAction::Click)), Err(Refusal::Hard(_))), "{role}");
        }
        let save = StepContext { target_role: Some("AXMenuItem"), target_title: Some("Save"), ..full() };
        assert_eq!(check_step(&save, &step(StepAction::Click)), Ok(()));
        let button = StepContext { target_role: Some("AXButton"), target_title: Some("Quit"), ..full() };
        assert_eq!(check_step(&button, &step(StepAction::Click)), Ok(()));
    }

    #[test]
    fn full_screen_needs_the_foreground_grant() {
        assert!(check_step(&full(), &keys("ctrl+cmd+f")).is_err());
        let granted = StepContext { foreground_granted: true, ..full() };
        assert_eq!(check_step(&granted, &keys("ctrl+cmd+f")), Ok(()));
        // The grant lifts nothing else.
        assert!(check_step(&granted, &keys("cmd+q")).is_err());
    }

    #[test]
    fn quit_logout_and_power_menu_items_are_refused_by_title() {
        for path in [
            &["Baaz Fixture", "Quit Baaz Fixture"][..],
            &["File", "Quit"],
            &["Apple", "Log Out Someone…"],
            &["Apple", "Lock Screen"],
            &["Apple", "Restart…"],
            &["Apple", "Shut Down..."],
            &["Apple", "Sleep"],
            &["Apple", "Force Quit…"],
        ] {
            assert!(matches!(check_step(&full(), &menu(path)), Err(Refusal::Hard(_))), "{path:?}");
        }
        for path in [&["Colour", "Blue"][..], &["File", "Save"], &["Edit", "Quite Long Item"], &["View", "Sleepy"]] {
            assert_eq!(check_step(&full(), &menu(path)), Ok(()), "{path:?}");
        }
    }

    #[test]
    fn the_read_tier_acts_on_nothing() {
        let ctx = StepContext { tier: Tier::Read, ..full() };
        for action in [StepAction::Click, StepAction::Scroll, StepAction::Type, StepAction::Wait] {
            let refusal = check_step(&ctx, &step(action)).expect_err("read tier");
            assert!(matches!(refusal, Refusal::Tier(_)));
            assert!(refusal.message().contains("browser"), "{}", refusal.message());
        }
    }

    #[test]
    fn the_click_tier_clicks_and_scrolls_only() {
        let ctx = StepContext { tier: Tier::Click, ..full() };
        for action in [StepAction::Click, StepAction::DoubleClick, StepAction::Scroll, StepAction::Wait] {
            assert_eq!(check_step(&ctx, &step(action)), Ok(()), "{action:?}");
        }
        for action in [StepAction::Type, StepAction::Key, StepAction::SetValue, StepAction::RightClick, StepAction::Menu] {
            let refusal = check_step(&ctx, &step(action)).expect_err("click tier");
            assert!(matches!(refusal, Refusal::Tier(_)), "{action:?}");
            assert!(refusal.message().contains("terminal"), "{}", refusal.message());
        }
        // A click with modifier keys held is not a plain left click.
        let modified = Step { action: StepAction::Click, keys: Some("cmd".into()), ..Step::default() };
        assert!(matches!(check_step(&ctx, &modified), Err(Refusal::Tier(_))));
    }

    #[test]
    fn a_refused_app_runs_no_step() {
        let ctx = StepContext { tier: Tier::Refused, ..full() };
        assert!(matches!(check_step(&ctx, &step(StepAction::Wait)), Err(Refusal::Hard(_))));
    }

    #[test]
    fn paste_is_refused_by_key_menu_or_button() {
        let chord = |keys: &str| Step { keys: Some(keys.into()), ..step(StepAction::Key) };
        for keys in ["cmd+v", "Command+Shift+V", "cmd+opt+shift+v"] {
            assert_eq!(check_step(&full(), &chord(keys)), Err(Refusal::Hard(PASTE.into())), "{keys}");
        }
        assert_eq!(check_step(&full(), &chord("v")), Ok(()), "a plain v types a letter");
        for path in [["Edit", "Paste"], ["Edit", "Paste and Match Style"], ["Bearbeiten", "Einsetzen"]] {
            let menu = Step { menu: Some(path.iter().map(|p| p.to_string()).collect()), ..step(StepAction::Menu) };
            assert_eq!(check_step(&full(), &menu), Err(Refusal::Hard(PASTE.into())), "{path:?}");
        }
        for role in ["AXMenuItem", "AXButton"] {
            let ctx = StepContext { target_role: Some(role), target_title: Some("Paste"), ..full() };
            assert_eq!(check_step(&ctx, &step(StepAction::Click)), Err(Refusal::Hard(PASTE.into())), "{role}");
        }
        let pasteboard = StepContext { target_role: Some("AXButton"), target_title: Some("Pasteboard settings"), ..full() };
        assert_eq!(check_step(&pasteboard, &step(StepAction::Click)), Ok(()));
    }

    #[test]
    fn keys_into_a_password_field_with_focus_now_are_refused() {
        use crate::backend::Keyboard;
        let secure = Keyboard { role: Some("AXTextField".into()), subrole: Some("AXSecureTextField".into()), title: None, default_button: None };
        let plain = Keyboard { role: Some("AXTextField".into()), ..Keyboard::default() };
        let key = |keys: &str| Step { keys: Some(keys.into()), ..step(StepAction::Key) };
        let typed = Step { text: Some("hunter2".into()), ..step(StepAction::Type) };
        for refused in [key("a"), key("shift+a"), key("space"), key("opt+3"), typed.clone()] {
            assert!(check_keyboard(&secure, &refused, None).is_err(), "{refused:?}");
            assert_eq!(check_keyboard(&plain, &refused, None), Ok(()), "{refused:?}");
        }
        // Moving or leaving the field is not typing into it.
        for allowed in [key("tab"), key("return"), key("esc"), key("cmd+a"), key("left")] {
            assert_eq!(check_keyboard(&secure, &allowed, None), Ok(()), "{allowed:?}");
        }
        // Typing with a ref goes to that field, checked by role: a text
        // field passes whatever has focus now; a button (which may move the
        // focus to a password field) is refused.
        let into = |target: &str| Step { target: Some(target.into()), ..typed.clone() };
        assert_eq!(check_keyboard(&secure, &into("s1:3"), Some("AXTextField")), Ok(()));
        assert!(check_keyboard(&plain, &into("s1:9"), Some("AXButton")).is_err());
        // Without a ref the focus now decides, even after an earlier step
        // named something.
        assert!(check_keyboard(&secure, &typed, Some("AXTextField")).is_err());
        assert_eq!(check_keyboard(&plain, &typed, Some("AXButton")), Ok(()));
    }
}
