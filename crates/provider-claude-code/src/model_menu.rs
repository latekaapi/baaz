//! Model names, labels, and aliases the adapter can offer offline.

/// One row of Baaz's supplied Claude Code model list: the `ModelCatalog:
/// Emulated` cell made concrete. `--model` takes aliases and ids but no
/// fixture enumerates them, so Baaz owns this list — and it stays owned
/// here, never upgraded into a probed `Native`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SuppliedModel {
    /// What `--model` carries: an alias, never a dated full id.
    pub id: &'static str,
    /// The human label the picker shows; the raw alias never renders.
    pub label: &'static str,
    /// One honest line: what the alias asks for.
    pub detail: &'static str,
}

/// What the chip reads for a Claude Code session nothing names a model for:
/// the CLI's own default, in the words its catalog gives that row. The same
/// words before the child's catalog lands and after it, so a fresh start
/// reads one thing every time (docs/90 11.2, F-006: it read "Sonnet", a
/// guess, until the catalog answered).
pub const CLAUDE_CODE_DEFAULT_LABEL: &str = "Default (recommended)";

/// The `ANTHROPIC_MODEL` seed: the env var the CLI itself honours. Empty
/// or whitespace-only means unset — there is no empty-named model.
pub fn claude_code_env_model() -> Option<String> {
    let model = std::env::var("ANTHROPIC_MODEL").ok()?;
    let model = model.trim().to_owned();
    if model.is_empty() { None } else { Some(model) }
}

/// The `model` key of one `settings.json`-shaped file. Anything unreadable
/// — missing, truncated, unparseable, or a non-string `model` — is `None`,
/// never an error.
fn settings_model_at(path: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let model = value.get("model")?.as_str()?;
    let model = model.trim().to_owned();
    if model.is_empty() { None } else { Some(model) }
}

/// The `claude` settings seed: `model` in `~/.claude/settings.json`,
/// overridden by `<workspace>/.claude/settings.json` and then by
/// `<workspace>/.claude/settings.local.json`, matching the CLI's own
/// precedence. `HOME` names the home dir (tests point it at a temp dir);
/// `workspace` is the session's workspace root.
pub fn claude_code_settings_model(
    home: Option<&std::path::Path>,
    workspace: Option<&std::path::Path>,
) -> Option<String> {
    let home = home
        .map(|home| home.to_path_buf())
        .or_else(|| std::env::var_os("HOME").map(std::path::PathBuf::from))?;
    let mut seed = settings_model_at(&home.join(".claude").join("settings.json"));
    if let Some(workspace) = workspace {
        if let Some(model) =
            settings_model_at(&workspace.join(".claude").join("settings.json"))
        {
            seed = Some(model);
        }
        if let Some(model) =
            settings_model_at(&workspace.join(".claude").join("settings.local.json"))
        {
            seed = Some(model);
        }
    }
    seed
}

/// The model the person's own setup names for a Claude Code session with no
/// pick: `ANTHROPIC_MODEL`, then the `claude` settings. `None` when neither
/// does: the CLI's default runs ([`CLAUDE_CODE_DEFAULT_LABEL`]). What other
/// sessions last ran on never counts: it is not what this one will run.
///
/// Display-only: the session's own stored pick (pending, fold, history,
/// the catalog's active row) outranks this in the view, and none of it
/// reaches the child's argv — a session the person never picked a model
/// for still spawns with no `--model` flag, letting the CLI resolve its
/// own default exactly as before.
pub fn claude_code_named_model(workspace: Option<&std::path::Path>) -> Option<String> {
    claude_code_env_model().or_else(|| claude_code_settings_model(None, workspace))
}

/// The Claude Code models Baaz offers: aliases `--model` accepts, in
/// picker order. No default is marked — no probe established one — so the
/// current session model marks the active row instead.
///
/// Labels are the bare family names the child's own catalog uses
/// (`displayName` "Haiku"), so the chip reads the same before and after
/// the catalog folds — it read "Claude Haiku", then "Haiku" (live
/// 2026-10-17) — and matches the full-id labels (`Haiku 4.5`).
pub fn claude_code_models() -> [SuppliedModel; 3] {
    [
        SuppliedModel {
            id: "sonnet",
            label: "Sonnet",
            detail: "The everyday model (--model sonnet; full ids work too)",
        },
        SuppliedModel {
            id: "opus",
            label: "Opus",
            detail: "The largest model (--model opus; full ids work too)",
        },
        SuppliedModel {
            id: "haiku",
            label: "Haiku",
            detail: "The fast model (--model haiku; full ids work too)",
        },
    ]
}

/// Baaz's supplied Claude Code catalog in the seam's neutral shape, with
/// the row matching `current` flagged active. A full dated id still
/// selects (aliases travel) without flagging a row it does not name.
pub fn claude_code_catalog(current: Option<&str>) -> Vec<provider::ModelSummary> {
    claude_code_models()
        .into_iter()
        .map(|row| provider::ModelSummary {
            id: row.id.to_owned(),
            label: row.label.to_owned(),
            active: Some(row.id) == current,
            unavailable_modes: claude_code_unavailable_modes(row.id),
            ..Default::default()
        })
        .collect()
}

