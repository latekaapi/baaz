use super::*;
use crate::overlays::{EffortOption, EffortOptions, effort_detail, effort_label};
use provider::registry::{EffortFallback, ModelMenu};

#[derive(Default)]
pub(super) struct Picks {
    /// The skills the session's own provider offers as `/name`
    /// ([`provider::ProviderEvent::SkillsListed`]): the `/` menu's Skills
    /// section on a provider whose skills the app does not manage (docs/82
    /// 5.5).
    pub(super) provider_skills: Vec<crate::skills::Skill>,
    /// A live draft on a shared-child provider (`ProviderTrait::SharedChild`,
    /// today Muse) opened while that child is still starting (it starts on
    /// demand, docs/50 P1): the chip and the model menu say so instead of
    /// reading the provider's name over an empty menu. Set by the
    /// application, which owns the connection.
    pub(super) shared_child_starting: bool,
    /// The model catalog, fetched when the picker opens. A snapshot: MSP has no
    /// catalog subscription.
    pub(super) models: Vec<ModelCatalogEntry>,
    /// Why the catalog is missing, when it is: the typed reason the picker
    /// shows instead of a silently empty menu. `None` means the last fetch
    /// succeeded (or none ran yet).
    pub(super) models_error: Option<String>,
    /// The model the person picked on the provider lane (Claude Code /
    /// Codex): what the chip reads until the server echoes. The muse lane
    /// never sets this — its chip moves only on `session/modelChanged` —
    /// and no lane ever changes provider, which has no setter by design.
    pub(super) pending_model: Option<String>,
    /// A muse mode pick's two wire steps (approval mode and permission
    /// profile) are on the wire. Picks never interleave: one runs at a
    /// time, and the latest pick made meanwhile waits in
    /// [`Self::mode_pick_queued`].
    pub(super) mode_pick_in_flight: bool,
    /// The newest muse mode pick made while another was on the wire —
    /// latest wins, an earlier waiting pick is dropped.
    pub(super) mode_pick_queued: Option<PermissionMode>,
    /// The model the provider's own settings name before a pick, cached
    /// so the composer can read it without revisiting those files.
    pub(super) configured_model: std::cell::OnceCell<Option<String>>,
    /// The last model a finished turn reported on the provider lane, in
    /// arrival order: replayed history's footers land here first, so a
    /// reopened session's chip names the session's model instead of the
    /// provider. A later pick (see [`Self::pending_model`]) or a
    /// live catalog row still wins; the muse lane never sets this.
    pub(super) history_model: Option<String>,
    /// The provider's advertised reasoning levels, keyed by catalog model
    /// id. Empty rows distinguish a catalog model from an off-catalog pick.
    pub(super) catalog_efforts: HashMap<String, Vec<String>>,
    /// The approval modes each catalog model cannot run in, folded from
    /// the neutral catalog's `unavailable_modes` (Claude Code: Auto on a
    /// row without `supportsAutoMode`). Model id → its limits; a model
    /// with none has no entry. The mode picker reads it for the chip's
    /// model, so a refused switch is explained before it is tried.
    pub(super) mode_limits: HashMap<String, Vec<PermissionMode>>,
    /// The session's reasoning effort. `None` is "Default", which omits the
    /// field; client-side, because nothing on the wire reflects it back.
    pub(super) effort: Option<ReasoningEffort>,
    /// The switch's pick, for the composer chip while this view is still
    /// drawn: the lane itself never changes, only the displayed mark.
    pub(super) switching_to: Option<ProviderId>,
    /// The model this session's thread was started on, when this process
    /// started it fresh on a provider whose thread takes its model at its
    /// start ([`provider::ProviderTrait::ModelAtThreadStart`]): the outer
    /// `None` for every other session (reopened, forked, other providers),
    /// the inner `None` when the open named no model and the CLI chose.
    /// A pick of another model before the first turn restarts the session
    /// on it ([`SessionRuntime::set_model`]).
    pub(super) fresh_thread_model: Option<Option<String>>,
    /// What this session read at its start ([`baaz_core::providers::launch_mark`]),
    /// when this process started it fresh.
    pub(super) launch_mark: Option<u64>,
    /// The effort a branch took from its source, or a reopened session kept,
    /// until its first turn goes ([`SessionRuntime::hold_effort`]): the level the CLI
    /// reports for the thread before that is nobody's pick.
    pub(super) held_effort: Option<Option<aui_protocol::ReasoningEffort>>,
}

