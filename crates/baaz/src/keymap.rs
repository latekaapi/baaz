//! Baaz's own keymap, as one table, plus the user file laid over it.
//!
//! Every shortcut the app binds lives in [`KEYMAP`]: the action's name, the
//! keystroke, the context it matches in, and — for the Settings UI a later
//! stage will build — the category and human label each binding belongs
//! beside, not in a second list that drifts. [`build_bindings`] turns the
//! table into the defaults [`load`] lays the user file over, and
//! [`crate::app::bind_keys`] installs what `load` returns, so there is
//! exactly one place that says what the app's shortcuts are.
//!
//! # The user file
//!
//! `~/Library/Application Support/baaz/keymap.json` ([`path`]), beside
//! `layout.json`, in Zed's shape: an array of `{context, bindings}` blocks,
//! where `bindings` maps a keystroke to an action name and `null` unbinds:
//!
//! ```json
//! [
//!   { "context": "AuiRoot", "bindings": { "cmd-t": "NewSession" } },
//!   { "context": null, "bindings": { "cmd-,": null } }
//! ]
//! ```
//!
//! A `null` (or missing, or empty) context is the global one, matching
//! [`KEYMAP`] rows with `context: None`. Any other context must name one of
//! the table's own contexts exactly — the tree is small on purpose
//! (docs/16-keymap.md §3.3) and a context that matches nothing would fail
//! silently, so it warns instead.
//!
//! [`load`] installs the defaults first and the accepted user bindings
//! second, so the user wins by gpui's existing depth-then-order rule. There
//! is deliberately no other override mechanism: the file is the source of
//! truth and the Settings Shortcuts section writes to it through
//! [`set_binding`] and [`clear_binding`], never to a second store.
//!
//! # Load-time validation
//!
//! A hand-edited file must never stop the app, and a keymap whose failure is
//! invisible is worse than one that refuses (docs/16-keymap.md §3.2). Every
//! refused entry leaves the default installed. [`crate::app::bind_keys`]
//! logs the warnings and returns them for the window's toast.
//!
//! * unknown action → warn, keep the default;
//! * invalid context (not one of the table's) or unparseable keystroke → warn;
//! * duplicate `(keystroke, context)` in the user file → warn, keep the first;
//! * [`RESERVED`] keystroke → warn, keep the default. This is the guarantee
//!   the reserved list exists for: it refuses at load, not only in the
//!   Settings UI, so a hand-edited file cannot rebind ⌘Q.
//!
//! A missing file loads silently. A malformed file is renamed beside the
//! original path and the window names that copy. The built-in bindings
//! apply until a valid file replaces it. Under `BAAZ_DETERMINISTIC=1`
//! the user file is ignored entirely, exactly as `layout::read` returns the
//! defaults, so a personal keymap cannot move the Shortcuts capture.
//!
//! The terminal dock's grid runs under `BaazTerminal` (see
//! [`crate::app::TERMINAL_CONTEXT`]): every key reaches the pty except ⌃`,
//! ⌘K, ⌘B, ⌘W, ⌘Q and ⌘N (bound at the root, above the grid) and ⌘C with a
//! selection (which the grid copies itself). The `NoAction` rows below keep
//! the composer's Enter, paste and history keys — and the turn's ⌃C — from
//! firing while the dock holds the keyboard: `BaazTerminal` hangs deeper in
//! the tree than they do, so it wins, and `NoAction` consumes the keystroke
//! without an action, which hands it to the grid's own key handler.

/// One row of the keymap: everything a shortcut is, in one place.
pub(crate) struct KeymapEntry {
    /// The action's bare name, matched to its type in [`build_bindings`].
    pub(crate) action: &'static str,
    /// The keystroke, as [`gpui::KeyBinding::new`] parses it.
    pub(crate) keystroke: &'static str,
    /// The context the binding matches in; `None` matches anywhere.
    pub(crate) context: Option<&'static str>,
    /// The Settings grouping this shortcut lists under in the Shortcuts
    /// section. It lives here so the grouping cannot drift from the
    /// binding.
    pub(crate) category: &'static str,
    /// The human-readable name the Settings UI shows. Kept here, for the
    /// same reason as `category`.
    pub(crate) label: &'static str,
}

/// Every shortcut the app binds: (action, keystroke, context, category,
/// human label). The keystrokes and contexts are exactly the ones
/// `bind_keys` used to spell out one call at a time; only the shape changed.
pub(crate) const KEYMAP: &[KeymapEntry] = &[
    KeymapEntry { action: "SendTurn", keystroke: "enter", context: Some("BaazComposer && !menu && !field"), category: "composer", label: "Send turn" },
    KeymapEntry { action: "MenuConfirm", keystroke: "enter", context: Some("BaazComposer && menu"), category: "composer", label: "Confirm menu selection" },
    KeymapEntry { action: "ConfirmField", keystroke: "enter", context: Some("BaazComposer && field"), category: "composer", label: "Send card field" },
    KeymapEntry { action: "SteerTurn", keystroke: "cmd-enter", context: Some(crate::app::COMPOSER_CONTEXT), category: "composer", label: "Interject into running turn" },
    KeymapEntry { action: "MenuUp", keystroke: "up", context: Some("BaazComposer && menu"), category: "composer", label: "Menu selection up" },
    KeymapEntry { action: "MenuDown", keystroke: "down", context: Some("BaazComposer && menu"), category: "composer", label: "Menu selection down" },
    KeymapEntry { action: "MenuLeft", keystroke: "left", context: Some("BaazComposer && menu"), category: "composer", label: "Effort down" },
    KeymapEntry { action: "MenuRight", keystroke: "right", context: Some("BaazComposer && menu"), category: "composer", label: "Effort up" },
    KeymapEntry { action: "HistoryPrev", keystroke: "up", context: Some("BaazComposer && histup && !menu"), category: "composer", label: "Previous prompt" },
    KeymapEntry { action: "HistoryNext", keystroke: "down", context: Some("BaazComposer && histdown && !menu"), category: "composer", label: "Next prompt" },
    KeymapEntry { action: "SelectPrev", keystroke: "up", context: Some(crate::app::PALETTE_QUERY_CONTEXT), category: "palette", label: "Palette selection up from the query field" },
    KeymapEntry { action: "SelectNext", keystroke: "down", context: Some(crate::app::PALETTE_QUERY_CONTEXT), category: "palette", label: "Palette selection down from the query field" },
    KeymapEntry { action: "PasteMaybeImage", keystroke: "cmd-v", context: Some(crate::app::COMPOSER_CONTEXT), category: "composer", label: "Paste, or attach an image" },
    KeymapEntry { action: "AttachFile", keystroke: "cmd-u", context: Some(crate::app::COMPOSER_CONTEXT), category: "composer", label: "Attach a file or photo" },
    KeymapEntry { action: "TogglePlan", keystroke: "shift-tab", context: Some(crate::app::COMPOSER_CONTEXT), category: "composer", label: "Toggle plan mode" },
    KeymapEntry { action: "Interrupt", keystroke: "ctrl-c", context: Some(aui::keys::ROOT_CONTEXT), category: "turn", label: "Stop the running turn" },
    KeymapEntry { action: "NewSession", keystroke: "cmd-n", context: Some(aui::keys::ROOT_CONTEXT), category: "session", label: "New session" },
    KeymapEntry { action: "AddProject", keystroke: "cmd-shift-o", context: Some(aui::keys::ROOT_CONTEXT), category: "project", label: "Add project" },
    KeymapEntry { action: "OpenModelMenu", keystroke: "cmd-shift-m", context: Some(aui::keys::ROOT_CONTEXT), category: "picker", label: "Open model picker" },
    KeymapEntry { action: "OpenEffortMenu", keystroke: "ctrl-cmd-e", context: Some(aui::keys::ROOT_CONTEXT), category: "picker", label: "Open reasoning-effort picker" },
    KeymapEntry { action: "OpenModeMenu", keystroke: "cmd-shift-p", context: Some(aui::keys::ROOT_CONTEXT), category: "picker", label: "Open approval-mode picker" },
    KeymapEntry { action: "FocusSearch", keystroke: "cmd-shift-f", context: Some(aui::keys::ROOT_CONTEXT), category: "search", label: "Focus sidebar search" },
    KeymapEntry { action: "CloseWindow", keystroke: "cmd-w", context: Some(aui::keys::ROOT_CONTEXT), category: "window", label: "Close window" },
    KeymapEntry { action: "QuitApp", keystroke: "cmd-q", context: Some(aui::keys::ROOT_CONTEXT), category: "window", label: "Quit app" },
    KeymapEntry { action: "MinimizeWindow", keystroke: "cmd-m", context: Some(aui::keys::ROOT_CONTEXT), category: "window", label: "Minimize window" },
    KeymapEntry { action: "OpenSettings", keystroke: "cmd-,", context: None, category: "settings", label: "Open settings" },
    KeymapEntry { action: "ConfirmRename", keystroke: "enter", context: Some(crate::app::RENAME_CONTEXT), category: "sidebar", label: "Confirm rename" },
    KeymapEntry { action: "CopySelection", keystroke: "cmd-c", context: Some(crate::session::TRANSCRIPT_COPY_KEYS), category: "transcript", label: "Copy selection" },
    KeymapEntry { action: "JumpNextWaiting", keystroke: "cmd-shift-j", context: Some(aui::keys::ROOT_CONTEXT), category: "session", label: "Jump to the next session that needs you" },
    KeymapEntry { action: "ToggleTerminal", keystroke: "ctrl-`", context: Some(aui::keys::ROOT_CONTEXT), category: "terminal", label: "Toggle terminal" },
    KeymapEntry { action: "CommitMessage", keystroke: "cmd-enter", context: Some("CommitMessage"), category: "pane", label: "Commit from the message" },
    KeymapEntry { action: "RightBack", keystroke: "cmd-[", context: Some("RightPane"), category: "pane", label: "Back in the right pane" },
    KeymapEntry { action: "ShowRightChanges", keystroke: "cmd-shift-d", context: Some(aui::keys::ROOT_CONTEXT), category: "pane", label: "Show Changes in the right pane" },
    KeymapEntry { action: "ShowRightFiles", keystroke: "cmd-alt-e", context: Some(aui::keys::ROOT_CONTEXT), category: "pane", label: "Show Files in the right pane" },
    KeymapEntry { action: "ShowRightBrowser", keystroke: "cmd-shift-b", context: Some(aui::keys::ROOT_CONTEXT), category: "pane", label: "Show the Page in the right pane" },
    KeymapEntry { action: "ToggleAgentLine", keystroke: "cmd-j", context: Some(crate::app::BROWSE_CONTEXT), category: "pane", label: "Ask about this page (the agent card)" },
    KeymapEntry { action: "ToggleAgentCard", keystroke: "cmd-e", context: Some(crate::app::BROWSE_CONTEXT), category: "pane", label: "Open the agent card" },
    KeymapEntry { action: "ToggleAgentColumn", keystroke: "cmd-shift-e", context: Some(crate::app::BROWSE_CONTEXT), category: "pane", label: "Dock the agent card as a column" },
    KeymapEntry { action: "ToggleBrowseMode", keystroke: "cmd-alt-b", context: Some(aui::keys::ROOT_CONTEXT), category: "pane", label: "Switch between Sessions and Browse" },
    KeymapEntry { action: "NewBrowserTab", keystroke: "cmd-t", context: Some(aui::keys::ROOT_CONTEXT), category: "pane", label: "New browser tab" },
    KeymapEntry { action: "CloseBrowseTab", keystroke: "cmd-w", context: Some(crate::app::BROWSE_CONTEXT), category: "pane", label: "Close tab" },
    KeymapEntry { action: "ReopenBrowseTab", keystroke: "cmd-shift-t", context: Some(crate::app::BROWSE_CONTEXT), category: "pane", label: "Reopen closed tab" },
    KeymapEntry { action: "BrowseTab1", keystroke: "cmd-1", context: Some(crate::app::BROWSE_CONTEXT), category: "pane", label: "Select tab 1" },
    KeymapEntry { action: "BrowseTab2", keystroke: "cmd-2", context: Some(crate::app::BROWSE_CONTEXT), category: "pane", label: "Select tab 2" },
    KeymapEntry { action: "BrowseTab3", keystroke: "cmd-3", context: Some(crate::app::BROWSE_CONTEXT), category: "pane", label: "Select tab 3" },
    KeymapEntry { action: "BrowseTab4", keystroke: "cmd-4", context: Some(crate::app::BROWSE_CONTEXT), category: "pane", label: "Select tab 4" },
    KeymapEntry { action: "BrowseTab5", keystroke: "cmd-5", context: Some(crate::app::BROWSE_CONTEXT), category: "pane", label: "Select tab 5" },
    KeymapEntry { action: "BrowseTab6", keystroke: "cmd-6", context: Some(crate::app::BROWSE_CONTEXT), category: "pane", label: "Select tab 6" },
    KeymapEntry { action: "BrowseTab7", keystroke: "cmd-7", context: Some(crate::app::BROWSE_CONTEXT), category: "pane", label: "Select tab 7" },
    KeymapEntry { action: "BrowseTab8", keystroke: "cmd-8", context: Some(crate::app::BROWSE_CONTEXT), category: "pane", label: "Select tab 8" },
    KeymapEntry { action: "BrowseTabLast", keystroke: "cmd-9", context: Some(crate::app::BROWSE_CONTEXT), category: "pane", label: "Select last tab" },
    KeymapEntry { action: "MoveBrowseTabUp", keystroke: "cmd-alt-up", context: Some(crate::app::BROWSE_CONTEXT), category: "pane", label: "Move tab up" },
    KeymapEntry { action: "ClosePeek", keystroke: "escape", context: Some(crate::app::BROWSE_CONTEXT), category: "pane", label: "Close Peek" },
    KeymapEntry { action: "PeekToTab", keystroke: "cmd-enter", context: Some(crate::app::BROWSE_CONTEXT), category: "pane", label: "Open Peek as a tab" },
    KeymapEntry { action: "BookmarkPage", keystroke: "cmd-d", context: Some(crate::app::BROWSE_CONTEXT), category: "pane", label: "Bookmark this page" },
    KeymapEntry { action: "FindInPage", keystroke: "cmd-f", context: Some(crate::app::BROWSE_CONTEXT), category: "pane", label: "Find in page" },
    KeymapEntry { action: "ZoomIn", keystroke: "cmd-=", context: Some(crate::app::BROWSE_CONTEXT), category: "pane", label: "Zoom in" },
    KeymapEntry { action: "ZoomOut", keystroke: "cmd--", context: Some(crate::app::BROWSE_CONTEXT), category: "pane", label: "Zoom out" },
    KeymapEntry { action: "ZoomReset", keystroke: "cmd-0", context: Some(crate::app::BROWSE_CONTEXT), category: "pane", label: "Actual size" },
    KeymapEntry { action: "ShowHistory", keystroke: "cmd-y", context: Some(aui::keys::ROOT_CONTEXT), category: "pane", label: "Show history" },
    KeymapEntry { action: "ShowBookmarks", keystroke: "cmd-shift-y", context: Some(aui::keys::ROOT_CONTEXT), category: "pane", label: "Show bookmarks" },
    KeymapEntry { action: "CopyLink", keystroke: "cmd-shift-c", context: Some(crate::app::BROWSE_CONTEXT), category: "pane", label: "Copy link" },
    KeymapEntry { action: "DevTools", keystroke: "alt-cmd-i", context: Some(crate::app::BROWSE_CONTEXT), category: "pane", label: "Open developer tools" },
    KeymapEntry { action: "MoveBrowseTabDown", keystroke: "cmd-alt-down", context: Some(crate::app::BROWSE_CONTEXT), category: "pane", label: "Move tab down" },
    KeymapEntry { action: "FocusAddress", keystroke: "cmd-l", context: Some(aui::keys::ROOT_CONTEXT), category: "pane", label: "Focus address bar" },
    KeymapEntry { action: "TerminalSigint", keystroke: "ctrl-c", context: Some(crate::app::TERMINAL_CONTEXT), category: "terminal", label: "Interrupt terminal program" },
    KeymapEntry { action: "NoAction", keystroke: "enter", context: Some("BaazTerminal && !menu"), category: "terminal", label: "Terminal takes the key" },
    KeymapEntry { action: "NoAction", keystroke: "up", context: Some("BaazTerminal && !menu"), category: "terminal", label: "Terminal takes the key" },
    KeymapEntry { action: "NoAction", keystroke: "down", context: Some("BaazTerminal && !menu"), category: "terminal", label: "Terminal takes the key" },
    KeymapEntry { action: "NoAction", keystroke: "cmd-v", context: Some("BaazTerminal"), category: "terminal", label: "Terminal takes the key" },
    KeymapEntry { action: "NoAction", keystroke: "cmd-u", context: Some("BaazTerminal"), category: "terminal", label: "Terminal takes the key" },
    KeymapEntry { action: "NoAction", keystroke: "cmd-enter", context: Some("BaazTerminal"), category: "terminal", label: "Terminal takes the key" },
    KeymapEntry { action: "NoAction", keystroke: "shift-tab", context: Some("BaazTerminal"), category: "terminal", label: "Terminal takes the key" },
    KeymapEntry { action: "SkillsUp", keystroke: "up", context: Some(crate::skills_page::SKILLS_CONTEXT), category: "skills", label: "Previous skill" },
    KeymapEntry { action: "SkillsDown", keystroke: "down", context: Some(crate::skills_page::SKILLS_CONTEXT), category: "skills", label: "Next skill" },
    KeymapEntry { action: "SkillsToggle", keystroke: "space", context: Some(crate::skills_page::SKILLS_CONTEXT), category: "skills", label: "Toggle the selected skill" },
    KeymapEntry { action: "SkillsEnter", keystroke: "enter", context: Some(crate::skills_page::SKILLS_CONTEXT), category: "skills", label: "Focus the skill detail" },
    KeymapEntry { action: "SkillsFind", keystroke: "cmd-f", context: Some(crate::skills_page::SKILLS_CONTEXT), category: "skills", label: "Search skills" },
    KeymapEntry { action: "SkillsClose", keystroke: "escape", context: Some(crate::skills_page::SKILLS_CONTEXT), category: "skills", label: "Leave the Skills page" },
    KeymapEntry { action: "SettingsFind", keystroke: "cmd-f", context: Some(crate::app::SETTINGS_CONTEXT), category: "settings", label: "Search shortcuts" },
    KeymapEntry { action: "FindInTranscript", keystroke: "cmd-f", context: Some(crate::app::SESSIONS_ROOT_CONTEXT), category: "transcript", label: "Find in transcript" },
    KeymapEntry { action: "FindNextInTranscript", keystroke: "cmd-g", context: Some(crate::app::SESSIONS_ROOT_CONTEXT), category: "transcript", label: "Next match" },
    KeymapEntry { action: "FindPrevInTranscript", keystroke: "cmd-shift-g", context: Some(crate::app::SESSIONS_ROOT_CONTEXT), category: "transcript", label: "Previous match" },
];

