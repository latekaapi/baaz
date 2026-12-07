use crate::test_support::*;
#[gpui::test]
fn early_stop_then_submit_refusal_restores_one_complete_draft(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("stop-then-submit-refusal");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let (view, _events) = open_lane_view_as(vc, "s-stop-then-refusal", "claude-code");
    vc.run_until_parked();
    vc.update(|window, cx| view.update(cx, |view, cx| {
        let runtime = view.runtime().clone();
        runtime.update(cx, |rt, cx| {
            rt.submit_on_provider("held prompt".into(), cx);
            // Stop's acknowledgement lands before the submission's refusal.
            rt.settle_early_stop(cx);
        });
        view.apply_restored_prompt(window, cx);
        runtime.update(cx, |rt, cx| {
            rt.restore_refused_draft(super::Draft {
                text: "held prompt".into(),
                files: vec![crate::attachments::pasted_text("paste", "folded text")],
                ..Default::default()
            }, Vec::new(), cx);
        });
        view.apply_restored_prompt(window, cx);
        assert_eq!(view.draft_text(cx), "held prompt");
        assert_eq!(view.rt(cx).attachments.files[0].text, "folded text");
    }));
    crate::db::flush();
    restore_state(state);
}

/// One comment is the message; several keep their lines and the
/// message names the files; a bare quote has nothing to say.
#[test]
fn a_message_of_comments_alone_has_words() {
    use super::super::{QuoteDraft, QuoteLocation, QuoteSide};
    let q = |path: &str, note: Option<&str>| QuoteDraft { id: "q".into(), text: "x".into(), source: None, code: Some((String::new(), 1)), span: None, location: Some(QuoteLocation { path: path.into(), first: 1, last: 1, side: QuoteSide::File }), note: note.map(Into::into) };
    let mut one = [q("a.py", Some("Swap them. ")), q("b.py", None)];
    assert_eq!(super::comment_words(&mut one).as_deref(), Some("Swap them."));
    assert!(one[0].note.is_none(), "said once");
    let mut two = [q("a.py", Some("x")), q("b.py", Some("y"))];
    assert_eq!(super::comment_words(&mut two).as_deref(), Some("See my comments on a.py, b.py."));
    assert!(two.iter().all(|q| q.note.is_some()));
    assert_eq!(super::comment_words(&mut [q("a.py", None)]), None);
}

/// Live 2026-10-21: a quoted pair of lines reached the bubble but not
/// the model. The prompt carries every quote ahead of the words.
#[test]
fn quotes_ride_ahead_of_the_typed_words() {
    use super::super::QuoteDraft;
    let q = |text: &str, code: Option<(&str, usize)>| QuoteDraft { id: "q".into(), text: text.into(), source: Some("t".into()), code: code.map(|(l, n)| (l.into(), n)), span: None, location: None, note: None };
    assert_eq!(super::quoted_prompt(&[], "hi"), "hi");
    assert_eq!(
        super::quoted_prompt(&[q("first line\n\nsecond", None)], "Why?"),
        "> first line\n>\n> second\n\nWhy?"
    );
    assert_eq!(
        super::quoted_prompt(&[q("-rw big.txt\ndrwx docs", Some(("shell", 2))), q("a ``` b", Some(("", 1)))], "Which is a folder?"),
        "```shell\n-rw big.txt\ndrwx docs\n```\n\n````\na ``` b\n````\n\nWhich is a folder?"
    );
}

/// (c) lines from the right pane name their file and lines
/// on the line above the fence, so the agent knows where they are.
#[test]
fn pane_quotes_name_their_file_and_lines() {
    use super::super::{QuoteDraft, QuoteLocation, QuoteSide};
    let q = |text: &str, lang: &str, n, path: &str, first, last, side| QuoteDraft {
        id: "q".into(),
        text: text.into(),
        source: None,
        code: Some((lang.into(), n)),
        span: None,
        location: Some(QuoteLocation { path: path.into(), first, last, side }),
        note: None,
    };
    // docs/90 10.1: a comment on words in a rendered file rides under
    // them, with their file and lines.
    let mut comment = q("Ship the importer", "", 2, "brief.md", 3, 4, QuoteSide::File);
    comment.note = Some("Who owns it?".into());
    assert_eq!(
        super::quoted_prompt(&[comment], "Fix these."),
        "From brief.md, lines 3–4:\n```\nShip the importer\n```\nComment: Who owns it?\n\nFix these."
    );
    assert_eq!(
        super::quoted_prompt(&[q("fn a() {}\nfn b() {}", "rust", 2, "src/a.rs", 12, 13, QuoteSide::File)], "Why two?"),
        "From src/a.rs, lines 12–13:\n```rust\nfn a() {}\nfn b() {}\n```\n\nWhy two?"
    );
    assert_eq!(
        super::quoted_prompt(&[q("+    both();", "diff", 1, "src/a.rs", 39, 39, QuoteSide::DiffNew)], "Ok?"),
        "From the diff of src/a.rs, line 39:\n```diff\n+    both();\n```\n\nOk?"
    );
    assert_eq!(
        super::quoted_prompt(&[q("-    one();\n-    two();", "diff", 2, "src/a.rs", 39, 40, QuoteSide::DiffOld)], "Why gone?"),
        "From the diff of src/a.rs, removed lines 39–40 (old numbering):\n```diff\n-    one();\n-    two();\n```\n\nWhy gone?"
    );
}

use super::*;

