//! The configured agents on Settings › Providers and their shared form.

use aui::data::{button, card, settings_row, ButtonSize};
use aui::util::{h_flex, v_flex};
use aui_tokens::{scale, ActiveAui, AuiStyled, TextRole};
use baaz_core::acp_agents::Agent;
use baaz_core::mcp_servers::{split_command_line, KEEP};
use gpui::{div, prelude::*, px, AnyElement, Context, Entity, Focusable as _, Task, Window};
use gpui_kit::base::input::TextareaState;
use provider::registry::{ConfiguredAgentAuth, ConfiguredAgentState};

use crate::dialogs::{form_body, AGENT_FORM};
use crate::providers::{ProviderId, ProviderMark as _};
use crate::settings::SettingsPage;
use crate::settings_mcp::{form_field, quote_word, text_state, SettingsFormIntent};

pub(crate) enum AgentIntent {
    Open(Option<Agent>),
    Close,
    Save,
    Saved(Result<(), String>),
    Remove(String),
    Removed(String, Result<(), String>),
    Check(String),
    Checked(String, Option<String>),
}

#[derive(Default)]
pub(crate) struct AgentsSettings {
    pub(crate) sheet: Option<AgentSheet>,
    #[cfg(all(test, feature = "probe"))]
    test_catalog: Option<baaz_core::acp_agents::Catalog>,
    remove_armed: Option<String>,
    pending: Option<Task<()>>,
    #[cfg(feature = "probe")]
    action_reply: Option<futures::channel::oneshot::Sender<crate::steps::StepResult>>,
    busy: Option<String>,
    error: Option<(String, String)>,
}

impl AgentsSettings {
    fn catalog(&self) -> Option<&baaz_core::acp_agents::Catalog> {
        #[cfg(all(test, feature = "probe"))]
        if let Some(catalog) = &self.test_catalog {
            return Some(catalog);
        }
        crate::runtime::acp_agents()
    }

    pub(crate) fn dismiss(&mut self) {
        if self.pending.is_none() {
            self.sheet = None;
        }
        self.remove_armed = None;
    }
}

pub(crate) struct AgentSheet {
    editing: Option<Agent>,
    name: Entity<TextareaState>,
    command: Entity<TextareaState>,
    env: Entity<TextareaState>,
    error: Option<String>,
}

fn environment(text: &str, original: &[(String, String)]) -> Result<Vec<(String, String)>, String> {
    text.lines().filter(|line| !line.trim().is_empty()).map(|line| {
        let (key, value) = line.split_once('=').ok_or("Use NAME=value for each environment variable.")?;
        let key = key.trim();
        let value = if value == KEEP {
            original.iter().find(|(old, _)| old == key).map(|(_, value)| value.as_str()).unwrap_or(value)
        } else {
            value
        };
        Ok((key.to_owned(), value.to_owned()))
    }).collect()
}

pub(crate) fn status_text(state: &ConfiguredAgentState) -> String {
    if state.command_missing {
        return "Command not found".into();
    }
    match &state.auth {
        ConfiguredAgentAuth::Unknown => "Configured".into(),
        ConfiguredAgentAuth::Ready => "Connected".into(),
        ConfiguredAgentAuth::SignInNeeded { command } => format!("Sign-in needed: run {command} to sign in, then check again"),
    }
}

impl SettingsPage {
    fn agent_intent(&mut self, intent: AgentIntent, window: Option<&mut Window>, cx: &mut Context<Self>) {
        self.form_intent(SettingsFormIntent::Agent(intent), window, cx);
    }

