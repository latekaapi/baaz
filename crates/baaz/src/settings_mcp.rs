//! Settings › MCP's own servers (docs/90 4.6, concept 4): "Add an MCP
//! server" and each added server's Edit and Remove.
//!
//! The list and its values live in [`baaz_core::mcp_servers`]
//! (`<state>/mcp-servers.json`, the values in the Keychain); every session
//! opened after a change gets the list, on each provider that takes it
//! (`ProviderTrait::AddedMcp`, rule 13). The page reads the list when it
//! opens and after each change, never per frame. The sheet is the
//! library's modal panel over the settings surface (the gallery's
//! `overlay/mcp-add`), like the Skills page's own dialogs.
//!
//! Owner of the state (rule 9): [`McpAdded`], one field on
//! [`SettingsPage`].

use aui::data::{button, segmented, settings_row, ButtonSize};
use aui::overlay::modal_panel;
use aui::util::{h_flex, v_flex};
use aui_tokens::{scale, ActiveAui, AuiStyled, TextRole};
use baaz_core::mcp_servers::{self, Draft, StoredServer, StoredTransport};
use gpui::{div, prelude::*, px, AnyElement, Context, Entity, Focusable as _, SharedString, Window};
use gpui_kit::base::input::TextareaState;
use gpui_kit::component::input::Textarea;

use crate::settings::SettingsPage;

/// The sheet's width: the Skills page's dialogs' measure.
const SHEET_W: f32 = 520.0;

/// What a server runs as, the sheet's segmented control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ServerKind {
    /// A command on this Mac (stdio).
    Command,
    /// An address (streamable HTTP).
    Url,
}

impl ServerKind {
    const ALL: [ServerKind; 2] = [ServerKind::Command, ServerKind::Url];

    fn label(self) -> &'static str {
        match self {
            ServerKind::Command => "Command",
            ServerKind::Url => "URL",
        }
    }
}

/// What happens to Settings › MCP's added servers
/// ([`SettingsPage::mcp_intent`]).
pub(crate) enum McpIntent {
    /// Open the sheet: to add, or on a stored server by name.
    Open(Option<String>),
    /// Close it unsaved.
    Close,
    /// Switch it between a command and a URL.
    Kind(ServerKind),
    /// Save it (off the UI thread).
    Save,
    /// The save landed.
    Saved(Result<(), String>),
    /// A row's Remove pressed (the second press removes).
    Remove(String),
    /// The remove landed.
    Removed(Result<(), String>),
    /// Re-read the list (a capture's step).
    #[cfg(feature = "probe")]
    Reload,
}

/// The open sheet: its fields, which server it edits, and the last refusal.
pub(crate) struct McpSheet {
    /// The server being edited, by its stored name; `None` adds one.
    pub(crate) editing: Option<String>,
    pub(crate) kind: ServerKind,
    pub(crate) name: Entity<TextareaState>,
    pub(crate) command: Entity<TextareaState>,
    pub(crate) env: Entity<TextareaState>,
    pub(crate) url: Entity<TextareaState>,
    pub(crate) headers: Entity<TextareaState>,
    /// What stopped the last Save, in the sheet's words.
    pub(crate) error: Option<String>,
    /// A save is running (the Keychain is written off the UI thread).
    pub(crate) saving: bool,
}

/// Settings › MCP's added servers: the list as last read, the sheet when
/// open, and the row whose Remove is armed.
#[derive(Default)]
pub(crate) struct McpAdded {
    /// The stored servers, read on open and after each change.
    pub(crate) servers: Vec<StoredServer>,
    /// The Add / Edit sheet.
    pub(crate) sheet: Option<McpSheet>,
    /// The server whose Remove was pressed once: a second press removes.
    pub(crate) remove_armed: Option<String>,
}

impl McpAdded {
    /// Re-read the list from the state dir.
    pub(crate) fn reload(&mut self) {
        self.servers = mcp_servers::load(&crate::store::support_dir());
        self.remove_armed = None;
    }
}

