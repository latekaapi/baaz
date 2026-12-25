//! What the window does for Settings: the rows' actions on the app (dialogs, resets, the provider and data commands).
use super::*;

impl Harness {
    /// Data › Prompt history › Clear…: ask first, naming what goes.
    pub(crate) fn ask_clear_prompt_history(&mut self, cx: &mut Context<Self>) {
        self.set_dialog(
            cx,
            crate::overlays::Dialog {
                title: "Clear prompt history?".to_owned(),
                detail: "Every message kept for ↑ in the composer, in every project. Sessions and their transcripts stay. This can’t be undone.".to_owned(),
                kind: aui::overlay::DialogKind::Warning,
                primary: "Clear prompt history",
                action: crate::overlays::DialogAction::ClearPromptHistory,
                archive_target: None,
            },
        );
    }

    /// Clear prompt history now (confirmed): the database's rows go off
    /// the UI thread, then every live session's composer re-reads its
    /// (now empty) history — the runtimes are the only holders of a copy
    /// ([`crate::session::SessionRuntime::load_history`]).
    pub(crate) fn clear_prompt_history_now(&mut self, cx: &mut Context<Self>) {
        let task = cx.background_executor().spawn(async move { baaz_core::history::clear_all() });
        cx.spawn(async move |this, cx| {
            let cleared = task.await;
            let _ = this.update(cx, |this, cx| {
                for runtime in this.registry.runtimes(this.active.as_ref(), cx) {
                    runtime.update(cx, |rt, cx| rt.load_history(cx));
                }
                let (title, body) = match cleared {
                    Some(1) => ("Prompt history cleared", "1 message forgotten".to_owned()),
                    Some(n) => ("Prompt history cleared", format!("{n} messages forgotten")),
                    None => ("Prompt history not cleared", "The database did not answer; nothing changed.".to_owned()),
                };
                this.overlays.update(cx, |o, cx| o.toast(title, body, cx));
            });
        })
        .detach();
    }

    /// The active session id for the page's restore record, if any.
    pub(super) fn settings_active_id(&self, cx: &mut Context<Self>) -> Option<String> {
        self.active.as_ref().map(|view| view.read(cx).rt(cx).session_id.clone())
    }

    /// Open the Settings page on the Providers section: where the account
    /// menu's "Providers…" row lands. Idempotent (open, never toggle).
    pub(crate) fn open_providers(&mut self, cx: &mut Context<Self>) {
        self.open_settings_page("providers", cx);
    }

    /// Open the Settings page on legacy dialog index `section` (menu rows,
    /// ⌘,): an index into [`SETTINGS_SECTIONS`] (0 is General, the only
    /// index a caller names). Idempotent (open, never toggle). Menus,
    /// palette and modal go first.
    pub(crate) fn open_settings(&mut self, section: usize, cx: &mut Context<Self>) {
        let target = SETTINGS_SECTIONS.get(section).map(|(id, _)| *id).unwrap_or("general");
        self.open_settings_page(target, cx);
    }

    /// Open the Settings page at `target` (`settings:<target>` spelling).
    /// Saves the active session for close-restore; hides (never writes)
    /// right-pane and terminal state. Opening closes the Skills page, so
    /// only one full-page route stands open. Opening arms the surface's
    /// focus, so keyboard nav and ⌘F work without a click first.
    pub(crate) fn open_settings_page(&mut self, target: &str, cx: &mut Context<Self>) {
        let active = self.settings_active_id(cx);
        self.settings_page.update(cx, |page, cx| page.open(target, active, cx));
        // Settings › Usage renders the saved statuses: fold in the readings
        // the open sessions hold first, as opening the account menu does
        // (a Claude session's `get_usage` answer lands before any turn,; found live 26 Nov 2026 missing from the page).
        if self.settings_page.read(cx).state.section == "usage" {
            self.refresh_account_usage(cx);
        }
        // Settings › Notifications reads macOS's answer afresh (docs/90
        // 9.6); it lands on macOS's thread, and a change redraws the page
        // through [`SettingsPage::macos_answered`] (docs/90 9.10).
        if self.settings_page.read(cx).state.section == "notifications" {
            crate::attention::refresh_authorization();
        }
        // Settings › Desktop checks afresh each time it opens.
        if self.settings_page.read(cx).state.section == "desktop" {
            self.refresh_desktop_setup(cx);
        }
        // Settings replaces the Skills page as it does the transcript, and
        // the session list: a row that goes reports no leave, so its hover
        // card closes here.
        self.leave_skills(cx);
        self.sidebar_pane.update(cx, |pane, cx| pane.close_row_detail(cx));
        self.overlays.update(cx, |overlays, cx| {
            overlays.close_menu(cx);
            overlays.close_palette(cx);
            overlays.close_dialog(cx);
        });
        if target.split('/').next() == Some(crate::settings_providers::PROVIDERS_SECTION_ID) {
            // The import offer on the Claude Code / Codex cards (docs/72):
            // the cached plan renders at once; a stale one recomputes
            // behind it, never on the render path.
            self.refresh_import_scan_if_stale(cx);
        }
    }

