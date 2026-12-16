//! Settings › Devices: pair a phone (a QR code, then four emoji to
//! compare), the phones paired with this Mac, and the relay they reach it
//! through. The bridge ([`crate::remote::bridge::RemoteBridge`]) does the
//! work; this page draws it and asks it.
use super::*;
use crate::remote::bridge::{PairingShown, RelayStatus, RemoteBridge};
use crate::remote::devices::{expires_in, last_seen, paired_on, qr_modules, short_build, RelayEdit};

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

impl SettingsPage {
    pub(super) fn settings_devices_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let bridge = RemoteBridge::ensure(cx);
        if self.devices.observed.is_none() {
            self.devices.observed = Some(cx.observe(&bridge, |_, _, cx| cx.notify()));
        }
        let pair = self.devices_pair_section(&bridge, cx);
        let phones = self.devices_phones_section(&bridge, cx);
        let awake = devices_awake_section(&bridge, cx);
        let relay = self.devices_relay_section(&bridge, window, cx);
        settings_sections_stack().child(pair).child(phones).children(awake).child(relay).into_any_element()
    }

    fn devices_pair_section(&mut self, bridge: &Entity<RemoteBridge>, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.aui().colors;
        let shown = bridge.read(cx).pairing().cloned();
        let connected = *bridge.read(cx).status() == RelayStatus::Connected;
        let origin = bridge.read(cx).app_origin();
        let start = {
            let bridge = bridge.clone();
            move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                bridge.update(cx, |b, cx| {
                    let Some(origin) = b.app_origin() else { return };
                    if let Err(error) = b.start_pairing(&origin, cx) {
                        crate::baaz_log!("remote: {error}");
                    }
                });
            }
        };
        let cancel = {
            let bridge = bridge.clone();
            move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| bridge.update(cx, |b, cx| b.cancel_pairing(cx))
        };
        let row = match shown {
            None => settings_row("Pair a phone")
                .description(if connected {
                    "Scan the code with the phone's camera, then check that both screens show the same four emoji."
                } else {
                    "Set a relay below first: your phone reaches this Mac through it."
                })
                .control(
                    button("devices-pair", "Pair a phone")
                        .accessibility_label("Pair a phone")
                        .disabled(!connected || origin.is_none())
                        .on_click(start),
                )
                .into_any_element(),
            Some(PairingShown::Link { url, expires }) => {
                self.devices_tick(bridge, cx);
                let code = qr_modules(&url).map(|(width, dark)| qr_grid(width, &dark, cx));
                let copy = move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| cx.write_to_clipboard(gpui::ClipboardItem::new_string(url.clone()));
                v_flex()
                    .gap(px(scale::SP_3))
                    .py(px(SETTINGS_ROW_PAD_Y))
                    .children(code)
                    .child(
                        div()
                            .text_role(TextRole::Body, cx)
                            .text_color(p.fg_muted)
                            .child(expires_in(expires, now_ms())),
                    )
                    .child(
                        h_flex()
                            .gap(px(scale::SP_2))
                            .child(button("devices-copy-link", "Copy link").accessibility_label("Copy the pairing link").on_click(copy))
                            .child(button("devices-pair-cancel", "Cancel").ghost().accessibility_label("Stop pairing").on_click(cancel)),
                    )
                    .into_any_element()
            }
            Some(PairingShown::Compare(sas)) => {
                let answer = |matches: bool| {
                    let bridge = bridge.clone();
                    move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| bridge.update(cx, |b, cx| b.confirm_pairing(matches, cx))
                };
                let emoji = baaz_remote::sas::emoji(sas);
                v_flex()
                    .gap(px(scale::SP_3))
                    .py(px(SETTINGS_ROW_PAD_Y))
                    .child(div().text_role(TextRole::Body, cx).child("Does your phone show these four emoji, in this order?"))
                    .child(
                        div()
                            .id("devices-sas")
                            .text_role(TextRole::Display, cx)
                            .role(gpui::Role::Label)
                            .aria_label(format!("The four emoji: {}", emoji.join(" ")))
                            .child(emoji.join("  ")),
                    )
                    .child(
                        h_flex()
                            .gap(px(scale::SP_2))
                            .child(button("devices-sas-match", "These match").primary().accessibility_label("These match").on_click(answer(true)))
                            .child(button("devices-sas-mismatch", "They don't match").accessibility_label("They don't match").on_click(answer(false))),
                    )
                    .into_any_element()
            }
            Some(PairingShown::Paired { device }) => settings_row(format!("Paired with {device}"))
                .description("It can now see this Mac's sessions and answer them.")
                .control(button("devices-pair-done", "Done").accessibility_label("Done pairing").on_click(cancel))
                .into_any_element(),
            Some(PairingShown::Failed) => settings_row("Pairing stopped")
                .description("Nothing was kept. Start again when both screens are ready.")
                .control(button("devices-pair-again", "Try again").accessibility_label("Pair a phone again").on_click(start))
                .into_any_element(),
        };
        section("Pair a phone").rows(vec![row]).into_any_element()
    }

    /// While a link shows, its countdown redraws once a second.
    fn devices_tick(&mut self, bridge: &Entity<RemoteBridge>, cx: &mut Context<Self>) {
        if self.devices.tick.is_some() || crate::runtime::captures() {
            return;
        }
        let bridge = bridge.clone();
        self.devices.tick = Some(cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
            let linked = bridge.read_with(cx, |b, _| matches!(b.pairing(), Some(PairingShown::Link { .. })));
            let alive = this
                .update(cx, |this, cx| {
                    if !linked {
                        this.devices.tick = None;
                    }
                    cx.notify();
                })
                .is_ok();
            if !alive || !linked {
                return;
            }
        }));
    }

    fn devices_phones_section(&mut self, bridge: &Entity<RemoteBridge>, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.aui().colors;
        let phones = bridge.read(cx).file().pairs.clone();
        if phones.is_empty() {
            let empty = div()
                .id("devices-no-phones")
                .w_full()
                .py(px(SETTINGS_ROW_PAD_Y))
                .text_role(TextRole::Body, cx)
                .text_color(p.fg_muted)
                .role(gpui::Role::Label)
                .aria_label("No phones paired")
                .child("No phones paired.");
            return section("Paired phones").rows(vec![empty.into_any_element()]).into_any_element();
        }
        let now = now_ms();
        let rows: Vec<AnyElement> = phones
            .into_iter()
            .map(|phone| {
                let armed = self.devices.remove_armed.as_deref() == Some(phone.pair_id.as_str());
                let id = phone.pair_id.clone();
                let bridge = bridge.clone();
                let remove = cx.listener(move |this: &mut Self, _: &(), _, cx| {
                    if this.devices.remove_armed.as_deref() == Some(id.as_str()) {
                        this.devices.remove_armed = None;
                        bridge.update(cx, |b, cx| b.remove_phone(&id, cx));
                    } else {
                        this.devices.remove_armed = Some(id.clone());
                    }
                    cx.notify();
                });
                let description = if armed {
                    "Press Remove again: it stops reaching this Mac at once.".to_owned()
                } else {
                    let build = if phone.build.is_empty() { String::new() } else { format!(" · App build {}", short_build(&phone.build)) };
                    format!("{} · {}{build}", paired_on(phone.paired_at), last_seen(phone.last_seen, now))
                };
                let label = if armed { "Remove now" } else { "Remove" };
                let mut control = button(SharedString::from(format!("devices-remove-{}", phone.pair_id)), label)
                    .accessibility_label(format!("{label} {}", phone.device_name))
                    .on_click(move |_, window, cx| remove(&(), window, cx));
                if armed {
                    control = control.danger();
                }
                settings_row(phone.device_name.clone()).description(description).control(control).into_any_element()
            })
            .collect();
        section("Paired phones")
            .rows(rows)
            .note("A phone reads and answers this Mac's sessions through the relay; the relay sees only sealed frames.")
            .into_any_element()
    }

    fn devices_relay_section(&mut self, bridge: &Entity<RemoteBridge>, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.aui().colors;
        let (status, relay_url) = {
            let b = bridge.read(cx);
            (b.status().clone(), b.file().relay_url.clone())
        };
        let words = match (&status, &relay_url) {
            (_, None) => "Not set",
            (RelayStatus::Off, Some(_)) => "Off in this run",
            (RelayStatus::Connecting, _) => "Connecting…",
            (RelayStatus::Connected, _) => "Connected",
            (RelayStatus::Unreachable, _) => "Can't reach it. Trying again.",
        };
        let Some(edit) = &self.devices.relay_edit else {
            let open = cx.listener(|this: &mut Self, _: &(), window, cx| this.devices_edit_relay(window, cx));
            let row = settings_row(relay_url.clone().unwrap_or_else(|| "Relay".to_owned()))
                .description(words)
                .control(
                    button("devices-relay-edit", if relay_url.is_some() { "Change…" } else { "Set relay…" })
                        .accessibility_label("Set the relay")
                        .on_click(move |_, window, cx| open(&(), window, cx)),
                );
            return section("Relay").rows(vec![row.into_any_element()]).into_any_element();
        };
        let field = |id: &'static str, label: &'static str, state: &Entity<TextareaState>, window: &mut Window, cx: &mut Context<Self>| {
            let frame = aui::data::field_frame(id, state, window, cx)
                .flex_none()
                .w(px(SHORTCUT_SEARCH_W))
                .role(gpui::Role::TextInput)
                .aria_label(label)
                .child(
                    gpui_kit::component::input::Textarea::new(state)
                        .appearance(false)
                        .bordered(false)
                        .role_size(TextRole::Body, cx)
                        .h_auto()
                        .whitespace_nowrap()
                        .into_any_element(),
                );
            settings_row(label).control(frame).into_any_element()
        };
        let (relay, app, secret) = (edit.relay.clone(), edit.app.clone(), edit.secret.clone());
        let mut rows = vec![
            field("devices-relay-url", "Relay address", &relay, window, cx),
            field("devices-app-url", "Phone app address", &app, window, cx),
            field("devices-relay-secret", "Enrollment secret", &secret, window, cx),
        ];
        if let Some(error) = &self.devices.relay_error {
            rows.push(
                div()
                    .id("devices-relay-error")
                    .role(gpui::Role::Alert)
                    .aria_label(error.clone())
                    .text_role(TextRole::Body, cx)
                    .text_color(p.warning)
                    .child(error.clone())
                    .into_any_element(),
            );
        }
        let save = cx.listener(|this: &mut Self, _: &(), _, cx| this.devices_save_relay(cx));
        let cancel = cx.listener(|this: &mut Self, _: &(), _, cx| {
            this.devices.relay_edit = None;
            this.devices.relay_error = None;
            cx.notify();
        });
        rows.push(
            h_flex()
                .gap(px(scale::SP_2))
                .py(px(SETTINGS_ROW_PAD_Y))
                .child(button("devices-relay-save", "Save").primary().accessibility_label("Save the relay").on_click(move |_, window, cx| save(&(), window, cx)))
                .child(button("devices-relay-cancel", "Cancel").ghost().accessibility_label("Cancel").on_click(move |_, window, cx| cancel(&(), window, cx)))
                .into_any_element(),
        );
        section("Relay")
            .rows(rows)
            .note("The secret is kept in the Keychain and never shown again; leave it empty to keep the one you set.")
            .into_any_element()
    }

    fn devices_edit_relay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bridge) = RemoteBridge::global(cx) else { return };
        let (relay_url, app_url) = {
            let file = bridge.read(cx).file();
            (file.relay_url.clone().unwrap_or_default(), file.app_url.clone().unwrap_or_default())
        };
        let mut field = |hint: &str, value: String| {
            cx.new(|cx| {
                let mut field = aui::composer::composer_state_rows(hint, 1, 1, window, cx);
                field.set_value(value, window, cx);
                field
            })
        };
        let relay = field("wss://relay.example", relay_url);
        let app = field("https://app.example", app_url);
        let secret = field("Only when the relay asks for one", String::new());
        self.devices.relay_edit = Some(RelayEdit { relay, app, secret });
        self.devices.relay_error = None;
        cx.notify();
    }

    fn devices_save_relay(&mut self, cx: &mut Context<Self>) {
        let (Some(edit), Some(bridge)) = (&self.devices.relay_edit, RemoteBridge::global(cx)) else { return };
        let read = |state: &Entity<TextareaState>, cx: &App| state.read(cx).value().trim().to_owned();
        let (relay, app, secret) = (read(&edit.relay, cx), read(&edit.app, cx), read(&edit.secret, cx));
        let ok = relay.is_empty() || relay.starts_with("wss://") || relay.starts_with("ws://127.0.0.1") || relay.starts_with("ws://localhost");
        if !ok {
            self.devices.relay_error = Some("The relay's address starts with wss://".to_owned());
            return cx.notify();
        }
        if !(app.is_empty() || app.starts_with("https://") || app.starts_with("http://127.0.0.1") || app.starts_with("http://localhost")) {
            self.devices.relay_error = Some("The phone app's address starts with https://".to_owned());
            return cx.notify();
        }
        let some = |text: String| (!text.is_empty()).then_some(text);
        let secret = (!secret.is_empty()).then_some(secret);
        match bridge.update(cx, |b, cx| b.set_relay(some(relay), some(app), secret.as_deref(), cx)) {
            Ok(()) => {
                self.devices.relay_edit = None;
                self.devices.relay_error = None;
            }
            Err(error) => self.devices.relay_error = Some(format!("Not saved: {error}")),
        }
        cx.notify();
    }
}