/// The values store this build uses: memory in a unit test (never the
/// person's Keychain), else the app's ([`mcp_servers::secret_store`]).
fn secrets() -> &'static dyn mcp_servers::SecretStore {
    #[cfg(test)]
    {
        static MEMORY: std::sync::OnceLock<mcp_servers::MemorySecrets> = std::sync::OnceLock::new();
        MEMORY.get_or_init(mcp_servers::MemorySecrets::default)
    }
    #[cfg(not(test))]
    mcp_servers::secret_store()
}

/// The sheet's fields as a draft, or what is wrong with them.
pub(crate) fn draft_from(kind: ServerKind, name: &str, command: &str, env: &str, url: &str, headers: &str) -> Result<Draft, String> {
    let (transport, values) = match kind {
        ServerKind::Command => {
            let (command, args) = mcp_servers::split_command_line(command)?;
            let (keys, values) = mcp_servers::parse_pairs(env, '=').map_err(|error| format!("Environment: {error}"))?;
            (StoredTransport::Stdio { command, args, env: keys }, values)
        }
        ServerKind::Url => {
            let (keys, values) = mcp_servers::parse_pairs(headers, ':').map_err(|error| format!("Headers: {error}"))?;
            (StoredTransport::Http { url: url.trim().to_owned(), headers: keys }, values)
        }
    };
    let draft = Draft { name: name.trim().to_owned(), transport, values };
    mcp_servers::check(&draft)?;
    Ok(draft)
}

/// Whether every provider offered now takes added servers; the ones that
/// do not are named on their own section (rule 14).
pub(crate) fn takes_added(id: crate::providers::ProviderId) -> bool {
    id.has(provider::ProviderTrait::AddedMcp)
}

fn text_state(placeholder: &str, rows: usize, value: &str, window: &mut Window, cx: &mut Context<SettingsPage>) -> Entity<TextareaState> {
    let value = value.to_owned();
    let placeholder = placeholder.to_owned();
    cx.new(move |cx| {
        let mut state = aui::composer::composer_state_rows(&placeholder, rows, rows.max(1) * 2, window, cx);
        if !value.is_empty() {
            state.set_value(value, window, cx);
        }
        state
    })
}

impl SettingsPage {
    /// Every change to Settings › MCP's added servers, their sheet and an
    /// armed Remove, and the page's one redraw for it (the state's owner
    /// notifies once). `window` is needed only to open the sheet (its
    /// fields are made and focused); without one an open does nothing.
    pub(crate) fn mcp_intent(&mut self, intent: McpIntent, window: Option<&mut Window>, cx: &mut Context<Self>) {
        match intent {
            McpIntent::Open(editing) => {
                if let Some(window) = window {
                    self.open_mcp_sheet(editing, window, cx);
                }
            }
            McpIntent::Close => self.mcp_added.sheet = None,
            McpIntent::Kind(kind) => {
                if let Some(sheet) = self.mcp_added.sheet.as_mut() {
                    sheet.kind = kind;
                    sheet.error = None;
                }
            }
            McpIntent::Save => self.save_mcp_sheet(cx),
            McpIntent::Saved(Ok(())) => {
                self.mcp_added.sheet = None;
                self.mcp_added.reload();
            }
            McpIntent::Saved(Err(error)) => {
                if let Some(sheet) = self.mcp_added.sheet.as_mut() {
                    sheet.saving = false;
                    sheet.error = Some(error);
                }
            }
            McpIntent::Remove(name) => self.press_remove_mcp(name, cx),
            McpIntent::Removed(result) => {
                self.mcp_added.reload();
                if let Err(error) = result {
                    self.overlays.update(cx, |overlays, cx| overlays.toast("Could not remove the server", error, cx));
                }
            }
            #[cfg(feature = "probe")]
            McpIntent::Reload => self.mcp_added.reload(),
        }
        cx.notify();
    }