/// Builds one [`gpui::KeyBinding`] per [`KEYMAP`] row, in table order.
/// Panics on an unknown action name, so a row that names no real action
/// fails loudly instead of registering nothing. The composer arrows'
/// field-depth twins ([`field_twin`]) ride after the table rows.
pub(crate) fn build_bindings() -> Vec<gpui::KeyBinding> {
    let mut bindings: Vec<gpui::KeyBinding> = KEYMAP
        .iter()
        .map(|entry| {
            binding_for_action(entry.action, entry.keystroke, entry.context)
                .unwrap_or_else(|| panic!("keymap table names an unknown action: {}", entry.action))
        })
        .collect();
    // The composer arrows' field-depth twins ride after the table rows
    // (still after the libraries, so they still win the tie).
    for entry in KEYMAP {
        if let Some(twin) = field_twin(entry.context, entry.keystroke) {
            bindings.extend(binding_for_action(entry.action, entry.keystroke, Some(&twin)));
        }
    }
    bindings
}

/// The composer's arrow keys and ⌘V, again at the text field's own depth.
///
/// The composer's textarea wears the input layer's `Input` context, whose
/// own `up` / `down` / `left` / `right` bindings (caret moves) match deeper
/// than anything bound on `BaazComposer`, an ancestor — and a caret move on
/// the first or last line consumes the key without moving. So the `@` and
/// `/` menus, the chip pickers' arrows and prompt history never received an
/// arrow while the field held focus (owner, 2026-10-14: "arrow keys are not
/// working in the dropdown"). The palette met the same wall and binds
/// `AuiMenu > Input` ([`crate::app::PALETTE_QUERY_CONTEXT`]); this is that
/// fix for every composer arrow: a descendant predicate matches at the
/// field's full depth, ties the textarea's binding, and wins by
/// registration order (Baaz binds after the libraries). The plain binding
/// stays for when focus is elsewhere in the composer (a chip clicked).
///
/// ⌘V met the same wall (F-024, docs/90 7.4): the textarea binds `cmd-v` →
/// its own text-only `Paste`, so `PasteMaybeImage` never fired with the
/// field focused and an image on the clipboard pasted nothing. Its twin
/// lets the composer's paste see the clipboard first; a plain short text
/// paste is handed back to the textarea's `Paste`.
fn field_twin(context: Option<&str>, keystroke: &str) -> Option<String> {
    let context = context?;
    let twinned = matches!(keystroke, "up" | "down" | "left" | "right" | "cmd-v");
    (twinned && context.starts_with(crate::app::COMPOSER_CONTEXT)).then(|| format!("({context}) > Input"))
}

/// One [`gpui::KeyBinding`] for a table action name, or `None` when the name
/// is unknown. The table constructor ([`build_bindings`]) and the user-file
/// loader share this, so the two can never disagree about what an action is
/// called: the table panics on `None`, the loader warns on it.
/// Parse a keystroke from text this app did not write into the binary (the
/// person's keymap, a step script, a page's key event): gpui-pre 0.3.12's
/// `Keystroke::parse` takes only `&'static str`.
pub(crate) fn parse_keystroke(source: &str) -> Result<gpui::Keystroke, gpui::InvalidKeystrokeError> {
    gpui::Keystroke::parse_with_os(source, gpui::OperatingSystem::Mac)
}

/// `keystroke` as the `'static` string gpui's `KeyBinding::new` takes:
/// each distinct keystroke text is leaked once and reused, so the pool is
/// bounded by the keystrokes a person ever wrote (gpui-pre 0.3.12 made
/// `KeyBinding::new` and `Keystroke::parse` take `&'static str`).
pub(crate) fn interned(keystroke: &str) -> &'static str {
    static POOL: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let mut pool = POOL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(found) = pool.iter().find(|known| **known == keystroke) {
        return found;
    }
    let leaked: &'static str = Box::leak(keystroke.to_owned().into_boxed_str());
    pool.push(leaked);
    leaked
}