/// The approval modes a supplied Claude Code alias cannot run in, before
/// the child's own catalog says: Auto on Haiku, the one row 2.1.276's
/// `initialize` answer lists without `supportsAutoMode` (the CLI refuses
/// `set_permission_mode{auto}` on it). The child's catalog replaces this
/// the moment it folds.
fn claude_code_unavailable_modes(id: &str) -> Vec<aui_protocol::PermissionMode> {
    if crate::argv::model_lacks_auto(id, None) {
        vec![aui_protocol::PermissionMode::OnRequest]
    } else {
        Vec::new()
    }
}

/// [`claude_code_unavailable_modes`] for every supplied alias that has
/// any, keyed like a folded catalog's limits.
pub fn claude_code_mode_limits() -> std::collections::HashMap<String, Vec<aui_protocol::PermissionMode>> {
    claude_code_models()
        .into_iter()
        .map(|row| (row.id.to_owned(), claude_code_unavailable_modes(row.id)))
        .filter(|(_, modes)| !modes.is_empty())
        .collect()
}

/// The human name the composer chip shows for a Claude Code model id the
/// catalog has no row for. The wire reports full ids (`claude-opus-5[1m]`,
/// `claude-opus-5`, dated `claude-haiku-4-5-20251001`) while the supplied
/// menu only names aliases — so without this the chip falls back to the
/// raw id. The menu keeps the id in the row detail; the chip shows this
/// label instead (W8: the chip read `claude-opus-5[1m]`).
///
/// Aliases resolve through the menu's own labels; full ids prettify to
/// family plus dotted version plus context (`claude-opus-5[1m]` →
/// `Opus 5 · 1M`, `claude-haiku-4-5-20251001` → `Haiku 4.5`). A trailing
/// `-YYYYMMDD` date strip is dropped, version dashes join with `.`, and
/// `fable` is known. Anything unrecognised passes through unchanged — an
/// honest raw id, not a mangled guess.
pub fn claude_code_model_label(id: &str) -> String {
    if let Some(row) = claude_code_models().into_iter().find(|row| row.id == id) {
        return row.label.to_owned();
    }
    let body = id.strip_prefix("claude-").unwrap_or(id);
    let (body, context) = match body.strip_suffix(']') {
        Some(inner) => match inner.split_once('[') {
            Some((base, context)) => (base, Some(context)),
            None => (body, None),
        },
        None => (body, None),
    };
    let (family, version) =
        body.split_once('-').map_or((body, ""), |(family, rest)| (family, rest));
    let family_label = match family {
        "opus" => "Opus",
        "sonnet" => "Sonnet",
        "haiku" => "Haiku",
        "fable" => "Fable",
        _ => return id.to_owned(),
    };
    // A dated id ends in `-YYYYMMDD`: the date is a build stamp, not the
    // version, so it goes before the dashes join with dots.
    let mut segments: Vec<&str> = version.split('-').filter(|segment| !segment.is_empty()).collect();
    if let Some(date) = segments.last() {
        if date.len() == 8 && date.bytes().all(|byte| byte.is_ascii_digit()) {
            segments.pop();
        }
    }
    let mut label = family_label.to_owned();
    if !segments.is_empty() {
        label.push(' ');
        label.push_str(&segments.join("."));
    }
    if let Some(context) = context.filter(|context| !context.is_empty()) {
        label.push_str(" · ");
        label.push_str(&context.to_uppercase());
    }
    label
}

/// Whether a Claude Code id names the Haiku family anywhere in the id,
/// like the provider lane's own check: the CLI runs its internal
/// sub-calls on Haiku, so a Haiku report is the one report that can be
/// somebody else's.
pub fn claude_code_is_haiku_model(id: &str) -> bool {
    id.to_ascii_lowercase().contains("haiku")
}

/// Whether `id` can name a model at all: non-empty and not a `<...>`
/// placeholder such as the `<synthetic>` the CLI emits on
/// error/synthetic messages. Placeholders never claim a turn; the next
/// source answers instead.
pub fn claude_code_is_model_id(id: &str) -> bool {
    let id = id.trim();
    !id.is_empty() && !id.starts_with('<')
}

/// Whether a Claude Code turn report is an internal sub-call's rather
/// than the session's: a Haiku report while a non-Haiku pick stands —
/// the CLI runs its own sub-calls on Haiku, so that combination is the
/// sub-call's, never the session's. Every other report (another family,
/// a fallback, an unknown id) is the session's own. `None` pick means no
/// pick stands, so nothing is a sub-call. A placeholder report is never
/// a sub-call either — it is not a report at all (see
/// [`claude_code_is_model_id`]).
pub fn claude_code_is_subcall_report(report: &str, pick: Option<&str>) -> bool {
    if !claude_code_is_model_id(report) || !claude_code_is_haiku_model(report) {
        return false;
    }
    pick.map(str::trim)
        .is_some_and(|pick| !pick.is_empty() && !claude_code_is_haiku_model(pick))
}
