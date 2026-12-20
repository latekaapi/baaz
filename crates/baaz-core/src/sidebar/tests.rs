use super::*;

/// The prefix-only flattening reads exactly what flattening the whole
/// text read: `one_line` and the echo check agree with their old
/// whole-text forms on short, long, cut-at-the-edge and elided input.
#[test]
fn prefix_flattening_matches_the_whole_text() {
    fn one_line_whole(text: &str) -> String {
        let flattened: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if flattened.chars().count() <= 80 {
            return flattened;
        }
        flattened.chars().take(79).collect::<String>() + "\u{2026}"
    }
    fn echoes_whole(label: &str, prompt: &str) -> bool {
        fn norm(text: &str) -> String {
            text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
        }
        let label: String =
            norm(label).trim_end_matches(['\u{2026}', '.', ' ']).chars().take(40).collect();
        if label.is_empty() {
            return false;
        }
        let prompt: String = norm(prompt).chars().take(40).collect();
        prompt.starts_with(&label)
    }
    let long = "Fix   the header\n\nso it aligns ".repeat(400);
    let texts = [
        String::new(),
        "   ".to_owned(),
        "Short prompt".to_owned(),
        "x".repeat(80),
        "x".repeat(81),
        format!("{} tail", "word ".repeat(16)),
        long.clone(),
        format!("{}{}", "Fix the header so it aligns with the rail ", ". ".repeat(200)),
        format!("{}…", &long[..120]),
        "ΣΊΣΥΦΟΣ ΚΑΙ ΟΔΥΣΣΕΑΣ ".repeat(10),
    ];
    for text in &texts {
        assert_eq!(one_line(text), one_line_whole(text), "one_line on {text:?}");
        for prompt in &texts {
            assert_eq!(
                echoes_prompt(text, prompt),
                echoes_whole(text, prompt),
                "echoes_prompt on {text:?} / {prompt:?}"
            );
        }
    }
}

fn at(days_ago: i64) -> DateTime<Local> {
    Local::now() - chrono::Duration::days(days_ago)
}

#[test]
fn buckets_are_calendar_days_not_rolling_hours() {
    let now = Local::now();
    assert_eq!(bucket(now, now), "Today");
    assert_eq!(bucket(at(1), now), "Yesterday");
    assert_eq!(bucket(at(3), now), "This week");
    assert_eq!(bucket(at(400), now), "Earlier");
}

#[test]
fn a_prompt_becomes_a_single_line_row() {
    assert_eq!(one_line("why does\n  this  panic"), "why does this panic");
    assert_eq!(one_line(&"x".repeat(200)).chars().count(), 80);
}

/// A 2,000-char single-line first message joins to a one-line row
/// title of at most 80 chars.
#[test]
fn a_two_thousand_char_first_message_yields_a_short_row_title() {
    let projects = crate::projects::Projects::default();
    let mut session = wire_session();
    session.first_user_prompt = Some("w".repeat(2000));
    session.turn_count = 1;
    let row = SessionEntry::join(&session, None, None, &projects);
    assert!(row.label.chars().count() <= 80, "row title is {} chars", row.label.chars().count());
    assert!(row.label.ends_with("\u{2026}"), "a cut title carries its elision");
}

/// [`rowless_session_project`]: the row first, then the facts a draft
/// files before its first send.
#[test]
fn a_rowless_session_names_its_project_past_the_rows() {
    let entries = vec![grouped_entry("s1", Some("p-baaz"), Some("/work/p-baaz"), 0)];
    let overrides: crate::sessions::Overrides = HashMap::new();
    assert_eq!(
        rowless_session_project("s1", &entries, &overrides).as_deref(),
        Some("p-baaz"),
        "a row names its own project"
    );
    assert_eq!(rowless_session_project("s-new", &entries, &overrides), None);
    let mut overrides = overrides;
    overrides.insert(
        "s-new".to_owned(),
        crate::sessions::SessionMeta { project: Some("p-agentic".to_owned()), ..Default::default() },
    );
    assert_eq!(
        rowless_session_project("s-new", &entries, &overrides).as_deref(),
        Some("p-agentic"),
        "a draft's override files its project before the first send"
    );
}

#[test]
fn an_unparseable_timestamp_sorts_last_rather_than_first() {
    assert!(parse_time("not a date") < Local::now() - chrono::Duration::days(365));
}

#[test]
fn elapsed_labels_are_quantised_against_the_given_clock() {
    let now = Local::now();
    assert_eq!(elapsed_at(now, now), "now");
    assert_eq!(elapsed_at(now - chrono::Duration::seconds(90), now), "1m");
    assert_eq!(elapsed_at(now - chrono::Duration::hours(2), now), "2h");
    assert_eq!(elapsed_at(now - chrono::Duration::days(3), now), "3d");
}

/// A `session/list` row as muse 1.2.1 serves it: the index-era members
/// plus the new derivations, each settable per test.
fn wire_session() -> ListedRow {
    ListedRow {
        session_id: "s1".into(),
        created_at: "2026-09-13T10:00:00Z".into(),
        updated_at: "2026-09-13T10:00:00Z".into(),
        status: Some("idle".into()),
        ..Default::default()
    }
}

fn old_index() -> IndexEntry {
    IndexEntry {
        session_name: Some("Old Name".into()),
        title: "Old Title".into(),
        first_user_prompt: Some("Old prompt".into()),
        search_text: String::new(),
        updated_at_us: None,
        workspace_root: None,
        created_by: None,
    }
}

/// The row's own `name` / `title` / `firstUserPrompt`
/// come before the index's copies, and the index stays the fallback for
/// older rows that predate the derivation.
#[test]
fn the_rows_own_words_come_before_the_index_copies() {
    let projects = crate::projects::Projects::default();
    let index = old_index();
    // An old row: nothing of its own, the index names it — by its
    // title, never Muse's random `session_name`.
    let old = SessionEntry::join(&wire_session(), Some(&index), None, &projects);
    assert_eq!(old.label, "Old Title");
    assert!(!old.needs_title, "the index named it");
    // Muse's served name is never a label: Muse 1.4 names every
    // session at random ("flax-deneb") and never says which a person
    // typed (owner, 2026-11-12). With nothing else the row is unnamed
    // and asks the transcript.
    let mut named = wire_session();
    named.name = Some("flax-deneb".into());
    let entry = SessionEntry::join(&named, None, None, &projects);
    assert_eq!(entry.label, UNNAMED);
    assert!(entry.needs_title);
    // …its own title wins over the index's…
    let mut titled = wire_session();
    titled.title = Some("Wire Title".into());
    let entry = SessionEntry::join(&titled, Some(&index), None, &projects);
    assert_eq!(entry.label, "Wire Title");
    // …and its own first prompt when it has neither.
    let mut prompted = wire_session();
    prompted.first_user_prompt = Some("Wire prompt".into());
    let entry = SessionEntry::join(&prompted, Some(&index), None, &projects);
    assert_eq!(entry.label, "Wire prompt");
    // The branch rides along for the row meta.
    let mut branched = wire_session();
    branched.branch = Some("feature-x".into());
    let entry = SessionEntry::join(&branched, None, None, &projects);
    assert_eq!(entry.branch.as_deref(), Some("feature-x"));
    assert_eq!(entry.label, UNNAMED);
    assert!(entry.needs_title);
}

/// Newest-first ids, the order `visible_sessions` and both groupings draw.
fn order_newest_first(rows: &[SessionEntry]) -> Vec<String> {
    let mut rows: Vec<&SessionEntry> = rows.iter().collect();
    rows.sort_by_key(|e| std::cmp::Reverse(e.updated));
    rows.into_iter().map(|e| e.id.clone()).collect()
}

/// B8: a Muse row's time is content activity, never the server clock.
/// muse stamps `updated_at` on `session/resume` (the leased touch that
/// regenerates the view sidecar); `last_activity_at` moves only on
/// content. The row sorts and reads by the activity — and by creation
/// while no content record exists, which a resume cannot advance either.
#[test]
fn muse_rows_sort_and_read_by_content_activity() {
    let projects = crate::projects::Projects::default();
    // Activity older than the server stamp: the row reads the activity.
    let mut resumed = wire_session();
    resumed.session_id = "resumed".into();
    resumed.created_at = "2026-09-10T10:00:00Z".into();
    resumed.last_activity_at = Some("2026-09-11T10:00:00Z".into());
    resumed.updated_at = "2026-09-13T10:00:00Z".into();
    resumed.turn_count = 3;
    let row = SessionEntry::join(&resumed, None, None, &projects);
    assert_eq!(row.updated.timestamp(), parse_time("2026-09-11T10:00:00Z").timestamp());
    // No content record yet: the row reads creation, not the resume stamp.
    let mut fresh = wire_session();
    fresh.session_id = "fresh".into();
    fresh.created_at = "2026-09-10T10:00:00Z".into();
    fresh.updated_at = "2026-09-13T10:00:00Z".into();
    let row = SessionEntry::join(&fresh, None, None, &projects);
    assert_eq!(row.updated.timestamp(), parse_time("2026-09-10T10:00:00Z").timestamp());
}