    pub(crate) fn apply_agent_intent(&mut self, intent: AgentIntent, window: Option<&mut Window>, cx: &mut Context<Self>) {
        match intent {
            AgentIntent::Open(editing) => {
                if let Some(window) = window {
                    self.open_agent_sheet(editing, window, cx);
                }
            }
            AgentIntent::Close => self.agents.dismiss(),
            AgentIntent::Save => self.save_agent(cx),
            AgentIntent::Saved(result) => {
                self.agents.pending = None;
                #[cfg(feature = "probe")]
                if let Some(reply) = self.agents.action_reply.take() {
                    let _ = reply.send(result.clone().map_err(|error| format!("the sheet refused the save: {error}")));
                }
                match result {
                    Ok(()) => {
                        crate::provider_status::recheck_provider(ProviderId::Acp);
                        self.agents.sheet = None;
                        self.agents.error = None;
                    }
                    Err(error) => {
                        if let Some(sheet) = self.agents.sheet.as_mut() {
                            sheet.error = Some(error);
                        }
                    }
                }
            }
            AgentIntent::Remove(id) => self.remove_agent(id, cx),
            AgentIntent::Removed(id, result) => {
                self.agents.pending = None;
                #[cfg(feature = "probe")]
                if let Some(reply) = self.agents.action_reply.take() {
                    let outcome = result.clone().and_then(|()| {
                        if self.agents.catalog().is_some_and(|catalog| catalog.select(Some(&id)).is_none()) {
                            Ok(())
                        } else {
                            Err(format!("Remove did not delete `{id}`"))
                        }
                    });
                    let _ = reply.send(outcome);
                }
                if result.is_ok() {
                    crate::provider_status::recheck_provider(ProviderId::Acp);
                    let no_agents = self.agents.catalog().is_none_or(|catalog| catalog.list().is_empty());
                    if no_agents && self.facts.new_provider == Some(ProviderId::Acp) {
                        cx.emit(crate::settings::SettingsEvent::SetDefaultProvider(crate::settings_providers::live_default_new_provider()));
                    }
                }
                self.agents.error = result.err().map(|message| (id, message));
            }
            AgentIntent::Check(id) => self.check_agent(id, cx),
            AgentIntent::Checked(id, error) => {
                crate::provider_status::recheck_provider(ProviderId::Acp);
                self.agents.pending = None;
                self.agents.busy = None;
                self.agents.error = error.map(|error| (id, error));
            }
        }
    }

    fn open_agent_sheet(&mut self, editing: Option<Agent>, window: &mut Window, cx: &mut Context<Self>) {
        if self.agents.pending.is_some() {
            return;
        }
        let (name, command, env) = editing.as_ref().map_or_else(
            || (String::new(), String::new(), String::new()),
            |agent| {
                let command = std::iter::once(&agent.program).chain(&agent.args).map(|word| quote_word(word)).collect::<Vec<_>>().join(" ");
                let env = agent.env.iter().map(|(key, _)| format!("{key}={KEEP}")).collect::<Vec<_>>().join("\n");
                (agent.name.clone(), command, env)
            },
        );
        self.agents.dismiss();
        let sheet = AgentSheet {
            editing,
            name: text_state("Agent name", 1, &name, window, cx),
            command: text_state("agent --stdio", 1, &command, window, cx),
            env: text_state("NAME=value", 2, &env, window, cx),
            error: None,
        };
        window.focus(&sheet.name.focus_handle(cx), cx);
        self.agents.sheet = Some(sheet);
    }

    fn save_agent(&mut self, cx: &mut Context<Self>) {
        if self.agents.pending.is_some() {
            return;
        }
        let Some(catalog) = self.agents.catalog().cloned() else { return };
        let Some(sheet) = self.agents.sheet.as_mut() else { return };
        sheet.error = None;
        let name = sheet.name.read(cx).value().to_string();
        let mut agent = sheet.editing.clone().unwrap_or_else(|| Agent::new(String::new(), String::new(), Vec::new(), Vec::new()));
        let parsed = split_command_line(&sheet.command.read(cx).value()).and_then(|(program, args)| {
            Ok((program, args, environment(&sheet.env.read(cx).value(), &agent.env)?))
        });
        let (program, args, env) = match parsed {
            Ok(parts) => parts,
            Err(error) => {
                sheet.error = Some(error);
                return;
            }
        };
        let editing = sheet.editing.is_some();
        agent.name = name;
        agent.program = program;
        agent.args = args;
        agent.env = env;
        let checking = agent.clone();
        let save = catalog.edit(move |agents| {
            if editing {
                if let Some(saved) = agents.iter_mut().find(|saved| saved.id() == agent.id()) {
                    *saved = agent;
                }
            } else {
                agents.push(agent);
            }
        });
        let saved = cx.background_spawn(async move {
            let result = save.wait().unwrap_or_else(|| Err("Could not open the agent configuration database.".into()));
            if result.is_ok() && editing && catalog.select(Some(checking.id())).is_none() {
                return Err("The agent was removed before the edit could be saved.".into());
            }
            if result.is_ok() && !crate::runtime::lanes_scripted() {
                let _ = catalog.resolve(&checking);
            }
            result
        });
        self.agents.pending = Some(cx.spawn(async move |this, cx| {
            let result = saved.await;
            let _ = this.update(cx, |this, cx| this.agent_intent(AgentIntent::Saved(result), None, cx));
        }));
    }