    /// Open the sheet: empty to add, or filled from `editing`'s stored
    /// fields (each value shown as [`mcp_servers::KEEP`], which keeps it).
    fn open_mcp_sheet(&mut self, editing: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let stored = editing.as_ref().and_then(|name| self.mcp_added.servers.iter().find(|server| &server.name == name).cloned());
        let (kind, command, env, url, headers) = match stored.as_ref().map(|server| &server.transport) {
            Some(StoredTransport::Stdio { command, args, .. }) => {
                let line = std::iter::once(command).chain(args).map(|word| quote_word(word)).collect::<Vec<_>>().join(" ");
                (ServerKind::Command, line, stored.as_ref().map(mcp_servers::edit_pairs).unwrap_or_default(), String::new(), String::new())
            }
            Some(StoredTransport::Http { url, .. }) => {
                (ServerKind::Url, String::new(), String::new(), url.clone(), stored.as_ref().map(mcp_servers::edit_pairs).unwrap_or_default())
            }
            None => (ServerKind::Command, String::new(), String::new(), String::new(), String::new()),
        };
        let name = stored.as_ref().map(|server| server.name.clone()).unwrap_or_default();
        let sheet = McpSheet {
            editing: stored.map(|server| server.name),
            kind,
            name: text_state("dataforseo", 1, &name, window, cx),
            command: text_state("npx -y @scope/server", 1, &command, window, cx),
            env: text_state("API_KEY=…  (one per line)", 2, &env, window, cx),
            url: text_state("https://mcp.example.com/mcp", 1, &url, window, cx),
            headers: text_state("Authorization: Bearer …  (one per line)", 2, &headers, window, cx),
            error: None,
            saving: false,
        };
        let focus = sheet.name.focus_handle(cx);
        self.mcp_added.sheet = Some(sheet);
        self.mcp_added.remove_armed = None;
        window.focus(&focus, cx);
    }

    /// Whether the sheet stands open (Escape closes it first).
    pub(crate) fn mcp_sheet_open(&self) -> bool {
        self.mcp_added.sheet.is_some()
    }

    /// Save the sheet: checked here, then the values into the Keychain and
    /// the list into its file off the UI thread; the sheet closes and the
    /// list re-reads when it lands, or the sheet says what stopped it.
    fn save_mcp_sheet(&mut self, cx: &mut Context<Self>) {
        let Some(sheet) = self.mcp_added.sheet.as_mut() else { return };
        if sheet.saving {
            return;
        }
        let read = |state: &Entity<TextareaState>| state.read(cx).value().to_string();
        let draft = draft_from(sheet.kind, &read(&sheet.name), &read(&sheet.command), &read(&sheet.env), &read(&sheet.url), &read(&sheet.headers));
        let draft = match draft {
            Ok(draft) => draft,
            Err(error) => {
                sheet.error = Some(error);
                return;
            }
        };
        sheet.saving = true;
        sheet.error = None;
        let editing = sheet.editing.clone();
        let state = crate::store::support_dir();
        let save = cx.background_spawn(async move { mcp_servers::save(&state, secrets(), draft, editing.as_deref()) });
        cx.spawn(async move |this, cx| {
            let result = save.await;
            let _ = this.update(cx, |this, cx| this.mcp_intent(McpIntent::Saved(result), None, cx));
        })
        .detach();
    }

    /// A row's Remove: the first press arms it, the second removes the
    /// server and forgets its values.
    fn press_remove_mcp(&mut self, name: String, cx: &mut Context<Self>) {
        if self.mcp_added.remove_armed.as_deref() != Some(name.as_str()) {
            self.mcp_added.remove_armed = Some(name);
            return;
        }
        let state = crate::store::support_dir();
        let remove = cx.background_spawn(async move { mcp_servers::remove(&state, secrets(), &name) });
        cx.spawn(async move |this, cx| {
            let result = remove.await;
            let _ = this.update(cx, |this, cx| this.mcp_intent(McpIntent::Removed(result), None, cx));
        })
        .detach();
    }