/// B8: a refresh where only `updated_at` moved (a resume, no new turn)
/// changes nothing on screen: same times, same order — and the reply
/// compares unchanged, so no regroup, retitle or search rebuild runs.
#[test]
fn a_resume_only_refresh_keeps_position_and_time() {
    let projects = crate::projects::Projects::default();
    let mut older = wire_session();
    older.session_id = "older".into();
    older.created_at = "2026-09-10T10:00:00Z".into();
    older.last_activity_at = Some("2026-09-11T10:00:00Z".into());
    older.updated_at = "2026-09-11T10:00:00Z".into();
    older.turn_count = 3;
    let mut newer = wire_session();
    newer.session_id = "newer".into();
    newer.created_at = "2026-09-10T12:00:00Z".into();
    newer.last_activity_at = Some("2026-09-12T10:00:00Z".into());
    newer.updated_at = "2026-09-12T10:00:00Z".into();
    newer.turn_count = 5;
    let before: Vec<SessionEntry> =
        [&older, &newer].iter().map(|s| SessionEntry::join(s, None, None, &projects)).collect();
    assert_eq!(order_newest_first(&before), vec!["newer".to_owned(), "older".to_owned()]);
    // The resume: the server stamps `updated_at` "now"; no content moved.
    older.updated_at = "2026-09-13T10:00:00Z".into();
    let after: Vec<SessionEntry> =
        [&older, &newer].iter().map(|s| SessionEntry::join(s, None, None, &projects)).collect();
    assert_eq!(
        order_newest_first(&after),
        vec!["newer".to_owned(), "older".to_owned()],
        "a resume alone never moves the row"
    );
    let time = |rows: &[SessionEntry], id: &str| {
        rows.iter().find(|e| e.id == id).expect("row").updated.timestamp()
    };
    assert_eq!(time(&after, "older"), time(&before, "older"), "a resume alone never restamps the row");
    assert!(list_apply_unchanged(&before, &after), "a resume-only reply applies as unchanged");
}

/// B8: a new turn moves the row. Only the activity field advances here
/// (the server stamp held fixed) to prove the row follows the activity
/// field, not the server clock.
#[test]
fn a_new_turn_moves_the_row() {
    let projects = crate::projects::Projects::default();
    let mut older = wire_session();
    older.session_id = "older".into();
    older.created_at = "2026-09-10T10:00:00Z".into();
    older.last_activity_at = Some("2026-09-11T10:00:00Z".into());
    older.updated_at = "2026-09-11T10:00:00Z".into();
    older.turn_count = 3;
    let mut newer = wire_session();
    newer.session_id = "newer".into();
    newer.created_at = "2026-09-10T12:00:00Z".into();
    newer.last_activity_at = Some("2026-09-12T10:00:00Z".into());
    newer.updated_at = "2026-09-12T10:00:00Z".into();
    newer.turn_count = 5;
    let before: Vec<SessionEntry> =
        [&older, &newer].iter().map(|s| SessionEntry::join(s, None, None, &projects)).collect();
    assert_eq!(order_newest_first(&before), vec!["newer".to_owned(), "older".to_owned()]);
    // A turn settles on "older": content (and the count) move.
    older.last_activity_at = Some("2026-09-13T10:00:00Z".into());
    older.turn_count = 4;
    let after: Vec<SessionEntry> =
        [&older, &newer].iter().map(|s| SessionEntry::join(s, None, None, &projects)).collect();
    assert_eq!(order_newest_first(&after), vec!["older".to_owned(), "newer".to_owned()]);
    assert_eq!(
        after.iter().find(|e| e.id == "older").expect("row").updated.timestamp(),
        parse_time("2026-09-13T10:00:00Z").timestamp()
    );
    assert!(!list_apply_unchanged(&before, &after), "a turn is a real change and applies");
}

/// B8: the activity time needs no local memory — it rides the wire, so
/// rejoining the same rows from scratch after a restart reproduces the
/// same times in the same order, even past a resume that stamped
/// `updated_at` "now" in between.
#[test]
fn activity_time_survives_a_restart_past_a_resume() {
    let projects = crate::projects::Projects::default();
    let mut older = wire_session();
    older.session_id = "older".into();
    older.created_at = "2026-09-10T10:00:00Z".into();
    older.last_activity_at = Some("2026-09-11T10:00:00Z".into());
    older.updated_at = "2026-09-11T10:00:00Z".into();
    older.turn_count = 3;
    let mut newer = wire_session();
    newer.session_id = "newer".into();
    newer.created_at = "2026-09-10T12:00:00Z".into();
    newer.last_activity_at = Some("2026-09-12T10:00:00Z".into());
    newer.updated_at = "2026-09-12T10:00:00Z".into();
    newer.turn_count = 5;
    let before: Vec<SessionEntry> =
        [&older, &newer].iter().map(|s| SessionEntry::join(s, None, None, &projects)).collect();
    // Restart: every local row dropped; meanwhile a resume stamped
    // "older"'s `updated_at`. Rejoin from the wire alone.
    older.updated_at = "2026-09-13T10:00:00Z".into();
    let rejoined: Vec<SessionEntry> =
        [&older, &newer].iter().map(|s| SessionEntry::join(s, None, None, &projects)).collect();
    assert_eq!(order_newest_first(&rejoined), order_newest_first(&before));
    for entry in &before {
        let again = rejoined.iter().find(|e| e.id == entry.id).expect("row");
        assert_eq!(again.updated.timestamp(), entry.updated.timestamp(), "restart keeps {}", entry.id);
    }
}

/// The cached join is the plain join, row for row, while reading each
/// distinct root once: repeats hit the cache, a missing root falls back
/// to its verbatim spelling exactly as the uncached path does, and a
/// row with no root reads nothing at all.
#[test]
fn join_cached_matches_join_and_reads_each_root_once() {
    let base = roots_base();
    let root_a = base.join("cache-a");
    let root_b = base.join("cache-b");
    std::fs::create_dir_all(&root_a).expect("temp root");
    std::fs::create_dir_all(&root_b).expect("temp root");
    // Never created: canonicalization fails and the verbatim spelling
    // is what both paths must keep.
    let gone = base.join("cache-gone");
    let adopted = |id: &str, root: std::path::PathBuf| crate::projects::Project {
        id: id.to_owned(),
        root,
        name: id.to_owned(),
        colour: 1,
        pinned: false,
        added_at: "2026-09-13T10:00:00Z".into(),
        last_opened_at: "2026-09-13T10:00:00Z".into(),
        defaults: crate::projects::ProjectDefaults::default(),
        claude_account: None,
    };
    let mut store = crate::projects::Projects::default();
    store.projects = vec![adopted("p-a", root_a.clone()), adopted("p-b", root_b.clone())];
    let roots: Vec<Option<String>> = vec![
        Some(root_a.to_string_lossy().into_owned()),
        Some(root_a.to_string_lossy().into_owned()),
        Some(root_b.to_string_lossy().into_owned()),
        Some(gone.to_string_lossy().into_owned()),
        None,
    ];
    let mut cache = crate::projects::CanonicalCache::default();
    for (i, root) in roots.iter().enumerate() {
        let mut session = wire_session();
        session.session_id = format!("c{i}");
        session.workspace_root = root.clone();
        let plain = SessionEntry::join(&session, None, None, &store);
        let cached = SessionEntry::join_cached(&session, None, None, &store, &mut cache);
        assert_eq!(plain, cached, "row {i} differs");
    }
    // The two adopted roots plus the missing one. The repeat and the
    // rootless row read nothing new.
    assert_eq!(cache.len(), 3);
    // The adopted rows resolved; the missing one fell back to Other.
    let resolved: Vec<Option<String>> = roots
        .iter()
        .map(|root| {
            let mut session = wire_session();
            session.workspace_root = root.clone();
            SessionEntry::join(&session, None, None, &store).project
        })
        .collect();
    assert_eq!(resolved[0].as_deref(), Some("p-a"));
    assert_eq!(resolved[2].as_deref(), Some("p-b"));
    assert_eq!(resolved[3], None);
    assert_eq!(resolved[4], None);
}