/// The real `model/list` response out of `fixtures/codex/basic.jsonl`,
/// mapped the way provider-codex's `ListModels` maps it: `displayName`
/// into the seam's `label`, each row's own `supportedReasoningEfforts`
/// into `efforts`, the id kept for the wire.
fn codex_fixture_catalog() -> Vec<provider::ModelSummary> {
    let text = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/codex/basic.jsonl"
    ))
    .expect("codex fixture reads");
    let mut result = None;
    for line in text.lines() {
        let frame: serde_json::Value = serde_json::from_str(line).expect("fixture decodes");
        let is_answer = frame.get("_dir").and_then(serde_json::Value::as_str)
            == Some("server->client")
            && frame.get("frame").and_then(|frame| frame.get("id"))
                == Some(&serde_json::json!(10));
        if is_answer {
            result = frame.get("frame").and_then(|frame| frame.get("result")).cloned();
        }
    }
    let result = result.expect("model/list response id 10");
    result
        .get("data")
        .and_then(serde_json::Value::as_array)
        .expect("the key is data, not models")
        .iter()
        .map(|row| {
            let id = row.get("id").and_then(serde_json::Value::as_str).expect("row id");
            provider::ModelSummary { default_effort: None, effort_notes: Vec::new(),
                unavailable_modes: Vec::new(),
                id: id.to_owned(),
                label: row
                    .get("displayName")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or(id)
                    .to_owned(),
                active: id == "gpt-5.6-sol",
                efforts: provider_codex::child::supported_efforts(&result, id)
                    .into_iter()
                    .map(|level| level.id)
                    .collect(),
                hidden: row
                    .get("hidden")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false),
                is_default: row
                    .get("isDefault")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false),
                description: row
                    .get("description")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned),
            }
        })
        .collect()
}

/// A Claude Code catalog in the seam's neutral shape, mapped the way
/// provider-claude-code's `ListModels` maps the `initialize` answer:
/// `value` into the id, `displayName` into the label, the description
/// plus the resolved id into the detail, each row's own
/// `supportedEffortLevels` into `efforts`. Values mirror the real
/// answer (`fixtures/claude-code/permission.jsonl`, `models[]`), with
/// one deliberate deviation: Fable carries a subset of levels, so the
/// off-catalog intersection differs from the union.
fn claude_fixture_catalog() -> Vec<provider::ModelSummary> {
    vec![
        provider::ModelSummary { default_effort: None, effort_notes: Vec::new(),
            unavailable_modes: Vec::new(),
            id: "default".into(),
            label: "Default (recommended)".into(),
            active: false,
            efforts: vec!["low", "medium", "high", "xhigh", "max"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            hidden: false,
            is_default: true,
            description: Some(
                "Opus 5 with 1M context · Best for everyday, complex tasks (claude-opus-5[1m])"
                    .into(),
            ),
        },
        provider::ModelSummary { default_effort: None, effort_notes: Vec::new(),
            unavailable_modes: Vec::new(),
            id: "opus[1m]".into(),
            label: "Opus (1M context)".into(),
            active: false,
            efforts: vec!["low", "medium", "high", "xhigh", "max"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            hidden: false,
            is_default: false,
            description: Some(
                "Opus 5 with 1M context · Best for everyday, complex tasks (claude-opus-5[1m])"
                    .into(),
            ),
        },
        provider::ModelSummary { default_effort: None, effort_notes: Vec::new(),
            unavailable_modes: Vec::new(),
            id: "claude-fable-5-1[1m]".into(),
            label: "Fable".into(),
            active: false,
            efforts: vec!["medium", "high", "xhigh", "max"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            hidden: false,
            is_default: false,
            description: Some(
                "Fable 5.1 · Most capable for your hardest and longest-running tasks \
                     (claude-fable-5-1)"
                    .into(),
            ),
        },
        provider::ModelSummary { default_effort: None, effort_notes: Vec::new(),
            unavailable_modes: Vec::new(),
            id: "sonnet".into(),
            label: "Sonnet".into(),
            active: false,
            efforts: vec!["low", "medium", "high", "xhigh", "max"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            hidden: false,
            is_default: false,
            description: Some("Sonnet 5 · Efficient for routine tasks (claude-sonnet-5)".into()),
        },
        provider::ModelSummary { default_effort: None, effort_notes: Vec::new(),
            // Haiku's row omits `supportsAutoMode`: the CLI refuses
            // `set_permission_mode{auto}` on it.
            unavailable_modes: vec![aui_protocol::PermissionMode::OnRequest],
            id: "haiku".into(),
            label: "Haiku".into(),
            active: false,
            efforts: Vec::new(),
            hidden: false,
            is_default: false,
            description: Some("Haiku 4.5 · Fastest for quick answers".into()),
        },
    ]
}

/// P3, codex: the catalog folds into `self.picks.models` from the real
/// fixture, human labels shown, wire ids kept, the current one marked.
#[gpui::test]
fn codex_catalog_from_the_fixture_folds_with_display_names(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let rows = codex_fixture_catalog();
    assert_eq!(rows.len(), 4, "the fixture lists four models");
    let view = lane_view(vc, "codex", "s-codex");
    vc.update(|_, cx| {
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.apply_model_catalog(rows, "openai", cx)));
        view.update(cx, |view, cx| {
            assert!(view.rt(cx).picks.models_error.is_none());
            let ids: Vec<&str> =
                view.rt(cx).picks.models.iter().map(|m| m.model_id.as_str()).collect();
            assert_eq!(ids, ["gpt-5.6-sol", "gpt-5.6-terra", "gpt-5.6-luna", "gpt-5.5"]);
            let labels: Vec<&str> =
                view.rt(cx).picks.models.iter().map(|m| m.display_label.as_str()).collect();
            assert_eq!(labels, ["GPT-5.6-Sol", "GPT-5.6-Terra", "GPT-5.6-Luna", "GPT-5.5"]);
            assert!(
                view.rt(cx).picks.models.iter().all(|m| m.display_label != m.model_id),
                "no raw slug where a display name exists"
            );
            let active: Vec<&str> = view
                .rt(cx).picks.models
                .iter()
                .filter(|m| m.is_active)
                .map(|m| m.model_id.as_str())
                .collect();
            assert_eq!(active, ["gpt-5.6-sol"], "the current one is marked");
            let sol = view.rt(cx).picks.models.iter().find(|m| m.model_id == "gpt-5.6-sol").expect("sol");
            assert!(sol.is_default, "the default flag folds");
            assert!(
                sol.description.as_deref().is_some_and(|detail| !detail.is_empty()),
                "the description folds: {:?}",
                sol.description
            );
        });
    });
}

/// P3, claude-code: the picker lists Baaz's supplied aliases with
/// human labels, and the chip follows the pick on the lane.
#[gpui::test]
fn claude_code_supplied_list_folds_with_current_marked(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let supplied = crate::providers::claude_code_models();
    assert_eq!(
        supplied.map(|row| row.id),
        ["sonnet", "opus", "haiku"],
        "Baaz owns this list: aliases --model accepts"
    );
    assert!(
        supplied.iter().all(|row| row.label != row.id),
        "the raw alias never renders"
    );
    let view = lane_view(vc, "claude-code", "s-claude");
    vc.update(|_, cx| {
        // Opening the chip folds the supplied list; nothing marks yet
        // because the session names no supplied alias.
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.load_models(cx)));
        view.update(cx, |view, cx| {
            assert_eq!(view.rt(cx).picks.models.len(), 3);
            assert!(view.rt(cx).picks.models_error.is_none());
            assert!(view.rt(cx).picks.models.iter().all(|m| !m.is_active));
        });
        // The read-only session records the pick under its wire id
        // and shows its human name on the chip.
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("opus", cx)));
        view.update(cx, |view, cx| {
            assert_eq!(view.rt(cx).model().as_ref(), "Opus");
            assert_eq!(view.rt(cx).picks.pending_model.as_deref(), Some("opus"));
            // Reopening the chip marks the pick.
            view.runtime().clone().update(cx, |rt, cx| rt.load_models(cx));
        });
        view.update(cx, |view, cx| {
            let active: Vec<&str> = view
                .rt(cx).picks.models
                .iter()
                .filter(|m| m.is_active)
                .map(|m| m.model_id.as_str())
                .collect();
            assert_eq!(active, ["opus"]);
        });
    });
}