    /// Settings › MCP's first section: the servers added in Baaz, each with
    /// Edit and Remove, then "Add an MCP server".
    pub(crate) fn added_mcp_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut rows: Vec<AnyElement> = Vec::new();
        if self.mcp_added.servers.is_empty() {
            rows.push(settings_row("None yet").description("A server you add here reaches every new session.").into_any_element());
        }
        for server in &self.mcp_added.servers {
            let name = server.name.clone();
            let edit_name = name.clone();
            let edit = cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, window, cx| this.mcp_intent(McpIntent::Open(Some(edit_name.clone())), Some(window), cx));
            let remove_name = name.clone();
            let remove = cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, _, cx| this.mcp_intent(McpIntent::Remove(remove_name.clone()), None, cx));
            let armed = self.mcp_added.remove_armed.as_deref() == Some(name.as_str());
            let remove_label = if armed { "Confirm remove" } else { "Remove" };
            let mut remove_button = button(SharedString::from(format!("settings-mcp-remove-{name}")), remove_label)
                .size(ButtonSize::Sm)
                .accessibility_label(SharedString::from(format!("{remove_label} MCP server {name}")))
                .on_click(remove);
            remove_button = if armed { remove_button.danger() } else { remove_button.ghost() };
            rows.push(
                settings_row(name.clone())
                    .description(server.summary())
                    .control(
                        h_flex()
                            .flex_none()
                            .gap(px(scale::SP_2))
                            .child(
                                button(SharedString::from(format!("settings-mcp-edit-{name}")), "Edit")
                                    .size(ButtonSize::Sm)
                                    .ghost()
                                    .accessibility_label(SharedString::from(format!("Edit MCP server {name}")))
                                    .on_click(edit),
                            )
                            .child(remove_button),
                    )
                    .into_any_element(),
            );
        }
        let add = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, window, cx| this.mcp_intent(McpIntent::Open(None), Some(window), cx));
        let group = aui::data::section("Added in Baaz")
            .rows(rows)
            .note("Every new session gets these, with their values from your Keychain. Sessions already open keep what they started with.");
        v_flex()
            .w_full()
            .gap(px(scale::SP_3))
            .debug_selector(|| "settings-mcp-added".to_owned())
            .child(group)
            .child(
                h_flex().w_full().child(
                    button("settings-mcp-add", "Add an MCP server")
                        .accessibility_label("Add an MCP server")
                        .on_click(add),
                ),
            )
            .into_any_element()
    }

    /// The Add / Edit sheet over the settings surface, when open.
    pub(crate) fn render_mcp_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let sheet = self.mcp_added.sheet.as_ref()?;
        let p = cx.aui().colors;
        let title = if sheet.editing.is_some() { "Edit MCP server" } else { "Add an MCP server" };
        let field = |id: &'static str, label: &'static str, hint: Option<&'static str>, state: &Entity<TextareaState>, window: &mut Window, cx: &mut Context<Self>| {
            let mut column = v_flex()
                .w_full()
                .gap(px(scale::SP_2))
                .child(div().flex_none().ui(TextRole::Caption, cx).text_color(cx.aui().colors.fg_muted).child(label))
                .child(
                    aui::data::field_frame(id, state, window, cx)
                        .flex_none()
                        .w_full()
                        .child(Textarea::new(state).appearance(false).bordered(false).role_size(TextRole::Body, cx).h_auto().into_any_element()),
                );
            if let Some(hint) = hint {
                column = column.child(div().flex_none().w_full().ui(TextRole::Caption, cx).text_color(cx.aui().colors.fg_muted).child(hint));
            }
            column
        };
        let labels: Vec<SharedString> = ServerKind::ALL.iter().map(|kind| SharedString::from(kind.label())).collect();
        let active = ServerKind::ALL.iter().position(|kind| *kind == sheet.kind).unwrap_or(0);
        let pick = cx.listener(|this: &mut Self, index: &usize, _, cx| {
            if let Some(kind) = ServerKind::ALL.get(*index).copied() {
                this.mcp_intent(McpIntent::Kind(kind), None, cx);
            }
        });
        let cancel = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| this.mcp_intent(McpIntent::Close, None, cx));
        let save = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| this.mcp_intent(McpIntent::Save, None, cx));
        let (name, command, env, url, headers) = (sheet.name.clone(), sheet.command.clone(), sheet.env.clone(), sheet.url.clone(), sheet.headers.clone());
        let (kind, error, saving, editing) = (sheet.kind, sheet.error.clone(), sheet.saving, sheet.editing.is_some());
        let mut card = v_flex()
            .w_full()
            .gap(px(scale::SP_3))
            .child(div().flex_none().text_role(TextRole::Title, cx).text_color(p.ink).child(title))
            .child(field("settings-mcp-sheet-name", "Name", Some("Letters, digits, - and _ · how agents see its tools."), &name, window, cx))
            .child(
                segmented("settings-mcp-sheet-kind", labels, active)
                    .accessibility_label("How the server runs")
                    .on_select(move |index, window, cx| pick(&index, window, cx)),
            );
        card = match kind {
            ServerKind::Command => card
                .child(field("settings-mcp-sheet-command", "Command", Some("The program and its arguments, as you would type them."), &command, window, cx))
                .child(field("settings-mcp-sheet-env", "Environment", Some("KEY=value, one per line."), &env, window, cx)),
            ServerKind::Url => card
                .child(field("settings-mcp-sheet-url", "URL", None, &url, window, cx))
                .child(field("settings-mcp-sheet-headers", "Headers", Some("Name: value, one per line."), &headers, window, cx)),
        };
        let keep = if editing { " ••••••  keeps a saved value." } else { "" };
        card = card.child(
            div()
                .flex_none()
                .w_full()
                .ui(TextRole::Caption, cx)
                .text_color(p.fg_muted)
                .child(format!("Values are kept in your Keychain and reach a session only as its own environment, never a file or a command line.{keep}")),
        );
        if let Some(error) = error {
            card = card.child(div().flex_none().w_full().ui(TextRole::Body, cx).text_color(p.warning).child(error));
        }
        let primary = if editing { "Save" } else { "Add server" };
        card = card.child(
            h_flex()
                .flex_none()
                .w_full()
                .justify_end()
                .gap(px(scale::SP_2))
                .child(button("settings-mcp-sheet-cancel", "Cancel").accessibility_label("Cancel adding an MCP server").on_click(cancel))
                .child(
                    button("settings-mcp-sheet-save", primary)
                        .primary()
                        .disabled(saving)
                        .accessibility_label(if editing { "Save MCP server" } else { "Add MCP server" })
                        .on_click(save),
                ),
        );
        let panel = modal_panel(SHEET_W, cx)
            .id("settings-mcp-sheet")
            .p(px(scale::SP_5))
            .gap(px(scale::SP_3))
            .role(gpui::Role::Dialog)
            .aria_label(title)
            .child(card);
        Some(aui::screens::sheet_scrim("settings-mcp-sheet-scrim", panel, None))
    }
}

