//! Settings › Providers › Claude Code: the owner's accounts (docs/93 4.3,
//! plan 95 8.3). The default account is the provider's own sign-in (its
//! card above); each added account is a row here with its dot, name, email,
//! plan and signed-in state, and Sign in again, Rename, Make default and
//! Remove. Add account makes the folder and opens the sign-in terminal
//! with that folder's two variables set, the command typed and not run.
//!
//! The state is owned here ([`ClaudeAccountsUi`], held by the Settings
//! page), never by `Harness` or `SessionView` (rule 9). The rows are drawn
//! on the provider's own page, so its name may appear (rule 14).

use aui::data::{button, settings_row, ButtonSize};
use aui::util::{h_flex, v_flex};
use aui_tokens::{scale, ActiveAui};
use baaz_core::claude_accounts::{self, Account, AccountStatus};
use gpui::{div, prelude::*, px, AnyElement, Context, Entity, SharedString, Window};
use gpui_kit::base::input::TextareaState;

use crate::settings::{SettingsEvent, SettingsPage};

/// The placeholder name an account carries until its sign-in names it.
pub(crate) const UNNAMED: &str = "New account";

/// What the page shows of the accounts, re-read on open and after each
/// change.
#[derive(Default)]
pub(crate) struct ClaudeAccountsUi {
    pub(crate) accounts: Vec<(Account, Option<AccountStatus>)>,
    /// The account new sessions take (`None`: the default account).
    pub(crate) default: Option<String>,
    /// The account whose Remove was pressed once: a second press removes.
    pub(crate) remove_armed: Option<String>,
    /// The account being renamed and its field.
    pub(crate) renaming: Option<(String, Entity<TextareaState>)>,
}

/// A press on an account row or the Add button.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AccountIntent {
    Add,
    SignIn(String),
    Rename(String),
    SaveName,
    CancelRename,
    MakeDefault(Option<String>),
    Remove(String),
}

fn state_dir() -> std::path::PathBuf {
    crate::store::support_dir()
}

fn claude_program() -> std::path::PathBuf {
    crate::provider_status::binary_path(crate::providers::ProviderId::ClaudeCode).unwrap_or_else(|| "claude".into())
}

/// The account's colour, from the palette's accent ramp by token name
/// (rule 16: no literal).
pub(crate) fn account_colour(colour: &str, cx: &gpui::App) -> gpui::Hsla {
    let c = cx.aui().colors;
    match colour {
        "green" => c.success,
        "amber" => c.warning,
        "purple" | "pink" => c.danger,
        "teal" => c.fg_muted,
        _ => c.accent,
    }
}

/// A small filled dot in an account's colour.
pub(crate) fn account_dot(colour: &str, cx: &gpui::App) -> gpui::Div {
    div().flex_none().size(px(scale::SP_2)).rounded_full().bg(account_colour(colour, cx))
}

/// One read of the accounts and the default from the store (blocking, a
/// small table).
pub(crate) fn read_accounts() -> (Vec<Account>, Option<String>) {
    crate::db::read(crate::db::path(), |db| {
        (claude_accounts::list(&db.conn).unwrap_or_default(), claude_accounts::default_account(&db.conn).ok().flatten())
    })
    .unwrap_or_default()
}