    /// Settings › Desktop's permission check, off the UI thread; the page
    /// redraws when it lands. Raises no prompt or alert.
    pub(crate) fn refresh_desktop_setup(&mut self, cx: &mut Context<Self>) {
        if let Some(check) = self.terminal_service.begin_desktop_setup_check() {
            self.run_desktop_setup(check, cx);
        }
    }

    #[cfg(feature = "probe")]
    /// `desktop-test-capture`: Settings › Desktop's Take a test capture, as
    /// its button does, on whichever driver this run has. Fails when the
    /// page does not offer the button.
    pub(crate) fn step_desktop_test_capture(&mut self, cx: &mut Context<Self>) -> crate::steps::StepResult {
        if !super::desktop::test_capture_offered(&self.terminal_service.desktop_setup()) {
            return Err("Settings › Desktop offers no test capture now (not checked yet, running, or done)".into());
        }
        let capture = self.terminal_service.begin_desktop_test_capture().ok_or("a test capture is running")?;
        self.run_desktop_setup(capture, cx);
        Ok(())
    }

    #[cfg(feature = "probe")]
    /// `desktop-fake:<scenario>`: script the desktop tools' state and
    /// settle it at once (idempotent: it sets, never toggles).
    pub(crate) fn step_desktop_fake(&mut self, scenario: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        use crate::terminal::service::Setup;
        if crate::runtime::desktop_backend() != crate::runtime::DesktopBackend::Scripted {
            return Err("the scripted desktop driver only".into());
        }
        let (setup, own_screen_recording) = match scenario {
            "settings-desktop" => (Setup::default(), false),
            "settings-desktop-ready" => (Setup { accessibility: true, screen_recording: true, capture_consented: true }, true),
            "settings-desktop-relaunch" => (Setup { accessibility: true, screen_recording: true, capture_consented: false }, false),
            "settings-desktop-off" => {
                // An app the person's user can change, outside /Applications.
                let app = std::path::PathBuf::from("/Users/Shared/Baaz.app");
                let off = provider_runtime::helper_seal::DesktopOff::Changeable { path: app.clone(), app };
                self.terminal_service.script_desktop_off(off.into());
                let check = self.terminal_service.begin_desktop_setup_check().ok_or("a check is running")?;
                check();
                return Ok(());
            }
            other => return self.step_desktop_scene(other, cx),
        };
        self.terminal_service.script_desktop_setup(setup, own_screen_recording);
        let check = self.terminal_service.begin_desktop_setup_check().ok_or("a check is running")?;
        // The check moves the desktop print, so the pump redraws.
        check();
        Ok(())
    }