impl Picks {
    pub(super) fn model_id(&self, store: &session_store::SessionStore, provider: ProviderId, provider_id: &str) -> String {
        if let Some(pending) = self.pending_model.as_deref() {
            return pending.to_owned();
        }
        if let Some(id) = store.side().model.as_ref().map(|m| m.id.clone()) {
            return id;
        }
        if let Some(id) = store.session().map(|s| s.model.clone()).filter(|m| !m.is_empty()) {
            return id;
        }
        if provider.has(provider::ProviderTrait::CatalogFlagsSessionModel) {
            // A reopened muse session's fold names no model, but its
            // `model/list` catalog still flags the effective row — and the
            // session's own past still outranks the catalog's default.
            if let Some(id) =
                self.models.iter().find(|m| m.is_active).map(|m| m.model_id.clone())
            {
                return id;
            }
            if let Some(model) = self.history_model.clone() {
                return model;
            }
            if let Some(id) =
                self.models.iter().find(|m| m.is_default).map(|m| m.model_id.clone())
            {
                return id;
            }
            return provider_id.to_owned();
        }
        if let Some(id) = self.models.iter().find(|m| m.is_active).map(|m| m.model_id.clone()) {
            return id;
        }
        // The session's own past wins over any generic default: a
        // reopened session names the model its history ran on.
        if let Some(model) = self.history_model.clone() {
            return model;
        }
        self.catalog_default_id().unwrap_or_default()
    }

    /// The catalog's default row (V1): a fresh session whose catalog names
    /// no active row yet still chips a model.
    fn catalog_default_id(&self) -> Option<String> {
        self.models.iter().find(|m| m.is_default).map(|m| m.model_id.clone())
    }

    pub(super) fn chip_model(&self, id: String, store: &session_store::SessionStore, provider: ProviderId, workspace: &str) -> String {
        let unnamed = id.is_empty()
            || (self.pending_model.is_none()
                && self.history_model.is_none()
                && store.side().model.is_none()
                && store.session().is_none_or(|session| session.model.is_empty())
                && !self.models.iter().any(|m| m.is_active)
                && self.catalog_default_id().as_deref() == Some(id.as_str()));
        let Some(configured_model) = provider.descriptor().model_menu.configured_model else {
            return id;
        };
        if !unnamed {
            return id;
        }
        self.configured_model
            .get_or_init(|| {
                let workspace = (!workspace.is_empty()).then(|| std::path::Path::new(workspace));
                configured_model(workspace)
            })
            .clone()
            .unwrap_or(id)
    }

    /// The effort options for the selected model, with the provider's
    /// fallback policy when a model has no catalog entry.
    pub(super) fn effort_options(&self, provider: ProviderId, model_id: impl FnOnce() -> String) -> EffortOptions {
        let menu = provider.descriptor().model_menu;
        let policy = menu.effort;
        let detailed = matches!(policy, EffortFallback::All(_));
        let intersection = matches!(policy, EffortFallback::Intersection(_));
        let current = if detailed {
            Some(model_id())
        } else {
            self.models.iter().find(|row| row.is_active).map(|row| row.model_id.clone())
                .or_else(|| self.pending_model.clone())
        };
        let model = current.as_deref().unwrap_or("this model");
        let row = detailed.then(|| self.models.iter().find(|row| row.model_id == model)).flatten();
        let levels = if detailed {
            row.and_then(ModelCatalogEntry::effort_tiers)
        } else {
            current.as_deref().and_then(|model| self.catalog_efforts.get(model))
                .map(|levels| levels.iter().map(String::as_str).collect())
        };
        let resolved = current.as_deref().filter(|_| intersection && levels.is_none())
            .and_then(|id| Self::matching_effort_levels(menu, id, &self.catalog_efforts));
        let (levels, note, matched) = match (levels, resolved.as_deref()) {
            (Some(levels), _) => (levels, None, true),
            (None, Some(levels)) => (levels.iter().map(String::as_str).collect(), None, true),
            (None, None) => {
                let catalog = &self.catalog_efforts;
                let label = provider.label();
                let off_catalog = || format!("Not in {label}'s model list — {label} validates the level");
                match policy {
                    EffortFallback::All(levels) => (levels.to_vec(), None, false),
                    EffortFallback::Union { order, before_catalog } => {
                        if current.is_none() {
                            return EffortOptions::Unavailable(
                                "No model is selected, so there is no catalog row to read reasoning levels from.".to_owned(),
                            );
                        }
                        let levels = if catalog.is_empty() {
                            before_catalog.to_vec()
                        } else {
                            order.iter().copied().filter(|level| {
                                catalog.values().any(|row| row.iter().any(|id| id.as_str() == *level))
                            }).collect()
                        };
                        (levels, Some(off_catalog()), false)
                    }
                    EffortFallback::Intersection(order) if !catalog.is_empty() => {
                        let values = catalog.values().map(Vec::as_slice).collect::<Vec<_>>();
                        (Self::intersect_effort_levels(order, &values), Some(off_catalog()), false)
                    }
                    EffortFallback::Intersection(_) => {
                        (Vec::new(), Some("Levels load when the session starts".to_owned()), false)
                    }
                }
            }
        };
        let has_levels = !levels.is_empty();
        let row = row.filter(|_| matched);
        let default = row.and_then(|row| row.default_reasoning_effort.as_deref())
            .and_then(crate::projects::parse_effort)
            .map_or_else(|| effort_detail(None).to_owned(), |level| {
                format!("The model's default: {}.", effort_label(Some(level)))
            });
        let mut options = vec![EffortOption { effort: None, detail: default }];
        for id in levels {
            let Some(effort) = crate::projects::parse_effort(id) else { continue };
            if intersection && options.iter().any(|option| option.effort == Some(effort)) {
                continue;
            }
            let detail = row.and_then(|row| row.effort_description(id))
                .unwrap_or_else(|| effort_detail(Some(effort))).to_owned();
            options.push(EffortOption { effort: Some(effort), detail });
        }
        let no_levels = if intersection { !has_levels } else { options.len() == 1 };
        if matched && no_levels {
            let suffix = match policy {
                EffortFallback::All(_) => "accepts no reasoning levels.",
                EffortFallback::Union { .. } => "advertises no reasoning levels in its catalog row.",
                EffortFallback::Intersection(_) => "offers no reasoning levels, so there is no effort to set.",
            };
            return EffortOptions::Unavailable(format!("{model} {suffix}"));
        }
        match note {
            Some(note) => EffortOptions::AvailableWithNote { options, note },
            None => EffortOptions::Available(options),
        }
    }