impl SettingsPage {
    /// Re-read the rows; their statuses follow off the UI thread. An
    /// account still on its placeholder name takes one from its email once
    /// it is signed in (docs/93 4.3: the owner can rename it).
    pub(crate) fn reload_claude_accounts(&mut self, cx: &mut Context<Self>) {
        let (accounts, default) = read_accounts();
        self.claude_accounts.default = default;
        self.claude_accounts.remove_armed = None;
        let keep: std::collections::HashMap<String, Option<AccountStatus>> =
            self.claude_accounts.accounts.drain(..).map(|(a, s)| (a.id, s)).collect();
        self.claude_accounts.accounts =
            accounts.iter().map(|a| (a.clone(), keep.get(&a.id).cloned().flatten())).collect();
        let (program, state) = (claude_program(), state_dir());
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move {
                    accounts
                        .into_iter()
                        .map(|account| {
                            let status = claude_accounts::read_status(&program, &claude_accounts::folder(&state, &account.id));
                            if account.name == UNNAMED {
                                if let Some(email) = status.email.clone() {
                                    let id = account.id.clone();
                                    crate::db::call(crate::db::path(), move |db| {
                                        let _ = claude_accounts::rename(&db.conn, &id, &claude_accounts::suggested_name(&email));
                                    });
                                }
                            }
                            (account.id, status)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let renamed = read_accounts().0;
                for (account, status) in &mut this.claude_accounts.accounts {
                    if let Some((_, read)) = read.iter().find(|(id, _)| *id == account.id) {
                        *status = Some(read.clone());
                    }
                    if let Some(fresh) = renamed.iter().find(|a| a.id == account.id) {
                        account.name = fresh.name.clone();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn account_intent(&mut self, intent: AccountIntent, window: Option<&mut Window>, cx: &mut Context<Self>) {
        match intent {
            AccountIntent::Add => {
                let state = state_dir();
                let owner = std::env::var_os("HOME").map(std::path::PathBuf::from);
                let made = crate::db::call(crate::db::path(), |db| claude_accounts::add(&db.conn, UNNAMED, chrono::Utc::now().timestamp()).ok()).flatten();
                if let Some(account) = made {
                    let folder = match owner {
                        Some(owner) => crate::providers::ensure_claude_account_home(&owner, &state, &account.id).ok(),
                        None => std::fs::create_dir_all(claude_accounts::folder(&state, &account.id)).ok().map(|()| claude_accounts::folder(&state, &account.id)),
                    };
                    if let Some(folder) = folder {
                        cx.emit(SettingsEvent::SignInClaudeAccount(claude_accounts::sign_in_line(&folder)));
                    }
                }
                self.reload_claude_accounts(cx);
            }
            AccountIntent::SignIn(id) => {
                let folder = claude_accounts::folder(&state_dir(), &id);
                cx.emit(SettingsEvent::SignInClaudeAccount(claude_accounts::sign_in_line(&folder)));
            }
            AccountIntent::Rename(id) => {
                let Some(window) = window else { return };
                let name = self.claude_accounts.accounts.iter().find(|(a, _)| a.id == id).map(|(a, _)| a.name.clone()).unwrap_or_default();
                let field = crate::settings_mcp::text_state("Account name", 1, &name, window, cx);
                self.claude_accounts.renaming = Some((id, field));
            }
            AccountIntent::SaveName => {
                if let Some((id, field)) = self.claude_accounts.renaming.take() {
                    let name = field.read(cx).value().to_string();
                    crate::db::call(crate::db::path(), move |db| claude_accounts::rename(&db.conn, &id, &name).ok());
                }
                self.reload_claude_accounts(cx);
            }
            AccountIntent::CancelRename => self.claude_accounts.renaming = None,
            AccountIntent::MakeDefault(id) => {
                crate::db::call(crate::db::path(), move |db| claude_accounts::set_default(&db.conn, id.as_deref()).ok());
                self.reload_claude_accounts(cx);
            }
            AccountIntent::Remove(id) => {
                if self.claude_accounts.remove_armed.as_deref() != Some(id.as_str()) {
                    self.claude_accounts.remove_armed = Some(id);
                } else {
                    let folder = claude_accounts::folder(&state_dir(), &id);
                    let program = claude_program();
                    cx.background_spawn(async move {
                        claude_accounts::sign_out(&program, &folder);
                        let _ = std::fs::remove_dir_all(&folder);
                    })
                    .detach();
                    crate::db::call(crate::db::path(), move |db| claude_accounts::remove(&db.conn, &id).ok());
                    self.reload_claude_accounts(cx);
                }
            }
        }
        cx.notify();
    }

    /// The Accounts group under the Claude Code card.
    pub(crate) fn claude_accounts_section(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ui = &self.claude_accounts;
        let mut rows: Vec<AnyElement> = Vec::new();
        let default_on = ui.default.is_none();
        let make_default = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, window, cx| this.account_intent(AccountIntent::MakeDefault(None), Some(window), cx));
        let mut first = settings_row("Default account").description(if default_on {
            "The sign-in on the card above · new sessions use it"
        } else {
            "The sign-in on the card above"
        });
        if !default_on && !ui.accounts.is_empty() {
            first = first.control(
                button("settings-claude-account-default-main", "Make default")
                    .size(ButtonSize::Sm)
                    .ghost()
                    .accessibility_label("Make the default account the one new sessions use")
                    .on_click(make_default),
            );
        }
        rows.push(first.into_any_element());
        for (account, status) in &ui.accounts {
            rows.push(self.account_row(account, status.as_ref(), window, cx));
        }
        let add = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, window, cx| this.account_intent(AccountIntent::Add, Some(window), cx));
        let check = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| {
            this.reload_claude_accounts(cx);
            cx.notify();
        });
        v_flex()
            .w_full()
            .gap(px(scale::SP_3))
            .debug_selector(|| "settings-claude-accounts".to_owned())
            .child(aui::data::section("Accounts").rows(rows).note(
                "Each account signs in on its own and keeps its own usage. A session stays on the account it started on; Continue in… moves it.",
            ))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(scale::SP_2))
                    .child(button("settings-claude-account-add", "Add account").accessibility_label("Add another account").on_click(add))
                    .when(!ui.accounts.is_empty(), |row| {
                        row.child(
                            button("settings-claude-account-check", "Check again")
                                .ghost()
                                .accessibility_label("Check every account's sign-in again")
                                .on_click(check),
                        )
                    }),
            )
            .into_any_element()
    }

    fn account_row(&self, account: &Account, status: Option<&AccountStatus>, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let id = account.id.clone();
        let ui = &self.claude_accounts;
        if let Some((_, field)) = ui.renaming.as_ref().filter(|(renaming, _)| *renaming == id) {
            let save = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, window, cx| this.account_intent(AccountIntent::SaveName, Some(window), cx));
            let cancel = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, window, cx| this.account_intent(AccountIntent::CancelRename, Some(window), cx));
            return v_flex()
                .w_full()
                .gap(px(scale::SP_2))
                .py(px(scale::SP_2))
                .child(crate::settings_mcp::form_field("settings-claude-account-name", "Account name", None, field, window, cx))
                .child(
                    h_flex()
                        .gap(px(scale::SP_2))
                        .child(button("settings-claude-account-rename-cancel", "Cancel").size(ButtonSize::Sm).ghost().accessibility_label("Cancel renaming the account").on_click(cancel))
                        .child(button("settings-claude-account-rename-save", "Save").size(ButtonSize::Sm).accessibility_label("Save the account's name").on_click(save)),
                )
                .into_any_element();
        }
        let signed_in = status.is_some_and(|s| s.signed_in);
        let description = match status {
            None => "Checking…".to_owned(),
            Some(s) if s.signed_in => {
                let mut words: Vec<String> = s.email.iter().cloned().collect();
                words.extend(s.plan.iter().cloned());
                if ui.default.as_deref() == Some(id.as_str()) {
                    words.push("new sessions use it".into());
                }
                if words.is_empty() { "Signed in".into() } else { words.join(" · ") }
            }
            Some(_) => "Signed out".to_owned(),
        };
        let name = account.name.clone();
        let mut controls = h_flex().flex_none().gap(px(scale::SP_2));
        if !signed_in && status.is_some() {
            let sign_in = { let id = id.clone(); cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, window, cx| this.account_intent(AccountIntent::SignIn(id.clone()), Some(window), cx)) };
            controls = controls.child(button(SharedString::from(format!("settings-claude-account-signin-{id}")), "Sign in again").size(ButtonSize::Sm).accessibility_label(SharedString::from(format!("Sign in to account {name} again"))).on_click(sign_in));
        }
        let rename = { let id = id.clone(); cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, window, cx| this.account_intent(AccountIntent::Rename(id.clone()), Some(window), cx)) };
        controls = controls.child(button(SharedString::from(format!("settings-claude-account-rename-{id}")), "Rename").size(ButtonSize::Sm).ghost().accessibility_label(SharedString::from(format!("Rename account {name}"))).on_click(rename));
        if ui.default.as_deref() != Some(id.as_str()) {
            let default = { let id = id.clone(); cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, window, cx| this.account_intent(AccountIntent::MakeDefault(Some(id.clone())), Some(window), cx)) };
            controls = controls.child(button(SharedString::from(format!("settings-claude-account-default-{id}")), "Make default").size(ButtonSize::Sm).ghost().accessibility_label(SharedString::from(format!("Make account {name} the one new sessions use"))).on_click(default));
        }
        let armed = ui.remove_armed.as_deref() == Some(id.as_str());
        let remove_label = if armed { "Confirm remove" } else { "Remove" };
        let remove = { let id = id.clone(); cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, window, cx| this.account_intent(AccountIntent::Remove(id.clone()), Some(window), cx)) };
        let remove_button = button(SharedString::from(format!("settings-claude-account-remove-{id}")), remove_label)
            .size(ButtonSize::Sm)
            .accessibility_label(SharedString::from(format!("{remove_label} account {name}")))
            .on_click(remove);
        controls = controls.child(if armed { remove_button.danger() } else { remove_button.ghost() });
        let description = if armed {
            "Sessions on this account stay readable but cannot continue. Press again to remove.".to_owned()
        } else {
            description
        };
        h_flex()
            .w_full()
            .gap(px(scale::SP_2))
            .items_center()
            .child(account_dot(&account.colour, cx))
            .child(div().flex_1().min_w_0().child(settings_row(name).description(description).control(controls)))
            .into_any_element()
    }
}

/// `accounts-fixture`: two added accounts in the capture's own store —
/// Work (signed in, the default for new sessions) and Personal (its folder
/// id ends `-out`, so the scripted status reads it signed out). Run before
/// opening the page, which reads them.
#[cfg(feature = "probe")]
pub(crate) fn step_accounts_fixture() -> crate::steps::StepResult {
    crate::db::call(crate::db::path(), |db| {
        claude_accounts::insert_with_id(&db.conn, "work", "Work", "green", 1)?;
        claude_accounts::insert_with_id(&db.conn, "personal-out", "Personal", "amber", 2)?;
        claude_accounts::set_default(&db.conn, Some("work"))
    })
    .ok_or("no state store")?
    .map_err(|error| format!("accounts-fixture: {error}"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_placeholder_is_not_a_name_from_an_email() {
        assert_ne!(super::UNNAMED, baaz_core::claude_accounts::suggested_name(""));
    }
}