/// A generated title ranks directly under a user-given name: above the
/// row's own words, the index title, and the derived first-prompt
/// cache — and it settles `needs_title`, so no `session/read` chases a
/// session that already has a name.
#[test]
fn a_generated_title_ranks_under_a_name_and_above_everything_else() {
    let projects = crate::projects::Projects::default();
    let index = old_index();
    let generated = || crate::sessions::SessionMeta {
        generated_title: Some("Tighten validation".into()),
        ..Default::default()
    };
    // Above the row's own title, the index title and the derived cache.
    let mut wired = wire_session();
    wired.title = Some("Wire Title".into());
    wired.first_user_prompt = Some("Wire prompt".into());
    let derived = crate::sessions::SessionMeta {
        derived_title: Some("First prompt".into()),
        ..Default::default()
    };
    let entry = SessionEntry::join(&wired, Some(&index), Some(&generated()), &projects);
    assert_eq!(entry.label, "Tighten validation");
    let entry = SessionEntry::join(&wired, Some(&index), Some(&derived), &projects);
    assert_eq!(entry.label, "Wire Title");
    let titled = SessionEntry::join(&wire_session(), None, Some(&generated()), &projects);
    assert_eq!(titled.label, "Tighten validation");
    assert!(!titled.needs_title, "a generated title settles the row");
    // …but a user-given name still wins.
    let named = crate::sessions::SessionMeta {
        name: Some("Ship it".into()),
        generated_title: Some("Tighten validation".into()),
        ..Default::default()
    };
    let entry = SessionEntry::join(&wired, Some(&index), Some(&named), &projects);
    assert_eq!(entry.label, "Ship it");
}

/// The crumb borrows the pending placeholder only while the row has no
/// better name: a first-prompt label never flickers.
#[test]
fn the_crumb_borrows_the_placeholder_only_while_untitled() {
    assert_eq!(display_label(UNNAMED, true), PLACEHOLDER_NAMING);
    assert_eq!(display_label(UNNAMED, false), UNNAMED);
    assert_eq!(display_label("Fix the header", true), "Fix the header");
}

#[test]
fn a_side_session_hides_from_the_wire_alone_with_no_local_record() {
    let projects = Projects::default();
    // The observed bug: a title side session listed with no override
    // drew a row titled with its own prompt.
    let mut side = wire_session();
    side.first_user_prompt = Some(crate::titles::title_prompt("Explain the layout"));
    let row = SessionEntry::join(&side, None, None, &projects);
    assert!(row.label.starts_with("Suggest a short title"), "the symptom: titled with its own prompt");
    assert!(row.side_marker, "recognised from the prompt prefix");
    assert!(row.hidden, "hidden with no local record");
    // The merge keeps it a hidden row, which is what the sidebar filter drops.
    let merged = merge_session_list(vec![row], &[]);
    assert!(merged.iter().all(|entry| entry.hidden));
    // The byline kind hides the same way; ordinary sessions are unaffected.
    let mut byline = wire_session();
    byline.first_user_prompt = Some(crate::byline::rewrite_prompt("fix it", "patched it"));
    let row = SessionEntry::join(&byline, None, None, &projects);
    assert!(row.hidden && row.side_marker);
    let mut ordinary = wire_session();
    ordinary.first_user_prompt = Some("Explain the layout".into());
    let row = SessionEntry::join(&ordinary, None, None, &projects);
    assert!(!row.hidden && !row.side_marker);
    // A side workspace marks the row even when the prompt is underivable.
    let mut rootless = wire_session();
    rootless.workspace_root =
        Some(crate::titles::side_workspace_dir().to_string_lossy().into_owned());
    let row = SessionEntry::join(&rootless, None, None, &projects);
    assert!(row.hidden && row.side_marker);
    // The local override path still hides exactly as before.
    let mut named = wire_session();
    named.first_user_prompt = Some("Explain the layout".into());
    let meta = SessionMeta { hidden: true, ..SessionMeta::default() };
    let row = SessionEntry::join(&named, None, Some(&meta), &projects);
    assert!(row.hidden && !row.side_marker);
    // Provisional rows hide the same way before the wire answers.
    let mut cache = crate::projects::CanonicalCache::default();
    let index = index_entry("", Some(&crate::titles::title_prompt("Explain the layout")));
    let row =
        SessionEntry::provisional("s", &index, None, &projects, &mut cache).expect("labelled");
    assert!(row.hidden && row.side_marker);
}

/// A plain idle row, for tests here and in `attention`.
pub fn entry(id: &str) -> SessionEntry {
    SessionEntry {
        id: id.to_owned(),
        label: "x".into(),
        updated: Local::now(),
        created: Local::now(),
        running: false,
        turns: 0,
        hidden: false,
        pinned: false,
        archived: false,
        description: String::new(),
        replayed: false,
        provider: ProviderId::native_lister(),
        named: false,
        needs_title: false,
        side_marker: false,
        title_pending: false,
        last_ask: None,
        local: false,
        provisional: false,
        turns_unknown: false,
        workspace: None,
        project: None,
        project_name: None,
        attention: Vec::new(),
        approval_command: None,
        pending_question: None,
        turn_started: None,
        last_error: None,
        unread: false,
        branch: None,
        tasks_running: 0,
        using_app: None,
        pages: 0,
        pull_request: None,
        message: None,
    }
}

#[test]
fn an_empty_row_is_noise_even_while_it_is_open() {
    // v0.1 prep task 3: a zero-turn unnamed session has no row, full
    // stop — being the currently open session no longer exempts it
    // (that exemption is what put a row in the sidebar for a brand-new
    // session the instant muse 1.3.0 started listing it).
    let row = entry("s");
    assert!(row.is_empty());
    let mut named = entry("n");
    named.named = true;
    assert!(!named.is_empty());
    let mut turned = entry("t");
    turned.turns = 1;
    assert!(!turned.is_empty());
    let mut running = entry("r");
    running.running = true;
    assert!(!running.is_empty());
}

#[test]
fn a_first_send_inserts_a_titled_local_row() {
    let now = Local::now();
    let row = local_started_row("s-new", "Fix the header".into(), Some("p".into()), Some("/w".into()), now);
    // Titled from the prompt, local so the wire replaces it on listing,
    // carrying the draft's project, and dated now for the top of the
    // group — but never named, so the empty filter still applies
    // anywhere but the open session.
    assert_eq!(row.label, "Fix the header");
    assert!(row.local);
    assert!(!row.named);
    assert_eq!(row.project.as_deref(), Some("p"));
    assert_eq!(row.updated, now);
    assert!(!row.is_empty());
    // The wire's later listing supersedes it, as before.
    let wire = vec![entry("s-new")];
    let merged = merge_session_list(wire, &[row]);
    assert_eq!(merged.len(), 1);
    assert!(!merged[0].local);
}

/// muse 1.3.0's own case: `session/list` already listed the draft as a
/// zero-turn wire row (`local: false`) before its first send, so
/// `turn/started` finds it via `find(...)` rather than needing to insert
/// one. It is noise (`is_empty`) until `first_send_update` runs.
#[test]
fn a_workers_first_row_is_named_by_its_task() {
    let brief = crate::origin::lead_brief("s-lead", "Price a SaaS for agencies");
    assert_eq!(send_title("s-1", Some(&brief), &Default::default()), Some("Price a SaaS for agencies"));
}

#[test]
fn first_send_update_reveals_a_wire_zero_turn_entry() {
    let now = Local::now();
    let mut row = entry("s-wire");
    assert!(row.is_empty());
    assert!(!row.local);
    let changed = first_send_update(&mut row, Some("Fix the header"), now, false);
    assert!(changed);
    assert!(row.running);
    assert_eq!(row.label, "Fix the header");
    assert_eq!(row.updated, now);
    assert!(!row.is_empty());
    // Titling is not naming: the empty filter's `named` exemption still
    // reads this as a first send, not a person's own choice.
    assert!(!row.named);
}