fn binding_for_action(action: &str, keystroke: &str, context: Option<&str>) -> Option<gpui::KeyBinding> {
    let keystroke = interned(keystroke);
    match action {
        "SendTurn" => Some(gpui::KeyBinding::new(keystroke, crate::app::SendTurn, context)),
        "CommitMessage" => Some(gpui::KeyBinding::new(keystroke, crate::app::CommitMessage, context)),
        "RightBack" => Some(gpui::KeyBinding::new(keystroke, crate::app::RightBack, context)),
        "MenuConfirm" => Some(gpui::KeyBinding::new(keystroke, crate::app::MenuConfirm, context)),
        "ConfirmField" => Some(gpui::KeyBinding::new(keystroke, crate::app::ConfirmField, context)),
        "SteerTurn" => Some(gpui::KeyBinding::new(keystroke, crate::app::SteerTurn, context)),
        "MenuUp" => Some(gpui::KeyBinding::new(keystroke, crate::app::MenuUp, context)),
        "MenuDown" => Some(gpui::KeyBinding::new(keystroke, crate::app::MenuDown, context)),
        "MenuLeft" => Some(gpui::KeyBinding::new(keystroke, crate::app::MenuLeft, context)),
        "MenuRight" => Some(gpui::KeyBinding::new(keystroke, crate::app::MenuRight, context)),
        "HistoryPrev" => Some(gpui::KeyBinding::new(keystroke, crate::app::HistoryPrev, context)),
        "HistoryNext" => Some(gpui::KeyBinding::new(keystroke, crate::app::HistoryNext, context)),
        "SelectPrev" => Some(gpui::KeyBinding::new(keystroke, aui::keys::SelectPrev, context)),
        "SelectNext" => Some(gpui::KeyBinding::new(keystroke, aui::keys::SelectNext, context)),
        "PasteMaybeImage" => Some(gpui::KeyBinding::new(
            keystroke,
            crate::app::PasteMaybeImage,
            context,
        )),
        "AttachFile" => Some(gpui::KeyBinding::new(keystroke, crate::app::AttachFile, context)),
        "TogglePlan" => Some(gpui::KeyBinding::new(keystroke, crate::app::TogglePlan, context)),
        "Interrupt" => Some(gpui::KeyBinding::new(keystroke, crate::app::Interrupt, context)),
        "NewSession" => Some(gpui::KeyBinding::new(keystroke, crate::app::NewSession, context)),
        "AddProject" => Some(gpui::KeyBinding::new(keystroke, crate::app::AddProject, context)),
        "OpenModelMenu" => Some(gpui::KeyBinding::new(keystroke, crate::app::OpenModelMenu, context)),
        "OpenEffortMenu" => Some(gpui::KeyBinding::new(keystroke, crate::app::OpenEffortMenu, context)),
        "ToggleAgentLine" => Some(gpui::KeyBinding::new(keystroke, crate::app::ToggleAgentLine, context)),
        "ToggleAgentCard" => Some(gpui::KeyBinding::new(keystroke, crate::app::ToggleAgentCard, context)),
        "ToggleAgentColumn" => Some(gpui::KeyBinding::new(keystroke, crate::app::ToggleAgentColumn, context)),
        "OpenModeMenu" => Some(gpui::KeyBinding::new(keystroke, crate::app::OpenModeMenu, context)),
        "FocusSearch" => Some(gpui::KeyBinding::new(keystroke, crate::app::FocusSearch, context)),
        "CloseWindow" => Some(gpui::KeyBinding::new(keystroke, crate::app::CloseWindow, context)),
        "QuitApp" => Some(gpui::KeyBinding::new(keystroke, crate::app::QuitApp, context)),
        "MinimizeWindow" => Some(gpui::KeyBinding::new(
            keystroke,
            crate::app::MinimizeWindow,
            context,
        )),
        "OpenSettings" => Some(gpui::KeyBinding::new(keystroke, crate::app::OpenSettings, context)),
        "ConfirmRename" => Some(gpui::KeyBinding::new(keystroke, crate::app::ConfirmRename, context)),
        "CopySelection" => Some(gpui::KeyBinding::new(keystroke, crate::app::CopySelection, context)),
        "ToggleTerminal" => Some(gpui::KeyBinding::new(keystroke, crate::app::ToggleTerminal, context)),
        "JumpNextWaiting" => Some(gpui::KeyBinding::new(keystroke, crate::app::JumpNextWaiting, context)),
        "ToggleRightPane" => Some(gpui::KeyBinding::new(
            keystroke,
            crate::app::ToggleRightPane,
            context,
        )),
        "ShowRightChanges" => Some(gpui::KeyBinding::new(
            keystroke,
            crate::app::ShowRightChanges,
            context,
        )),
        "ShowRightFiles" => Some(gpui::KeyBinding::new(
            keystroke,
            crate::app::ShowRightFiles,
            context,
        )),
        "ShowRightBrowser" => Some(gpui::KeyBinding::new(
            keystroke,
            crate::app::ShowRightBrowser,
            context,
        )),
        "ToggleBrowseMode" => Some(gpui::KeyBinding::new(
            keystroke,
            crate::app::ToggleBrowseMode,
            context,
        )),
        "NewBrowserTab" => Some(gpui::KeyBinding::new(
            keystroke,
            crate::app::NewBrowserTab,
            context,
        )),
        "CloseBrowseTab" => Some(gpui::KeyBinding::new(
            keystroke,
            crate::app::CloseBrowseTab,
            context,
        )),
        "ReopenBrowseTab" => Some(gpui::KeyBinding::new(
            keystroke,
            crate::app::ReopenBrowseTab,
            context,
        )),
        "BrowseTab1" => Some(gpui::KeyBinding::new(keystroke, crate::app::BrowseTab1, context)),
        "BrowseTab2" => Some(gpui::KeyBinding::new(keystroke, crate::app::BrowseTab2, context)),
        "BrowseTab3" => Some(gpui::KeyBinding::new(keystroke, crate::app::BrowseTab3, context)),
        "BrowseTab4" => Some(gpui::KeyBinding::new(keystroke, crate::app::BrowseTab4, context)),
        "BrowseTab5" => Some(gpui::KeyBinding::new(keystroke, crate::app::BrowseTab5, context)),
        "BrowseTab6" => Some(gpui::KeyBinding::new(keystroke, crate::app::BrowseTab6, context)),
        "BrowseTab7" => Some(gpui::KeyBinding::new(keystroke, crate::app::BrowseTab7, context)),
        "BrowseTab8" => Some(gpui::KeyBinding::new(keystroke, crate::app::BrowseTab8, context)),
        "BrowseTabLast" => Some(gpui::KeyBinding::new(
            keystroke,
            crate::app::BrowseTabLast,
            context,
        )),
        "MoveBrowseTabUp" => Some(gpui::KeyBinding::new(
            keystroke,
            crate::app::MoveBrowseTabUp,
            context,
        )),
        "MoveBrowseTabDown" => Some(gpui::KeyBinding::new(
            keystroke,
            crate::app::MoveBrowseTabDown,
            context,
        )),
        "FindInPage" => Some(gpui::KeyBinding::new(keystroke, crate::app::FindInPage, context)),
        "ZoomIn" => Some(gpui::KeyBinding::new(keystroke, crate::app::ZoomIn, context)),
        "ZoomOut" => Some(gpui::KeyBinding::new(keystroke, crate::app::ZoomOut, context)),
        "ZoomReset" => Some(gpui::KeyBinding::new(keystroke, crate::app::ZoomReset, context)),
        "ShowHistory" => Some(gpui::KeyBinding::new(keystroke, crate::app::ShowHistory, context)),
        "ShowBookmarks" => Some(gpui::KeyBinding::new(keystroke, crate::app::ShowBookmarks, context)),
        "ClosePeek" => Some(gpui::KeyBinding::new(keystroke, crate::app::ClosePeek, context)),
        "PeekToTab" => Some(gpui::KeyBinding::new(keystroke, crate::app::PeekToTab, context)),
        "BookmarkPage" => Some(gpui::KeyBinding::new(keystroke, crate::app::BookmarkPage, context)),
        "CopyLink" => Some(gpui::KeyBinding::new(keystroke, crate::app::CopyLink, context)),
        "DevTools" => Some(gpui::KeyBinding::new(keystroke, crate::app::DevTools, context)),
        "FocusAddress" => Some(gpui::KeyBinding::new(keystroke, aui_webview::FocusAddress, context)),
        "TerminalSigint" => Some(gpui::KeyBinding::new(keystroke, crate::app::TerminalSigint, context)),
        "SkillsUp" => Some(gpui::KeyBinding::new(keystroke, crate::app::SkillsUp, context)),
        "SkillsDown" => Some(gpui::KeyBinding::new(keystroke, crate::app::SkillsDown, context)),
        "SkillsToggle" => Some(gpui::KeyBinding::new(keystroke, crate::app::SkillsToggle, context)),
        "SkillsEnter" => Some(gpui::KeyBinding::new(keystroke, crate::app::SkillsEnter, context)),
        "SkillsFind" => Some(gpui::KeyBinding::new(keystroke, crate::app::SkillsFind, context)),
        "SkillsClose" => Some(gpui::KeyBinding::new(keystroke, crate::app::SkillsClose, context)),
        "SettingsFind" => Some(gpui::KeyBinding::new(keystroke, crate::app::SettingsFind, context)),
        "FindInTranscript" => Some(gpui::KeyBinding::new(keystroke, crate::app::FindInTranscript, context)),
        "FindNextInTranscript" => Some(gpui::KeyBinding::new(keystroke, crate::app::FindNextInTranscript, context)),
        "FindPrevInTranscript" => Some(gpui::KeyBinding::new(keystroke, crate::app::FindPrevInTranscript, context)),
        "NoAction" => Some(gpui::KeyBinding::new(keystroke, gpui::NoAction {}, context)),
        _ => None,
    }
}

/// The library's own app-level keys, bound by `aui::keys::bind` with no
/// context (see `../agentic-ui/crates/aui/src/keys.rs`): they are not part of
/// the loaded keymap below, so the claimed set adds them explicitly. The
/// library's `tab`/`shift-tab` (`AuiRoot`) and `escape` (menu contexts) stay
/// out through the modifier rule in [`claimable_keystroke`], exactly as if
/// they had been table rows.
pub(crate) const AUI_ROOT_KEYS: &[&str] = &["cmd-b", "cmd-k", "cmd-\\"];

/// Keystrokes the Chromium page keeps even when the host claims app keys:
/// editing (cut/copy/paste/select-all) and undo/redo belong to the focused
/// field or page, never to a host shortcut — and so does ⌃C, which terminals
/// and editors in web pages use. The host's own ⌃C binding still fires while
/// gpui holds the keyboard; the page simply never hands it over. Compared
/// structurally (parsed on both sides), never as strings.
// ⌘↩ is the page's (forms, chat boxes); the router takes it only while a Peek is
// open (`browser::peek_split::peek_claims`).
const PAGE_OWNED: &[&str] = &["cmd-c", "cmd-v", "cmd-x", "cmd-a", "cmd-z", "cmd-shift-z", "ctrl-c", "cmd-enter"];

/// Whether a parsed keystroke is app-level while a page holds the keyboard:
/// it carries ⌘, ⌃ or ⌥ (plain and shift-only keys are typing and must reach
/// the page) and it is not one of [`PAGE_OWNED`].
fn claimable_keystroke(keystroke: &gpui::Keystroke) -> bool {
    let modified =
        keystroke.modifiers.control || keystroke.modifiers.alt || keystroke.modifiers.platform;
    if !modified {
        return false;
    }
    !PAGE_OWNED.iter().any(|owned| {
        crate::keymap::parse_keystroke(owned).is_ok_and(|parsed| parsed == *keystroke)
    })
}

/// The app-level keystrokes claimed while a Chromium page holds the keyboard:
/// [`AUI_ROOT_KEYS`] first, then the single-keystroke bindings from
/// `bindings` (the loaded keymap — defaults plus the user file) whose context
/// is global (`None`), `AuiRoot`, or [`crate::app::BROWSE_CONTEXT`], minus
/// [`PAGE_OWNED`] and typing keys.
/// The library keys seed the set before the bindings run so the user file
/// still gets the last word: a `null` eviction removes a library key exactly
/// like a table row. Pure and not behind the `cef` feature, so unit tests
/// pin it without a page.
///
/// The `BaazBrowse` rows join the set unconditionally — not only while
/// Browse is current. Claiming only takes the keystroke back from the page;
/// gpui's own context dispatch still scopes what fires, so in Sessions ⌘W
/// reaches `CloseWindow` while in Browse the outer `BaazBrowse` wrapper
/// wins with `CloseBrowseTab`. A mode-dependent snapshot would go stale on
/// every switch; the union never does. The live-mode filter lives one
/// layer down, in [`claims_keystroke`]: `BaazBrowse`-only chords claim
/// only while Browse is live, so a page in Sessions keeps them.
pub(crate) fn claimed_shortcuts(bindings: &[gpui::KeyBinding]) -> Vec<gpui::Keystroke> {
    let mut claimed: Vec<gpui::Keystroke> = Vec::new();
    for keystroke in AUI_ROOT_KEYS {
        if let Ok(parsed) = crate::keymap::parse_keystroke(keystroke) {
            if claimable_keystroke(&parsed) && !claimed.contains(&parsed) {
                claimed.push(parsed);
            }
        }
    }
    for binding in bindings {
        if binding.keystrokes().len() != 1 {
            continue;
        }
        let app_level = match binding.predicate() {
            None => true,
            Some(predicate) => {
                let context = predicate.to_string();
                context == aui::keys::ROOT_CONTEXT || context == crate::app::BROWSE_CONTEXT
            }
        };
        if !app_level {
            continue;
        }
        // `inner` is the parsed keystroke the binding matches; comparing it
        // structurally (not the source spelling) is what lets `shift-cmd-t`
        // match a `cmd-shift-t` row.
        let Some(keystroke) = binding.keystrokes().first() else {
            continue;
        };
        let parsed = keystroke.inner().clone();
        // A `null` user entry loads as a trailing `NoAction` binding that wins
        // the tie by order and consumes the keystroke — the same mechanism
        // the terminal rows use. It evicts the key from the claimed set, so
        // an unbound shortcut stays with the page.
        if binding.action().name().rsplit("::").next() == Some("NoAction") {
            claimed.retain(|claimed| claimed != &parsed);
            continue;
        }
        if claimable_keystroke(&parsed) && !claimed.contains(&parsed) {
            claimed.push(parsed);
        }
    }
    claimed
}