/// One word of a command line as the sheet shows it again: quoted when it
/// holds a space or a quote, so it splits back the same.
fn quote_word(word: &str) -> String {
    if !word.is_empty() && !word.contains(|char: char| char.is_whitespace() || "'\"\\".contains(char)) {
        return word.to_owned();
    }
    format!("'{}'", word.replace('\'', "'\\''"))
}

#[cfg(feature = "probe")]
impl crate::app::Harness {
    /// `mcp:<added|add|edit>` on an open Settings › MCP (docs/90 4.6),
    /// idempotent so both settle shots agree. `added` keeps the two sample
    /// servers (a command with one variable, a URL with one header) in the
    /// capture's own state — its values in memory, never the Keychain — and
    /// re-reads the list; `add` opens the sheet filled as a person would
    /// fill it; `edit` opens it on the first added server. `Err` when the
    /// page is not on MCP, or nothing is there to edit.
    #[cfg(feature = "probe")]
    pub(crate) fn step_mcp(&mut self, rest: &str, window: &mut Window, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let page = self.settings_page.clone();
        let on_mcp = page.read(cx).state.open && page.read(cx).state.section == "mcp";
        if !on_mcp {
            return Err("Settings › MCP is not open (step `settings:mcp` first)".into());
        }
        match rest.trim() {
            "added" => {
                let state = crate::store::support_dir();
                for draft in sample_drafts() {
                    let name = draft.name.clone();
                    let replacing = mcp_servers::load(&state).iter().any(|server| server.name == name).then_some(name);
                    mcp_servers::save(&state, secrets(), draft, replacing.as_deref())?;
                }
                page.update(cx, |page, cx| page.mcp_intent(McpIntent::Reload, None, cx));
                Ok(())
            }
            "add" => {
                page.update(cx, |page, cx| {
                    page.mcp_intent(McpIntent::Open(None), Some(window), cx);
                    if let Some(sheet) = page.mcp_added.sheet.as_ref() {
                        let fill = [
                            (&sheet.name, "dataforseo"),
                            (&sheet.command, "npx -y dataforseo-mcp-server"),
                            (&sheet.env, "DATAFORSEO_USERNAME=me@example.com\nDATAFORSEO_PASSWORD=example-only"),
                        ];
                        for (state, text) in fill {
                            state.update(cx, |state, cx| state.set_value(text.to_owned(), window, cx));
                        }
                    }
                });
                if page.read(cx).mcp_sheet_open() { Ok(()) } else { Err("the sheet did not open".into()) }
            }
            "edit" => {
                let first = page.read(cx).mcp_added.servers.first().map(|server| server.name.clone()).ok_or("no server is added to edit")?;
                page.update(cx, |page, cx| page.mcp_intent(McpIntent::Open(Some(first)), Some(window), cx));
                Ok(())
            }
            other => Err(format!("unknown mcp step `{other}` (added, add or edit)")),
        }
    }
}