#[gpui::test]
fn a_session_with_turns_changes_model_and_the_chip_updates(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = lane_view(vc, "codex", "s-turns");
    vc.update(|_, cx| {
        view.update(cx, |view, cx| {
            // A transcript already in the session, not a fresh one.
            view.runtime().clone().update(cx, |rt, _| rt.append_client_block("t-seed",
                Block::Text { text: "earlier work".into(), streaming: false },
            ));
            assert!(view.rt(cx).has_turns(), "the session has turns in it");
            view.runtime().clone().update(cx, |rt, cx| rt.apply_model_catalog(codex_fixture_catalog(), "openai", cx));
        });
        // The read-only chip follows the pick with existing turns, too.
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("gpt-5.6-terra", cx)));
        view.update(cx, |view, cx| {
            assert_eq!(view.rt(cx).model().as_ref(), "GPT-5.6-Terra");
            let active: Vec<&str> = view
                .rt(cx).picks.models
                .iter()
                .filter(|m| m.is_active)
                .map(|m| m.model_id.as_str())
                .collect();
            assert_eq!(active, ["gpt-5.6-terra"]);
            assert_eq!(view.rt(cx).provider_kind(), ProviderId::Codex, "the lane never moves");
            assert_eq!(view.rt(cx).session_id, "s-turns");
            assert_eq!(view.rt(cx).picks.pending_model.as_deref(), Some("gpt-5.6-terra"));
        });
    });
}

/// P4, codex: the effort list for `gpt-5.6-sol` comes from the fixture
/// catalog's own `efforts` — folded through the neutral seam, never a
/// raw `model/list` answer — and selecting a different model changes
/// the list. That second half is the per-model proof: a hardcoded menu
/// cannot pass it.
#[gpui::test]
fn codex_effort_list_comes_from_the_fixture_and_follows_the_model(cx: &mut gpui::TestAppContext) {
    use crate::overlays::{EffortOptions, effort_label, effort_row_id};
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = lane_view(vc, "codex", "s-effort");
    vc.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.runtime().clone().update(cx, |rt, cx| rt.apply_model_catalog(codex_fixture_catalog(), "openai", cx));
        });
        view.update(cx, |view, cx| {
            let EffortOptions::Available(options) = view.rt(cx).effort_options() else {
                panic!("sol names a catalog row with levels");
            };
            let ids: Vec<String> = options.iter().map(|o| effort_row_id(o.effort)).collect();
            assert_eq!(ids, ["default", "Low", "Medium", "High", "Xhigh", "Max", "Ultra"]);
            let low = options.iter().find(|o| effort_row_id(o.effort) == "Low").expect("low");
            assert_eq!(effort_label(low.effort), "Low");
        });
        // Selecting a different model changes the list: gpt-5.5 stops
        // at xhigh, where sol reaches ultra.
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("gpt-5.5", cx)));
        view.update(cx, |view, cx| {
            let EffortOptions::Available(options) = view.rt(cx).effort_options() else {
                panic!("gpt-5.5 names a catalog row with levels");
            };
            let ids: Vec<String> = options.iter().map(|o| effort_row_id(o.effort)).collect();
            assert_eq!(ids, ["default", "Low", "Medium", "High", "Xhigh"]);
            assert!(
                !ids.iter().any(|id| id == "Ultra" || id == "Max"),
                "the old model's levels are gone: {ids:?}"
            );
        });
        // The open menu counts the new list, not the old constant.
        view.update(cx, |view, cx| view.toggle_picker(MenuKind::Effort, cx));
        let rows = view.read(cx).menu_rows(cx);
        assert_eq!(rows, 5, "the menu follows the new model, not the old constant");
    });
}