    fn remove_agent(&mut self, id: String, cx: &mut Context<Self>) {
        if self.agents.pending.is_some() {
            return;
        }
        if self.agents.remove_armed.as_deref() != Some(id.as_str()) {
            self.agents.remove_armed = Some(id);
            return;
        }
        let Some(catalog) = self.agents.catalog().cloned() else { return };
        self.agents.remove_armed = None;
        let remove = catalog.edit({
            let id = id.clone();
            move |agents| agents.retain(|agent| agent.id() != id)
        });
        let removed = cx.background_spawn(async move {
            remove.wait().unwrap_or_else(|| Err("Could not open the agent configuration database.".into()))
        });
        self.agents.pending = Some(cx.spawn(async move |this, cx| {
            let result = removed.await;
            let _ = this.update(cx, |this, cx| this.agent_intent(AgentIntent::Removed(id, result), None, cx));
        }));
    }

    fn check_agent(&mut self, id: String, cx: &mut Context<Self>) {
        if self.agents.pending.is_some() {
            return;
        }
        self.agents.busy = Some(id.clone());
        self.agents.error = None;
        let workspace = std::env::temp_dir();
        let fallback = crate::runtime::Lanes::scripted_if(crate::runtime::lanes_scripted());
        let lanes = crate::runtime::lanes_for(fallback);
        let check = cx.background_spawn({
            let id = id.clone();
            async move {
                let registry = crate::providers::Registry::for_window(lanes, Default::default());
                registry.check_acp_agent_again(&id, &workspace)
            }
        });
        self.agents.pending = Some(cx.spawn(async move |this, cx| {
            let error = check.await.err().filter(|error| error.hint() != provider::RefusalHint::SignedOut).map(|error| error.to_string());
            let _ = this.update(cx, |this, cx| this.agent_intent(AgentIntent::Checked(id, error), None, cx));
        }));
    }