thread_local! {
    /// The current claimed set, as the CEF key router sees it: refreshed by
    /// [`refresh_claimed_keys`] whenever the keymap is (re)installed and by
    /// [`refresh_claimed_from_disk`] after a binding is set or cleared. The
    /// `claims` closure reads this snapshot instead of borrowing gpui state,
    /// which it must not do from inside the CEF callback.
    static CLAIMED_KEYS: std::cell::RefCell<Vec<gpui::Keystroke>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// The `BaazBrowse`-only chords inside that snapshot (bound in
    /// `BaazBrowse` and nowhere app-level): ⌘⇧T, ⌘1–⌘9, ⌥⌘↑/↓. ⌘W and ⌘T
    /// also bind outside Browse, so they never land here.
    static BROWSE_ONLY_KEYS: std::cell::RefCell<Vec<gpui::Keystroke>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// The live mode the claim check filters `BaazBrowse` rows by: set by
    /// [`crate::app::Harness::set_mode`], read by [`claims_keystroke`].
    /// The CEF callback cannot borrow gpui state, so the flag rides here.
    static BROWSE_LIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Note the live mode for the claim check: true while Browse is current,
/// so a page in Sessions keeps the `BaazBrowse`-only chords. Called by
/// [`crate::app::Harness::set_mode`] (and at startup for the initial
/// mode); the snapshot itself never changes on a switch.
pub(crate) fn set_claim_live_browse(live: bool) {
    BROWSE_LIVE.with(|slot| slot.set(live));
}

/// Recompute the claimed-set snapshot from freshly installed bindings.
/// Called by [`crate::app::bind_keys`], so every (re)install refreshes it.
/// The `BaazBrowse`-only subset refreshes alongside, from the same rows.
pub(crate) fn refresh_claimed_keys(bindings: &[gpui::KeyBinding]) {
    CLAIMED_KEYS.with(|slot| *slot.borrow_mut() = claimed_shortcuts(bindings));
    BROWSE_ONLY_KEYS.with(|slot| *slot.borrow_mut() = browse_only_shortcuts(bindings));
}

/// The claimed keystrokes bound in `BaazBrowse` and in no app-level
/// context (global or `AuiRoot`): ⌘⇧T, ⌘1–⌘9, ⌥⌘↑/↓. ⌘W and ⌘T also bind
/// at the root, so they never land here. [`claims_keystroke`] filters
/// these by the live mode; the snapshot itself is mode-independent, so
/// a rebind (never a mode switch) is what refreshes it. Pure, so unit
/// tests pin both modes' membership without a page.
pub(crate) fn browse_only_shortcuts(bindings: &[gpui::KeyBinding]) -> Vec<gpui::Keystroke> {
    let mut browse: Vec<gpui::Keystroke> = Vec::new();
    let mut app_level: Vec<gpui::Keystroke> = Vec::new();
    for binding in bindings {
        if binding.keystrokes().len() != 1 {
            continue;
        }
        let Some(keystroke) = binding.keystrokes().first() else {
            continue;
        };
        let parsed = keystroke.inner().clone();
        let no_action = binding.action().name().rsplit("::").next() == Some("NoAction");
        match binding.predicate() {
            None => {
                if no_action {
                    app_level.retain(|claimed| claimed != &parsed);
                } else if !app_level.contains(&parsed) {
                    app_level.push(parsed);
                }
            }
            Some(predicate) => {
                let context = predicate.to_string();
                if context == crate::app::BROWSE_CONTEXT {
                    if no_action {
                        browse.retain(|claimed| claimed != &parsed);
                    } else if !browse.contains(&parsed) {
                        browse.push(parsed);
                    }
                } else if context == aui::keys::ROOT_CONTEXT {
                    if no_action {
                        app_level.retain(|claimed| claimed != &parsed);
                    } else if !app_level.contains(&parsed) {
                        app_level.push(parsed);
                    }
                }
            }
        }
    }
    browse.retain(|keystroke| !app_level.contains(keystroke));
    browse
}

/// Recompute the claimed-set snapshot from disk, after a binding is set,
/// cleared, unbound or restored. The Settings page reloads the live bindings
/// through [`crate::app::bind_keys`] right after, which refreshes again —
/// this covers writers that never reinstall.
pub(crate) fn refresh_claimed_from_disk() {
    refresh_claimed_keys(&load().bindings);
}

/// Whether the CEF page should swallow `keystroke` (a
/// `gpui::Keystroke::parse`-compatible string like `cmd-k`) for the host:
/// membership in the current claimed-set snapshot, compared structurally so
/// modifier order never matters. Unparseable input claims nothing.
///
/// `BaazBrowse`-only chords (see [`browse_only_shortcuts`]) claim only
/// while Browse is live ([`BROWSE_LIVE`]): a page in Sessions keeps
/// ⌘1–⌘9, ⌘⇧T and ⌥⌘↑/↓. Chords that also bind at the root (⌘W, ⌘T)
/// claim in both modes, as their Sessions handlers require.
///
/// Only built where something reads it: the `cef` router and the unit tests.
/// Without either it would be dead code, and `-D warnings` says so loudly.
#[cfg(any(all(test, feature = "probe"), feature = "cef"))]
pub(crate) fn claims_keystroke(keystroke: &str) -> bool {
    let Ok(incoming) = crate::keymap::parse_keystroke(keystroke) else {
        return false;
    };
    if !BROWSE_LIVE.with(|slot| slot.get())
        && BROWSE_ONLY_KEYS.with(|slot| slot.borrow().contains(&incoming))
    {
        return false;
    }
    CLAIMED_KEYS.with(|slot| slot.borrow().contains(&incoming))
}

/// A keystroke the user may not bind, in any context, to any action — not
/// through the Settings UI and not by hand-editing the file either.
pub struct ReservedBinding {
    /// The keystroke, in [`gpui::KeyBinding::new`] spelling (lowercase).
    pub keystroke: &'static str,
    /// Why it refuses: what the UI shows beside `editable: false`.
    pub reason: &'static str,
}

/// The bindings that refuse to be rebound: ⌘Q, ⌘W, ⌘H and the text editing
/// keys (docs/16-keymap.md §3.2). The defaults still bind some of these —
/// ⌘Q quits, ⌘W closes, ⌘C copies in the transcript — reserved means the
/// *user* cannot change what they do, not that the app does without them.
/// A user-file entry naming one warns and is dropped at load ([`load`]), and
/// [`set_binding`]/[`unbind_binding`] return [`KeymapError::Reserved`].
pub const RESERVED: &[ReservedBinding] = &[
    ReservedBinding {
        keystroke: "cmd-q",
        reason: "Quits the app; macOS expects ⌘Q to quit, in every context",
    },
    ReservedBinding {
        keystroke: "cmd-w",
        reason: "Closes the window; the red dot and ⌘W are the same act",
    },
    ReservedBinding {
        keystroke: "cmd-h",
        reason: "Hides the app; a macOS standard no window gives up",
    },
    ReservedBinding {
        keystroke: "cmd-z",
        reason: "Text editing; the focused field owns undo",
    },
    ReservedBinding {
        keystroke: "cmd-shift-z",
        reason: "Text editing; the focused field owns redo",
    },
    ReservedBinding {
        keystroke: "cmd-x",
        reason: "Text editing; the focused field owns cut",
    },
    ReservedBinding {
        keystroke: "cmd-c",
        reason: "Text editing; the focused field owns copy",
    },
    ReservedBinding {
        keystroke: "cmd-v",
        reason: "Text editing; the focused field owns paste",
    },
    ReservedBinding {
        keystroke: "cmd-a",
        reason: "Text editing; the focused field owns select-all",
    },
];

/// Whether the keystroke is [`RESERVED`], case-insensitively: `Cmd-Q` is ⌘Q.
pub fn is_reserved(keystroke: &str) -> bool {
    reserved_reason(keystroke).is_some()
}

/// Why the keystroke is [`RESERVED`], for the `editable: false` row.
pub fn reserved_reason(keystroke: &str) -> Option<&'static str> {
    let wanted = keystroke.trim().to_lowercase();
    RESERVED.iter().find(|reserved| reserved.keystroke == wanted).map(|reserved| reserved.reason)
}

/// `~/Library/Application Support/baaz/keymap.json`, beside `layout.json`.
pub fn path() -> std::path::PathBuf {
    crate::store::support_dir().join("keymap.json")
}

/// What a missing keymap file starts as when the Shortcuts page's "Open
/// keymap" creates it (docs/82 8.8): one empty global block, valid as it
/// stands (it loads with no warning and changes nothing), in the shape the
/// module doc describes, so the person sees where a binding goes.
pub(crate) const TEMPLATE: &str = "[\n  {\n    \"context\": null,\n    \"bindings\": {}\n  }\n]\n";

/// The keymap file at `path`, created from [`TEMPLATE`] when it does not
/// exist yet (never overwritten). Returns the path, ready to open.
pub(crate) fn ensure_file_at(path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    if !path.exists() {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        match std::fs::OpenOptions::new().write(true).create_new(true).open(path) {
            Ok(mut file) => std::io::Write::write_all(&mut file, TEMPLATE.as_bytes())?,
            // Written between the check and the open: keep theirs.
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Ok(path.to_path_buf())
}

/// What tells one version of the keymap file from another: its modified
/// time and length, `None` while there is no file.
pub(crate) type FileStamp = Option<(std::time::SystemTime, u64)>;

/// [`FileStamp`] of the file at `path`.
pub(crate) fn stamp_of(path: &std::path::Path) -> FileStamp {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// The keymap file's stamp when [`crate::app::bind_keys`] last installed
/// it: a regained window focus compares against it
/// ([`changed_since_install`]). `None` until the first install.
static INSTALLED_STAMP: std::sync::Mutex<Option<FileStamp>> = std::sync::Mutex::new(None);

/// Record that the file as it is now is what gets installed: called by
/// [`crate::app::bind_keys`] right before it loads.
pub(crate) fn note_installed() {
    let now = stamp_of(&path());
    *INSTALLED_STAMP.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(now);
}

/// Whether the file moved since [`note_installed`] last ran: edited by
/// hand (the Shortcuts page's "Open keymap"), created or removed. Never
/// in a run whose state is isolated — the user file is ignored there.
pub(crate) fn changed_since_install() -> bool {
    if crate::runtime::state_isolated() {
        return false;
    }
    let installed = *INSTALLED_STAMP.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    installed.is_some_and(|installed| installed != stamp_of(&path()))
}

/// One `{context, bindings}` block of the user file. `bindings` maps a
/// keystroke to an action name; `null` unbinds that keystroke in the block's
/// context. A `null`, missing or empty `context` is the global one.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct UserBlock {
    #[serde(default)]
    context: Option<String>,
    #[serde(default)]
    bindings: std::collections::BTreeMap<String, Option<String>>,
}

/// What [`load`] installed: the defaults plus the accepted user bindings, in
/// the order gpui should see them, and one warning per refused entry.
pub struct LoadedKeymap {
    /// Defaults first, accepted user bindings second, so the user wins by
    /// gpui's existing depth-then-order rule. No other override mechanism.
    pub bindings: Vec<gpui::KeyBinding>,
    /// One line per refused user-file entry (unknown action, invalid
    /// context, bad keystroke, duplicate, reserved) plus one for a
    /// truncated or unparseable file. The window shows these after installation.
    pub warnings: Vec<String>,
}

/// Load the keymap: the built-in [`KEYMAP`] first, `keymap.json` second.
///
/// Never fails: a missing file is the defaults, a malformed one warns once
/// and is the defaults, and every refused entry warns and keeps the
/// default. Under `BAAZ_DETERMINISTIC=1` the user file is ignored entirely.
/// Blocking; call it off the UI thread.
pub fn load() -> LoadedKeymap {
    load_from_path(&path(), crate::runtime::state_isolated())
}

/// [`load`] against an explicit file, so tests never touch `HOME` or the
/// real `Application Support`. `ignore_user` forces the deterministic path.
pub(crate) fn load_from_path(path: &std::path::Path, ignore_user: bool) -> LoadedKeymap {
    let mut bindings = build_bindings();
    let mut warnings = Vec::new();
    if ignore_user {
        return LoadedKeymap { bindings, warnings };
    }
    let blocks = match read_blocks(path) {
        Ok(blocks) => blocks,
        Err(error) => {
            warnings.push(format!("Couldn’t load keymap.json ({error}). Using the built-in shortcuts."));
            return LoadedKeymap { bindings, warnings };
        }
    };
    let (accepted, mut refused) = resolve_user_blocks(&blocks);
    warnings.append(&mut refused);
    for entry in accepted {
        let context = entry.context.as_deref();
        match entry.action {
            // `null` unbinds: a `NoAction` binding loads after the default
            // for the same keystroke and context, wins the tie by order, and
            // consumes the keystroke — the same mechanism the `BaazTerminal`
            // rows use to hand keys to the grid.
            None => {
                bindings.push(gpui::KeyBinding::new(interned(&entry.keystroke), gpui::NoAction {}, context));
                if let Some(twin) = field_twin(context, &entry.keystroke) {
                    bindings.push(gpui::KeyBinding::new(interned(&entry.keystroke), gpui::NoAction {}, Some(&twin)));
                }
            }
            Some(action) => {
                if let Some(twin) = field_twin(context, &entry.keystroke) {
                    bindings.extend(binding_for_action(&action, &entry.keystroke, Some(&twin)));
                }
                // `resolve_user_blocks` only accepts known actions with valid
                // keystrokes, so this cannot fail; a failure would be a
                // validation hole, and losing the binding loudly beats
                // installing nothing silently.
                match binding_for_action(&action, &entry.keystroke, context) {
                    Some(binding) => bindings.push(binding),
                    None => warnings.push(format!(
                        "keymap.json entry for {action:?} did not build; keeping the built-in shortcuts"
                    )),
                }
            }
        }
    }
    LoadedKeymap { bindings, warnings }
}

/// One user-file entry that survived validation: rebind this keystroke in
/// this context to this action, or unbind it when `action` is `None`.
struct AcceptedBinding {
    keystroke: String,
    context: Option<String>,
    action: Option<String>,
}

/// The table's action names, including `NoAction` (which a user entry may
/// name explicitly to unbind, exactly like `null`).
fn known_action(name: &str) -> bool {
    KEYMAP.iter().any(|row| row.action == name)
}

/// The table's contexts: what a user block may name. `None` (a null, missing
/// or empty block context) is always valid — it is the global one.
fn known_context(context: Option<&str>) -> bool {
    match normalise_context(context) {
        None => true,
        Some(context) => KEYMAP.iter().any(|row| row.context == Some(context.as_str())),
    }
}

/// Lowercase and trim a user-written keystroke: `Cmd-Q` is ⌘Q, and gpui
/// spells every default lowercase.
fn normalise_keystroke(keystroke: &str) -> String {
    keystroke.trim().to_lowercase()
}

/// Trim a user-written context; empty means global.
fn normalise_context(context: Option<&str>) -> Option<String> {
    match context.map(str::trim) {
        None | Some("") => None,
        Some(context) => Some(context.to_string()),
    }
}

/// A user-written keystroke gpui can parse, as a single keystroke: chords
/// and sequences are not supported, and gpui's own parser decides.
fn valid_keystroke(keystroke: &str) -> bool {
    keystroke.split_whitespace().count() == 1
        && parse_keystroke(keystroke).is_ok()
}

/// Validate parsed user blocks in file order: the accepted entries plus one
/// warning per refused one. Pure, so the unit tests pin the rules without a
/// window; [`load_from_path`] only adds the file and the bindings.
fn resolve_user_blocks(blocks: &[UserBlock]) -> (Vec<AcceptedBinding>, Vec<String>) {
    let mut accepted = Vec::new();
    let mut warnings = Vec::new();
    // Duplicate `(keystroke, context)` pairs in the user file: the first
    // wins, like the built-in table's test. The key is the normalised pair,
    // so `Cmd-Q` and `cmd-q` in one context collide rather than stack.
    let mut seen: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
    for block in blocks {
        let context = normalise_context(block.context.as_deref());
        if !known_context(block.context.as_deref()) {
            warnings.push(format!(
                "keymap.json context {:?} is not one of the app's contexts; its {} {} ignored",
                block.context.as_deref().unwrap_or(""),
                block.bindings.len(),
                if block.bindings.len() == 1 { "binding is" } else { "bindings are" },
            ));
            continue;
        }
        let context_key = context.clone().unwrap_or_default();
        for (keystroke, action) in &block.bindings {
            let key = normalise_keystroke(keystroke);
            if is_reserved(&key) {
                warnings.push(format!(
                    "keymap.json entry for {key:?} is reserved ({}); keeping the built-in binding",
                    reserved_reason(&key).unwrap_or("reserved"),
                ));
                continue;
            }
            if !seen.insert((key.clone(), context_key.clone())) {
                warnings.push(format!(
                    "keymap.json binds {key:?} twice in the same context; keeping the first"
                ));
                continue;
            }
            match action {
                // `null` unbinds (§3.2), and so does the explicit `NoAction`
                // spelling the built-in table already uses: both mean "this
                // keystroke reaches no action in this context".
                None => accepted.push(AcceptedBinding {
                    keystroke: key,
                    context: context.clone(),
                    action: None,
                }),
                Some(name) if name == "NoAction" => accepted.push(AcceptedBinding {
                    keystroke: key,
                    context: context.clone(),
                    action: None,
                }),
                Some(name) if known_action(name) => {
                    if !valid_keystroke(&key) {
                        warnings.push(format!(
                            "keymap.json keystroke {keystroke:?} does not parse; its entry is ignored"
                        ));
                        continue;
                    }
                    accepted.push(AcceptedBinding {
                        keystroke: key,
                        context: context.clone(),
                        action: Some(name.clone()),
                    });
                }
                Some(name) => warnings.push(format!(
                    "keymap.json action {name:?} is unknown; keeping the built-in binding for {key:?}"
                )),
            }
        }
    }
    (accepted, warnings)
}

/// What setting, clearing or unbinding a binding can refuse. The sibling
/// Settings UI matches on this to say why a row will not take a keystroke.
#[derive(Debug, PartialEq, Eq)]
pub enum KeymapError {
    /// The keystroke is [`RESERVED`]: carries the keystroke and the reason.
    Reserved {
        keystroke: String,
        reason: String,
    },
    /// The action names no row of [`KEYMAP`].
    UnknownAction(String),
    /// The context is not one of the table's contexts.
    InvalidContext(String),
    /// The keystroke does not parse as a single keystroke.
    InvalidKeystroke(String),
    /// Reading, preserving or saving the user's file failed.
    File(String),
}

impl std::fmt::Display for KeymapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KeymapError::File(message) => f.write_str(message),
            KeymapError::Reserved { keystroke, reason } => {
                write!(f, "{keystroke:?} is reserved: {reason}")
            }
            KeymapError::UnknownAction(action) => write!(f, "unknown action {action:?}"),
            KeymapError::InvalidContext(context) => write!(f, "invalid context {context:?}"),
            KeymapError::InvalidKeystroke(keystroke) => write!(f, "invalid keystroke {keystroke:?}"),
        }
    }
}