/// Y1, codex: the session runs `gpt-6-astra`, which the catalog omits.
/// The model menu still lists the current model as a checked row, and
/// the effort menu offers the catalog's union with the muted note —
/// never "unavailable", never "reopen the session on its lane".
#[gpui::test]
fn codex_off_catalog_model_lists_and_offers_the_union(cx: &mut gpui::TestAppContext) {
    use crate::overlays::{EffortOptions, effort_row_id};
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = lane_view(vc, "codex", "s-off-catalog");
    vc.update(|_, cx| {
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.apply_model_catalog(codex_fixture_catalog(), "openai", cx)));
        // The session runs a model the catalog omits.
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("gpt-6-astra", cx)));
        view.update(cx, |view, cx| {
            let current: Vec<&str> = view
                .rt(cx).picks.models
                .iter()
                .filter(|m| m.is_active)
                .map(|m| m.model_id.as_str())
                .collect();
            assert_eq!(current, ["gpt-6-astra"], "the current model lists, checked");
            assert_eq!(view.rt(cx).model().as_ref(), "gpt-6-astra");
        });
        view.update(cx, |view, cx| {
            let EffortOptions::AvailableWithNote { options, note } = view.rt(cx).effort_options()
            else {
                panic!("an off-catalog model still gets an effort list");
            };
            let ids: Vec<String> = options.iter().map(|o| effort_row_id(o.effort)).collect();
            assert_eq!(
                ids,
                ["default", "Low", "Medium", "High", "Xhigh", "Max", "Ultra"],
                "the union of levels the catalog reports: {ids:?}"
            );
            assert_eq!(note, "Not in Codex's model list — Codex validates the level");
            assert!(
                !note.contains("reopen"),
                "no reopen-the-session wording: {note:?}"
            );
        });
        // The open menu counts the union, note included in no extra row.
        view.update(cx, |view, cx| view.toggle_picker(MenuKind::Effort, cx));
        let rows = view.read(cx).menu_rows(cx);
        assert_eq!(rows, 7, "Default plus the six union levels");
    });
}

/// Owner round B3: a Codex session runs a model its `model/list` omits
/// (an older CLI under a config naming a newer model). The model menu
/// opens with the note under the rows saying why and what fixes it; a
/// listed model, and a Claude Code session, get none.
#[gpui::test]
fn codex_unlisted_model_gets_the_menu_note(cx: &mut gpui::TestAppContext) {
    use crate::session::pickers::ModelPicker;
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = lane_view(vc, "codex", "s-unlisted");
    vc.update(|_, cx| {
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.apply_model_catalog(codex_fixture_catalog(), "openai", cx)));
        // A listed model: no note.
        view.update(cx, |view, cx| {
            assert_eq!(view.rt(cx).model_id(), "gpt-5.6-sol");
            assert_eq!(view.rt(cx).unlisted_model_note(), None, "a listed model gets no note");
        });
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("gpt-6.2-sol", cx)));
        view.update(cx, |view, cx| {
            let note = view.rt(cx).unlisted_model_note().expect("an unlisted model gets the note");
            assert!(note.starts_with("gpt-6.2-sol isn't in this Codex's model list"), "{note}");
            assert!(note.contains("Update Codex"), "it says what fixes it: {note}");
        });
        // The open menu carries it under the rows.
        view.update(cx, |view, cx| view.toggle_picker(MenuKind::Model, cx));
        view.update(cx, |view, cx| {
            let picker: gpui::Entity<ModelPicker> = view.model_picker(cx).expect("the model picker is open");
            let note = picker.read(cx).delegate.note.clone();
            assert!(note.is_some_and(|n| n.starts_with("gpt-6.2-sol")), "the menu draws the note");
        });
    });
    // Claude Code: a resolved full id beside the catalog's aliases is
    // not "unlisted".
    let view = lane_view(vc, "claude-code", "s-unlisted-claude");
    vc.update(|_, cx| {
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.apply_model_catalog(claude_fixture_catalog(), "anthropic", cx)));
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("claude-opus-5-5", cx)));
        view.update(cx, |view, cx| assert_eq!(view.rt(cx).unlisted_model_note(), None));
    });
}

/// Auto on a Claude Code model without it: the mode picker's Auto row
/// says "Not available for Haiku" while the chip's model is Haiku —
/// alias or the resolved full id the stream reports — and nothing on
/// a model that has auto, or for any other mode.
#[gpui::test]
fn claude_code_auto_is_unavailable_on_a_model_without_it(cx: &mut gpui::TestAppContext) {
    use aui_protocol::PermissionMode;
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = lane_view(vc, "claude-code", "s-auto");
    vc.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.runtime().clone().update(cx, |rt, cx| rt.apply_model_catalog(claude_fixture_catalog(), "anthropic", cx))
        });
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("haiku", cx)));
        view.update(cx, |view, cx| {
            assert_eq!(
                view.rt(cx).mode_unavailable(PermissionMode::OnRequest).as_deref(),
                Some("Not available for Haiku")
            );
            for mode in [PermissionMode::AllowAll, PermissionMode::PromptUnmatched, PermissionMode::DenyUnmatched] {
                assert_eq!(view.rt(cx).mode_unavailable(mode), None, "{mode:?} stays available");
            }
            assert_eq!(
                view.rt(cx).resolve_mode_limits("claude-haiku-4-5-20251001", &view.rt(cx).picks.mode_limits),
                vec![PermissionMode::OnRequest],
                "the resolved id finds Haiku's row"
            );
            assert!(view.rt(cx).resolve_mode_limits("claude-sonnet-5", &view.rt(cx).picks.mode_limits).is_empty());
        });
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("sonnet", cx)));
        view.update(cx, |view, cx| {
            assert_eq!(view.rt(cx).mode_unavailable(PermissionMode::OnRequest), None);
        });
    });
}