    pub(super) fn matching_effort_levels(
        menu: ModelMenu,
        model: &str,
        efforts: &HashMap<String, Vec<String>>,
    ) -> Option<Vec<String>> {
        match menu.matching_rows(model, efforts).as_slice() {
            [] => None,
            [row] => Some(row.to_vec()),
            rows => {
                let EffortFallback::Intersection(order) = menu.effort else { return None };
                Some(Self::intersect_effort_levels(order, rows).into_iter().map(str::to_owned).collect())
            }
        }
    }

    fn intersect_effort_levels(
        order: &'static [&'static str],
        rows: &[&[String]],
    ) -> Vec<&'static str> {
        let mut rows = rows.iter().filter(|row| !row.is_empty()).peekable();
        if rows.peek().is_none() {
            return Vec::new();
        }
        order.iter().copied().filter(|level| {
            rows.clone().all(|row| row.iter().any(|id| id.as_str() == *level))
        }).collect()
    }

    /// Fold a neutral model catalog into the picker: human labels shown,
    /// Fold the provider's rows, effort levels and mode limits into the
    /// picker. An off-catalog session model gets its own checked row.
    pub(super) fn apply_catalog(
        &mut self,
        rows: Vec<provider::ModelSummary>,
        provider: ProviderId,
        provider_id: &str,
        session_provider_key: &str,
        current: String,
    ) {
        let policy = provider.descriptor().model_menu.effort;
        let detailed_rows = matches!(policy, EffortFallback::All(_));
        let replace_efforts = match policy {
            EffortFallback::All(_) => false,
            EffortFallback::Union { .. } => true,
            // Offline aliases have no effort data.
            EffortFallback::Intersection(_) => rows.iter().any(|row| !row.efforts.is_empty()),
        };
        if replace_efforts {
            self.catalog_efforts = rows.iter().map(|row| (row.id.clone(), row.efforts.clone())).collect();
        }
        self.mode_limits = rows
            .iter()
            .filter(|row| !row.unavailable_modes.is_empty())
            .map(|row| (row.id.clone(), row.unavailable_modes.clone()))
            .collect();
        let shared_catalog = provider.has(provider::ProviderTrait::CatalogFlagsSessionModel);
        // docs/90 9.7 (F-101): a model the account was refused stays out.
        let refused = super::refused_models(provider);
        self.models = rows
            .into_iter()
            .filter(|row| !refused.contains(&row.id))
            .map(|row| ModelCatalogEntry {
                efforts: if detailed_rows { row.efforts } else { Vec::new() },
                default_reasoning_effort: row.default_effort,
                effort_notes: row.effort_notes,
                context_limit: None,
                description: row.description,
                display_label: if shared_catalog { SessionRuntime::muse_row_label(&row.id, &row.label) } else { row.label },
                is_active: row.active,
                is_default: row.is_default,
                model_id: row.id,
                provider_id: provider_id.to_owned(),
            })
            .collect();
        // The session's model names no catalog row (Codex serves models its
        // list omits; Claude Code reports resolved full ids): list it as a
        // checked row rather than hiding what the session runs. A refold
        // never duplicates the pick path's row.
        // A provider id is never a model: it is what `model_id` falls back
        // to when nothing names one yet (a fresh Muse session before its
        // first turn), so it earns no row.
        if !current.is_empty()
            && current != session_provider_key
            && !self.models.iter().any(|row| row.model_id == current)
        {
            let label = provider.descriptor().model_menu.label_for(&current);
            self.models.push(ModelCatalogEntry {
                context_limit: None,
                description: None,
                display_label: label,
                is_active: true,
                is_default: false,
                model_id: current,
                provider_id: provider_id.to_owned(),
                ..Default::default()
            });
        }
        self.models_error = None;
    }
}