impl std::error::Error for KeymapError {}

/// Check one write the way the loader checks one entry, normalised.
fn check_write(
    action: &str,
    keystroke: &str,
    context: Option<&str>,
) -> Result<(String, String, Option<String>), KeymapError> {
    if !known_action(action) || action == "NoAction" {
        return Err(KeymapError::UnknownAction(action.to_string()));
    }
    if !known_context(context) {
        return Err(KeymapError::InvalidContext(context.unwrap_or("").to_string()));
    }
    let key = normalise_keystroke(keystroke);
    if !valid_keystroke(&key) {
        return Err(KeymapError::InvalidKeystroke(keystroke.to_string()));
    }
    if let Some(reason) = reserved_reason(&key) {
        return Err(KeymapError::Reserved {
            keystroke: key,
            reason: reason.to_string(),
        });
    }
    Ok((action.to_string(), key, normalise_context(context)))
}

/// A missing file means defaults. Passive readers of the shortcut list
/// keep the file in place so an editor can finish or correct it.
fn read_blocks(path: &std::path::Path) -> std::io::Result<Vec<UserBlock>> {
    let bytes = match std::fs::read(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        other => other?,
    };
    serde_json::from_slice(&bytes).map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

#[cfg(test)]
thread_local! { static BEFORE_KEYMAP_RECOVERY: std::cell::Cell<Option<fn(&std::path::Path)>> = const { std::cell::Cell::new(None) }; }

/// An explicit edit preserves the malformed bytes it actually read. If an
/// editor corrected the file meanwhile, read the current bindings instead.
fn read_for_edit(path: &std::path::Path) -> Result<(Vec<UserBlock>, Option<String>), KeymapError> {
    let read_error = |error| KeymapError::File(format!("Couldn’t read keymap.json: {error}"));
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok((Vec::new(), None)),
        Err(error) => return Err(read_error(error)),
    };
    let error = match serde_json::from_slice(&bytes) {
        Ok(blocks) => return Ok((blocks, None)),
        Err(error) => error,
    };
    #[cfg(test)]
    BEFORE_KEYMAP_RECOVERY.with(|callback| {
        if let Some(replace) = callback.take() { replace(path); }
    });
    let current = std::fs::read(path).map_err(read_error)?;
    if current != bytes {
        return serde_json::from_slice(&current).map(|blocks| (blocks, None))
            .map_err(|_| KeymapError::File("keymap.json changed while editing. Try the edit again.".into()));
    }
    let name = format!("keymap.json.corrupt-{}", uuid::Uuid::new_v4());
    // Save the snapshot itself, so a replacement file can never become the backup.
    crate::store::write_atomic(&path.with_file_name(&name), &bytes)
        .map_err(|cause| KeymapError::File(format!("Couldn’t preserve malformed keymap.json: {cause}")))?;
    Ok((Vec::new(), Some(format!("keymap.json was malformed ({error}). The original was kept as {name}"))))
}

/// Write the edited bindings atomically before refreshing their live state.
fn write_blocks(path: &std::path::Path, blocks: &[UserBlock]) -> Result<(), KeymapError> {
    let failed = |error| KeymapError::File(format!("Couldn’t save keymap.json: {error}"));
    let bytes = serde_json::to_vec_pretty(blocks).map_err(std::io::Error::other).map_err(failed)?;
    crate::store::write_atomic(path, &bytes).map_err(failed)
}

/// Drop empty blocks so the file stays hand-readable.
fn prune_blocks(blocks: &mut Vec<UserBlock>) {
    blocks.retain(|block| !block.bindings.is_empty());
}

/// Set (or rebind) an action's binding in a context, writing the file.
/// The Settings Shortcuts section writes through this: it validates exactly
/// what the loader validates — reserved keystrokes refuse here too, so the
/// UI and a hand-edited file cannot disagree.
///
/// Replacing moves the action: entries that would shadow the new one (the
/// same keystroke in the same context) or be shadowed by it (the action's
/// old keystrokes in the same context) are removed first, so the file never
/// holds a duplicate pair the loader would have to resolve.
pub fn set_binding(action: &str, keystroke: &str, context: Option<&str>) -> Result<Option<String>, KeymapError> {
    let (action, key, context) = check_write(action, keystroke, context)?;
    let path = path();
    let (mut blocks, warning) = read_for_edit(&path)?;
    let context_key = context.clone().unwrap_or_default();
    for block in &mut blocks {
        if normalise_context(block.context.as_deref()).unwrap_or_default() != context_key {
            continue;
        }
        block.bindings.retain(|existing_key, existing_action| {
            normalise_keystroke(existing_key) != key && *existing_action != Some(action.clone())
        });
    }
    match blocks.iter_mut().find(|block| {
        normalise_context(block.context.as_deref()).unwrap_or_default() == context_key
    }) {
        Some(block) => {
            block.bindings.insert(key, Some(action));
        }
        None => {
            let mut bindings = std::collections::BTreeMap::new();
            bindings.insert(key, Some(action));
            blocks.push(UserBlock { context, bindings });
        }
    }
    prune_blocks(&mut blocks);
    write_blocks(&path, &blocks)?;
    refresh_claimed_from_disk();
    Ok(warning)
}

/// Forget an action's user-set bindings in a context, restoring the default.
/// Removes both rebinds and unbinds (`null`s at the action's default
/// keystrokes); a no-op when the file says nothing about the action. Only
/// restores, so nothing about it can be reserved.
pub fn clear_binding(action: &str, context: Option<&str>) -> Result<(), KeymapError> {
    if !known_action(action) || action == "NoAction" {
        return Err(KeymapError::UnknownAction(action.to_string()));
    }
    if !known_context(context) {
        return Err(KeymapError::InvalidContext(context.unwrap_or("").to_string()));
    }
    let context = normalise_context(context);
    let context_key = context.clone().unwrap_or_default();
    // The default keystrokes a `null` for this action could sit on.
    let defaults: Vec<String> = KEYMAP
        .iter()
        .filter(|row| row.action == action && row.context == context.as_deref())
        .map(|row| normalise_keystroke(row.keystroke))
        .collect();
    let path = path();
    let mut blocks = read_blocks(&path).map_err(|error| KeymapError::File(format!("Couldn’t read keymap.json: {error}")))?;
    let mut changed = false;
    for block in &mut blocks {
        if normalise_context(block.context.as_deref()).unwrap_or_default() != context_key {
            continue;
        }
        let before = block.bindings.len();
        block.bindings.retain(|existing_key, existing_action| {
            !(existing_action.as_deref() == Some(action)
                || (existing_action.is_none() && defaults.contains(&normalise_keystroke(existing_key))))
        });
        changed |= block.bindings.len() != before;
    }
    prune_blocks(&mut blocks);
    if changed {
        write_blocks(&path, &blocks)?;
    }
    refresh_claimed_from_disk();
    Ok(())
}

/// Forget every user-set binding, restoring the shipped defaults: the
/// Shortcuts page's "Restore defaults". Removes the user file when one
/// exists; `false` is "already default".
pub fn restore_defaults() -> Result<(bool, Option<String>), KeymapError> {
    let path = path();
    let (_, warning) = read_for_edit(&path)?;
    let restored = match std::fs::remove_file(path) {
        Ok(()) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(KeymapError::File(format!("Couldn’t remove keymap.json: {error}"))),
    };
    refresh_claimed_from_disk();
    Ok((restored, warning))
}

/// Unbind an action in a context: write `null` at its current effective
/// keystroke. Refuses when that keystroke is [`RESERVED`] — ⌘Q stays bound —
/// and is a no-op when the action has no binding there.
#[cfg(feature = "probe")]
#[cfg(test)]
pub fn unbind_binding(action: &str, context: Option<&str>) -> Result<(), KeymapError> {
    if !known_action(action) || action == "NoAction" {
        return Err(KeymapError::UnknownAction(action.to_string()));
    }
    if !known_context(context) {
        return Err(KeymapError::InvalidContext(context.unwrap_or("").to_string()));
    }
    let context = normalise_context(context);
    let Some(current) = effective_binding(action, context.as_deref()) else {
        return Ok(());
    };
    if let Some(reason) = reserved_reason(&current.keystroke) {
        return Err(KeymapError::Reserved {
            keystroke: current.keystroke,
            reason: reason.to_string(),
        });
    }
    let context_key = context.clone().unwrap_or_default();
    let path = path();
    let (mut blocks, _) = read_for_edit(&path)?;
    for block in &mut blocks {
        if normalise_context(block.context.as_deref()).unwrap_or_default() != context_key {
            continue;
        }
        block.bindings.retain(|existing_key, _| normalise_keystroke(existing_key) != current.keystroke);
    }
    match blocks.iter_mut().find(|block| {
        normalise_context(block.context.as_deref()).unwrap_or_default() == context_key
    }) {
        Some(block) => {
            block.bindings.insert(current.keystroke, None);
        }
        None => {
            let mut bindings = std::collections::BTreeMap::new();
            bindings.insert(current.keystroke, None);
            blocks.push(UserBlock { context, bindings });
        }
    }
    prune_blocks(&mut blocks);
    write_blocks(&path, &blocks)?;
    refresh_claimed_from_disk();
    Ok(())
}

/// One live binding: what the Settings Shortcuts section lists. A row with
/// `editable: false` is [`RESERVED`] and `reserved_reason` says why.
#[derive(Clone, Debug)]
pub struct EffectiveBinding {
    /// The table action name.
    pub action: String,
    /// The keystroke that fires it, lowercase.
    pub keystroke: String,
    /// The context it fires in; `None` is global.
    pub context: Option<String>,
    /// The table grouping, for the section's headings. Kept so the grouping
    /// cannot drift from the binding.
    pub category: String,
    /// The human label, for the row. Kept here, same reason.
    pub label: String,
    /// False for reserved keystrokes: the row renders read-only. The refusal
    /// itself is enforced at load, not here.
    pub editable: bool,
    /// Why `editable` is false.
    pub reserved_reason: Option<String>,
}

/// Every live binding: the defaults overlaid with the user file, in that
/// order. A user entry for a `(keystroke, context)` the defaults hold
/// replaces the default row (it wins the tie at dispatch); `null` removes
/// it. `NoAction` rows are the terminal's implementation detail, not
/// shortcuts, so they are not listed.
/// What the Settings Shortcuts section lists. It lives here, beside the
/// loader it reads, so the two cannot drift — the same reason
/// `KeymapEntry::category` and `::label` are kept.
pub fn effective_bindings() -> Vec<EffectiveBinding> {
    let mut rows: Vec<(String, String, Option<String>)> = KEYMAP
        .iter()
        .filter(|row| row.action != "NoAction")
        .map(|row| (row.action.to_string(), normalise_keystroke(row.keystroke), normalise_context(row.context)))
        .collect();
    let (accepted, _) = if crate::runtime::state_isolated() {
        (Vec::new(), Vec::new())
    } else {
        resolve_user_blocks(&read_blocks(&path()).unwrap_or_default())
    };
    for entry in accepted {
        rows.retain(|(_, key, context)| {
            !(key == &entry.keystroke && context == &entry.context)
        });
        if let Some(action) = entry.action {
            rows.push((action, entry.keystroke, entry.context));
        }
    }
    rows.into_iter()
        .map(|(action, keystroke, context)| {
            let (category, label) = KEYMAP
                .iter()
                .find(|row| row.action == action)
                .map(|row| (row.category.to_string(), row.label.to_string()))
                .unwrap_or_default();
            let reserved_reason = reserved_reason(&keystroke).map(str::to_string);
            EffectiveBinding {
                action,
                keystroke,
                context,
                category,
                label,
                editable: reserved_reason.is_none(),
                reserved_reason,
            }
        })
        .collect()
}

/// The current effective binding for one action in one context: the last
/// live row, so a user rebind wins over the default. `None` when the action
/// is unbound there.
/// What the Settings Shortcuts section reads per row. It lives here, beside
/// the loader it reads, so the two cannot drift — the same reason
/// `KeymapEntry::category` and `::label` are kept.
pub fn effective_binding(action: &str, context: Option<&str>) -> Option<EffectiveBinding> {
    let context = normalise_context(context);
    effective_bindings().into_iter().rfind(|row| row.action == action && row.context == context)
}

#[cfg(feature = "probe")]
#[cfg(test)]
mod tests {
    use super::{build_bindings, KEYMAP};
    use std::collections::HashSet;