    #[cfg(feature = "probe")]
    /// `desktop-fake` scenes past Settings: the right pane's Desktop
    /// screen (with four steps, empty, stopped), the sidebar row of a
    /// session using an app, and Baaz's desktop cards on the open session.
    fn step_desktop_scene(&mut self, scenario: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        use crate::terminal::service::{AskKind, Runs};
        use desktop_core::safety::Tier;
        let fixture = || Runs::App { name: "Baaz Fixture".into(), bundle_id: "sh.baaz.fixture".into() };
        let card = |this: &mut Self, kind: AskKind, command: &str, cx: &mut Context<Self>| -> crate::steps::StepResult {
            let view = this.active.clone().ok_or("no session is open")?;
            let runtime = view.read(cx).runtime().clone();
            runtime.update(cx, |rt, cx| rt.ask_terminal(kind, command, fixture(), false, Box::new(|_| {}), cx));
            Ok(())
        };
        match scenario {
            "desktop-grant-card" => card(self, AskKind::DesktopApp(Tier::Full), "Baaz Fixture", cx),
            "desktop-grant-card-click" => card(self, AskKind::DesktopApp(Tier::Click), "Baaz Fixture", cx),
            "desktop-grant-card-read" => card(self, AskKind::DesktopApp(Tier::Read), "Baaz Fixture", cx),
            "desktop-foreground-card" => card(self, AskKind::DesktopFront, "Baaz Fixture", cx),
            "desktop-ask-delete" => card(self, AskKind::DesktopPress, "Delete all", cx),
            "desktop-launch-card" => card(self, AskKind::DesktopLaunch, "/Applications/Baaz Fixture.app --profile 'demo run'", cx),
            "desktop-launch-card-project" => card(self, AskKind::DesktopLaunchInProject, "/work/fixture/build/BaazFixture.app --reset", cx),
            "right-desktop-empty" => {
                self.select_right(crate::layout::RightKind::Desktop, cx);
                Ok(())
            }
            "right-desktop" | "right-desktop-stopped" | "sidebar-desktop-using" => {
                // The populated sidebar's running session holds the app;
                // the pane scenes use the open one.
                let session = if scenario == "sidebar-desktop-using" { "p-web-1".to_owned() } else { self.active_id(cx).ok_or("no session is open")? };
                let apps = ["sh.baaz.fixture"];
                let read = self.terminal_service.desktop_call_for_test(&session, "desktop_read", serde_json::json!({"app": "sh.baaz.fixture"}), &apps);
                let read = &read["result"];
                let tree = read["tree"].as_str().ok_or_else(|| format!("the fixture gave no tree: {read}"))?;
                let snapshot = read["snapshot"].as_str().unwrap_or_default();
                let ref_of = |title: &str| -> Result<String, String> {
                    let line = tree.lines().find(|line| line.contains(&format!("\"{title}\""))).ok_or_else(|| format!("no {title}"))?;
                    Ok(format!("{snapshot}:{}", line.trim_start().trim_start_matches('[').split(']').next().unwrap_or_default()))
                };
                let steps = serde_json::json!([
                    {"action": "click", "ref": ref_of("Increment")?},
                    {"action": "click", "ref": ref_of("Increment")?},
                    {"action": "type", "ref": ref_of("Name")?, "text": "Baaz"},
                    {"action": "click", "ref": ref_of("Enabled")?},
                ]);
                let acted = self.terminal_service.desktop_call_for_test(&session, "desktop_act", serde_json::json!({"app": "sh.baaz.fixture", "steps": steps}), &apps);
                if acted["result"]["done"] != 4 {
                    return Err(format!("the act did not run: {acted}"));
                }
                if scenario == "right-desktop-stopped" {
                    self.terminal_service.end_desktop_of(&session);
                    self.terminal_service.mark_desktop_stopped(&session);
                }
                // The act moved the desktop print: the pump redraws.
                if scenario != "sidebar-desktop-using" {
                    self.select_right(crate::layout::RightKind::Desktop, cx);
                }
                Ok(())
            }
            other => Err(format!("unknown scenario {other:?}")),
        }
    }

    /// Runs a Settings › Desktop job off the UI thread; the view it writes
    /// moves the desktop print, so the pump redraws at its start and end.
    fn run_desktop_setup(&mut self, job: Box<dyn FnOnce() + Send>, cx: &mut Context<Self>) {
        cx.background_executor().spawn(async move { job() }).detach();
    }