/// Y1, claude-code: folding the `initialize` catalog lists the real
/// rows — Fable included, with the resolved id in the detail — and the
/// effort menu follows each row: sonnet's own levels, Haiku's reason.
#[gpui::test]
fn claude_code_catalog_folds_with_fable_and_per_row_effort(cx: &mut gpui::TestAppContext) {
    use crate::overlays::{EffortOptions, effort_row_id};
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = lane_view(vc, "claude-code", "s-catalog");
    vc.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.runtime().clone().update(cx, |rt, cx| rt.apply_model_catalog(claude_fixture_catalog(), "anthropic", cx))
        });
        view.update(cx, |view, cx| {
            let ids: Vec<&str> =
                view.rt(cx).picks.models.iter().map(|m| m.model_id.as_str()).collect();
            assert_eq!(
                ids,
                ["default", "opus[1m]", "claude-fable-5-1[1m]", "sonnet", "haiku"]
            );
            let labels: Vec<&str> =
                view.rt(cx).picks.models.iter().map(|m| m.display_label.as_str()).collect();
            assert_eq!(
                labels,
                ["Default (recommended)", "Opus (1M context)", "Fable", "Sonnet", "Haiku"]
            );
            let fable = view
                .rt(cx).picks.models
                .iter()
                .find(|m| m.model_id == "claude-fable-5-1[1m]")
                .expect("fable folds");
            assert!(
                fable.description.as_deref().is_some_and(|detail| detail
                    .contains("claude-fable-5-1")),
                "the detail line names the resolved id: {:?}",
                fable.description
            );
        });
        // Sonnet's row names five levels: the menu lists them.
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("sonnet", cx)));
        view.update(cx, |view, cx| {
            let EffortOptions::Available(options) = view.rt(cx).effort_options() else {
                panic!("sonnet names effort levels");
            };
            let ids: Vec<String> = options.iter().map(|o| effort_row_id(o.effort)).collect();
            assert_eq!(ids, ["default", "Low", "Medium", "High", "Xhigh", "Max"]);
        });
        // Fable's row names a subset: the menu lists only those.
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("claude-fable-5-1[1m]", cx)));
        view.update(cx, |view, cx| {
            let EffortOptions::Available(options) = view.rt(cx).effort_options() else {
                panic!("fable names effort levels");
            };
            let ids: Vec<String> = options.iter().map(|o| effort_row_id(o.effort)).collect();
            assert_eq!(ids, ["default", "Medium", "High", "Xhigh", "Max"]);
        });
        // Haiku's row names none: the menu says why instead of listing
        // the launch flag's levels.
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("haiku", cx)));
        view.update(cx, |view, cx| {
            let EffortOptions::Unavailable(reason) = view.rt(cx).effort_options() else {
                panic!("haiku names no effort levels");
            };
            assert!(
                reason.contains("haiku"),
                "the reason names the model: {reason:?}"
            );
        });
    });
}

/// H3: two catalog rows of one family (`opus[1m]`, `opus-4`) and a
/// resolved id that matches neither exactly. The menu is the levels
/// both support — the same answer every run, never one row picked by
/// map order.
#[test]
fn a_same_family_collision_offers_only_the_shared_levels() {
    let levels = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<Vec<_>>();
    let menu = ProviderId::ClaudeCode.descriptor().model_menu;
    let efforts: std::collections::HashMap<String, Vec<String>> = [
        ("opus[1m]".to_string(), levels(&["low", "medium", "high", "xhigh", "max"])),
        ("opus-4".to_string(), levels(&["low", "medium", "high"])),
        ("sonnet".to_string(), levels(&["low", "medium"])),
    ]
    .into_iter()
    .collect();
    for _ in 0..16 {
        assert_eq!(
            crate::session::picks::Picks::matching_effort_levels(menu, "claude-opus-5[1m]", &efforts),
            Some(levels(&["low", "medium", "high"])),
            "the shared levels of both opus rows, whatever the map order"
        );
    }
    let one: std::collections::HashMap<String, Vec<String>> =
        [("opus[1m]".to_string(), levels(&["low", "high"]))].into_iter().collect();
    assert_eq!(crate::session::picks::Picks::matching_effort_levels(menu, "claude-opus-5[1m]", &one), Some(levels(&["low", "high"])));
    assert_eq!(crate::session::picks::Picks::matching_effort_levels(menu, "claude-haiku-4-5", &efforts), None, "no haiku row: no match");
}

/// H3, claude-code: the session runs `claude-opus-5[1m]` — the
/// resolved full id the stream reports after a turn, which the catalog
/// never lists as a value. It resolves to the `opus[1m]` row, so the
/// menu lists that row's levels with no off-catalog note.
#[gpui::test]
fn claude_code_resolved_id_resolves_to_its_catalog_row(cx: &mut gpui::TestAppContext) {
    use crate::overlays::{EffortOptions, effort_row_id};
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = lane_view(vc, "claude-code", "s-claude-resolved");
    vc.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.runtime().clone().update(cx, |rt, cx| rt.apply_model_catalog(claude_fixture_catalog(), "anthropic", cx))
        });
        // The stream's resolved id, never a catalog value.
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("claude-opus-5[1m]", cx)));
        view.update(cx, |view, cx| {
            let EffortOptions::Available(options) = view.rt(cx).effort_options() else {
                panic!("the resolved id finds its catalog row");
            };
            let ids: Vec<String> = options.iter().map(|o| effort_row_id(o.effort)).collect();
            assert_eq!(
                ids,
                ["default", "Low", "Medium", "High", "Xhigh", "Max"],
                "the opus row's levels: {ids:?}"
            );
        });
        // A dated full id resolves through its family too — here to
        // Haiku, whose row names no levels, so the menu says why.
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("claude-haiku-4-5-20251001", cx)));
        view.update(cx, |view, cx| {
            let EffortOptions::Unavailable(reason) = view.rt(cx).effort_options() else {
                panic!("the dated id finds Haiku's level-less row");
            };
            assert!(
                reason.contains("claude-haiku-4-5-20251001"),
                "the reason names the model: {reason:?}"
            );
        });
    });
}

/// H3, claude-code: the session runs `claude-quantum-9`, which no
/// catalog row matches even after normalising. The effort menu offers
/// the levels every row supports (the intersection — Fable's subset
/// drops Low) with the muted note, never the union, never
/// "unavailable".
#[gpui::test]
fn claude_code_unmatched_model_offers_the_intersection_with_a_note(
    cx: &mut gpui::TestAppContext,
) {
    use crate::overlays::{EffortOptions, effort_row_id};
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = lane_view(vc, "claude-code", "s-claude-off-catalog");
    vc.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.runtime().clone().update(cx, |rt, cx| rt.apply_model_catalog(claude_fixture_catalog(), "anthropic", cx))
        });
        // The session runs a model no catalog row matches.
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("claude-quantum-9", cx)));
        view.update(cx, |view, cx| {
            let EffortOptions::AvailableWithNote { options, note } = view.rt(cx).effort_options()
            else {
                panic!("an unmatched model still gets an effort list");
            };
            let ids: Vec<String> = options.iter().map(|o| effort_row_id(o.effort)).collect();
            assert_eq!(
                ids,
                ["default", "Medium", "High", "Xhigh", "Max"],
                "the intersection of levels the catalog reports: {ids:?}"
            );
            assert_eq!(note, "Not in Claude Code's model list — Claude Code validates the level");
        });
        // The open menu counts the intersection, note in no extra row.
        view.update(cx, |view, cx| view.toggle_picker(MenuKind::Effort, cx));
        let rows = view.read(cx).menu_rows(cx);
        assert_eq!(rows, 5, "Default plus the four intersection levels");
    });
}