    pub(crate) fn settings_agent_cards(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut column = v_flex().w_full().gap(px(scale::SP_3));
        if let Some(catalog) = crate::runtime::acp_agents() {
            for (agent, state) in catalog.statuses() {
                let name = agent.name.clone();
                let id = agent.id().to_owned();
                let checking = self.agents.busy.as_deref() == Some(id.as_str());
                let error = self.agents.error.as_ref().filter(|(key, _)| key == &id).map(|(_, message)| message.clone());
                let status = if checking { "Checking…".into() } else { error.unwrap_or_else(|| status_text(&state)) };
                // The version follows a short status; a sign-in line is an
                // instruction and ends on its own words.
                let signing_in = matches!(state.auth, ConfiguredAgentAuth::SignInNeeded { .. });
                let status = state.version.clone().filter(|_| !signing_in)
                    .map_or_else(|| status.clone(), |version| format!("{status} · {version}"));
                let check = cx.listener({
                    let id = id.clone();
                    move |this: &mut Self, _: &gpui::ClickEvent, _, cx| this.agent_intent(AgentIntent::Check(id.clone()), None, cx)
                });
                let edit = cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, window, cx| this.agent_intent(AgentIntent::Open(Some(agent.clone())), Some(window), cx));
                let remove = cx.listener({
                    let id = id.clone();
                    move |this: &mut Self, _: &gpui::ClickEvent, _, cx| this.agent_intent(AgentIntent::Remove(id.clone()), None, cx)
                });
                let armed = self.agents.remove_armed.as_deref() == Some(id.as_str());
                let remove_label = if armed { "Confirm remove" } else { "Remove" };
                let busy = self.agents.pending.is_some();
                let remove_button = button(gpui::SharedString::from(format!("remove-agent-{id}")), remove_label)
                    .size(ButtonSize::Sm).disabled(busy).accessibility_label(format!("{remove_label} {name}")).on_click(remove);
                let controls = h_flex().flex_none().gap(px(scale::SP_2))
                    .child(button(gpui::SharedString::from(format!("check-agent-{id}")), "Check again").size(ButtonSize::Sm).ghost()
                        .disabled(busy).accessibility_label(format!("Check {name} again")).on_click(check))
                    .child(button(gpui::SharedString::from(format!("edit-agent-{id}")), "Edit").size(ButtonSize::Sm).ghost()
                        .disabled(busy).accessibility_label(format!("Edit {name}")).on_click(edit))
                    .child(if armed { remove_button.danger() } else { remove_button.ghost() });
                column = column.child(card().label(name.clone()).section(
                    h_flex().w_full().items_center().gap(px(scale::SP_3))
                        .child(aui_icons::provider_mark(ProviderId::Acp.icon()))
                        .child(settings_row(name).description(status).control(controls)),
                ));
            }
        }
        let add = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, window, cx| this.agent_intent(AgentIntent::Open(None), Some(window), cx));
        column.child(
            h_flex().items_center().gap(px(scale::SP_2))
                .child(button("settings-add-agent", "Add agent").accessibility_label("Add agent")
                    .disabled(self.agents.pending.is_some()).on_click(add))
                .child(aui::data::preview_tag("add-agent-preview", "Add agent")),
        ).into_any_element()
    }

    pub(crate) fn render_agent_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let sheet = self.agents.sheet.as_ref()?;
        let editing = sheet.editing.is_some();
        let title = if editing { "Edit agent" } else { "Add agent" };
        let (name, command, env) = (sheet.name.clone(), sheet.command.clone(), sheet.env.clone());
        let error = sheet.error.clone();
        let mut body = form_body(title, cx)
            .child(form_field("agent-name", "Name", None, &name, window, cx))
            .child(form_field("agent-command", "Command", Some("The program and its arguments."), &command, window, cx))
            .child(form_field("agent-env", "Environment (optional)", Some("NAME=value, one per line."), &env, window, cx));
        if let Some(error) = error {
            body = body.child(div().ui(TextRole::Body, cx).text_color(cx.aui().colors.warning).child(error));
        }
        let saving = self.agents.pending.is_some();
        let cancel = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| {
            this.agent_intent(AgentIntent::Close, None, cx);
        });
        let save = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| this.agent_intent(AgentIntent::Save, None, cx));
        let primary = if editing { "Save agent" } else { "Add agent" };
        Some(AGENT_FORM.show(title, body, [
            button("agent-cancel", "Cancel").disabled(saving).accessibility_label("Cancel agent configuration").on_click(cancel),
            button("agent-save", primary).primary().disabled(saving).accessibility_label(primary).on_click(save),
        ], cx))
    }
}

#[cfg(feature = "probe")]
impl SettingsPage {
    /// The open sheet's text fields, by the label each draws: the agent
    /// sheet's, else Settings › MCP's. Empty when no sheet is open. The
    /// MCP sheet offers only the fields its kind shows (Command and
    /// Environment, or URL and Headers): typing into a hidden one would
    /// do nothing a person could see.
    pub(crate) fn sheet_fields(&self) -> Vec<(&'static str, Entity<TextareaState>)> {
        if let Some(sheet) = self.agents.sheet.as_ref() {
            return vec![("Name", sheet.name.clone()), ("Command", sheet.command.clone()), ("Environment (optional)", sheet.env.clone())];
        }
        if let Some(sheet) = self.mcp_added.sheet.as_ref() {
            let mut fields = vec![("Name", sheet.name.clone())];
            if sheet.kind == crate::settings_mcp::ServerKind::Command {
                fields.extend([("Command", sheet.command.clone()), ("Environment", sheet.env.clone())]);
            } else {
                fields.extend([("URL", sheet.url.clone()), ("Headers", sheet.headers.clone())]);
            }
            return fields;
        }
        Vec::new()
    }
}

/// The field a `field:` step names: its drawn label, case ignored, with or
/// without a trailing "(optional)".
#[cfg(feature = "probe")]
fn label_matches(drawn: &str, asked: &str) -> bool {
    let asked = asked.trim();
    drawn.eq_ignore_ascii_case(asked) || drawn.trim_end_matches(" (optional)").eq_ignore_ascii_case(asked)
}