    /// Close the Settings page, restoring the saved session. Scroll,
    /// draft, focus, right pane and terminal come back exactly: the page
    /// never wrote their state, it only hid them. Closing hands the
    /// keyboard to the composer next frame.
    pub(crate) fn close_settings(&mut self, cx: &mut Context<Self>) {
        self.settings_page.update(cx, |page, cx| page.close(cx));
        self.refresh_stale_draft(cx);
        self.arm_composer_focus(cx);
    }

    /// One Escape press on the page (§1.3 order): cancel a recording, clear
    /// the Shortcuts search, go up from a provider sub-page — the page's own
    /// layers ([`SettingsPage::escape`]) — else close and restore. Returns
    /// `true` when the page stood open.
    pub(crate) fn settings_escape(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.settings_open(cx) {
            return false;
        }
        match self.settings_page.update(cx, |page, cx| page.escape(cx)) {
            SettingsEscape::Close => self.close_settings(cx),
            // Up from a sub-page moves the nav's selection and the crumbs,
            // which the root's frame draws: the page's own notify redraws it.
            SettingsEscape::UpToProviders | SettingsEscape::CancelRecording | SettingsEscape::ClearSearch | SettingsEscape::CloseSheet => {}
        }
        true
    }

    /// Leave the page for navigation (⌘N, palette jump, session click):
    /// the destination owns the next route, so nothing is restored.
    pub(crate) fn exit_settings_for_navigation(&mut self, cx: &mut Context<Self>) {
        self.settings_page.update(cx, |page, cx| page.exit_for_navigation(cx));
    }

    #[cfg(feature = "probe")]
    /// `settings[:<section>]`: open the page, optionally at that section
    /// (`settings:sidebar`, `settings:providers/codex`, or a row id that
    /// names its home page). Empty reopens the last-visited section
    /// (General on first open). A target the page does not know is an
    /// `Err` and opens nothing — the page would otherwise fall back to
    /// General and the capture would show the wrong section. Idempotent:
    /// open, never toggle.
    pub(crate) fn step_settings(&mut self, rest: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let target = rest.trim();
        if !settings_target_known(target) {
            return Err(format!("no settings section or row named {target:?}"));
        }
        self.open_settings_page(target, cx);
        Ok(())
    }

    /// Flip one Settings switch by its row id and persist it.
    ///
    /// Unknown ids are ignored: a later section adds its own id to
    /// [`apply_setting`].
    pub(crate) fn flip_setting(&mut self, id: &str, on: bool, cx: &mut Context<Self>) {
        if let Some(provider) = crate::settings_providers::parse_enabled_row(id) {
            self.flip_provider_enabled(provider, on, cx);
            return;
        }
        // Every reader observes the layout global, so the change reaches
        // them all from here — the fold switch re-folds every open view,
        // parked ones included (B12fix), with no push into them.
        if !crate::layout::Layout::stage(cx, |layout| apply_setting(layout, id, on)) {
            return;
        }
        crate::layout::Layout::save(cx);
        self.invalidate_list(cx);
        // A Notifications switch applies now: the Dock badge follows its
        // switch without waiting for a session to move (task 3.5).
        if id.starts_with("notify_") {
            self.check_attention(cx);
        }
    }

    /// Settings › Appearance › Theme: store `pref` and paint with it now.
    /// The stored choice is what the next launch opens in (see
    /// [`boot_theme`]); View → Toggle Theme goes through here too, so the
    /// page always shows what the window paints.
    pub(crate) fn set_theme_pref(
        &mut self,
        pref: crate::layout::ThemePref,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        crate::layout::Layout::update(cx, |layout| layout.theme = pref);
        self.apply_theme_pref(window, cx);
    }

    /// Paint with the stored theme choice, System resolved against the
    /// system's appearance now. A no-op when the window already paints it.
    /// The window's appearance observer calls this while the choice is
    /// System, so a macOS switch repaints Baaz too.
    pub(crate) fn apply_theme_pref(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let kind = crate::layout::Layout::get(cx).theme.resolve(crate::layout::appearance_is_dark(cx.window_appearance()));
        if cx.aui().kind != kind {
            aui_tokens::AuiTheme::set_kind(kind, window, cx);
            // Rows cached with the old palette rebuild on the next frame.
            self.invalidate_list(cx);
        }
        cx.notify();
    }