/// H3 (was W4c), claude-code: before any catalog folds the effort menu
/// offers only Default, with the note saying the levels load when the
/// session starts — never the `--effort` launch flag's levels as if a
/// model validated them. The flag list stays argv validation only.
#[gpui::test]
fn claude_code_pre_catalog_menu_offers_only_default(cx: &mut gpui::TestAppContext) {
    use crate::overlays::{EffortOptions, effort_label, effort_row_id};
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = lane_view(vc, "claude-code", "s-effort");
    vc.update(|window, cx| {
        view.update(cx, |view, cx| {
            let EffortOptions::AvailableWithNote { options, note } = view.rt(cx).effort_options()
            else {
                panic!("pre-catalog offers only Default");
            };
            let ids: Vec<String> = options.iter().map(|o| effort_row_id(o.effort)).collect();
            assert_eq!(ids, ["default"], "no hardcoded flag levels: {ids:?}");
            assert!(
                note.contains("when the session starts"),
                "the note says when the levels arrive: {note:?}"
            );
            assert_eq!(
                provider_claude_code::argv::CLAUDE_EFFORT_LEVELS,
                ["low", "medium", "high", "xhigh", "max"],
                "the flag list itself is unchanged for argv validation"
            );
        });
        view.update(cx, |view, cx| view.toggle_picker(MenuKind::Effort, cx));
        let rows = view.read(cx).menu_rows(cx);
        assert_eq!(rows, 1, "Default alone");
        view.update(cx, |view, cx| view.confirm_menu(window, cx));
        view.update(cx, |view, cx| {
            assert_eq!(effort_label(view.rt(cx).picks.effort), "Default", "the chip stays on Default");
        });
    });
}

/// P4, existing session: a session with turns in it changes effort —
/// the pick applies and the chip reads it at once, exactly as on a
/// fresh session.
#[gpui::test]
fn an_existing_session_changes_effort_and_the_chip_updates(cx: &mut gpui::TestAppContext) {
    use crate::overlays::effort_label;
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = lane_view(vc, "codex", "s-effort-turns");
    vc.update(|_, cx| {
        view.update(cx, |view, cx| {
            // A transcript already in the session, not a fresh one.
            view.runtime().clone().update(cx, |rt, _| rt.append_client_block("t-seed",
                Block::Text { text: "earlier work".into(), streaming: false },
            ));
            assert!(view.rt(cx).has_turns(), "the session has turns in it");
            view.runtime().clone().update(cx, |rt, cx| rt.apply_model_catalog(codex_fixture_catalog(), "openai", cx));
        });
        view.update(cx, |view, cx| {
            view.pick_effort(Some(aui_protocol::ReasoningEffort::High), cx)
        });
        view.update(cx, |view, cx| {
            assert_eq!(view.rt(cx).picks.effort, Some(aui_protocol::ReasoningEffort::High));
            assert_eq!(effort_label(view.rt(cx).picks.effort), "High", "the chip follows the pick");
        });
        // The open menu highlights the picked row.
        view.update(cx, |view, cx| view.toggle_picker(MenuKind::Effort, cx));
        view.update(cx, |view, cx| {
            use crate::overlays::EffortOptions;
            let selected = view.overlays.read(cx).menu().map(|m| m.selected);
            let EffortOptions::Available(options) = view.rt(cx).effort_options() else {
                panic!("the picked row lists while turns are in");
            };
            let position = options.iter().position(|o| o.effort == view.rt(cx).picks.effort);
            assert_eq!(selected, position, "the highlight sits on the pick");
        });
    });
}

/// P4, muse: the lane that always worked keeps its full menu —
/// `Default` plus the whole closed enum, with today's detail lines.
#[gpui::test]
fn muse_keeps_the_full_menu(cx: &mut gpui::TestAppContext) {
    use crate::overlays::{EffortOptions, effort_row_id};
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = lane_view(vc, "muse", "s-muse-effort");
    vc.update(|_, cx| {
        view.update(cx, |view, cx| {
            let EffortOptions::Available(options) = view.rt(cx).effort_options() else {
                panic!("the muse lane always offers effort");
            };
            let ids: Vec<String> = options.iter().map(|o| effort_row_id(o.effort)).collect();
            assert_eq!(
                ids,
                [
                    "default", "None", "Minimal", "Low", "Medium", "High", "Xhigh", "Max",
                    "Ultra"
                ]
            );
            let ultra = options.iter().find(|o| effort_row_id(o.effort) == "Ultra").expect("ultra");
            assert_eq!(ultra.detail, "The largest budget MSP accepts.");
        });
    });
}