/// A send titles a zero-turn row only while no generated title stands,
/// and a recorded send makes a zero-turn row non-empty.
#[test]
fn a_send_never_retitles_over_a_generated_title_and_a_sent_row_is_not_empty() {
    let mut overrides = crate::sessions::Overrides::new();
    assert_eq!(send_title("s-1", Some("raw prompt"), &overrides), Some("raw prompt"));
    overrides.entry("s-1".into()).or_default().generated_title = Some("Generated".into());
    assert_eq!(send_title("s-1", Some("raw prompt"), &overrides), None);
    let mut row = entry("s-1");
    row.label = "Generated".into();
    first_send_update(&mut row, send_title("s-1", Some("raw prompt"), &overrides), Local::now(), false);
    assert_eq!(row.label, "Generated", "the retry keeps the generated title");
    let mut sent = entry("s-2");
    assert!(sent.is_empty());
    sent.last_ask = Some("Explain the schema".into());
    assert!(!sent.is_empty(), "a recorded ask is a send");
    let mut store = crate::provider_sessions::ProviderSessionStore::new();
    assert!(!sent_to("s-3", &overrides));
    crate::provider_sessions::upsert_open(&mut store, &mut overrides, "codex", "s-3", None, None, None);
    crate::provider_sessions::note_first_prompt(&store, &mut overrides, "s-3", "Draw the db");
    assert!(sent_to("s-3", &overrides), "an admitted first prompt is a send");
}

/// The pre-1.3.0 shape still works the same way: a `local` placeholder
/// row already in the list (rather than newly inserted) is revealed
/// exactly like a wire one.
#[test]
fn first_send_update_reveals_a_local_entry() {
    let now = Local::now();
    let mut row = local_started_row("s-local", UNNAMED.to_owned(), None, None, now);
    row.running = false; // as it would be once parked back into `self.sessions`
    let changed = first_send_update(&mut row, Some("Fix the header"), now, false);
    assert!(changed);
    assert!(row.running);
    assert_eq!(row.label, "Fix the header");
    assert!(row.local);
}

/// A later turn on a session that already has one is never a first
/// send: the row is left exactly as it was.
#[test]
fn first_send_update_leaves_a_turned_entry_untouched() {
    let now = Local::now();
    let mut row = entry("s-turned");
    row.turns = 3;
    row.label = "Existing title".into();
    let before = row.clone();
    let changed = first_send_update(&mut row, Some("Ignored prompt"), now, false);
    assert!(!changed);
    assert_eq!(row, before);
}

/// A user-given name outranks the prompt, exactly as [`SessionEntry::join`]
/// ranks it: a first send titles an unnamed row, never renames a named one.
#[test]
fn first_send_update_never_overwrites_a_user_given_name() {
    let now = Local::now();
    let mut row = entry("s-named");
    row.named = true;
    row.label = "My name".into();
    first_send_update(&mut row, Some("Ignored prompt"), now, false);
    assert_eq!(row.label, "My name");
}

/// The grouping tests' roots on disk: availability hides a missing root,
/// so fake `/work` paths would group everything into Unfiled.
/// One shared base per test-binary run; `create_dir_all` is idempotent
/// across the parallel tests that share it.
fn roots_base() -> std::path::PathBuf {
    let base = std::env::temp_dir().join(format!("baaz-sidebar-{}", std::process::id()));
    std::fs::create_dir_all(&base).expect("temp roots");
    base
}

fn grouped_entry(id: &str, project: Option<&str>, workspace: Option<&str>, days_ago: i64) -> SessionEntry {
    let mut e = entry(id);
    e.label = format!("session {id}");
    e.project = project.map(str::to_owned);
    e.workspace = workspace.map(str::to_owned);
    e.updated = Local::now() - chrono::Duration::days(days_ago);
    e.turns = 1;
    e
}

