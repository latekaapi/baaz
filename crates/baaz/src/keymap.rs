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
    KeymapEntry { action: "ToggleContextMeter", keystroke: "cmd-shift-u", context: Some(crate::app::COMPOSER_CONTEXT), category: "composer", label: "Show the context window's breakdown" },
    KeymapEntry { action: "Interrupt", keystroke: "ctrl-c", context: Some(aui::keys::ROOT_CONTEXT), category: "turn", label: "Stop the running turn" },
    KeymapEntry { action: "NewSession", keystroke: "cmd-n", context: Some(aui::keys::ROOT_CONTEXT), category: "session", label: "New session" },
    KeymapEntry { action: "AddProject", keystroke: "cmd-shift-o", context: Some(aui::keys::ROOT_CONTEXT), category: "project", label: "Add project" },
    KeymapEntry { action: "OpenModelMenu", keystroke: "cmd-shift-m", context: Some(aui::keys::ROOT_CONTEXT), category: "picker", label: "Open model picker" },
    KeymapEntry { action: "OpenEffortMenu", keystroke: "ctrl-cmd-e", context: Some(aui::keys::ROOT_CONTEXT), category: "picker", label: "Open reasoning-effort picker" },
    KeymapEntry { action: "OpenModeMenu", keystroke: "cmd-shift-p", context: Some(aui::keys::ROOT_CONTEXT), category: "picker", label: "Open approval-mode picker" },
    KeymapEntry { action: "FocusSearch", keystroke: "cmd-shift-f", context: Some(aui::keys::ROOT_CONTEXT), category: "search", label: "Focus sidebar search" },
    KeymapEntry { action: "CloseWindow", keystroke: "cmd-w", context: Some(crate::app::SESSIONS_ROOT_CONTEXT), category: "window", label: "Close window" },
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
/// ⌘V met the same wall: the textarea binds `cmd-v` →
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
        "ToggleContextMeter" => Some(gpui::KeyBinding::new(keystroke, crate::app::ToggleContextMeter, context)),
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

/// The Sessions-root actions a focused page keeps: its own find answers ⌘F
/// and ⌘G there, so the transcript's find never claims them.
const PAGE_KEEPS_IN_SESSIONS: &[&str] = &["FindInTranscript", "FindNextInTranscript", "FindPrevInTranscript"];

/// Whether a binding in `context` claims its chord from a focused page as an
/// app-level key, in either mode: a root row, or a Sessions-root row (bound
/// `AuiRoot && !BaazBrowse` so that Browse's same-node `BaazBrowse` row
/// never ties it — docs/95 6.4) other than the ones the page keeps. ⌘W is
/// such a row: `CloseWindow` in Sessions, `CloseBrowseTab` in Browse, so it
/// claims in both modes, as it did when both bound on the root node.
fn claims_at_root(context: &str, binding: &gpui::KeyBinding) -> bool {
    context == aui::keys::ROOT_CONTEXT
        || (context == crate::app::SESSIONS_ROOT_CONTEXT
            && !binding
                .action()
                .name()
                .rsplit("::")
                .next()
                .is_some_and(|action| PAGE_KEEPS_IN_SESSIONS.contains(&action)))
}

/// The app-level keystrokes claimed while a Chromium page holds the keyboard:
/// [`AUI_ROOT_KEYS`] first, then the single-keystroke bindings from
/// `bindings` (the loaded keymap — defaults plus the user file) whose context
/// is global (`None`), `AuiRoot` (or Sessions-root, see [`claims_at_root`]),
/// or [`crate::app::BROWSE_CONTEXT`], minus
/// [`PAGE_OWNED`] and typing keys.
/// The library keys seed the set before the bindings run so the user file
/// still gets the last word: a `null` eviction removes a library key exactly
/// like a table row. Pure and not behind the `cef` feature, so unit tests
/// pin it without a page.
///
/// The `BaazBrowse` rows join the set unconditionally — not only while
/// Browse is current. Claiming only takes the keystroke back from the page;
/// gpui's own context dispatch still scopes what fires, so in Sessions ⌘W
/// reaches `CloseWindow` (bound Sessions-only) while in Browse it reaches
/// `CloseBrowseTab`. A mode-dependent snapshot would go stale on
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
                claims_at_root(&context, binding) || context == crate::app::BROWSE_CONTEXT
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
                } else if claims_at_root(&context, binding) {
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
/// keymap" creates it: one empty global block, valid as it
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
    /// Another action already fires on the keystroke in the same context:
    /// carries the keystroke and that action's label (A-059). Taking it
    /// silently would leave two rows on one keycap.
    Taken {
        keystroke: String,
        by: String,
    },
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
            KeymapError::Taken { keystroke, by } => {
                write!(f, "{} already does \u{201c}{by}\u{201d}. Rebind that one first.", crate::settings::keystroke_glyphs(keystroke))
            }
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
/// holds a duplicate pair the loader would have to resolve. The action's
/// shipped keystrokes in the context are written as `null` (A-059): a
/// rebind replaces the default, never adds a second keycap beside it.
///
/// A keystroke another action already fires on in the context is refused
/// with [`KeymapError::Taken`], naming that action: taking it silently
/// left two rows on one keycap and one of them dead.
pub fn set_binding(action: &str, keystroke: &str, context: Option<&str>) -> Result<Option<String>, KeymapError> {
    let (action, key, context) = check_write(action, keystroke, context)?;
    if let Some(other) = effective_bindings()
        .into_iter()
        .find(|row| row.keystroke == key && row.context == context && row.action != action)
    {
        return Err(KeymapError::Taken { keystroke: key, by: other.label });
    }
    let defaults: Vec<String> = KEYMAP
        .iter()
        .filter(|row| row.action == action && row.context == context.as_deref())
        .map(|row| normalise_keystroke(row.keystroke))
        .filter(|default| *default != key)
        .collect();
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
            for default in defaults {
                block.bindings.entry(default).or_insert(None);
            }
        }
        None => {
            let mut bindings = std::collections::BTreeMap::new();
            bindings.insert(key, Some(action));
            for default in defaults {
                bindings.entry(default).or_insert(None);
            }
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
mod tests;