#[cfg(feature = "probe")]
impl crate::app::Harness {
    #[cfg(feature = "probe")]
    pub(crate) fn step_agent_add(&mut self, window: &mut Window, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let page = self.settings_page.clone();
        if !page.read(cx).state.open || page.read(cx).state.section != "providers" {
            return Err("Open Settings › Providers first.".into());
        }
        page.update(cx, |page, cx| page.agent_intent(AgentIntent::Open(None), Some(window), cx));
        Ok(())
    }

    /// `field:<label>=<text>`: type `<text>` into the open sheet's field
    /// with that label, replacing what it held, as typing would. `\n` in
    /// the text is a new line (one environment variable per line). Fails
    /// with no sheet open, a label the sheet does not draw, a payload with
    /// no `=`, or a field that does not then hold the text.
    #[cfg(feature = "probe")]
    pub(crate) fn step_field(&mut self, rest: &str, window: &mut Window, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let (label, text) = rest.split_once('=').ok_or("`field` needs <label>=<text>")?;
        let text = text.replace("\\n", "\n");
        let page = self.settings_page.clone();
        let fields = page.read(cx).sheet_fields();
        if fields.is_empty() {
            return Err("no sheet with fields is open".into());
        }
        let (_, state) = fields.iter().find(|(drawn, _)| label_matches(drawn, label)).ok_or_else(|| {
            let drawn = fields.iter().map(|(drawn, _)| *drawn).collect::<Vec<_>>().join(", ");
            format!("the open sheet has no field `{label}` (it has {drawn})")
        })?;
        state.update(cx, |state, cx| state.set_value(text.clone(), window, cx));
        if state.read(cx).value() != text {
            return Err(format!("the `{label}` field did not take the text"));
        }
        page.update(cx, |_, cx| cx.notify());
        Ok(())
    }

    /// `agent-save`: the agent sheet's primary button (Add agent or Save
    /// agent). Fails with no sheet open, another action already running, or a
    /// sheet the save refuses. The runner waits for the save completion.
    #[cfg(feature = "probe")]
    pub(crate) fn step_agent_save(&mut self, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let page = self.settings_page.clone();
        if page.read(cx).agents.sheet.is_none() {
            return Err("no agent sheet is open (step `agent-add` first)".into());
        }
        if page.read(cx).agents.pending.is_some() {
            return Err("another agent action is already running".into());
        }
        if page.read(cx).agents.catalog().is_none() {
            return Err("there is no agent configuration to save to".into());
        }
        page.update(cx, |page, cx| page.agent_intent(AgentIntent::Save, None, cx));
        let page = page.read(cx);
        if let Some(error) = page.agents.sheet.as_ref().and_then(|sheet| sheet.error.clone()) {
            return Err(format!("the sheet refused the save: {error}"));
        }
        if page.agents.pending.is_none() {
            return Err("the save did not start".into());
        }
        Ok(())
    }

    pub(crate) fn agent_action_completion(&self, cx: &mut Context<Self>) -> Option<crate::steps::StepCompletion> {
        self.settings_page.update(cx, |page, _| {
            page.agents.pending.as_ref()?;
            let (reply, completion) = futures::channel::oneshot::channel();
            page.agents.action_reply = Some(reply);
            Some(completion)
        })
    }

    /// `agent-remove:<name or id>`: the agent card's Remove button, pressed
    /// once — as in the window, the first press arms it ("Confirm remove")
    /// and a second press removes the agent. Fails off Settings › Providers,
    /// for an agent that is not configured, while another agent action
    /// runs, or when the press neither arms nor completes a removal.
    #[cfg(feature = "probe")]
    pub(crate) fn step_agent_remove(&mut self, rest: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let page = self.settings_page.clone();
        if !page.read(cx).state.open || page.read(cx).state.section != "providers" {
            return Err("Open Settings › Providers first.".into());
        }
        let wanted = rest.trim();
        let catalog = page.read(cx).agents.catalog().ok_or("there is no agent configuration")?;
        let agent = catalog
            .list()
            .into_iter()
            .find(|agent| agent.id() == wanted || agent.name.eq_ignore_ascii_case(wanted))
            .ok_or_else(|| format!("no configured agent is called `{wanted}`"))?;
        if page.read(cx).agents.pending.is_some() {
            return Err("another agent action is running".into());
        }
        let id = agent.id().to_owned();
        page.update(cx, |page, cx| page.agent_intent(AgentIntent::Remove(id.clone()), None, cx));
        let agents = &page.read(cx).agents;
        if agents.remove_armed.as_deref() != Some(id.as_str()) && agents.pending.is_none() {
            return Err(format!("Remove did nothing for `{wanted}`"));
        }
        Ok(())
    }
}