#[test]
fn a_replay_takes_its_workspace_from_the_capture() {
    let dir = std::env::temp_dir().join(format!("baaz-replay-ws-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let capture = dir.join("capture.jsonl");
    std::fs::write(
        &capture,
        "--> {\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"session/start\",\"params\":{\"workspaceRoot\":\"/work/a\"}}\n<-- {\"jsonrpc\":\"2.0\",\"method\":\"session/started\",\"params\":{\"session\":{\"workspaceRoot\":\"/work/a\"}}}\n",
    )
    .expect("capture");
    assert_eq!(replay_workspace(&capture).as_deref(), Some("/work/a"));
    // The first `session/…` line decides: when it carries no root the
    // row has no workspace even if a later line does.
    std::fs::write(
        &capture,
        "<-- {\"jsonrpc\":\"2.0\",\"method\":\"session/started\",\"params\":{\"session\":{}}}\n<-- {\"jsonrpc\":\"2.0\",\"method\":\"session/branchChanged\",\"params\":{\"workspaceRoot\":\"/work/b\"}}\n",
    )
    .expect("capture");
    assert_eq!(replay_workspace(&capture), None);
    assert_eq!(replay_workspace(&dir.join("missing.jsonl")), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_local_row_survives_until_the_wire_lists_it() {
    let mut local = entry("new");
    local.local = true;
    local.label = "Fix the parser".to_owned();
    // Not listed yet: the local row survives, still local.
    let merged = merge_session_list(Vec::new(), std::slice::from_ref(&local));
    assert_eq!(merged, vec![local.clone()]);
    // Listed now: the joined wire row replaces it, no longer local.
    let mut wire = entry("new");
    wire.label = "Fix the parser".to_owned();
    let merged = merge_session_list(vec![wire.clone()], std::slice::from_ref(&local));
    assert_eq!(merged, vec![wire]);
    // A non-local row is never kept past the reply.
    let gone = entry("old");
    let merged = merge_session_list(Vec::new(), std::slice::from_ref(&gone));
    assert!(merged.is_empty());
}

/// A session another client made — the `muse` CLI (no client name) or
/// another app — draws no row and no hidden count, unless the person
/// has used it in Baaz; Baaz's own, and an index that cannot say, draw
/// as before (owner, 2026-11-12: 1,450 `muse exec` exam runs filled the
/// sidebar).
#[test]
fn a_session_another_client_made_is_not_listed() {
    // Reads the state dir (`support_dir`), so it holds the lock the
    // tests that point `BAAZ_STATE_DIR` elsewhere hold.
    let _guard = crate::store::test_env_lock();
    // The state dir exists before the first look: the own-root check
    // canonicalizes it once, and a missing dir keeps its raw (`/var/…`)
    // spelling while the workspace made under it later resolves
    // (`/private/var/…`). Nothing else in the run is relied on to have
    // made it.
    let _ = std::fs::create_dir_all(crate::store::support_dir().join("workspace"));
    let projects = Projects::default();
    let made_by = |creator: Option<&str>| IndexEntry {
        title: "You are writing items for an exam".into(),
        created_by: creator.map(str::to_owned),
        ..IndexEntry::default()
    };
    let wire = wire_session();
    for creator in [Some(""), Some("cockpit")] {
        let index = made_by(creator);
        let row = SessionEntry::join(&wire, Some(&index), None, &projects);
        assert!(row.hidden && row.side_marker, "{creator:?} made it: no row");
        assert!(made_by_another_client(Some(&index), None, None));
    }
    for creator in [Some("baaz"), Some("baaz_check"), Some("harness"), None] {
        let index = made_by(creator);
        let row = SessionEntry::join(&wire, Some(&index), None, &projects);
        assert!(!row.hidden && !row.side_marker, "{creator:?}: listed as before");
    }
    // Adopted in Baaz — a pin, a project, a name — keeps it.
    let cli = made_by(Some(""));
    for meta in [
        SessionMeta { pinned: true, ..SessionMeta::default() },
        SessionMeta { project: Some("p".into()), ..SessionMeta::default() },
        SessionMeta { name: Some("mine".into()), ..SessionMeta::default() },
    ] {
        let row = SessionEntry::join(&wire, Some(&cli), Some(&meta), &projects);
        assert!(!row.side_marker, "used here: listed ({meta:?})");
    }
    // Archiving is not use, and neither is a byline: opening a row
    // used to write one, so the exam runs the owner clicked carried it.
    let archived = SessionMeta { archived: true, ..SessionMeta::default() };
    assert!(made_by_another_client(Some(&cli), None, Some(&archived)));
    let clicked = SessionMeta {
        last_ask: Some("You are writing items".into()),
        last_summary: Some("[{\"level\": \"tgt_lt\"".into()),
        ..SessionMeta::default()
    };
    assert!(made_by_another_client(Some(&cli), None, Some(&clicked)));
    // A temp-folder run is scripted whoever made it — Baaz's own
    // test and check runs included — but this run's own state dir is not.
    let baaz = made_by(Some("baaz"));
    assert!(made_by_another_client(Some(&baaz), Some("/private/var/folders/h8/x/T/exam-muse-dsyzyF"), None));
    assert!(made_by_another_client(Some(&baaz), Some("/tmp/bz.kfMJ/side-sessions"), None));
    assert!(!made_by_another_client(Some(&baaz), Some("/Users/me/baaz-sessions"), None));
    // Made first: a missing folder keeps its raw (`/var/…`) spelling
    // while the state dir above it resolves (`/private/var/…`), so the
    // answer would turn on whether another test had made it already.
    let own = crate::store::support_dir().join("workspace");
    let _ = std::fs::create_dir_all(&own);
    assert!(!made_by_another_client(Some(&baaz), Some(&own.to_string_lossy()), None), "this run's own workspace");
    // Baaz's helper sessions, from any state dir, by their label.
    assert!(crate::titles::looks_like_side_session(Some("baaz auto-title"), Some("/Users/me/Projects/x")));
    assert!(!crate::titles::looks_like_side_session(Some("baaz draft of my essay"), None));
    // The provisional boot row follows the same rule.
    let mut cache = crate::projects::CanonicalCache::default();
    let row = SessionEntry::provisional("s", &cli, None, &projects, &mut cache).expect("labelled");
    assert!(row.hidden && row.side_marker);
}

fn index_entry(title: &str, prompt: Option<&str>) -> IndexEntry {
    IndexEntry {
        title: title.to_owned(),
        first_user_prompt: prompt.map(str::to_owned),
        updated_at_us: Some(1_700_000_000_000_000),
        ..IndexEntry::default()
    }
}

#[test]
fn provisional_rows_carry_only_what_the_index_knows() {
    let projects = Projects::default();
    let mut cache = crate::projects::CanonicalCache::default();
    // The label ladder is the index's own: title, then first prompt —
    // never Muse's random session name, and Muse's placeholder title
    // counts as none.
    let mut named = index_entry("Generated title", Some("why panic"));
    named.session_name = Some("flax-deneb".into());
    let row = SessionEntry::provisional("s", &named, None, &projects, &mut cache).expect("labelled");
    assert_eq!(row.label, "Generated title");
    let row = SessionEntry::provisional("s", &index_entry("Fix the parser", Some("why panic")), None, &projects, &mut cache).expect("labelled");
    assert_eq!(row.label, "Fix the parser");
    let row = SessionEntry::provisional("s", &index_entry("", Some("why panic")), None, &projects, &mut cache).expect("labelled");
    assert_eq!(row.label, "why panic");
    assert!(SessionEntry::provisional("s", &index_entry("New session", None), None, &projects, &mut cache).is_none());
    assert!(SessionEntry::provisional("s", &IndexEntry::default(), None, &projects, &mut cache).is_none());
    // A store name outranks the index, and the store's flags ride along
    // so a hidden session never flashes into view.
    let meta = SessionMeta { name: Some("mine".into()), hidden: true, pinned: true, ..SessionMeta::default() };
    let row = SessionEntry::provisional("s", &named, Some(&meta), &projects, &mut cache).expect("labelled");
    assert_eq!(row.label, "mine");
    assert!(row.hidden && row.pinned);
    assert!(row.provisional);
    // Nothing the wire owns: no turns, idle, no branch, no error — and
    // no title read may ever spend itself on a row the wire has not
    // listed yet.
    assert_eq!((row.turns, row.running, row.branch.clone(), row.last_error.clone()), (0, false, None, None));
    assert!(!row.needs_title);
    assert!(!row.local && !row.replayed);
    // The time is the index's, in epoch microseconds.
    assert_eq!(row.updated.timestamp_micros(), 1_700_000_000_000_000);
}

#[test]
fn the_first_list_reply_replaces_provisional_rows_wholesale() {
    let projects = Projects::default();
    let mut cache = crate::projects::CanonicalCache::default();
    let provisional =
        SessionEntry::provisional("s", &index_entry("Fix the parser", Some("why panic")), None, &projects, &mut cache)
            .expect("labelled");
    // Provisional rows are never local, so the merge drops every one of
    // them the moment the wire answers — locals alone survive.
    let merged = merge_session_list(Vec::new(), std::slice::from_ref(&provisional));
    assert!(merged.is_empty());
    let wire = entry("s");
    let merged = merge_session_list(vec![wire.clone()], std::slice::from_ref(&provisional));
    assert_eq!(merged, vec![wire]);
    assert!(!merged.iter().any(|e| e.provisional));
}

#[test]
fn a_repeat_list_reply_applies_nothing() {
    let wire = vec![entry("a"), entry("b")];
    // The same rows in the same order: a second apply must cost nothing.
    assert!(list_apply_unchanged(&wire, &wire));
    // A local row is the window's own and survives any merge, so it
    // never counts as a change either.
    let mut local = entry("new");
    local.local = true;
    let existing = vec![wire[0].clone(), wire[1].clone(), local];
    assert!(list_apply_unchanged(&existing, &wire));
    // Anything else — a reorder, a new row, a dropped row, a relabel —
    // is a real change. (Reordered from clones, so only the order
    // differs — fresh `entry` values would differ in their timestamps
    // too and prove nothing.)
    assert!(!list_apply_unchanged(&wire, &[wire[1].clone(), wire[0].clone()]));
    assert!(!list_apply_unchanged(&wire, &[entry("a")]));
    let mut relabelled = entry("a");
    relabelled.label = "changed".into();
    assert!(!list_apply_unchanged(&[relabelled, entry("b")], &wire));
    // And a provisional row never matches its wire successor: the first
    // reply always applies wholesale.
    let projects = Projects::default();
    let mut cache = crate::projects::CanonicalCache::default();
    let provisional =
        SessionEntry::provisional("a", &index_entry("Fix the parser", Some("why panic")), None, &projects, &mut cache)
            .expect("labelled");
    assert!(!list_apply_unchanged(&[provisional, entry("b")], &wire));
}

#[test]
fn a_session_with_no_turns_is_empty() {
    assert!(entry("a").is_empty());
}

/// v0.1 prep task 3: being the open session no longer exempts a
/// zero-turn, unnamed row — see [`SessionEntry::is_empty`]'s doc for why
/// (`load_sessions` merges muse 1.3.0's now-unfiltered `session/list`,
/// and the old exemption fired on every brand-new session as a result).
#[test]
fn the_open_session_is_empty_too_until_it_has_something_to_show() {
    assert!(entry("a").is_empty());
}

#[test]
fn a_running_session_is_never_empty() {
    let mut running = entry("a");
    running.running = true;
    assert!(!running.is_empty());
}

#[test]
fn a_named_session_is_never_empty() {
    let mut named = entry("a");
    named.named = true;
    assert!(!named.is_empty());
}

#[test]
fn a_session_with_turns_is_never_empty() {
    let mut turned = entry("a");
    turned.turns = 1;
    assert!(!turned.is_empty());
}

fn meta_with(summary: Option<&str>, derived: Option<&str>) -> SessionMeta {
    SessionMeta {
        last_summary: summary.map(str::to_owned),
        derived_title: derived.map(str::to_owned),
        ..SessionMeta::default()
    }
}

fn indexed(prompt: Option<&str>, title: &str, name: Option<&str>) -> IndexEntry {
    IndexEntry {
        session_name: name.map(str::to_owned),
        title: title.to_owned(),
        first_user_prompt: prompt.map(str::to_owned),
        ..IndexEntry::default()
    }
}

#[test]
fn the_description_prefers_the_last_summary_then_the_prompt() {
    let prompt = "Run the shell command `ls` in the workspace, then use your question tool";
    // A summary wins even when the label already is the prompt.
    let meta = meta_with(Some("Fixed the parser panic"), None);
    let index = indexed(Some(prompt), prompt, None);
    assert_eq!(describe(Some(&meta), Some(&index), prompt, false), "Fixed the parser panic");
    // A Muse title that is the whole first prompt must not repeat below itself.
    assert_eq!(describe(None, Some(&index), prompt, false), "");
    // A derived title elided from the prompt is the same words twice.
    assert_eq!(describe(None, Some(&index), "Run the shell command…", false), "");
    // A user-given name earns the prompt below it.
    let named = indexed(Some(prompt), "", Some("ls run"));
    assert_eq!(describe(None, Some(&named), "ls run", true), prompt);
    // A Muse title of its own earns the prompt too.
    let titled = indexed(Some("why does this panic"), "Parser panic", None);
    assert_eq!(describe(None, Some(&titled), "Parser panic", false), "why does this panic");
    // Without a summary or a showable prompt the row carries the turns
    // meta alone; a stale derived title is not a description line.
    assert_eq!(describe(Some(&meta_with(None, Some("cargo test"))), None, "cargo test", false), "");
    assert_eq!(describe(None, None, "New session", false), "");
}

#[test]
fn a_label_cut_from_the_prompt_echoes_it() {
    let prompt = "Run the shell command `ls` in the workspace, then ask";
    assert!(echoes_prompt(prompt, prompt));
    assert!(echoes_prompt("Run the shell command…", prompt));
    assert!(echoes_prompt("RUN THE SHELL   COMMAND", prompt));
    assert!(!echoes_prompt("Parser panic", "why does this panic"));
    assert!(!echoes_prompt("", prompt));
}

#[test]
fn a_long_summary_is_cut_where_the_row_would_truncate_it() {
    let meta = meta_with(Some(&"w".repeat(200)), None);
    assert_eq!(describe(Some(&meta), None, "x", false).chars().count(), 80);
}

fn provider_record() -> crate::provider_sessions::ProviderSessionRecord {
    crate::provider_sessions::ProviderSessionRecord {
        provider: "claude-code".into(),
        session_id: "s-provider".into(),
        workspace: None,
        created_ms: 1_700_000_000_000,
        updated_ms: 1_700_000_000_000,
        turns: 2,
        origin: None,
    }
}

/// A Claude Code or Codex row sorts by Created on its record's open time,
/// not its last turn, so a finished turn never moves it (owner, 20 Dec
/// 2026); a record with no open time falls back to its activity.
#[test]
fn a_provider_row_is_created_when_its_record_opened() {
    let projects = Projects::default();
    let mut record = provider_record();
    record.updated_ms = record.created_ms + 3_600_000;
    let row = SessionEntry::provider_row(&record, None, &projects).expect("a registered provider");
    assert_eq!(row.created.timestamp_millis(), record.created_ms, "created is the record's open time");
    assert_eq!(row.updated.timestamp_millis(), record.updated_ms);
    record.created_ms = 0;
    let row = SessionEntry::provider_row(&record, None, &projects).expect("a registered provider");
    assert_eq!(row.created, row.updated, "no open time: activity stands in");
}

/// The W5 title arm: the provider row's label is its row's own title —
/// name, generated title, ack title, first prompt, derived title — in
/// that order, all read from the one row.
#[test]
fn provider_labels_prefer_a_name_then_the_generated_title() {
    let projects = Projects::default();
    let record = provider_record();
    let mut facts = SessionMeta {
        provider_title: Some("Ack title".into()),
        first_prompt: Some("Fix the header".into()),
        ..SessionMeta::default()
    };
    let row = SessionEntry::provider_row(&record, Some(&facts), &projects).expect("a registered provider");
    assert_eq!(row.label, "Ack title");
    facts.provider_title = None;
    let row = SessionEntry::provider_row(&record, Some(&facts), &projects).expect("a registered provider");
    assert_eq!(row.label, "Fix the header");
    let meta = SessionMeta {
        first_prompt: Some("Fix the header".into()),
        generated_title: Some("Shiny generated".into()),
        last_ask: Some("Fix the header".into()),
        last_summary: Some("Fixed it".into()),
        ..SessionMeta::default()
    };
    let row = SessionEntry::provider_row(&record, Some(&meta), &projects).expect("a registered provider");
    assert_eq!(row.label, "Shiny generated", "the auto-title outranks the first prompt");
    assert_eq!(row.last_ask.as_deref(), Some("Fix the header"), "the byline ask rides along");
    let named = SessionMeta { name: Some("Mine".into()), ..SessionMeta::default() };
    let row = SessionEntry::provider_row(&record, Some(&named), &projects).expect("a registered provider");
    assert_eq!(row.label, "Mine", "a user-given name outranks everything");
}

/// The W5 merge arm: provider rows survive a `session/list` reply that
/// never names them, and never count toward its unchanged check.
#[test]
fn the_list_merge_keeps_provider_rows_past_every_reply() {
    let projects = Projects::default();
    let provider = SessionEntry::provider_row(&provider_record(), None, &projects).expect("a registered provider");
    let merged = merge_session_list(Vec::new(), std::slice::from_ref(&provider));
    assert_eq!(merged.len(), 1, "the provider row survives an empty reply");
    assert_eq!(merged[0].provider, ProviderId::ClaudeCode);
    // A reply that matches the muse rows still applies wholesale with
    // a provider row standing beside them.
    let wire = SessionEntry::join(&wire_session(), None, None, &projects);
    let existing = vec![wire.clone(), provider];
    assert!(
        list_apply_unchanged(&existing, std::slice::from_ref(&wire)),
        "provider rows never count against the unchanged check"
    );
    let merged = merge_session_list(vec![wire], &existing);
    assert_eq!(merged.len(), 2, "wire rows and provider rows merge, newest-first downstream");
}

/// X3b fixtures: a 2-hop mixed chain, claude-code (A) → codex (B) →
/// muse (C). Lane halves live in the provider store, the muse
/// destination's half in the overrides — exactly what
/// `persist_handoff_links` writes.
fn chain_record(
    facts: &mut crate::sessions::Overrides,
    id: &str,
    provider: &str,
    turns: u64,
    prompt: Option<&str>,
    to: Option<&str>,
    from: Option<(&str, &str)>,
) -> crate::provider_sessions::ProviderSessionRecord {
    let meta = facts.entry(id.to_owned()).or_default();
    meta.first_prompt = prompt.map(str::to_owned);
    meta.handoff_to = to.map(str::to_owned);
    meta.handoff_from = from.map(|(source, _)| source.to_owned());
    meta.handoff_from_provider = from.map(|(_, provider)| provider.to_owned());
    crate::provider_sessions::ProviderSessionRecord {
        provider: provider.into(),
        session_id: id.into(),
        workspace: None,
        created_ms: 1_700_000_000_000,
        updated_ms: 1_700_000_000_000,
        turns,
        origin: None,
    }
}

fn chain_stores() -> (crate::provider_sessions::ProviderSessionStore, crate::sessions::Overrides) {
    let mut provider = crate::provider_sessions::ProviderSessionStore::new();
    let mut overrides = crate::sessions::Overrides::new();
    provider.insert(
        "chain-a".into(),
        chain_record(&mut overrides, "chain-a", "claude-code", 2, Some("Chart the Greyport ferry routes"), Some("chain-b"), None),
    );
    provider.insert(
        "chain-b".into(),
        chain_record(
            &mut overrides,
            "chain-b",
            "codex",
            3,
            Some("Second leg"),
            Some("chain-c"),
            Some(("chain-a", "claude-code")),
        ),
    );
    overrides.insert(
        "chain-c".into(),
        SessionMeta {
            handoff_from: Some("chain-b".into()),
            handoff_from_provider: Some("codex".into()),
            handoff_title: None,
            ..SessionMeta::default()
        },
    );
    (provider, overrides)
}

fn chain_rows(
    provider: &crate::provider_sessions::ProviderSessionStore,
    overrides: &crate::sessions::Overrides,
) -> Vec<SessionEntry> {
    let projects = Projects::default();
    let mut row_a = SessionEntry::provider_row(&provider["chain-a"], overrides.get("chain-a"), &projects).expect("a registered provider");
    row_a.updated = Local::now() - chrono::Duration::days(2);
    let mut row_b = SessionEntry::provider_row(&provider["chain-b"], overrides.get("chain-b"), &projects).expect("a registered provider");
    row_b.updated = Local::now() - chrono::Duration::days(1);
    let mut row_c = entry("chain-c");
    row_c.label = "Later words".into();
    // The wire's 5 minus the hidden pack exchange: the fixture mirrors
    // what `join` builds for a destination (see `visible_turns`).
    row_c.turns = visible_turns(5, true);
    row_c.updated = Local::now();
    vec![row_a, row_b, row_c]
}

/// A 2-hop mixed chain lists one row: the head's id, the original
/// title, the summed visible turns, the head's provider badge and time.
#[test]
fn a_two_hop_mixed_chain_lists_one_row_with_the_original_title_and_summed_turns() {
    let (provider, overrides) = chain_stores();
    let rows = chain_rows(&provider, &overrides);
    assert_eq!(rows[0].label, "Chart the Greyport ferry routes");
    let collapsed = collapse_handoff_chains(rows, &provider, &overrides);
    assert_eq!(collapsed.len(), 1, "three members, one row, drew {collapsed:?}");
    let row = &collapsed[0];
    assert_eq!(row.id, "chain-c", "the head is what is listed");
    assert_eq!(row.label, "Chart the Greyport ferry routes", "the chain keeps its original title");
    assert_eq!(row.turns, 8, "2 + (3 - 1) + (5 - 1): each destination hides its pack exchange");
    assert_eq!(row.provider, ProviderId::Muse, "the chain's row is its head's: the Muse head, wearing Muse's mark");
}

/// The collapsed row keeps the head's own recency: no reorder jump
/// beyond what `updated` would cause anyway.
#[test]
fn the_collapsed_row_reads_the_heads_own_time() {
    let (provider, overrides) = chain_stores();
    let rows = chain_rows(&provider, &overrides);
    let head_time = rows[2].updated;
    let collapsed = collapse_handoff_chains(rows, &provider, &overrides);
    assert_eq!(collapsed[0].updated, head_time);
}

/// Member ids resolve to the head; unlinked ids resolve to themselves.
#[test]
fn member_ids_resolve_to_the_head() {
    let (provider, overrides) = chain_stores();
    let rows = chain_rows(&provider, &overrides);
    assert_eq!(chain_head("chain-a", &provider, &overrides, &rows), "chain-c");
    assert_eq!(chain_head("chain-b", &provider, &overrides, &rows), "chain-c");
    assert_eq!(chain_head("chain-c", &provider, &overrides, &rows), "chain-c");
    assert_eq!(chain_head("unlinked", &provider, &overrides, &rows), "unlinked");
}

/// The whole chain is one expansion unit: archiving the head can cover
/// every member, so none resurfaces.
#[test]
fn chain_members_cover_the_whole_chain() {
    let (provider, overrides) = chain_stores();
    let rows = chain_rows(&provider, &overrides);
    for id in ["chain-a", "chain-b", "chain-c"] {
        assert_eq!(
            chain_members(id, &provider, &overrides, &rows),
            vec!["chain-a".to_owned(), "chain-b".to_owned(), "chain-c".to_owned()],
            "every member expands to the whole chain from {id}"
        );
    }
    assert_eq!(chain_members("unlinked", &provider, &overrides, &rows), vec!["unlinked".to_owned()]);
}

/// Archiving the head hides all members: with every member flagged, the
/// collapse still yields the single head row, archived.
#[test]
fn archiving_the_head_hides_all_members() {
    let (provider, mut overrides) = chain_stores();
    for id in ["chain-a", "chain-b", "chain-c"] {
        overrides.entry(id.into()).or_default().archived = true;
    }
    let projects = Projects::default();
    let mut rows = vec![
        SessionEntry::provider_row(&provider["chain-a"], overrides.get("chain-a"), &projects).expect("a registered provider"),
        SessionEntry::provider_row(&provider["chain-b"], overrides.get("chain-b"), &projects).expect("a registered provider"),
    ];
    let mut head = entry("chain-c");
    head.archived = true;
    head.turns = visible_turns(5, true);
    rows.push(head);
    let collapsed = collapse_handoff_chains(rows, &provider, &overrides);
    assert_eq!(collapsed.len(), 1);
    assert!(collapsed[0].archived, "the one row carries the archive flag: the visible filter drops it");
}

/// A user rename of the head wins over the chain's original title.
#[test]
fn a_renamed_head_keeps_its_own_title() {
    let (provider, overrides) = chain_stores();
    let mut rows = chain_rows(&provider, &overrides);
    rows[2].label = "Mine".into();
    rows[2].named = true;
    let collapsed = collapse_handoff_chains(rows, &provider, &overrides);
    assert_eq!(collapsed[0].label, "Mine");
    assert_eq!(collapsed[0].turns, 8, "the rename changes the title, not the count");
}

/// Y2a: the pack turn and its bubble are the handoff speaking, never
/// words to title or byline from — matched by header and by display.
#[test]
fn pack_text_is_never_title_or_byline_material() {
    assert!(is_pack_text("Continuing a session handed off from Muse: goal words"));
    assert!(is_pack_text("Handed off from Muse: Fix it (3 recent turns, 1 open todo, 2 files touched)"));
    assert!(!is_pack_text("Fix the header"));
    assert!(!is_pack_text(""));
}

/// Y2a: the destination's first real message is a live turn, not a
/// first send — the row goes running, the chain title stands.
#[test]
fn a_handoff_destinations_first_send_keeps_the_chain_title() {
    let now = Local::now();
    let mut row = entry("dest");
    row.label = "Chart the Greyport ferry routes".into();
    let changed = first_send_update(&mut row, Some("my next message"), now, true);
    assert!(changed, "the live turn still reveals the row");
    assert!(row.running);
    assert_eq!(row.label, "Chart the Greyport ferry routes");
    assert_eq!(row.updated, now);
}

/// Y2a3: only a handoff destination has a pack turn — a normal
/// session whose first words start with "Handed off from " is titled
/// from them like any other message.
#[test]
fn a_non_handoff_prompts_pack_shaped_words_still_title_the_row() {
    let now = Local::now();
    let mut row = entry("fresh");
    row.label = UNNAMED.into();
    let changed = first_send_update(
        &mut row,
        Some("Handed off from Muse: Fix it (3 recent turns, 0 open todos, 0 files touched)"),
        now,
        false,
    );
    assert!(changed, "the first send still reveals the row");
    assert!(row.running);
    assert_eq!(
        row.label,
        "Handed off from Muse: Fix it (3 recent turns, 0 open todos, 0 files touched)",
        "a non-destination's own words title it, pack-shaped or not"
    );
}

/// Y2a: the persisted chain title outranks the destination's own
/// title and first prompt, all on the destination's one row.
#[test]
fn the_chain_title_outranks_a_destinations_own_words() {
    let projects = Projects::default();
    let mut record = provider_record();
    record.session_id = "dest".into();
    let mut meta = SessionMeta {
        provider_title: Some("Handed off from Muse: Fix it".into()),
        first_prompt: Some("my next message".into()),
        handoff_title: Some("Chart the Greyport ferry routes".into()),
        ..SessionMeta::default()
    };
    let row = SessionEntry::provider_row(&record, Some(&meta), &projects).expect("a registered provider");
    assert_eq!(row.label, "Chart the Greyport ferry routes");
    meta.handoff_title = None;
    let row = SessionEntry::provider_row(&record, Some(&meta), &projects).expect("a registered provider");
    assert_eq!(row.label, "Handed off from Muse: Fix it", "without a chain title the ladder is untouched");
}

/// Y2a: the head reads the chain title from its row.
#[test]
fn handoff_title_reads_from_the_row() {
    let mut overrides = crate::sessions::Overrides::new();
    assert!(handoff_title_of("dest", &overrides).is_none());
    overrides.insert(
        "dest".into(),
        SessionMeta { handoff_title: Some("  Chart the routes  ".into()), ..SessionMeta::default() },
    );
    assert_eq!(handoff_title_of("dest", &overrides).as_deref(), Some("Chart the routes"));
}

/// Y2a: the pack turn and its acknowledgement never become the
/// byline — when the newest ask is the destination's pack, neither
/// half lands — while real turns pass through untouched. Y2a3: the
/// skip is gated on the destination — pack-shaped words on any other
/// session land like any other byline.
#[test]
fn byline_skips_the_pack_turn_and_its_acknowledgement() {
    let (summary, ask) = byline_landable(
        Some("Context received; I will wait.".into()),
        Some("Handed off from Muse: Fix it (1 recent turn, 0 open todos, 0 files touched)".into()),
        true,
    );
    assert_eq!((summary, ask), (None, None));
    let (summary, ask) =
        byline_landable(Some("Fixed it".into()), Some("Fix the header".into()), false);
    assert_eq!(summary.as_deref(), Some("Fixed it"));
    assert_eq!(ask.as_deref(), Some("Fix the header"));
    let (summary, ask) = byline_landable(
        Some("Context received; I will wait.".into()),
        Some("Handed off from Muse: Fix it (1 recent turn, 0 open todos, 0 files touched)".into()),
        false,
    );
    assert_eq!(summary.as_deref(), Some("Context received; I will wait."));
    assert_eq!(
        ask.as_deref(),
        Some("Handed off from Muse: Fix it (1 recent turn, 0 open todos, 0 files touched)")
    );
}

/// Y2a: collapse is idempotent and order-independent — storage keeps
/// every member, the view derives the same head row however the rows
/// arrived.
#[test]
fn collapse_is_idempotent_in_any_order() {
    let (provider, mut overrides) = chain_stores();
    overrides.entry("chain-b".into()).or_default().handoff_title = Some("Chart the Greyport ferry routes".into());
    overrides.entry("chain-c".into()).or_default().handoff_title =
        Some("Chart the Greyport ferry routes".into());
    let mut rows = chain_rows(&provider, &overrides);
    // The tail row reads stale words now; the persisted chain title —
    // copied at activation — still wins over any member relabel.
    rows[0].label = "Stale tail words".into();
    let once = collapse_handoff_chains(rows.clone(), &provider, &overrides);
    assert_eq!(once.len(), 1, "three members, one row");
    assert_eq!(once[0].id, "chain-c");
    assert_eq!(once[0].label, "Chart the Greyport ferry routes", "the persisted title, not a member relabel");
    let twice = collapse_handoff_chains(once.clone(), &provider, &overrides);
    assert_eq!(twice, once, "a second run changes nothing");
    let mut reversed = rows;
    reversed.reverse();
    let flipped = collapse_handoff_chains(reversed, &provider, &overrides);
    assert_eq!(flipped, once, "arrival order changes nothing");
}

/// Y2a: the collapsed head carries the chain's state — pinned and
/// needs-you attention ORed across members, newest time, summed
/// honest turns. Y2a3: a live turn ORs across members too.
#[test]
fn the_collapsed_head_carries_the_chains_state() {
    use Attention;
    let (provider, overrides) = chain_stores();
    let mut rows = chain_rows(&provider, &overrides);
    rows[0].pinned = true;
    rows[0].running = true;
    rows[0].attention = vec![Attention::ApprovalPending];
    rows[1].attention = vec![Attention::InputPending];
    let collapsed = collapse_handoff_chains(rows, &provider, &overrides);
    assert_eq!(collapsed.len(), 1);
    let head = &collapsed[0];
    assert!(head.running, "a live turn on a member shows on the one row (Y2a3)");
    assert!(head.pinned, "pin rides the head even though the source holds it");
    assert!(
        head.attention.contains(&Attention::ApprovalPending)
            && head.attention.contains(&Attention::InputPending),
        "needs-you from any member shows on the one row, drew {:?}",
        head.attention
    );
}

/// An unlinked session passes through untouched.
#[test]
fn an_unlinked_session_is_unaffected() {
    let (provider, overrides) = chain_stores();
    let plain = entry("plain");
    let collapsed = collapse_handoff_chains(vec![plain.clone()], &provider, &overrides);
    assert_eq!(collapsed, vec![plain]);
}

/// A dangling `handoff_to` (destination missing from both stores and the
/// rows) keeps the source listed.
#[test]
fn a_dangling_handoff_to_keeps_the_source_listed() {
    let (mut provider, mut overrides) = chain_stores();
    provider.insert(
        "dangling".into(),
        chain_record(&mut overrides, "dangling", "codex", 1, Some("Lost leg"), Some("gone"), None),
    );
    let projects = Projects::default();
    let rows = vec![
        SessionEntry::provider_row(&provider["dangling"], overrides.get("dangling"), &projects).expect("a registered provider"),
        entry("plain"),
    ];
    assert_eq!(chain_head("dangling", &provider, &overrides, &rows), "dangling");
    let collapsed = collapse_handoff_chains(rows, &provider, &overrides);
    assert_eq!(collapsed.len(), 2, "a missing destination lists the source");
    assert_eq!(collapsed[0].id, "dangling");
}

/// The destination row takes the source row's place: the head is
/// emitted where the chain's first member stands.
#[test]
fn the_head_takes_the_source_rows_place() {
    let (provider, overrides) = chain_stores();
    let mut rows = chain_rows(&provider, &overrides);
    let plain = entry("plain");
    rows.insert(1, plain);
    let collapsed = collapse_handoff_chains(rows, &provider, &overrides);
    assert_eq!(collapsed.len(), 2);
    assert_eq!(collapsed[0].id, "chain-c", "the head sits in the source's slot");
    assert_eq!(collapsed[1].id, "plain");
}

/// A head with no row yet waits: members stay listed until the head's
/// row arrives, and the next build heals the chain.
#[test]
fn a_headless_chain_waits_for_the_heads_row() {
    let (provider, overrides) = chain_stores();
    let rows = chain_rows(&provider, &overrides);
    let member_rows = vec![rows[0].clone(), rows[1].clone()];
    let collapsed = collapse_handoff_chains(member_rows, &provider, &overrides);
    assert_eq!(collapsed.len(), 2, "no head row, no collapse");
}

/// X3d: a settle on an unlinked session needs no collapse — the O(1)
/// row refresh stands on its own — while any chain member's settle
/// re-sums the chain.
#[test]
fn x3d_an_unlinked_settle_needs_no_collapse() {
    let (_, overrides) = chain_stores();
    assert!(!needs_collapse("unlinked", &overrides));
    assert!(!needs_collapse("no-such-session", &overrides));
    assert!(needs_collapse("chain-a", &overrides));
    assert!(needs_collapse("chain-b", &overrides));
    assert!(needs_collapse("chain-c", &overrides));
}

/// X3d: the hidden pack exchange is exactly one counted turn per
/// destination member.
#[test]
fn x3d_visible_turns_hide_the_pack_exchange() {
    assert_eq!(visible_turns(5, false), 5);
    assert_eq!(visible_turns(2, true), 1);
    assert_eq!(visible_turns(0, true), 0, "saturates, never wraps");
}

/// Corrupt links must not hang the list build: a two-cycle lists both
/// rows rather than looping.
#[test]
fn a_handoff_cycle_lists_rather_than_loops() {
    let mut provider = crate::provider_sessions::ProviderSessionStore::new();
    let mut overrides = crate::sessions::Overrides::new();
    provider.insert(
        "loop-a".into(),
        chain_record(&mut overrides, "loop-a", "claude-code", 1, Some("A leg"), Some("loop-b"), None),
    );
    provider.insert(
        "loop-b".into(),
        chain_record(&mut overrides, "loop-b", "codex", 1, Some("B leg"), Some("loop-a"), None),
    );
    let projects = Projects::default();
    let rows = vec![
        SessionEntry::provider_row(&provider["loop-a"], overrides.get("loop-a"), &projects).expect("a registered provider"),
        SessionEntry::provider_row(&provider["loop-b"], overrides.get("loop-b"), &projects).expect("a registered provider"),
    ];
    let collapsed = collapse_handoff_chains(rows, &provider, &overrides);
    assert_eq!(collapsed.len(), 2, "a cycle is two singletons, never a hang");
}

fn sorted_ids(rows: &mut [SessionEntry], order: crate::layout::SortBy) -> Vec<String> {
    sort_rows(rows, order);
    rows.iter().map(|e| e.id.clone()).collect()
}

#[test]
fn sort_rows_orders_by_the_chosen_key_with_pinned_first() {
    use crate::layout::SortBy;
    let base = Local::now();
    let mk = |id: &str, label: &str, updated: i64, created: i64, pinned: bool| {
        let mut e = entry(id);
        e.label = label.into();
        e.updated = base - chrono::Duration::minutes(updated);
        e.created = base - chrono::Duration::minutes(created);
        e.pinned = pinned;
        e
    };
    let mut rows = vec![
        mk("old-pinned", "zeta", 500, 500, true),
        mk("a", "banana", 10, 400, false),
        mk("b", "Apple", 30, 100, false),
        mk("c", "apple", 20, 300, false),
    ];
    assert_eq!(sorted_ids(&mut rows, SortBy::Recent), ["old-pinned", "a", "c", "b"]);
    assert_eq!(sorted_ids(&mut rows, SortBy::Created), ["old-pinned", "b", "c", "a"]);
    // Case-insensitive name; the "apple" tie breaks by recency (c is newer than b).
    assert_eq!(sorted_ids(&mut rows, SortBy::Name), ["old-pinned", "c", "b", "a"]);
}

/// docs/95 5.4: the ladder is the one precedence, so search (which reads
/// it) finds a row by the title the sidebar shows — a generated or chain
/// title over the index's copy — and a rename always outranks the chain.
#[test]
fn the_ladder_ranks_given_titles_over_the_index_and_a_rename_over_the_chain() {
    let index = old_index();
    let mut meta = crate::sessions::SessionMeta { generated_title: Some("Generated".into()), ..Default::default() };
    assert_eq!(label_ladder(Some(&meta), None, Some(&index)), Some("Generated"));
    meta.handoff_title = Some("Chain".into());
    assert_eq!(label_ladder(Some(&meta), None, Some(&index)), Some("Chain"));
    meta.name = Some("Renamed".into());
    assert_eq!(label_ladder(Some(&meta), None, Some(&index)), Some("Renamed"));
    assert_eq!(meta.title(), Some("Renamed"));
    // With no reader saying anything, the stored row's own words still name it.
    let stored = crate::sessions::SessionMeta { first_prompt: Some("Stored prompt".into()), ..Default::default() };
    assert_eq!(label_ladder(Some(&stored), None, None), Some("Stored prompt"));
}