/// The capture's two sample servers.
#[cfg(feature = "probe")]
fn sample_drafts() -> Vec<Draft> {
    vec![
        Draft {
            name: "echo".into(),
            transport: StoredTransport::Stdio { command: "python3".into(), args: vec!["fixtures/mcp/echo_server.py".into()], env: vec!["ECHO_TOKEN".into()] },
            values: vec![Some("sample-only".into())],
        },
        Draft {
            name: "docs-search".into(),
            transport: StoredTransport::Http { url: "https://mcp.example.com/mcp".into(), headers: vec!["Authorization".into()] },
            values: vec![Some("Bearer sample-only".into())],
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sheet's fields make the draft the store keeps: a command line
    /// split as a shell would, `KEY=value` lines, a URL with `Name: value`
    /// headers; a bad field says which one.
    #[test]
    fn the_sheets_fields_make_a_draft() {
        let draft = draft_from(ServerKind::Command, " docs ", "npx -y '@scope/server x'", "API_KEY=abc\nREGION=eu", "", "").expect("command draft");
        assert_eq!(draft.name, "docs");
        assert_eq!(draft.transport, StoredTransport::Stdio { command: "npx".into(), args: vec!["-y".into(), "@scope/server x".into()], env: vec!["API_KEY".into(), "REGION".into()] });
        assert_eq!(draft.values, [Some("abc".to_owned()), Some("eu".to_owned())]);
        let draft = draft_from(ServerKind::Url, "web", "", "", "https://mcp.example.test/v1", "Authorization: Bearer t").expect("url draft");
        assert_eq!(draft.transport, StoredTransport::Http { url: "https://mcp.example.test/v1".into(), headers: vec!["Authorization".into()] });
        assert!(draft_from(ServerKind::Url, "web", "", "", "mcp.example.test", "").expect_err("no scheme").starts_with("URL"));
        assert!(draft_from(ServerKind::Command, "", "npx x", "", "", "").expect_err("no name").starts_with("Name"));
        assert!(draft_from(ServerKind::Command, "x", "npx", "no equals", "", "").expect_err("bad env").starts_with("Environment"));
    }

    /// A stored command line shows again so that it splits back the same.
    #[test]
    fn a_stored_command_line_round_trips_through_the_sheet() {
        let words = ["npx", "-y", "@scope/server x", "it's", ""];
        let line = words.iter().map(|word| quote_word(word)).collect::<Vec<_>>().join(" ");
        let (command, args) = mcp_servers::split_command_line(&line).expect("splits");
        assert_eq!(std::iter::once(command).chain(args).collect::<Vec<_>>(), words);
    }
}