    /// "Open keymap" (8.8): a missing file is created from the template,
    /// which loads with no warning and the defaults intact; an existing
    /// file is never overwritten; the stamp tells an edit from the file
    /// as it was.
    #[test]
    fn the_keymap_template_is_created_once_and_loads_clean() {
        use super::{ensure_file_at, load_from_path, stamp_of, TEMPLATE};
        let dir = std::env::temp_dir().join(format!("baaz-keymap-template-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("keymap.json");
        assert_eq!(stamp_of(&path), None, "no file, no stamp");
        ensure_file_at(&path).expect("created");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), TEMPLATE);
        let loaded = load_from_path(&path, false);
        assert!(loaded.warnings.is_empty(), "the template loads clean: {:?}", loaded.warnings);
        assert_eq!(loaded.bindings.len(), build_bindings().len(), "the template changes nothing");
        let before = stamp_of(&path);
        assert!(before.is_some());
        std::fs::write(&path, "[{\"context\": null, \"bindings\": {\"cmd-shift-9\": \"NewSession\"}}]").expect("hand edit");
        assert_ne!(stamp_of(&path), before, "an edit moves the stamp");
        ensure_file_at(&path).expect("kept");
        assert!(std::fs::read_to_string(&path).expect("read").contains("cmd-shift-9"), "an existing file is never overwritten");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every action named in the table builds a binding for that same
    /// action, in table order — then the composer arrows' field-depth
    /// twins, and nothing else. A new action without a keystroke fails
    /// here (unknown name panics, or the table prefix disagrees), and a
    /// dead keystroke cannot linger.
    #[test]
    fn every_table_action_has_a_binding_and_vice_versa() {
        let bindings = build_bindings();
        for (row, binding) in KEYMAP.iter().zip(bindings.iter()) {
            let built = binding.action().name().rsplit("::").next().unwrap_or("");
            assert_eq!(
                built, row.action,
                "row ({}, {}) built a binding for a different action",
                row.action, row.keystroke
            );
            assert_eq!(
                binding.keystrokes().len(),
                1,
                "row ({}, {}) should be a single keystroke",
                row.action,
                row.keystroke
            );
            assert_eq!(
                binding.predicate().is_some(),
                row.context.is_some(),
                "row ({}, {}) lost or gained its context",
                row.action,
                row.keystroke
            );
        }
        // Then the composer arrows' field-depth twins (`field_twin`), one
        // per composer arrow row, each matching inside the text field.
        let twins: Vec<_> = KEYMAP.iter().filter_map(|row| super::field_twin(row.context, row.keystroke)).collect();
        assert_eq!(twins.len(), 7, "menu up/down/left/right, history prev/next and paste");
        for (binding, twin) in bindings[KEYMAP.len()..KEYMAP.len() + twins.len()].iter().zip(twins.iter()) {
            assert!(twin.ends_with("> Input"), "{twin} matches at the field's depth");
            assert!(binding.predicate().is_some(), "a twin carries its predicate");
        }
        assert_eq!(bindings.len(), KEYMAP.len() + twins.len(), "the twins are the whole tail");
    }

    /// No two rows claim the same keystroke in the same context: that is
    /// the conflict check, and the reason a table beats 36 loose calls.
    #[test]
    fn no_duplicate_keystroke_context_pairs() {
        let mut seen = HashSet::new();
        for row in KEYMAP {
            let pair = (row.keystroke, row.context.unwrap_or(""));
            assert!(
                seen.insert(pair),
                "duplicate keymap row: keystroke {:?} in context {:?}",
                row.keystroke,
                row.context
            );
        }
    }

    /// B8: the three right-pane shortcuts are registered — ⌘⇧D Changes,
    /// ⌘⌥E Files (⌘⇧E docks the agent column in Browse, owner 8 Nov), ⌘⇧B Browser — each on
    /// its own free chord in the root context, so they list in Settings →
    /// Shortcuts and none of them collides with an existing row.
    #[test]
    fn right_pane_shortcuts_are_registered_without_conflicts() {
        for (action, keystroke) in [
            ("ShowRightChanges", "cmd-shift-d"),
            ("ShowRightFiles", "cmd-alt-e"),
            ("ShowRightBrowser", "cmd-shift-b"),
        ] {
            let row = KEYMAP
                .iter()
                .find(|row| row.action == action)
                .unwrap_or_else(|| panic!("keymap has no {action} row"));
            assert_eq!(row.keystroke, keystroke, "{action} rides the wrong chord");
            assert_eq!(row.category, "pane", "{action} lists outside the pane group");
            assert!(!row.label.is_empty(), "{action} has no Settings label");
            // Free chords: no other row claims the same keystroke anywhere.
            let claims = KEYMAP.iter().filter(|row| row.keystroke == keystroke).count();
            assert_eq!(claims, 1, "{keystroke:?} is claimed {claims} times");
        }
        // The effort picker moved to ⌃⌘E (owner 8 Nov) so ⌘⇧E docks the
        // agent column (docs/27 §9).
        let effort = KEYMAP.iter().find(|row| row.action == "OpenEffortMenu").expect("effort row");
        assert_eq!(effort.keystroke, "ctrl-cmd-e");
    }

    /// The Settings-stage metadata is filled in for every row, so no
    /// shortcut arrives there without a grouping and a label.
    #[test]
    fn every_row_has_a_category_and_label() {
        let categories: HashSet<&str> = [
            "composer", "turn", "session", "project", "picker", "palette", "search", "window", "settings",
            "sidebar", "transcript", "terminal", "pane", "skills",
        ]
        .into_iter()
        .collect();
        for row in KEYMAP {
            assert!(
                categories.contains(row.category),
                "row ({}, {}) names an unknown category {:?}",
                row.action,
                row.keystroke,
                row.category
            );
            assert!(
                !row.label.is_empty(),
                "row ({}, {}) has an empty human label",
                row.action,
                row.keystroke
            );
        }
    }

    // ── the user file over the defaults ──

    use gpui::TestAppContext;

    /// The action's bare name: `NewSession`, not the path gpui reports.
    fn action_name(binding: &gpui::KeyBinding) -> &str {
        binding.action().name().rsplit("::").next().unwrap_or("")
    }

    /// One installed keystroke in `keymap.json` spelling: `cmd-t`, `enter`.
    /// gpui's `Display` is platform glyphs, so the tests read the parsed
    /// modifiers and key instead — the same keystroke, in stable text.
    fn key_id(binding: &gpui::KeyBinding) -> String {
        binding
            .keystrokes()
            .iter()
            .map(|stroke| {
                let modifiers = stroke.modifiers();
                format!(
                    "{}{}{}{}{}",
                    if modifiers.control { "ctrl-" } else { "" },
                    if modifiers.alt { "alt-" } else { "" },
                    if modifiers.platform { "cmd-" } else { "" },
                    if modifiers.shift { "shift-" } else { "" },
                    stroke.key(),
                )
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The installed context in source spelling: `AuiRoot`, or `None` global.
    fn context_text(binding: &gpui::KeyBinding) -> Option<String> {
        binding.predicate().map(|predicate| predicate.to_string())
    }

    /// `(action, keystroke, context)` per installed binding, in order.
    fn binding_rows(bindings: &[gpui::KeyBinding]) -> Vec<(String, String, Option<String>)> {
        bindings
            .iter()
            .map(|binding| (action_name(binding).to_string(), key_id(binding), context_text(binding)))
            .collect()
    }

    /// `(keystroke, context)` for one action, in install order: the last row
    /// wins a tie, so the tail is what the keystroke fires.
    fn rows_for<'a>(
        bindings: impl Iterator<Item = &'a gpui::KeyBinding>,
        action: &str,
    ) -> Vec<(String, Option<String>)> {
        bindings
            .filter(|binding| action_name(binding) == action)
            .map(|binding| (key_id(binding), context_text(binding)))
            .collect()
    }

    /// A user file that touches nothing real: the caller picks the name, the
    /// helper picks a fresh temp path.
    fn user_file(name: &str, text: &str) -> std::path::PathBuf {
        let pid = std::process::id();
        let dir = std::env::temp_dir().join(format!("baaz-keymap-{name}-{pid}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("keymap test dir");
        let path = dir.join("keymap.json");
        std::fs::write(&path, text).expect("keymap test file");
        path
    }

    /// Holds [`crate::store::test_env_lock`] while a test moves
    /// `BAAZ_STATE_DIR` or `BAAZ_DETERMINISTIC`, and restores both after:
    /// the variables are process-global, so two such tests at once would
    /// read each other's state. `BAAZ_DETERMINISTIC` starts removed, so a
    /// capture-mode outer environment cannot silently switch the user file
    /// off under a test that needs it read.
    struct EnvLock {
        _guard: std::sync::MutexGuard<'static, ()>,
        state_dir: Option<std::ffi::OsString>,
        deterministic: Option<std::ffi::OsString>,
    }

    impl EnvLock {
        fn hold() -> Self {
            let locked = Self {
                _guard: crate::store::test_env_lock(),
                state_dir: std::env::var_os("BAAZ_STATE_DIR"),
                deterministic: std::env::var_os("BAAZ_DETERMINISTIC"),
            };
            std::env::remove_var("BAAZ_DETERMINISTIC");
            locked
        }

        fn point_state_at(&self, name: &str) -> std::path::PathBuf {
            let pid = std::process::id();
            let dir = std::env::temp_dir().join(format!("baaz-keymap-state-{name}-{pid}"));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("keymap test state dir");
            std::env::set_var("BAAZ_STATE_DIR", &dir);
            dir
        }
    }

    impl Drop for EnvLock {
        fn drop(&mut self) {
            match &self.state_dir {
                Some(value) => std::env::set_var("BAAZ_STATE_DIR", value),
                None => std::env::remove_var("BAAZ_STATE_DIR"),
            }
            match &self.deterministic {
                Some(value) => std::env::set_var("BAAZ_DETERMINISTIC", value),
                None => std::env::remove_var("BAAZ_DETERMINISTIC"),
            }
        }
    }

    /// The reachability test: a binding written in `keymap.json` must be
    /// installed by the real [`crate::app::bind_keys`], after the default,
    /// so it wins the tie. Reverting `bind_keys` to `build_bindings()`
    /// leaves only `cmd-n` and fails this.
    #[gpui::test]
    fn user_binding_overrides_the_default_through_bind_keys(cx: &mut TestAppContext) {
        let _env = EnvLock::hold();
        let dir = _env.point_state_at("override");
        std::fs::write(
            dir.join("keymap.json"),
            r#"[{ "context": "AuiRoot", "bindings": { "cmd-t": "NewSession" } }]"#,
        )
        .expect("keymap test file");
        cx.update(crate::app::bind_keys);
        let installed = cx.update(|cx| {
            let map = cx.key_bindings();
            let borrowed = map.borrow();
            rows_for(borrowed.bindings(), "NewSession")
        });
        assert_eq!(
            installed,
            vec![
                ("cmd-n".to_string(), Some("AuiRoot".to_string())),
                ("cmd-t".to_string(), Some("AuiRoot".to_string())),
            ],
            "the user binding installs after the default, so it wins the tie"
        );
    }

    /// `null` unbinds: the loader appends a `NoAction` binding that loads
    /// after the default for the same keystroke and context and consumes
    /// it — the same mechanism the terminal rows use to hand keys to the
    /// grid. gpui's own `bindings_for_action` then lists no live binding,
    /// which is what "fires nothing" means here.
    #[gpui::test]
    fn null_unbinds_so_the_keystroke_fires_nothing(cx: &mut TestAppContext) {
        let path = user_file("unbind", r#"[{ "context": "AuiRoot", "bindings": { "cmd-n": null } }]"#);
        let loaded = super::load_from_path(&path, false);
        assert!(loaded.warnings.is_empty(), "unbinding warns nothing: {:?}", loaded.warnings);
        cx.update(|cx| {
            cx.bind_keys(loaded.bindings);
        });
        let (last_action, live) = cx.update(|cx| {
            let map = cx.key_bindings();
            let borrowed = map.borrow();
            let last = borrowed
                .bindings()
                .rfind(|binding| key_id(binding) == "cmd-n" && context_text(binding).as_deref() == Some("AuiRoot"))
                .map(action_name)
                .unwrap_or("<missing>")
                .to_string();
            let live = borrowed.bindings_for_action(&crate::app::NewSession).count();
            (last, live)
        });
        assert_eq!(last_action, "NoAction", "the unbind loads after the default and consumes cmd-n");
        assert_eq!(live, 0, "gpui lists no live NewSession binding: cmd-n fires nothing");
    }

    /// An unknown action warns and installs nothing: the default stands
    /// alone. The assertion is the default, not the warning.
    #[test]
    fn unknown_action_warns_and_leaves_the_default_installed() {
        let path = user_file(
            "unknown-action",
            r#"[{ "context": "AuiRoot", "bindings": { "cmd-n": "NoSuchAction" } }]"#,
        );
        let loaded = super::load_from_path(&path, false);
        assert!(
            loaded.warnings.iter().any(|warning| warning.contains("NoSuchAction")),
            "an unknown action warns, naming it: {:?}",
            loaded.warnings
        );
        assert_eq!(
            rows_for(loaded.bindings.iter(), "NewSession"),
            vec![("cmd-n".to_string(), Some("AuiRoot".to_string()))],
            "the refused entry installs nothing: the default stands alone"
        );
    }

    /// An invalid context warns and the whole block is skipped, so the
    /// default is all that remains — and the would-be keystroke is bound
    /// nowhere.
    #[test]
    fn invalid_context_warns_and_keeps_the_default() {
        let path = user_file(
            "invalid-context",
            r#"[{ "context": "NoSuchContext", "bindings": { "cmd-alt-y": "NewSession" } }]"#,
        );
        let loaded = super::load_from_path(&path, false);
        assert!(
            loaded.warnings.iter().any(|warning| warning.contains("NoSuchContext")),
            "an invalid context warns, naming it: {:?}",
            loaded.warnings
        );
        assert_eq!(
            rows_for(loaded.bindings.iter(), "NewSession"),
            vec![("cmd-n".to_string(), Some("AuiRoot".to_string()))],
            "the skipped block installs nothing: the default stands alone"
        );
        assert!(
            binding_rows(&loaded.bindings).iter().all(|(_, key, _)| key != "cmd-alt-y"),
            "the would-be keystroke is bound nowhere"
        );
    }

    /// A duplicate `(keystroke, context)` in the user file warns and the
    /// first entry wins: exactly one `cmd-alt-y` survives, for the first
    /// action. (The fixture used to be `cmd-t`; B2a-H3 binds that to
    /// `NewBrowserTab`, so the free chord moved.)
    #[test]
    fn duplicate_keystroke_context_warns_and_keeps_the_first() {
        let path = user_file(
            "duplicate",
            r#"[{ "context": "AuiRoot", "bindings": { "cmd-alt-y": "NewSession" } },
                { "context": "AuiRoot", "bindings": { "cmd-alt-y": "OpenModelMenu" } }]"#,
        );
        let loaded = super::load_from_path(&path, false);
        assert!(
            loaded.warnings.iter().any(|warning| warning.contains("twice")),
            "a duplicate warns: {:?}",
            loaded.warnings
        );
        let rows = binding_rows(&loaded.bindings);
        let kept: Vec<_> = rows
            .iter()
            .filter(|(_, key, context)| (key == "cmd-alt-y" || key == "alt-cmd-y") && context.as_deref() == Some("AuiRoot"))
            .collect();
        assert_eq!(kept.len(), 1, "exactly one cmd-alt-y survives: {kept:?}");
        assert_eq!(kept[0].0, "NewSession", "the first entry wins");
    }

    /// The guarantee the reserved list exists for: a hand-written
    /// `keymap.json` that steals ⌘Q is refused at load — not only in a
    /// Settings UI that does not exist yet — and ⌘Q still quits. Deleting
    /// the reserved check from the load path appends the user binding after
    /// the default and fails this.
    #[test]
    fn reserved_cmd_q_is_refused_at_load_and_still_quits() {
        let path = user_file(
            "reserved",
            r#"[{ "context": "AuiRoot", "bindings": { "Cmd-Q": "NewSession" } }]"#,
        );
        let loaded = super::load_from_path(&path, false);
        assert!(
            loaded.warnings.iter().any(|warning| warning.contains("reserved")),
            "refusing ⌘Q warns: {:?}",
            loaded.warnings
        );
        let rows = binding_rows(&loaded.bindings);
        let cmd_q: Vec<_> = rows
            .iter()
            .filter(|(_, key, context)| key == "cmd-q" && context.as_deref() == Some("AuiRoot"))
            .collect();
        assert_eq!(cmd_q.len(), 1, "the refused entry installs nothing beside the default: {cmd_q:?}");
        assert_eq!(cmd_q[0].0, "QuitApp", "⌘Q still quits");
        assert!(
            rows.iter().all(|(action, key, _)| action != "NewSession" || key != "cmd-q"),
            "no user binding steals ⌘Q: {rows:?}"
        );
    }

    /// Under `BAAZ_DETERMINISTIC=1` a present `keymap.json` changes nothing:
    /// the load is exactly the defaults, with nothing to warn about.
    #[test]
    fn deterministic_mode_ignores_a_present_keymap() {
        let _env = EnvLock::hold();
        let dir = _env.point_state_at("deterministic");
        std::fs::write(
            dir.join("keymap.json"),
            r#"[{ "context": "AuiRoot", "bindings": { "cmd-t": "NewSession" } }]"#,
        )
        .expect("keymap test file");
        std::env::set_var("BAAZ_DETERMINISTIC", "1");
        let loaded = super::load();
        let defaults = vec![("cmd-n".to_string(), Some("AuiRoot".to_string()))];
        assert!(loaded.warnings.is_empty(), "ignored, so nothing to warn about: {:?}", loaded.warnings);
        assert_eq!(
            rows_for(loaded.bindings.iter(), "NewSession"),
            defaults,
            "the present file changes nothing"
        );
        let direct = super::load_from_path(&dir.join("keymap.json"), true);
        assert_eq!(
            rows_for(direct.bindings.iter(), "NewSession"),
            defaults,
            "the explicit flag ignores the file too"
        );
    }

    /// ⌘L focuses the address bar from anywhere at root level: the table
    /// carries the row with the pane grouping and label (removing it
    /// leaves only the webview's own context binding, which never fires
    /// while the native page holds the keyboard), and it builds a binding
    /// for that same action.
    #[test]
    fn cmd_l_focuses_the_address_bar_from_the_root() {
        let row = KEYMAP
            .iter()
            .find(|row| row.action == "FocusAddress")
            .expect("the keymap carries a FocusAddress row");
        assert_eq!(row.keystroke, "cmd-l");
        assert_eq!(row.context, Some(aui::keys::ROOT_CONTEXT));
        assert_eq!(row.category, "pane");
        assert_eq!(row.label, "Focus address bar");
        let bindings = build_bindings();
        let built = bindings
            .iter()
            .find(|binding| action_name(binding) == "FocusAddress")
            .expect("FocusAddress builds a binding");
        assert_eq!(key_id(built), "cmd-l");
        assert_eq!(context_text(built), Some(aui::keys::ROOT_CONTEXT.to_string()));
    }

    #[test]
    fn recovery_does_not_move_an_editors_corrected_keymap_aside() {
        let env = EnvLock::hold();
        let dir = env.point_state_at("corrected-during-recovery");
        let path = dir.join("keymap.json");
        let valid = r#"[{"bindings":{"cmd-alt-y":"NewSession"}}]"#;
        std::fs::write(&path, "{truncated").unwrap();
        super::BEFORE_KEYMAP_RECOVERY.with(|hook| hook.set(Some(|path| {
            let corrected = path.with_extension("tmp");
            std::fs::write(&corrected, r#"[{"bindings":{"cmd-alt-y":"NewSession"}}]"#).unwrap();
            std::fs::rename(corrected, path).unwrap();
        })));
        let _ = super::set_binding("OpenModelMenu", "cmd-y", Some("AuiRoot"));
        assert!(super::read_blocks(&path).unwrap().iter().any(|b| b.bindings.contains_key("cmd-alt-y")));
        assert!(!std::fs::read_dir(&dir).unwrap().flatten().any(|entry|
            entry.file_name().to_string_lossy().starts_with("keymap.json.corrupt-") &&
            std::fs::read_to_string(entry.path()).ok().as_deref() == Some(valid)));
    }

    /// A truncated file boots with exactly the defaults and warns once for
    /// the whole file, including where the original can be found.
    #[test]
    fn malformed_file_boots_with_defaults_and_warns_once() {
        let path = user_file("malformed", "{ truncated");
        let first = super::load_from_path(&path, false);
        assert_eq!(first.warnings.len(), 1);
        assert_eq!(std::fs::read_to_string(&path).as_deref().ok(), Some("{ truncated"));
        let loaded = super::load_from_path(&path, false);
        assert_eq!(loaded.warnings.len(), 1, "one warning for the whole file: {:?}", loaded.warnings);
        assert_eq!(
            binding_rows(&loaded.bindings),
            binding_rows(&super::build_bindings()),
            "a malformed file is exactly the defaults"
        );
    }

    /// The write path round-trips through the file the loader reads: set a
    /// rebind, see it load after the default; clear it, see the default
    /// stand alone; unbind it, see `null` consume the keystroke; clear
    /// again, see the default back. Reserved keystrokes refuse on the way
    /// in, so the UI and a hand-edited file cannot disagree.
    #[test]
    fn set_clear_and_unbind_round_trip_through_the_file() {
        let _env = EnvLock::hold();
        let dir = _env.point_state_at("round-trip");
        let path = dir.join("keymap.json");
        let defaults = vec![("cmd-n".to_string(), Some("AuiRoot".to_string()))];

        super::set_binding("NewSession", "cmd-t", Some("AuiRoot")).expect("set a binding");
        let file = std::fs::read_to_string(&path).expect("the write lands in the file");
        assert!(file.contains("cmd-t") && file.contains("NewSession"), "the file holds the rebind: {file}");
        let loaded = super::load_from_path(&path, false);
        assert_eq!(
            rows_for(loaded.bindings.iter(), "NewSession").last(),
            Some(&("cmd-t".to_string(), Some("AuiRoot".to_string()))),
            "the rebind loads after the default, so it wins"
        );

        super::clear_binding("NewSession", Some("AuiRoot")).expect("clear restores the default");
        let loaded = super::load_from_path(&path, false);
        assert_eq!(
            rows_for(loaded.bindings.iter(), "NewSession"),
            defaults,
            "clearing restores the default"
        );

        super::unbind_binding("NewSession", Some("AuiRoot")).expect("unbind writes null");
        let loaded = super::load_from_path(&path, false);
        let last = binding_rows(&loaded.bindings)
            .into_iter()
            .rfind(|(_, key, context)| key == "cmd-n" && context == &Some("AuiRoot".to_string()))
            .map(|(action, _, _)| action);
        assert_eq!(last.as_deref(), Some("NoAction"), "unbinding writes null at the default keystroke");

        super::clear_binding("NewSession", Some("AuiRoot")).expect("clear removes the null");
        let loaded = super::load_from_path(&path, false);
        assert_eq!(
            rows_for(loaded.bindings.iter(), "NewSession"),
            defaults,
            "clearing the null brings the default back"
        );

        assert!(
            matches!(
                super::set_binding("NewSession", "cmd-q", Some("AuiRoot")),
                Err(super::KeymapError::Reserved { .. })
            ),
            "⌘Q refuses through the write path too"
        );
        assert!(
            matches!(
                super::unbind_binding("QuitApp", Some("AuiRoot")),
                Err(super::KeymapError::Reserved { .. })
            ),
            "⌘Q stays bound"
        );
    }

    /// Every write leaves a complete file and no temporary beside it: the
    /// seed block survives the write intact, and the directory holds only
    /// `keymap.json`. Crash-atomicity itself is [`crate::store::write_atomic`]'s
    /// contract — write beside, then rename — covered by its own test; this
    /// pins that the keymap's writers go through it.
    #[test]
    fn a_write_leaves_a_complete_file_and_no_temporary() {
        let _env = EnvLock::hold();
        let dir = _env.point_state_at("atomic");
        std::fs::write(
            dir.join("keymap.json"),
            r#"[{ "context": null, "bindings": { "cmd-o": "OpenSettings" } }]"#,
        )
        .expect("seed file");
        super::set_binding("NewSession", "cmd-t", Some("AuiRoot")).expect("a second write");
        let entries: Vec<String> = std::fs::read_dir(&dir)
            .expect("state dir")
            .map(|entry| entry.expect("dir entry").file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["keymap.json".to_string()], "no temporary beside the file: {entries:?}");
        let text = std::fs::read_to_string(dir.join("keymap.json")).expect("the file");
        let blocks: Vec<serde_json::Value> = serde_json::from_str(&text).expect("complete JSON, never half a write");
        assert_eq!(blocks.len(), 2, "the seed block and the write are both there: {text}");
        assert!(text.contains("cmd-o") && text.contains("cmd-t"), "both bindings survive: {text}");
    }

    /// Whether the claimed set holds `keystroke`, parsed structurally.
    fn claimed_has(claimed: &[gpui::Keystroke], keystroke: &str) -> bool {
        let parsed = crate::keymap::parse_keystroke(keystroke).expect("the test's own keystroke parses");
        claimed.contains(&parsed)
    }

    /// The claimed set carries the app shortcuts a focused page must hand
    /// back: Baaz rows at the root (`cmd-l`, `cmd-n`, `cmd-,`,
    /// `cmd-shift-b`, `cmd-alt-b`) and the library's own (`cmd-k`,
    /// `cmd-\`), in one set.
    #[test]
    fn claimed_set_contains_app_shortcuts() {
        let claimed = super::claimed_shortcuts(&super::build_bindings());
        for keystroke in ["cmd-k", "cmd-l", "cmd-n", "cmd-,", "cmd-shift-b", "cmd-\\", "cmd-alt-b"] {
            assert!(claimed_has(&claimed, keystroke), "{keystroke:?} must be claimed");
        }
    }

    /// The mode switch's own row: ⌥⌘B binds `ToggleBrowseMode` at the
    /// root, so a focused page hands it back — the AuiRoot context is
    /// what puts it in the claimed set.
    #[test]
    fn browse_toggle_is_bound_and_claimed_at_the_root() {
        let row = super::KEYMAP
            .iter()
            .find(|row| row.action == "ToggleBrowseMode")
            .expect("a ToggleBrowseMode row");
        assert_eq!(row.keystroke, "cmd-alt-b");
        assert_eq!(row.context, Some(aui::keys::ROOT_CONTEXT));
        assert_eq!(row.category, "pane");
        assert_eq!(row.label, "Switch between Sessions and Browse");
        let claimed = super::claimed_shortcuts(&super::build_bindings());
        assert!(claimed_has(&claimed, "cmd-alt-b"), "⌥⌘B must be claimed");
    }

    /// B2a-H3: every Browse tab shortcut is a table row in the right
    /// context — ⌘T at the root (so it fires from Sessions too, where
    /// the handler switches to Browse first), the rest in `BaazBrowse`
    /// (so Sessions keeps ⌘W closing the window and ⌘N untouched).
    #[test]
    fn browse_tab_shortcuts_are_bound_in_their_contexts() {
        let browse = Some(crate::app::BROWSE_CONTEXT);
        let root = Some(aui::keys::ROOT_CONTEXT);
        for (action, keystroke, context) in [
            ("NewBrowserTab", "cmd-t", root),
            ("CloseBrowseTab", "cmd-w", browse),
            ("ReopenBrowseTab", "cmd-shift-t", browse),
            ("BrowseTab1", "cmd-1", browse),
            ("BrowseTab2", "cmd-2", browse),
            ("BrowseTab3", "cmd-3", browse),
            ("BrowseTab4", "cmd-4", browse),
            ("BrowseTab5", "cmd-5", browse),
            ("BrowseTab6", "cmd-6", browse),
            ("BrowseTab7", "cmd-7", browse),
            ("BrowseTab8", "cmd-8", browse),
            ("BrowseTabLast", "cmd-9", browse),
            ("MoveBrowseTabUp", "cmd-alt-up", browse),
            ("MoveBrowseTabDown", "cmd-alt-down", browse),
            ("FindInPage", "cmd-f", browse),
            ("CopyLink", "cmd-shift-c", browse),
            ("DevTools", "alt-cmd-i", browse),
        ] {
            let row = super::KEYMAP
                .iter()
                .find(|row| row.action == action)
                .unwrap_or_else(|| panic!("keymap has no {action} row"));
            assert_eq!(row.keystroke, keystroke, "{action} rides the wrong chord");
            assert_eq!(row.context, context, "{action} binds in the wrong context");
            assert_eq!(row.category, "pane", "{action} lists outside the pane group");
            assert!(!row.label.is_empty(), "{action} has no Settings label");
        }
        // Sessions' own chords stand exactly where they were.
        let new = super::KEYMAP
            .iter()
            .find(|row| row.action == "NewSession")
            .expect("a NewSession row");
        assert_eq!((new.keystroke, new.context), ("cmd-n", root));
        let close = super::KEYMAP
            .iter()
            .find(|row| row.action == "CloseWindow")
            .expect("a CloseWindow row");
        assert_eq!((close.keystroke, close.context), ("cmd-w", root));
    }

    /// B2a-H3: every Browse chord is claimed while a page holds the
    /// keyboard — the `BaazBrowse` rows through the extended claimed
    /// set — while the page keeps its editing keys.
    #[test]
    fn browse_tab_shortcuts_are_all_claimed() {
        let claimed = super::claimed_shortcuts(&super::build_bindings());
        for keystroke in [
            "cmd-t",
            "cmd-w",
            "cmd-shift-t",
            "cmd-1",
            "cmd-8",
            "cmd-9",
            "cmd-alt-up",
            "cmd-alt-down",
        ] {
            assert!(claimed_has(&claimed, keystroke), "{keystroke:?} must be claimed");
        }
        super::refresh_claimed_keys(&super::build_bindings());
        // The thread-local starts in Sessions: Browse-only chords claim
        // only once the live mode says Browse (see
        // `claims_filter_browse_chords_by_live_mode` for both halves).
        super::set_claim_live_browse(true);
        assert!(super::claims_keystroke("cmd-alt-down"), "⌥⌘↓ is claimed");
        assert!(!super::claims_keystroke("cmd-c"), "the page keeps ⌘C");
        super::set_claim_live_browse(false);
    }

    /// The claimed set never takes what belongs to the page or the typing:
    /// editing keys (`cmd-c`, `cmd-v`, `cmd-a`, `cmd-z`), ⌃C (terminals and
    /// editors in web pages), bare keys (`enter`, `a`) and shift-only keys
    /// (`shift-a`).
    #[test]
    fn claimed_set_excludes_page_and_typing_keys() {
        let claimed = super::claimed_shortcuts(&super::build_bindings());
        for keystroke in ["cmd-c", "cmd-v", "cmd-a", "cmd-z", "ctrl-c", "enter", "a", "shift-a"] {
            assert!(!claimed_has(&claimed, keystroke), "{keystroke:?} must not be claimed");
        }
    }

    /// A user rebinding moves the key in the set: unbinding ⌘N and binding
    /// ⌘T to NewSession swaps one for the other, through the same loader
    /// the app installs.
    #[test]
    fn user_rebinding_moves_the_key_in_the_claimed_set() {
        let path = user_file(
            "reclaim",
            r#"[{ "context": "AuiRoot", "bindings": { "cmd-n": null } },
                { "context": "AuiRoot", "bindings": { "cmd-t": "NewSession" } }]"#,
        );
        let loaded = super::load_from_path(&path, false);
        assert!(loaded.warnings.is_empty(), "the rebind warns nothing: {:?}", loaded.warnings);
        let claimed = super::claimed_shortcuts(&loaded.bindings);
        assert!(!claimed_has(&claimed, "cmd-n"), "the unbound ⌘N leaves the set");
        assert!(claimed_has(&claimed, "cmd-t"), "the rebound ⌘T joins the set");
    }

    /// Unbinding a library key hands it back too: the library keys seed the
    /// claimed set before the bindings run, so a user `null` evicts ⌘K
    /// instead of the seed re-adding it afterwards — while the rest of the
    /// set stands untouched.
    #[test]
    fn user_unbind_of_a_library_key_leaves_it_with_the_page() {
        let path = user_file("unbind-library", r#"[{ "context": "AuiRoot", "bindings": { "cmd-k": null } }]"#);
        let loaded = super::load_from_path(&path, false);
        assert!(loaded.warnings.is_empty(), "unbinding warns nothing: {:?}", loaded.warnings);
        let claimed = super::claimed_shortcuts(&loaded.bindings);
        assert!(!claimed_has(&claimed, "cmd-k"), "the unbound library ⌘K stays with the page");
        assert!(claimed_has(&claimed, "cmd-l"), "the rest of the set is untouched");
    }

    /// docs/90 7.4 (F-024): ⌘V with the composer's text field focused
    /// resolves to `PasteMaybeImage`, not the field's own text-only `Paste`
    /// — the library binds `cmd-v` on `Input`, which matches deeper than
    /// `BaazComposer`, so without the field-depth twin an image on the
    /// clipboard pasted nothing. Outside the composer the field's paste
    /// stays the field's.
    #[test]
    fn cmd_v_in_the_composer_field_is_paste_maybe_image() {
        // Libraries bind first (gpui-base's `Input` paste), Baaz after.
        let mut bindings = vec![gpui::KeyBinding::new("cmd-v", gpui_kit::base::input::Paste, Some("Input"))];
        bindings.extend(super::build_bindings());
        let keymap = gpui::Keymap::new(bindings);
        let ctx = |source: &str| gpui::KeyContext::parse(source).expect("a context");
        let winner = |stack: &[gpui::KeyContext]| -> Option<String> {
            let keystroke = gpui::Keystroke::parse("cmd-v").expect("a keystroke");
            let (found, _) = keymap.bindings_for_input(&[keystroke], stack);
            found.first().map(|binding| binding.action().name().rsplit("::").next().unwrap_or_default().to_owned())
        };
        let root = ctx(aui::keys::ROOT_CONTEXT);
        let composer = ctx(crate::app::COMPOSER_CONTEXT);
        let field = ctx("Input");
        assert_eq!(winner(&[root.clone(), composer.clone(), field.clone()]).as_deref(), Some("PasteMaybeImage"));
        assert_eq!(winner(&[root.clone(), composer]).as_deref(), Some("PasteMaybeImage"), "a chip focused");
        assert_eq!(winner(&[root, field]).as_deref(), Some("Paste"), "another field keeps its own paste");
    }

    /// docs/82 7.5: ⌘F opens the transcript's find at the Sessions root, and
    /// never takes ⌘F from Browse (whose root wears `BaazBrowse`), Settings
    /// or Skills (deeper nodes), nor ⌘G from anything; the find keys stay out
    /// of the set a focused web page yields to the app.
    #[test]
    fn transcript_find_keys_never_take_cmd_f_from_browse_settings_or_skills() {
        let keymap = gpui::Keymap::new(super::build_bindings());
        let ctx = |source: &str| gpui::KeyContext::parse(source).expect("a context");
        let winner = |key: &'static str, stack: &[gpui::KeyContext]| -> Option<String> {
            let keystroke = gpui::Keystroke::parse(key).expect("a keystroke");
            let (found, _) = keymap.bindings_for_input(&[keystroke], stack);
            found.first().map(|binding| binding.action().name().rsplit("::").next().unwrap_or_default().to_owned())
        };
        let sessions_root = ctx(aui::keys::ROOT_CONTEXT);
        let browse_root = ctx(crate::app::BROWSE_ROOT_CONTEXT);
        // Sessions, focus anywhere under the root (the composer included).
        assert_eq!(winner("cmd-f", std::slice::from_ref(&sessions_root)).as_deref(), Some("FindInTranscript"));
        assert_eq!(winner("cmd-f", &[sessions_root.clone(), ctx(crate::app::COMPOSER_CONTEXT)]).as_deref(), Some("FindInTranscript"));
        assert_eq!(winner("cmd-g", std::slice::from_ref(&sessions_root)).as_deref(), Some("FindNextInTranscript"));
        assert_eq!(winner("cmd-shift-g", std::slice::from_ref(&sessions_root)).as_deref(), Some("FindPrevInTranscript"));
        // Browse keeps its own find.
        assert_eq!(winner("cmd-f", std::slice::from_ref(&browse_root)).as_deref(), Some("FindInPage"));
        assert_eq!(winner("cmd-g", std::slice::from_ref(&browse_root)), None);
        // Settings and Skills keep their search fields.
        assert_eq!(winner("cmd-f", &[sessions_root.clone(), ctx(crate::app::SETTINGS_CONTEXT)]).as_deref(), Some("SettingsFind"));
        assert_eq!(winner("cmd-f", &[sessions_root.clone(), ctx(crate::skills_page::SKILLS_CONTEXT)]).as_deref(), Some("SkillsFind"));
        // A focused page keeps ⌘F and ⌘G in Sessions: the find rows are not
        // app-level claims, so ⌘F stays Browse-only and ⌘G unclaimed.
        let bindings = super::build_bindings();
        assert!(claimed_has(&super::browse_only_shortcuts(&bindings), "cmd-f"));
        assert!(!claimed_has(&super::claimed_shortcuts(&bindings), "cmd-g"));
        // The rows list under the transcript in Settings › Shortcuts.
        for action in ["FindInTranscript", "FindNextInTranscript", "FindPrevInTranscript"] {
            let row = super::KEYMAP.iter().find(|row| row.action == action).expect("a row");
            assert_eq!(row.category, "transcript");
            assert_eq!(row.context, Some(crate::app::SESSIONS_ROOT_CONTEXT));
        }
    }

    /// B2a-H3b: the `BaazBrowse`-only subset is exactly the chords that
    /// bind in `BaazBrowse` and nowhere app-level — ⌘⇧T, ⌘1–⌘9, ⌥⌘↑/↓ —
    /// while the dual-bound chords (⌘W, ⌘T) stay out of it.
    #[test]
    fn browse_only_subset_holds_exactly_the_browse_only_chords() {
        let only = super::browse_only_shortcuts(&super::build_bindings());
        for keystroke in [
            "cmd-shift-t",
            "cmd-1",
            "cmd-8",
            "cmd-9",
            "cmd-alt-up",
            "cmd-alt-down",
            "cmd-f",
            "cmd-shift-c",
            "alt-cmd-i",
        ] {
            assert!(claimed_has(&only, keystroke), "{keystroke:?} is Browse-only");
        }
        for keystroke in ["cmd-w", "cmd-t", "cmd-k", "cmd-c"] {
            assert!(!claimed_has(&only, keystroke), "{keystroke:?} is not Browse-only");
        }
    }

    /// B2a-H3b: the claim check filters that subset by the live mode. In
    /// Sessions a page keeps ⌘1–⌘9, ⌘⇧T and ⌥⌘↑/↓ while ⌘W and ⌘T still
    /// claim (their Sessions handlers need them); in Browse everything
    /// claims. The snapshot itself never changes on a switch.
    #[test]
    fn claims_filter_browse_chords_by_live_mode() {
        super::refresh_claimed_keys(&super::build_bindings());
        super::set_claim_live_browse(false);
        for keystroke in ["cmd-1", "cmd-9", "cmd-shift-t", "cmd-alt-up", "cmd-alt-down"] {
            assert!(!super::claims_keystroke(keystroke), "Sessions keeps {keystroke:?}");
        }
        assert!(super::claims_keystroke("cmd-w"), "Sessions still claims ⌘W for CloseWindow");
        assert!(super::claims_keystroke("cmd-t"), "Sessions still claims ⌘T for NewBrowserTab");
        super::set_claim_live_browse(true);
        for keystroke in ["cmd-1", "cmd-9", "cmd-shift-t", "cmd-alt-up", "cmd-alt-down", "cmd-w", "cmd-t"] {
            assert!(super::claims_keystroke(keystroke), "Browse claims {keystroke:?}");
        }
        super::set_claim_live_browse(false);
    }

    /// The thread-local snapshot the CEF router reads: refreshed from the
    /// defaults it claims ⌘K structurally (`shift-cmd-d` matches the
    /// `cmd-shift-d` row) and refuses the page's keys and garbage.
    #[test]
    fn claims_snapshot_matches_structurally_not_as_strings() {
        super::refresh_claimed_keys(&super::build_bindings());
        assert!(super::claims_keystroke("cmd-k"), "⌘K is claimed");
        assert!(
            super::claims_keystroke("shift-cmd-d"),
            "modifier order never matters: the ⌘⇧D row matches"
        );
        assert!(!super::claims_keystroke("cmd-c"), "the page keeps ⌘C");
        assert!(!super::claims_keystroke("a"), "typing reaches the page");
        assert!(super::claims_keystroke("cmd-alt-b"), "⌥⌘B switches modes");
        assert!(!super::claims_keystroke("not-a-keystroke-["), "garbage claims nothing");
    }
}