    /// Settings › Appearance › Density: store `pref` and lay the window out
    /// at it now — every text role and the shared row height (task 2.10).
    pub(crate) fn set_density_pref(
        &mut self,
        pref: crate::layout::DensityPref,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        crate::layout::Layout::update(cx, |layout| layout.density = pref);
        if cx.aui().density != pref.density() {
            aui_tokens::AuiTheme::set_density(pref.density(), window, cx);
            // Rows cached at the old sizes rebuild on the next frame.
            self.invalidate_list(cx);
            self.retype_sessions(cx);
        }
    }

    /// Settings › Appearance › Text size: store `pref` and set every text
    /// role at it now (task 2.10).
    pub(crate) fn set_text_size_pref(
        &mut self,
        pref: crate::layout::TextSizePref,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        crate::layout::Layout::update(cx, |layout| layout.text_size = pref);
        if cx.aui().text_size != pref.text_size() {
            aui_tokens::AuiTheme::set_text_size(pref.text_size(), window, cx);
            self.invalidate_list(cx);
            self.retype_sessions(cx);
        }
    }

    /// Every live transcript (open, parked, the browser chat) measures its
    /// rows again at the new type: see [`crate::session::SessionView::retype`].
    pub(super) fn retype_sessions(&mut self, cx: &mut Context<Self>) {
        for view in self.registry.live(self.active.as_ref()) {
            view.update(cx, |view, cx| view.retype(cx));
        }
    }