#[cfg(all(test, feature = "probe"))]
mod tests {
    use super::*;
    use crate::provider_status::{self, Auth, Installed, ProviderStatus};
    use crate::test_support::{boot_harness, hermetic_scripted, restore_scripted};

    /// The agent sheet driven by verbs, as the window drives it: Add agent,
    /// then type into its fields. Every verb fails where it would do
    /// nothing: no sheet, an unknown field, a payload with no `=`, an agent
    /// that is not there, a save with nowhere to save to (a unit test
    /// installs no runtime, so no catalog; Save and Remove against a real
    /// catalog are the probe's `settings-acp-*` captures).
    #[gpui::test]
    fn the_agent_sheet_takes_field_verbs_and_refuses_what_does_nothing(cx: &mut gpui::TestAppContext) {
        let state = hermetic_scripted(None);
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let baaz = boot_harness(vc, &state.4);
        let step = |vc: &mut gpui::VisualTestContext, step: &str| {
            vc.update(|window, cx| baaz.update(cx, |h, cx| crate::steps::run_one_step(h, step, window, cx)))
        };
        assert!(step(vc, "field:Name=Test agent").is_err(), "no sheet open");
        assert!(step(vc, "agent-save").is_err(), "no sheet to save");
        assert!(step(vc, "agent-remove:Test agent").is_err(), "not on Settings › Providers");
        step(vc, "settings:providers").expect("Settings › Providers opens");
        assert!(step(vc, "agent-remove:Test agent").is_err(), "no such agent");
        step(vc, "agent-add").expect("the sheet opens");
        assert!(step(vc, "field:Colour=red").is_err(), "the sheet draws no such field");
        assert!(step(vc, "field:Name").is_err(), "no `=`");
        step(vc, "field:name=Test agent").expect("labels match without case");
        step(vc, "field:Command=/bin/echo --stdio").expect("the command");
        step(vc, "field:Environment=A=1\\nB=2").expect("`(optional)` may be left off; \\n is a new line");
        let values = vc.update(|_, cx| {
            baaz.read(cx).settings_page.read(cx).sheet_fields().iter().map(|(_, state)| state.read(cx).value().to_string()).collect::<Vec<_>>()
        });
        assert_eq!(values, ["Test agent", "/bin/echo --stdio", "A=1\nB=2"]);
        assert!(step(vc, "agent-save").is_err(), "no catalog to save to in a unit test");
        restore_scripted(state);
    }

    #[gpui::test]
    fn agent_save_reports_duplicate_and_can_retry_after_a_parse_error(cx: &mut gpui::TestAppContext) {
        let state = hermetic_scripted(None);
        let catalog = baaz_core::acp_agents::Catalog::for_test(&state.4);
        catalog.edit(|agents| agents.push(Agent::new("Existing".into(), "/bin/echo".into(), vec![], vec![])))
            .wait().unwrap().unwrap();
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let baaz = boot_harness(vc, &state.4);
        let page = vc.update(|_, cx| baaz.read(cx).settings_page.clone());
        vc.update(|_, cx| page.update(cx, |page, _| page.agents.test_catalog = Some(catalog.clone())));
        let run = |vc: &mut gpui::VisualTestContext, steps: &[&str]| {
            vc.update(|_, cx| baaz.update(cx, |h, cx| {
                h.capture.set_steps_done(false);
                h.args.steps = steps.iter().map(|step| (*step).into()).collect();
                crate::steps::run_steps(h, cx);
            }));
            vc.run_until_parked();
            assert!(vc.update(|_, cx| baaz.read(cx).capture.steps_done()));
        };
        let name = |vc: &mut gpui::VisualTestContext| {
            vc.update(|_, cx| page.read(cx).agents.sheet.as_ref().unwrap().name.read(cx).value().to_string())
        };

        run(vc, &["settings:providers", "agent-add", "field:Name=Existing", "field:Command=/bin/echo",
            "agent-save", "field:Name=Script incorrectly continued"]);
        assert_eq!(name(vc), "Existing", "duplicate validation stops the script");
        assert_eq!(catalog.list().len(), 1);
        assert!(vc.update(|_, cx| page.read(cx).agents.sheet.as_ref().unwrap().error.is_some()));

        run(vc, &["field:Name=New agent", "field:Command=", "agent-save"]);
        assert!(vc.update(|_, cx| page.read(cx).agents.sheet.as_ref().unwrap().error.is_some()));

        run(vc, &["field:Command=/bin/echo --stdio", "agent-save", "agent-add"]);
        assert_eq!(name(vc), "", "the successful retry lets the script open a fresh sheet");
        assert_eq!(catalog.list().len(), 2);
        baaz_core::db::close(baaz_core::db::path_in(&state.4));
        restore_scripted(state);
    }