/// muse 1.4.9: a row naming its tiers narrows the menu to them, with
/// the host's own text and the row's default as what Default means; a
/// tier the closed enum cannot spell is skipped; a row naming none
/// (an older host) keeps the full menu; and the list follows the model.
#[gpui::test]
fn muse_effort_list_follows_the_rows_own_tiers(cx: &mut gpui::TestAppContext) {
    use crate::overlays::{EffortOptions, effort_row_id};
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = lane_view(vc, "muse", "s-muse-tiers");
    vc.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.runtime().as_mut(cx).picks.models = vec![
                ModelCatalogEntry {
                    display_label: "Tiered".into(),
                    is_active: true,
                    model_id: "tiered".into(),
                    provider_id: "meta".into(),
                    default_reasoning_effort: Some("medium".into()),
                    efforts: ["low", "medium", "hyper", "high"].map(str::to_owned).to_vec(),
                    effort_notes: vec![("low".into(), "Quick answers".into())],
                    ..Default::default()
                },
                ModelCatalogEntry {
                    display_label: "Old host".into(),
                    model_id: "untiered".into(),
                    provider_id: "meta".into(),
                    ..Default::default()
                },
            ];
        });
        view.update(cx, |view, cx| {
            let EffortOptions::Available(options) = view.rt(cx).effort_options() else {
                panic!("the tiered row offers levels");
            };
            let ids: Vec<String> = options.iter().map(|o| effort_row_id(o.effort)).collect();
            assert_eq!(ids, ["default", "Low", "Medium", "High"], "only the row's own tiers");
            assert_eq!(options[0].detail, "The model's default: Medium.");
            assert_eq!(options[1].detail, "Quick answers");
            assert_eq!(view.rt(cx).effort_levels().len(), 3, "the slider walks the same stops");
        });
    });
}

/// P3, unavailable catalog: the chip's menu explains itself in the
/// typed-reason row — never a dead click, never a silent empty menu.
#[gpui::test]
fn an_unanswered_catalog_explains_itself(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = lane_view(vc, "codex", "s-nolane");
    vc.update(|window, cx| {
        // Opening the chip cannot list: no live lane, so a reason.
        view.update(cx, |view, cx| view.toggle_picker(MenuKind::Model, cx));
        view.update(cx, |view, cx| {
            assert!(view.rt(cx).picks.models.is_empty());
            assert!(
                view.rt(cx).picks.models_error.as_ref().is_some_and(|reason| !reason.is_empty()),
                "the chip says why"
            );
        });
        // The menu still counts one row — the reason — and Enter on it
        // restates the reason and closes, rather than going dead.
        let rows = view.read(cx).menu_rows(cx);
        assert_eq!(rows, 1, "the reason row, never zero rows");
        view.update(cx, |view, cx| view.confirm_menu(window, cx));
        view.update(cx, |view, cx| {
            assert!(view.overlays.read(cx).menu().is_none(), "the row acted and closed");
        });
    });
}

/// P6: `setprovider:<id>` is the provider picker's menu row as a
/// A disabled provider leaves the composer menu: the filtered rows
/// name only the enabled providers (plus the session's own lane,
/// which always stays so it can describe itself). Pure rows, no
/// window.
#[test]
fn disabled_providers_leave_the_composer_menu() {
    let rows = SessionRuntime::provider_rows_for(
        ProviderId::Muse,
        false,
        &[ProviderId::Muse, ProviderId::Codex],
    );
    assert!(
        rows.iter().all(|row| !row.id.contains("claude-code")),
        "claude-code left the menu: {:?}",
        rows.iter().map(|row| &row.id).collect::<Vec<_>>()
    );
    assert!(rows.iter().any(|row| row.id == "codex"));
    // The session's own lane stays even switched off mid-run.
    let rows =
        SessionRuntime::provider_rows_for(ProviderId::ClaudeCode, false, &[ProviderId::Muse]);
    assert!(rows.iter().any(|row| row.id == "claude-code"));
}

/// one provider order everywhere. The
/// registry's order is Claude Code, Codex, Muse, and every list of
/// providers reads it — the first-run Connect rows and its "New
/// sessions start in" picker (Settings › Providers draws the same
/// picker), Settings › Providers' rows and cards (the live statuses),
/// the composer's provider menu (also "Continue in…" on a started
/// session, and the new-session choice), the account menu's usage bars,
/// and the default when nothing is picked. A surface that kept an
/// order of its own fails here.
#[test]
fn one_provider_order_on_every_surface() {
    use crate::provider_status::{Advisory, Auth, Installed, ProviderStatus};
    let one = ProviderId::all();
    assert_eq!(&one[..3], &[ProviderId::ClaudeCode, ProviderId::Codex, ProviderId::Muse], "the one order");
    assert_eq!(ProviderId::first(), ProviderId::ClaudeCode);
    // Statuses handed in back to front: no surface may take their order.
    let connected = |id: ProviderId| ProviderStatus {
        provider: id,
        installed: Installed::yes("1.0", "/bin/x"),
        auth: Auth::SignedIn { email: Some("a@x.com".into()), plan: None, method: None, source: None },
        enabled: true,
        advisory: Advisory::None,
        checked_at: Some(1),
        usage: None,
    };
    let statuses: Vec<ProviderStatus> = one.iter().rev().copied().map(connected).collect();
    let keys = |ids: Vec<ProviderId>| ids.into_iter().map(ProviderId::as_str).collect::<Vec<_>>();
    let want = keys(one.clone());
    // Connect rows and the default picker's choices.
    let rows = crate::connect::build_rows(&statuses, &crate::connect::CodexLogin::Idle);
    assert_eq!(rows.iter().map(|row| row.id.to_string()).collect::<Vec<_>>(), want, "connect rows");
    assert_eq!(keys(crate::connect::connected_choices(&statuses)), want, "new sessions start in");
    // Settings › Providers: rows and cards draw the live statuses.
    let live: Vec<ProviderId> = crate::provider_status::live_statuses().iter().map(|s| s.provider).collect();
    assert_eq!(keys(live), want, "settings rows and cards");
    // The composer's provider menu / Continue in… / the new-session choice.
    let menu_ids: Vec<ProviderId> = one.iter().rev().copied().collect();
    for has_turns in [false, true] {
        let menu = SessionRuntime::provider_rows_for(ProviderId::Muse, has_turns, &menu_ids);
        assert_eq!(menu.iter().map(|row| row.id.clone()).collect::<Vec<_>>(), want, "composer menu");
    }
    assert_eq!(keys(crate::settings_providers::visible_provider_ids(&statuses)), want, "enabled for menus");
    // The account menu's usage bars.
    let bars: Vec<ProviderId> = crate::account_usage::usage_rows(&statuses, None, 0)
        .iter()
        .filter_map(|row| crate::providers::provider_from_icon(row.provider))
        .collect();
    assert_eq!(keys(bars), want, "usage bars");
    // Nothing picked, everything connected: the first in the one order.
    assert_eq!(crate::settings_providers::default_new_provider(&statuses), Some(ProviderId::first()));
}