/// The QR code as a grid of squares in the page's own colours: ink on the
/// page, with the quiet zone the code needs around it.
fn qr_grid(width: usize, dark: &[bool], cx: &App) -> AnyElement {
    let p = cx.aui().colors;
    let module = px(scale::SP_1);
    let rows = (0..width).map(|y| {
        h_flex().children((0..width).map(|x| {
            let on = dark.get(y * width + x).copied().unwrap_or(false);
            div().size(module).when(on, |d| d.bg(p.ink))
        }))
    });
    div()
        .id("devices-qr")
        .flex_none()
        .p(px(scale::SP_4))
        .bg(p.bg)
        .role(gpui::Role::Image)
        .aria_label("QR code for pairing a phone")
        .child(v_flex().children(rows))
        .into_any_element()
}

/// Words for the keep-awake offer and switch: the Mac answers the phone
/// only while awake, and closing the lid sleeps it whatever this says.
const KEEP_AWAKE_ASK: &str = "Your phone can only reach this Mac while it's awake. Keep it awake while sessions run?";
const KEEP_AWAKE_LID: &str = "Only while a session is running. Closing the lid still puts the Mac to sleep.";

/// Once a phone is paired: the offer until it is answered, then the switch.
fn devices_awake_section(bridge: &Entity<RemoteBridge>, cx: &mut Context<SettingsPage>) -> Option<AnyElement> {
    let file = bridge.read(cx).file();
    if file.pairs.is_empty() {
        return None;
    }
    let (offer, on) = (file.offers_keep_awake(), file.keep_awake == Some(true));
    let set = |on: bool| {
        let bridge = bridge.clone();
        move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| bridge.update(cx, |b, cx| b.set_keep_awake(on, cx))
    };
    let row = if offer {
        settings_row(KEEP_AWAKE_ASK)
            .description(KEEP_AWAKE_LID)
            .control(
                h_flex()
                    .gap(px(scale::SP_2))
                    .child(button("devices-awake-yes", "Keep awake").primary().accessibility_label("Keep this Mac awake while sessions run").on_click(set(true)))
                    .child(button("devices-awake-no", "Not now").accessibility_label("Not now: let this Mac sleep as usual").on_click(set(false))),
            )
            .into_any_element()
    } else {
        let bridge = bridge.clone();
        settings_row("Keep this Mac awake while sessions run")
            .description(KEEP_AWAKE_LID)
            .control(
                switch("devices-keep-awake", on, false)
                    .accessibility_label("Keep this Mac awake while sessions run")
                    .on_intent(move |_, _, cx| bridge.update(cx, |b, cx| b.set_keep_awake(!on, cx))),
            )
            .into_any_element()
    };
    Some(section("Away from this Mac").rows(vec![row]).into_any_element())
}