    /// The Settings → Browser page's Chromium row: leave Settings for
    /// Browse and show `chrome://settings` in a person tab, where
    /// Chromium owns passwords, cookies and site settings. An existing
    /// `chrome://settings` tab is selected instead of opening another.
    pub(crate) fn open_chromium_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_settings(cx);
        self.set_mode(crate::layout::Mode::Browse, window, cx);
        self.ensure_tabs_loaded(cx);
        let space = self.browser.read(cx).browse_space();
        let existing = self
            .browser
            .read(cx)
            .tabs
            .person_tabs(space.as_deref())
            .iter()
            .find(|tab| tab.url == CHROMIUM_SETTINGS_URL)
            .map(|tab| tab.id);
        match existing {
            Some(id) => self.select_browse_sidebar_tab(id, window, cx),
            None => {
                if let Err(reason) = self.open_new_tab(CHROMIUM_SETTINGS_URL, window, cx) {
                    crate::baaz_log!("open_chromium_settings: no tab opened: {reason}");
                }
            }
        }
    }

    #[cfg(feature = "probe")]
    /// `settings-set:<key>=<value>`: the scripted twin of the Settings
    /// rows that are not plain switches. `search-engine=<name>`,
    /// `summary-line=<on|off>`, `theme=<system|light|dark>`,
    /// `density=<comfortable|compact>` and `text-size=<default|large>` land
    /// instantly; an unknown key or a value that does not parse is an
    /// `Err`, never a silent no-op.
    pub(crate) fn step_settings_set(&mut self, rest: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let (key, value) =
            rest.split_once('=').map(|(key, value)| (key.trim(), value.trim())).unwrap_or((rest.trim(), ""));
        match key {
            "search-engine" => match SearchEngine::parse(value) {
                Some(engine) => {
                    set_search_engine(engine, cx);
                    Ok(())
                }
                None => Err(format!("unknown search engine {value:?}")),
            },
            "summary-line" => {
                let on = match value {
                    "on" => true,
                    "off" => false,
                    _ => return Err(format!("summary-line wants on or off, not {value:?}")),
                };
                self.flip_setting("summary_line", on, cx);
                Ok(())
            }
            "theme" => match crate::layout::ThemePref::parse(value) {
                Some(pref) => {
                    self.set_theme_pref(pref, None, cx);
                    Ok(())
                }
                None => Err(format!("theme wants system, light or dark, not {value:?}")),
            },
            "density" => match crate::layout::DensityPref::parse(value) {
                Some(pref) => {
                    self.set_density_pref(pref, None, cx);
                    Ok(())
                }
                None => Err(format!("density wants comfortable or compact, not {value:?}")),
            },
            "text-size" => match crate::layout::TextSizePref::parse(value) {
                Some(pref) => {
                    self.set_text_size_pref(pref, None, cx);
                    Ok(())
                }
                None => Err(format!("text-size wants default or large, not {value:?}")),
            },
            _ => Err(format!(
                "unknown settings key {key:?} (expected search-engine=<name>, summary-line=<on|off>, theme=<system|light|dark>, density=<comfortable|compact> or text-size=<default|large>)"
            )),
        }
    }

    #[cfg(feature = "probe")]
    /// `auto-title`: flip the automatic-naming switch and persist it. The
    /// switch itself lives on the Settings page's General section; this
    /// verb is what captures flip. Off means no title model call ever.
    /// Always flips: `Ok`.
    pub(crate) fn step_auto_title(&mut self, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let on = !crate::layout::Layout::get(cx).auto_title;
        if !crate::layout::Layout::update(cx, |layout| apply_setting(layout, "auto_title", on)) {
            return Err("no auto_title switch to flip".to_owned());
        }
        self.invalidate_list(cx);
        Ok(())
    }

    #[cfg(feature = "probe")]
    /// `auto-summary`: flip the sidebar-summaries switch and persist it.
    /// See [`Self::step_auto_title`]. Off means no rewrite model call ever;
    /// the ladder's preview rung still fills every second line. Always flips: `Ok`.
    pub(crate) fn step_auto_summary(&mut self, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let on = !crate::layout::Layout::get(cx).auto_summary;
        if !crate::layout::Layout::update(cx, |layout| apply_setting(layout, "auto_summary", on)) {
            return Err("no auto_summary switch to flip".to_owned());
        }
        self.invalidate_list(cx);
        Ok(())
    }

    /// Whether the Settings page stands open (`Route::Settings`).
    pub(crate) fn settings_open(&self, cx: &App) -> bool {
        self.settings_page.read(cx).is_open()
    }

    /// The open page's id (`general`, `providers/codex`), empty while shut.
    /// The probe's crumb verb and the tests read it.
    #[cfg(feature = "probe")]
    pub(crate) fn settings_section(&self, cx: &App) -> String {
        self.settings_page.read(cx).state.section.clone()
    }

    /// What the page needs from the root now (see [`SettingsFacts`]): only
    /// the open section's data is gathered; a shut page gets the defaults.
    pub(crate) fn settings_facts(&self, cx: &App) -> SettingsFacts {
        let page = self.settings_page.read(cx);
        if !page.state.open {
            return SettingsFacts::default();
        }
        let section = page.state.section.as_str();
        let mut facts = SettingsFacts {
            new_provider: self.default_provider_id(cx),
            ..SettingsFacts::default()
        };
        match section {
            "archived" => {
                let list = self.session_list.read(cx);
                let mut archived: Vec<&crate::sidebar::SessionEntry> = list.sessions.iter().filter(|e| e.archived).collect();
                archived.sort_by(|a, b| a.updated.cmp(&b.updated).reverse());
                facts.archived = archived
                    .into_iter()
                    .map(|entry| ArchivedRow {
                        id: entry.id.clone(),
                        label: entry.label.clone(),
                        project: entry.project_name.clone().unwrap_or_else(|| "Unfiled".to_owned()),
                        updated: entry.updated,
                    })
                    .collect();
            }
            "usage" => {
                let (range, split) = (page.state.usage_range.unwrap_or(1), page.state.usage_split.unwrap_or(1));
                let days = crate::usage_page::RANGE_DAYS[range.min(2)];
                let by = crate::usage_page::split_at(split);
                let totals = crate::usage_page::totals(by, days);
                let projects = &self.session_list.read(cx).projects;
                let today = crate::usage_page::today();
                let project = |id: &str| projects.find_available(id).map(|p| p.name.clone()).unwrap_or_else(|| id.to_owned());
                let names = |key: &str| crate::usage_page::key_words(by, key, today, &project);
                let signed_in = matches!(self.auth, crate::login::Auth::SignedIn(_));
                let feed = signed_in.then(|| crate::account_usage::TierFeed { tier: self.provider_model.read(cx).tier.clone() });
                let statuses = crate::provider_status::live_statuses();
                let rows = crate::account_usage::usage_rows(&statuses, feed, crate::clock::unix_secs() as i64);
                let connected: Vec<aui_icons::Provider> = statuses
                    .iter()
                    .filter(|status| status.enabled && status.headline() == crate::provider_status::Headline::Connected)
                    .map(|status| status.provider.icon())
                    .collect();
                facts.usage = Some(aui::screens::UsagePageModel {
                    limits: crate::usage_page::limits(rows, &connected),
                    range,
                    split,
                    lines: crate::usage_page::lines(&totals, &names),
                    total: crate::usage_page::total_line(&totals, days).into(),
                });
            }
            "memory" => {
                let projects = self.session_list.read(cx).projects.sorted().into_iter().map(|p| (p.name.clone(), p.root.clone()));
                facts.memory = memory_groups_cached(projects, &self.visible_sessions(cx));
            }
            "data" => {
                facts.history_pages = self.browser.read(cx).data.read(cx).history_len();
                facts.storage = baaz_core::store::storage_size_cached();
                facts.last_crash = baaz_core::crash::latest(&crate::store::support_dir());
                facts.kept = baaz_core::restore::kept_cached();
            }
            "desktop" => facts.desktop = self.terminal_service.desktop_setup(),
            "browser" => {
                facts.default_browser = self.default_browser_handler(cx).map(str::to_owned);
                facts.default_browser_pending = self.browser.read(cx).default_browser.default_browser_confirm_pending;
                let data = self.browser.read(cx).data.read(cx);
                facts.excluded_sites = data.excluded().to_vec();
                facts.sites = data.sites().clone();
            }
            _ if site_subpage_origin(section).is_some() => {
                facts.sites = self.browser.read(cx).data.read(cx).sites().clone();
            }
            _ => {
                if let Some(id) = provider_subpage_id(section) {
                    facts.import_line = self.import_card_line(id, cx);
                }
            }
        }
        facts
    }

    /// Run `f` on the page with fresh facts: every root call into the page
    /// that reads them goes through here.
    pub(crate) fn with_settings_page<R>(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut SettingsPage, &mut Context<SettingsPage>) -> R,
    ) -> R {
        let facts = self.settings_facts(cx);
        self.settings_page.update(cx, |page, cx| {
            page.facts = facts;
            f(page, cx)
        })
    }

    /// The page's three slots for this frame, facts pushed first: its
    /// section list for the sidebar column, its surface for the centre
    /// (composed uncached: the facts arrive during this render), and the
    /// bar (the root's sidebar toggle, the page's crumbs and close).
    pub(crate) fn compose_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) -> (AnyElement, AnyElement, crate::app::BarChrome) {
        let lead = self.render_sidebar_toggle(cx);
        let (nav, title, right) = self.with_settings_page(cx, |page, cx| {
            (page.render_nav(cx), page.render_crumbs(cx), page.actions(window, cx))
        });
        let chrome = crate::app::BarChrome { lead, switch: None, title: Some(title), right };
        (nav, self.settings_page.clone().into_any_element(), chrome)
    }

    /// One event from the page, mapped to the root's own method.
    pub(crate) fn on_settings_event(
        &mut self,
        _page: &Entity<SettingsPage>,
        event: &SettingsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The arms that change only what the page shows repaint once, here.
        let mut repaint = false;
        match event {
            SettingsEvent::Navigate(target) => self.open_settings_page(target, cx),
            SettingsEvent::Close => self.close_settings(cx),
            SettingsEvent::UsageView => repaint = true,
            SettingsEvent::Flip { id, on } => self.flip_setting(id, *on, cx),
            SettingsEvent::Theme(pref) => self.set_theme_pref(*pref, Some(window), cx),
            SettingsEvent::TextSize(pref) => self.set_text_size_pref(*pref, Some(window), cx),
            SettingsEvent::Density(pref) => self.set_density_pref(*pref, Some(window), cx),
            SettingsEvent::FlipProvider { id, on } => self.flip_provider_enabled(*id, *on, cx),
            SettingsEvent::ProviderIntent(intent) => self.handle_provider_intent(intent.clone(), window, cx),
            SettingsEvent::SetDefaultProvider(id) => {
                let id = *id;
                self.provider_model.update(cx, |model, _| model.choose_new_provider(id));
                repaint = true;
            }
            SettingsEvent::OpenConnect => self.open_connect_screen(cx),
            SettingsEvent::OpenImportSheet => self.open_import_sheet(cx),
            SettingsEvent::SignInClaudeAccount(line) => self.open_account_sign_in(line.clone(), window, cx),
            SettingsEvent::Unarchive(id) => self.unarchive_session(id.clone(), cx),
            SettingsEvent::ClearHistory => self.ask_clear_history(cx),
            SettingsEvent::ClearSessionSignIns => self.ask_clear_session_signins(cx),
            SettingsEvent::ClearPromptHistory => self.ask_clear_prompt_history(cx),
            SettingsEvent::RestoreKept => {
                if let Some(kept) = baaz_core::restore::kept_cached() {
                    self.show_kept_notice(&kept, cx);
                }
            }
            SettingsEvent::OpenNote(path) => {
                if !self.show_text_file(path, cx) {
                    self.overlays.update(cx, |overlays, cx| overlays.toast("Memory", "That note is gone.", cx));
                }
            }
            SettingsEvent::DeleteNote { dir, title } => {
                let change = baaz_core::memory::Change { delete: true, ..Default::default() };
                if let Err(error) = baaz_core::memory::edit(dir, title, &change) {
                    self.overlays.update(cx, |overlays, cx| overlays.toast("Memory", error, cx));
                }
                forget_memory_groups();
                repaint = true;
            }
            SettingsEvent::ImportChrome => self.open_chrome_import(cx),
            SettingsEvent::IncludeSite(site) => {
                self.browser.read(cx).data.clone().update(cx, |data, cx| data.include(site, cx));
            }
            SettingsEvent::SetSitePermission { origin, key, answer } => {
                let value = answer.map(|answer| answer.as_str());
                // The store's front changes, and the Browse view (whose
                // frame the page's facts come from) redraws with it.
                self.browser.read(cx).data.clone().update(cx, |data, cx| data.set_site(origin, key, value, cx));
            }
            SettingsEvent::ResetSiteZoom(origin) => self.set_site_zoom(origin, 100, cx),
            SettingsEvent::ClearSite(origin) => {
                self.browser.read(cx).data.clone().update(cx, |data, cx| data.clear_site(origin, cx));
                self.apply_site_zoom_to_open_pages(origin, 100, cx);
                if site_subpage_origin(&self.settings_page.read(cx).state.section) == Some(origin.as_str()) {
                    self.open_settings_page("browser", cx);
                }
            }
            SettingsEvent::DesktopTestCapture => {
                if let Some(capture) = self.terminal_service.begin_desktop_test_capture() {
                    self.run_desktop_setup(capture, cx);
                }
            }
            SettingsEvent::RelaunchForDesktop => {
                if crate::runtime::captures() {
                    return;
                }
                match crate::relaunch::relaunch() {
                    Ok(()) => cx.quit(),
                    Err(error) => {
                        crate::baaz_log!("desktop: could not relaunch ({error})");
                        self.overlays.update(cx, |overlays, cx| {
                            overlays.toast("Couldn't restart Baaz", "Quit and open Baaz again for Screen Recording to take effect.", cx)
                        });
                    }
                }
            }
            SettingsEvent::MakeDefaultBrowser => {
                if !crate::default_browser::make_baaz_default() {
                    crate::baaz_log!("Couldn't change the default browser (macOS refused the request)");
                }
                // macOS confirms asynchronously: wait for the re-read
                // (~1 s) and the next focus-regain instead of showing a
                // stale handler.
                self.browser.update(cx, |browser, cx| browser.await_default_browser(cx));
            }
            SettingsEvent::OpenChromiumSettings => self.open_chromium_settings(window, cx),
        }
        if repaint {
            cx.notify();
        }
    }
}