    #[gpui::test]
    fn acp_settings_completions_refresh_status_after_add_repair_check_and_remove(cx: &mut gpui::TestAppContext) {
        let state = hermetic_scripted(None);
        let catalog = baaz_core::acp_agents::Catalog::for_test(&state.4);
        let report = |version: Option<&str>| {
            let mut status = ProviderStatus::checking(ProviderId::Acp);
            status.auth = if version.is_some() { Auth::Unverified } else { Auth::Unknown };
            status.installed = version.map_or(Installed::No, |v| Installed::yes(v, "/bin/test-agent"));
            status.checked_at = Some(1);
            std::env::set_var("BAAZ_PROVIDER_STATUS_SCRIPT", serde_json::to_string(&[status]).unwrap());
        };
        report(None);
        provider_status::recheck_provider(ProviderId::Acp);
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let baaz = boot_harness(vc, &state.4);
        let page = vc.update(|_, cx| baaz.read(cx).settings_page.clone());
        vc.update(|_, cx| page.update(cx, |page, _| page.agents.test_catalog = Some(catalog.clone())));

        let intent = |vc: &mut gpui::VisualTestContext, intent| {
            vc.update(|window, cx| page.update(cx, |page, cx| page.agent_intent(intent, Some(window), cx)));
        };
        let field = |vc: &mut gpui::VisualTestContext, step: &str| {
            vc.update(|window, cx| baaz.update(cx, |h, cx| crate::steps::run_one_step(h, step, window, cx))).unwrap();
        };
        let complete = |vc: &mut gpui::VisualTestContext, action, operation, old, version| {
            report(version);
            assert_eq!(provider_status::live_version(ProviderId::Acp).as_deref(), old);
            intent(vc, action);
            vc.run_until_parked();
            assert!(vc.update(|_, cx| page.read(cx).agents.pending.is_none()), "{operation} must deliver its completion");
            assert_eq!(provider_status::live_version(ProviderId::Acp).as_deref(), version, "{operation} must refresh status");
        };

        intent(vc, AgentIntent::Open(None));
        field(vc, "field:Name=Example Agent");
        field(vc, "field:Command=/bin/echo");
        complete(vc, AgentIntent::Save, "add", None, Some("1.0"));
        let agent = catalog.list().into_iter().next().expect("the add persisted the agent");
        let id = agent.id().to_owned();

        intent(vc, AgentIntent::Open(Some(agent)));
        field(vc, "field:Command=/bin/echo --stdio");
        complete(vc, AgentIntent::Save, "repair", Some("1.0"), Some("2.0"));
        assert_eq!(catalog.select(Some(&id)).unwrap().args, ["--stdio"]);

        complete(vc, AgentIntent::Check(id.clone()), "check", Some("2.0"), Some("3.0"));
        assert!(vc.update(|_, cx| page.read(cx).agents.error.is_none()));

        intent(vc, AgentIntent::Remove(id.clone()));
        assert!(catalog.select(Some(&id)).is_some(), "the first press only arms removal");
        complete(vc, AgentIntent::Remove(id.clone()), "remove", Some("3.0"), None);
        assert!(catalog.select(Some(&id)).is_none(), "the confirming press deletes the saved agent");

        baaz_core::db::close(baaz_core::db::path_in(&state.4));
        report(None);
        provider_status::recheck_provider(ProviderId::Acp);
        restore_scripted(state);
    }
}