/// verb — the same `pick_provider` the click and Enter paths call.
/// A fresh session emits the swap; a session with turns keeps its
/// lane (the verb still routes through the menu, so a new session
/// starts on the pick) and fails loudly saying so; an unknown id
/// fails loudly and changes nothing. No child spawns anywhere:
/// the pick and the failure accounting are what this drives,
/// offline throughout.
#[gpui::test]
fn setprovider_verbs_route_through_the_menu_path(cx: &mut gpui::TestAppContext) {
    use std::cell::RefCell;
    use std::rc::Rc;
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = lane_view(vc, "muse", "s-setprovider");
    // The picks the verb asks for, as the application would see
    // them. gpui activates the listener on defer, so subscribe in
    // one update and emit in the next.
    let swaps: Rc<RefCell<Vec<ProviderId>>> = Rc::default();
    let new_on: Rc<RefCell<Vec<ProviderId>>> = Rc::default();
    let sub = vc.update(|_, cx| {
        let (swaps, new_on) = (swaps.clone(), new_on.clone());
        cx.subscribe(&view, move |_, event: &SessionEvent, _| match event {
            SessionEvent::SwitchProvider { provider } => swaps.borrow_mut().push(*provider),
            SessionEvent::HandoffRequested { provider, .. } => new_on.borrow_mut().push(*provider),
            _ => {}
        })
    });
    // A fresh session on Muse moves to Claude Code.
    vc.update(|window, cx| {
        view.update(cx, |view, cx| {
            crate::steps::session_step(view, "setprovider:claude-code", window, cx)
        })
    })
    .expect("a fresh session swaps lanes through the application");
    vc.update(|_, cx| {
        assert_eq!(*swaps.borrow(), [ProviderId::ClaudeCode]);
        assert!(new_on.borrow().is_empty(), "no new-session detour on a fresh session");
        assert_eq!(view.read(cx).rt(cx).provider_kind(), ProviderId::Muse, "the view never swaps lanes live");
    });
    // Picking the session's own lane is a no-op success, like its
    // menu row — a setter, not a toggle — and an unknown id fails
    // loudly instead of falling back to Muse for a typo.
    let (same, unknown) = vc.update(|window, cx| {
        view.update(cx, |view, cx| {
            (
                crate::steps::session_step(view, "setprovider:muse", window, cx),
                crate::steps::session_step(view, "setprovider:not-a-lane", window, cx),
            )
        })
    });
    same.expect("picking the session's own lane is a no-op success");
    let reason = unknown.expect_err("an unknown provider id is a failure, not a silent no-op");
    assert!(reason.contains("not-a-lane"), "the failure names the id: {reason}");
    vc.update(|_, cx| {
        assert_eq!(swaps.borrow().len(), 1, "the unknown id emitted nothing");
        assert!(new_on.borrow().is_empty());
        assert_eq!(view.read(cx).rt(cx).provider_kind(), ProviderId::Muse);
    });
    // A session with turns keeps its lane: the verb behaves exactly
    // as the menu does (a new session starts on the pick) and says
    // so as a failure rather than reading as an in-place swap.
    vc.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.runtime().clone().update(cx, |rt, _| rt.append_client_block("t-seed",
                Block::Text { text: "earlier work".into(), streaming: false },
            ));
        });
        assert!(view.read(cx).rt(cx).has_turns(), "the session has turns in it");
    });
    let detour = vc.update(|window, cx| {
        view.update(cx, |view, cx| {
            crate::steps::session_step(view, "setprovider:codex", window, cx)
        })
    });
    assert_eq!(*new_on.borrow(), [ProviderId::Codex], "the menu's new-session path, verbatim");
    let reason = detour.expect_err("the detour is a failure, never a silent non-swap");
    assert!(reason.contains("new session"), "the failure says a new session started: {reason}");
    vc.update(|_, cx| {
        assert_eq!(view.read(cx).rt(cx).provider_kind(), ProviderId::Muse, "the live session never changes lanes");
    });
    // `seteffort:` rides the same shape: a known level applies
    // through the menu's own pick, an unknown spelling fails loudly.
    let (known, unknown) = vc.update(|window, cx| {
        view.update(cx, |view, cx| {
            (
                crate::steps::session_step(view, "seteffort:high", window, cx),
                crate::steps::session_step(view, "seteffort:sideways", window, cx),
            )
        })
    });
    known.expect("a known effort level applies");
    let reason = unknown.expect_err("an unknown effort level is a failure");
    assert!(reason.contains("sideways"), "the failure names the spelling: {reason}");
    vc.update(|_, cx| {
        assert_eq!(view.read(cx).rt(cx).picks.effort, Some(aui_protocol::ReasoningEffort::High), "the unknown spelling changed nothing");
    });
    drop(sub);
}

/// The case that stranded a session for twelve hours: Stop is the only
/// way out of a turn the window thinks is running, and the provider
/// answers that there is nothing to stop — by its typed hint, or (Codex)
/// in words.
#[test]
fn a_turn_over_refusal_settles_and_others_report() {
    let refused = |hint| {
        provider::ProviderError::Refused(provider::Refusal {
            hint,
            title: "Muse refused the command".into(),
            reason: "rejected".into(),
            severity: provider::Severity::Banner,
            session_scoped: true,
        })
    };
    assert!(interrupt_provider_found_turn_over(&refused(provider::RefusalHint::TurnOver)));
    assert!(!interrupt_provider_found_turn_over(&refused(provider::RefusalHint::None)));
    assert!(interrupt_provider_found_turn_over(&provider::ProviderError::Rejected {
        reason: "no running turn was ever observed; nothing to stop".into(),
    }));
    assert!(!interrupt_provider_found_turn_over(&provider::ProviderError::Unavailable {
        reason: "the agent process exited".into(),
    }));
}
