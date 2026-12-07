use super::*;

/// Key-based billing recognizes the reported method or key source.
#[test]
fn an_api_key_login_bills_by_key() {
    let signed = |method: Option<&str>, source: Option<&str>| Auth::SignedIn {
        email: None,
        plan: None,
        method: method.map(str::to_owned),
        source: source.map(str::to_owned),
    };
    assert!(signed(Some("api-key"), None).bills_by_key());
    assert!(signed(Some("apiKey"), None).bills_by_key());
    assert!(signed(None, Some("ANTHROPIC_API_KEY")).bills_by_key());
    assert!(!signed(Some("oauth"), None).bills_by_key());
    assert!(!signed(Some("chatgpt"), None).bills_by_key());
    assert!(!Auth::Unknown.bills_by_key());
}
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn sandbox() -> TestSandbox {
    TestSandbox::hold()
}

fn ok_version(version: &str) -> RunOutcome {
    RunOutcome::Output {
        code: Some(0),
        stdout: format!("{version}\n"),
        stderr: String::new(),
        timed_out: false,
    }
}

fn scripted_service(
    versions: HashMap<ProviderId, RunOutcome>,
    claude_auth: RunOutcome,
    codex: Result<provider_codex::probe::CodexProbe, String>,
) -> Service {
    let probes = Probes {
        resolve: Arc::new(move |id| {
            Some(PathBuf::from(match id {
                ProviderId::Muse => "/bin/muse".to_owned(),
                ProviderId::ClaudeCode => "/bin/claude".to_owned(),
                ProviderId::Codex => "/bin/codex".to_owned(),
                other => format!("/bin/{}", other.as_str()),
            }))
        }),
        run: Arc::new(move |program, args| {
            // The auth-status call and the `--version` call share one
            // program: route by argv, so a failing auth probe does not
            // masquerade as a failing binary.
            let is_version = args.first().is_some_and(|arg| arg == "--version");
            if !is_version && program.contains("claude") && !program.contains("codex") {
                return claude_auth.clone();
            }
            versions
                .get(&provider_for_program(program))
                .cloned()
                .unwrap_or(RunOutcome::NotFound)
        }),
        codex_server: Arc::new(move |_, _| codex.clone()),
    };
    Service::with_probes(probes)
}

#[test]
fn every_headline_state_renders() {
    let _env = sandbox();
    let mut statuses = HashMap::new();
    statuses.insert(ProviderId::Muse, ProviderStatus::checking(ProviderId::Muse));
    let mut disabled = ProviderStatus::checking(ProviderId::ClaudeCode);
    disabled.enabled = false;
    // Disabled still needs a probe result (or cache) behind it:
    // with nothing known yet the headline is Checking, per the §2
    // precedence.
    disabled.checked_at = Some(1);
    statuses.insert(ProviderId::ClaudeCode, disabled);
    let mut missing = ProviderStatus::checking(ProviderId::Codex);
    missing.installed = Installed::No;
    missing.checked_at = Some(1);
    statuses.insert(ProviderId::Codex, missing);
    assert_eq!(statuses[&ProviderId::Muse].headline_text(), "Checking…");
    assert_eq!(statuses[&ProviderId::ClaudeCode].headline_text(), "Disabled");
    assert_eq!(statuses[&ProviderId::Codex].headline_text(), "Not installed");
}

#[test]
fn cant_run_signed_out_unverified_and_connected_render() {
    let _env = sandbox();
    let mut status = ProviderStatus::checking(ProviderId::Muse);
    status.checked_at = Some(1);
    status.installed = Installed::yes("1.4.0", "/bin/muse");
    status.advisory = Advisory::cant_run("boom", false);
    assert_eq!(status.headline_text(), "Can't run");
    status.advisory = Advisory::None;
    status.auth = Auth::SignedOut;
    assert_eq!(status.headline_text(), "Signed out");
    status.auth = Auth::Unverified;
    assert_eq!(status.headline_text(), "Installed · sign-in not verified");
    status.auth = Auth::SignedIn {
        email: Some("a@x.com".into()),
        plan: Some("Claude Max".into()),
        method: Some("oauth".into()),
        source: None,
    };
    assert_eq!(status.headline_text(), "Connected · a@x.com · Claude Max");
}

#[test]
fn precedence_is_checking_disabled_not_installed_cant_run_signed_out() {
    let _env = sandbox();
    // Disabled beats everything below it, even Can't run + Signed out.
    let mut status = ProviderStatus::checking(ProviderId::Codex);
    status.checked_at = Some(1);
    status.enabled = false;
    status.installed = Installed::No;
    status.advisory = Advisory::cant_run("x", false);
    status.auth = Auth::SignedOut;
    assert_eq!(status.headline(), Headline::Disabled);
    // Not installed beats Can't run.
    status.enabled = true;
    assert_eq!(status.headline(), Headline::NotInstalled);
    // Can't run beats Signed out.
    status.installed = Installed::yes("0.144.6", "/bin/codex");
    assert_eq!(status.headline(), Headline::CantRun);
    // Signed out beats Unverified.
    status.advisory = Advisory::None;
    assert_eq!(status.headline(), Headline::SignedOut);
}

#[test]
fn a_version_timeout_is_cant_run_never_not_installed() {
    let _env = sandbox();
    let mut versions = HashMap::new();
    versions.insert(
        ProviderId::ClaudeCode,
        RunOutcome::Output {
            code: None,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: true,
        },
    );
    let mut service = scripted_service(
        versions,
        RunOutcome::Output {
            code: None,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: true,
        },
        Err("unreachable".into()),
    );
    service.probe_one(ProviderId::ClaudeCode);
    let status = service.status(ProviderId::ClaudeCode);
    assert!(matches!(status.installed, Installed::Yes { .. }), "a timeout must not read Not installed");
    assert_eq!(status.headline(), Headline::CantRun);
    assert_eq!(status.headline_text(), "Couldn't check — Re-check");
}

#[test]
fn a_missing_binary_is_not_installed() {
    let _env = sandbox();
    let probes = Probes {
        resolve: Arc::new(|_| None),
        run: Arc::new(|_, _| panic!("no binary, no run")),
        codex_server: Arc::new(|_, _| Err("unreachable".into())),
    };
    let mut service = Service::with_probes(probes);
    service.probe_one(ProviderId::Codex);
    assert_eq!(service.status(ProviderId::Codex).headline(), Headline::NotInstalled);
}

#[test]
fn a_failing_auth_probe_with_a_running_binary_is_unverified() {
    let _env = sandbox();
    let mut versions = HashMap::new();
    versions.insert(ProviderId::ClaudeCode, ok_version("2.1.276"));
    let mut service = scripted_service(
        versions,
        RunOutcome::Output {
            code: Some(1),
            stdout: String::new(),
            stderr: "auth exploded".into(),
            timed_out: false,
        },
        Err("unreachable".into()),
    );
    service.probe_one(ProviderId::ClaudeCode);
    let status = service.status(ProviderId::ClaudeCode);
    assert_eq!(status.headline(), Headline::Unverified);
    assert_eq!(status.headline_text(), "Installed · sign-in not verified");
}

#[test]
fn a_reprobe_keeps_the_saved_usage_reading() {
    // Review finding: boot restores the cache, then probes; the Claude
    // Code probe reads no usage and used to replace the status whole,
    // wiping the saved reading on every launch.
    let _env = sandbox();
    let mut versions = HashMap::new();
    versions.insert(ProviderId::ClaudeCode, ok_version("2.1.276"));
    let mut service = scripted_service(
        versions,
        RunOutcome::Output {
            code: Some(0),
            stdout: r#"{"loggedIn":true,"authMethod":"oauth","email":"a@x.com","subscriptionType":"max"}"#.into(),
            stderr: String::new(),
            timed_out: false,
        },
        Err("unreachable".into()),
    );
    let saved = UsageSnapshot { unofficial: false,
        provider: "claude-code".into(),
        plan: Some("Max".into()),
        windows: Vec::new(),
        as_of: 1_700_000_000,
    };
    service.statuses.entry(ProviderId::ClaudeCode).or_insert_with(|| ProviderStatus::checking(ProviderId::ClaudeCode)).usage =
        Some(saved.clone());
    service.probe_one(ProviderId::ClaudeCode);
    assert_eq!(service.status(ProviderId::ClaudeCode).usage, Some(saved));
}

/// claude 2.1.276 signed out: exit 1 with `loggedIn: false` on stdout
/// (verified live with an empty CLAUDE_CONFIG_DIR). The JSON decides:
/// Signed out, never "sign-in not verified".
#[test]
fn a_signed_out_claude_reads_signed_out_despite_exit_one() {
    let _env = sandbox();
    let mut versions = HashMap::new();
    versions.insert(ProviderId::ClaudeCode, ok_version("2.1.276"));
    let mut service = scripted_service(
        versions,
        RunOutcome::Output {
            code: Some(1),
            stdout: r#"{"loggedIn":false,"authMethod":"none","apiProvider":"firstParty"}"#.into(),
            stderr: String::new(),
            timed_out: false,
        },
        Err("unreachable".into()),
    );
    service.probe_one(ProviderId::ClaudeCode);
    assert_eq!(service.status(ProviderId::ClaudeCode).headline(), Headline::SignedOut);
}

#[test]
fn claude_max_and_pro_labels_come_from_subscription_type() {
    let _env = sandbox();
    let mut versions = HashMap::new();
    versions.insert(ProviderId::ClaudeCode, ok_version("2.1.276"));
    let mut service = scripted_service(
        versions,
        RunOutcome::Output {
            code: Some(0),
            stdout: r#"{"loggedIn":true,"authMethod":"oauth","email":"a@x.com","subscriptionType":"max"}"#.into(),
            stderr: String::new(),
            timed_out: false,
        },
        Err("unreachable".into()),
    );
    service.probe_one(ProviderId::ClaudeCode);
    assert_eq!(
        service.status(ProviderId::ClaudeCode).headline_text(),
        "Connected · a@x.com · Claude Max"
    );
}

#[test]
fn codex_null_account_with_openai_auth_required_is_signed_out() {
    let _env = sandbox();
    let mut versions = HashMap::new();
    versions.insert(ProviderId::Codex, ok_version("codex-cli 0.144.6"));
    let mut service = scripted_service(
        versions,
        ok_version("x"),
        Ok(provider_codex::probe::CodexProbe::signed_out()),
    );
    service.probe_one(ProviderId::Codex);
    assert_eq!(service.status(ProviderId::Codex).headline(), Headline::SignedOut);
}

#[test]
fn the_real_version_lines_parse_and_old_ones_read_too_old() {
    assert_eq!(version_triplet("2.1.276 (Claude Code)"), Some((2, 1, 276)));
    assert_eq!(version_triplet("codex-cli 0.144.6"), Some((0, 144, 6)));
    assert_eq!(version_triplet("Muse Code 1.4.11 (1.4.11-R6667.1)"), Some((1, 4, 11)));
    assert_eq!(version_triplet("not a version"), None);
    assert_eq!(floor_advisory(ProviderId::ClaudeCode, "2.1.276 (Claude Code)"), Advisory::None);
    assert_eq!(floor_advisory(ProviderId::ClaudeCode, "2.1.300 (Claude Code)"), Advisory::None);
    assert_eq!(
        floor_advisory(ProviderId::ClaudeCode, "2.0.9 (Claude Code)"),
        Advisory::TooOld { need: "2.1.276".into() }
    );
    assert_eq!(
        floor_advisory(ProviderId::Codex, "codex-cli 0.99.0"),
        Advisory::TooOld { need: "0.144.6".into() }
    );
    assert_eq!(
        floor_advisory(ProviderId::Muse, "Muse Code 1.1.0 (1.1.0-R1.1)"),
        Advisory::TooOld { need: "1.2.1".into() }
    );
    // An unreadable version is never called too old.
    assert_eq!(floor_advisory(ProviderId::Codex, "garbage"), Advisory::None);
}

#[test]
fn a_too_old_cli_is_still_usable_and_says_so() {
    let _env = sandbox();
    let mut versions = HashMap::new();
    versions.insert(ProviderId::Codex, ok_version("codex-cli 0.99.0"));
    let mut service = scripted_service(
        versions,
        ok_version("x"),
        Ok(provider_codex::probe::CodexProbe::signed_out()),
    );
    service.probe_one(ProviderId::Codex);
    let status = service.status(ProviderId::Codex);
    assert_eq!(status.advisory, Advisory::TooOld { need: "0.144.6".into() });
    // Advisory only: the headline still follows the login.
    assert_eq!(status.headline(), Headline::SignedOut);
}

#[test]
fn muse_reads_signed_out_when_its_connection_says_so() {
    let _env = sandbox();
    let mut versions = HashMap::new();
    versions.insert(ProviderId::Muse, ok_version("Muse Code 1.4.11 (1.4.11-R6667.1)"));
    let mut service = scripted_service(versions, ok_version("x"), Err("unused".into()));
    // Not read yet: still checking (there is nothing cached to keep).
    service.probe_one(ProviderId::Muse);
    assert_eq!(service.status(ProviderId::Muse).headline(), Headline::Checking);
    // The connection could not say: not verified, never "checking" for ever.
    service.set_muse_auth(MuseAuthRead::Failed);
    service.probe_one(ProviderId::Muse);
    assert_eq!(service.status(ProviderId::Muse).headline(), Headline::Unverified);
    // The connection said "no login": Signed out, not "not verified".
    service.set_muse_auth(None);
    service.probe_one(ProviderId::Muse);
    assert_eq!(service.status(ProviderId::Muse).headline(), Headline::SignedOut);
    service.set_muse_auth(Some(MuseAccount { email: Some("a@x.com".into()), plan: None }));
    service.probe_one(ProviderId::Muse);
    assert_eq!(service.status(ProviderId::Muse).headline(), Headline::Connected);
}

#[test]
fn a_muse_probe_before_the_connection_answers_keeps_the_cached_login() {
    // The boot probe runs before `account/read` lands; it used to replace
    // a cached Connected with "sign-in not verified" + Sign in, the flash
    // every signed-in launch showed (docs/65 §1 case d).
    let _env = sandbox();
    let mut versions = HashMap::new();
    versions.insert(ProviderId::Muse, ok_version("Muse Code 1.4.11 (1.4.11-R6667.1)"));
    let mut service = scripted_service(versions, ok_version("x"), Err("unused".into()));
    service.set_muse_auth(Some(MuseAccount { email: Some("a@x.com".into()), plan: None }));
    service.probe_one(ProviderId::Muse);
    assert_eq!(service.status(ProviderId::Muse).headline(), Headline::Connected);
    service.set_muse_auth(MuseAuthRead::NotRead);
    service.probe_one(ProviderId::Muse);
    assert_eq!(service.status(ProviderId::Muse).headline(), Headline::Connected);
    // A binary that is gone is not kept signed in.
    let mut gone = Service::with_probes(Probes {
        resolve: Arc::new(|_| None),
        run: Arc::new(|_, _| RunOutcome::NotFound),
        codex_server: Arc::new(|_, _| Err("unused".into())),
    });
    gone.put(service.status(ProviderId::Muse));
    gone.probe_one(ProviderId::Muse);
    assert_eq!(gone.status(ProviderId::Muse).headline(), Headline::NotInstalled);
}

/// A signed-in Claude Code with an observable version probe.
fn claude_probe(on_version: impl Fn() + Send + Sync + 'static) -> Probes {
    Probes {
        resolve: Arc::new(|_| Some(PathBuf::from("/bin/claude"))),
        run: Arc::new(move |_, args| {
            if args.first().map(String::as_str) == Some("--version") {
                on_version();
                return RunOutcome::Output {
                    code: Some(0),
                    stdout: "2.1.276 (Claude Code)\n".into(),
                    stderr: String::new(),
                    timed_out: false,
                };
            }
            RunOutcome::Output {
                code: Some(0),
                stdout: r#"{"loggedIn":true,"authMethod":"claude.ai","email":"a@x.com","subscriptionType":"max"}"#.into(),
                stderr: String::new(),
                timed_out: false,
            }
        }),
        codex_server: Arc::new(|_, _| Err("unused".into())),
    }
}

fn slow_claude(on_version: impl Fn() + Send + Sync + 'static) -> Probes {
    claude_probe(move || {
        on_version();
        std::thread::sleep(Duration::from_millis(300));
    })
}

/// Reset the process-wide live service to Checking for every provider.
fn reset_live() {
    let deadline = Instant::now() + Duration::from_secs(10);
    while probes_in_flight() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut live = live_service();
    live.rerun.clear();
    for id in ProviderId::all() {
        live.service.put(ProviderStatus::checking(id));
    }
}

fn wait_for_probes() {
    let deadline = Instant::now() + Duration::from_secs(10);
    std::thread::sleep(Duration::from_millis(20));
    while probes_in_flight() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!probes_in_flight(), "probes settle");
}

#[test]
fn a_queued_probe_keeps_its_in_flight_slot() {
    let _env = sandbox();
    reset_live();
    let mut live = live_service();
    let id = ProviderId::ClaudeCode;
    live.in_flight.insert(id);
    live.rerun.insert(id);

    assert!(live.finish_probe(id), "the refresh requested a rerun");
    let reserved = live.in_flight.contains(&id);
    assert!(!live.finish_probe(id), "no further refresh was requested");
    assert!(!live.in_flight.contains(&id), "the final result releases the slot");
    assert!(reserved, "a queued rerun must never look idle");
}

#[test]
fn a_panicking_provider_probe_releases_its_slot_and_queued_rerun() {
    let _env = sandbox();
    reset_live();
    let id = ProviderId::ClaudeCode;
    {
        let mut live = live_service();
        live.in_flight.insert(id);
        live.rerun.insert(id);
    }
    let probes = claude_probe(|| panic!("test probe panicked"));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| probe_and_publish(id, probes)));
    let (reserved, queued) = {
        let mut live = live_service();
        (live.in_flight.remove(&id), live.rerun.remove(&id))
    };
    assert!(result.is_err(), "the probe did panic");
    assert_eq!((reserved, queued), (false, false), "the panic releases both flags");
    refresh_with(vec![id], claude_probe(|| {}));
    wait_for_probes();
    assert!(matches!(live_service().service.status(id).installed, Installed::Yes { .. }));
}

#[test]
fn refreshes_during_a_probe_coalesce_into_one_rerun() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _env = sandbox();
    reset_live();
    let runs = Arc::new(AtomicUsize::new(0));
    let counted = runs.clone();
    let (started_tx, started_rx) = crossbeam_channel::bounded(1);
    let (release_tx, release_rx) = crossbeam_channel::bounded(1);
    let probes = claude_probe(move || {
        if counted.fetch_add(1, Ordering::SeqCst) == 0 {
            started_tx.send(()).expect("the test waits for the first probe");
            release_rx.recv_timeout(Duration::from_secs(10)).expect("the test releases the first probe");
        }
    });
    refresh_with(vec![ProviderId::ClaudeCode], probes.clone());
    started_rx.recv_timeout(Duration::from_secs(10)).expect("the first probe starts");
    // Three more asks while the first runs: one re-run, not three probes.
    for _ in 0..3 {
        refresh_with(vec![ProviderId::ClaudeCode], probes.clone());
    }
    release_tx.send(()).expect("the first probe is still running");
    wait_for_probes();
    assert_eq!(runs.load(Ordering::SeqCst), 2);
    assert_eq!(live_service().service.status(ProviderId::ClaudeCode).headline(), Headline::Connected);
}

#[test]
fn a_slow_probe_never_overwrites_what_landed_meanwhile() {
    // The Muse flip (docs/65 §1 case d): a refresh started before Muse
    // signed in used to write its whole stale map back, cache included.
    let env = sandbox();
    reset_live();
    refresh_with(vec![ProviderId::ClaudeCode], slow_claude(|| {}));
    std::thread::sleep(Duration::from_millis(50));
    let mut muse = ProviderStatus::checking(ProviderId::Muse);
    muse.installed = Installed::yes("Muse Code 1.4.11", "/bin/muse");
    muse.auth = Auth::SignedIn { email: Some("m@x.com".into()), plan: None, method: None, source: None };
    muse.checked_at = Some(1);
    {
        let mut live = live_service();
        live.service.put(muse.clone());
        publish(&mut live);
    }
    wait_for_probes();
    assert_eq!(live_service().service.status(ProviderId::Muse).headline(), Headline::Connected);
    assert_eq!(live_service().service.status(ProviderId::ClaudeCode).headline(), Headline::Connected);
    // The file follows the live service, not the probe's stale copy.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let cached = read_cache();
        let muse_ok = cached.iter().any(|s| s.provider == ProviderId::Muse && s.headline() == Headline::Connected);
        let claude_ok =
            cached.iter().any(|s| s.provider == ProviderId::ClaudeCode && s.headline() == Headline::Connected);
        if muse_ok && claude_ok {
            break;
        }
        assert!(Instant::now() < deadline, "cache holds both: {cached:?} in {:?}", env.state_dir());
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_setup_watch_rechecks_until_the_install_lands_then_stops() {
    // docs/65 S6: Baaz typed an install; the person runs it; the watch
    // re-probes until the status moves, then stops on its own.
    let _env = sandbox();
    reset_live();
    let mut missing = ProviderStatus::checking(ProviderId::ClaudeCode);
    missing.installed = Installed::No;
    missing.checked_at = Some(1);
    live_service().service.put(missing);
    let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = runs.clone();
    let probes = slow_claude(move || {
        counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    });
    watch_setup_with(ProviderId::ClaudeCode, Duration::from_millis(20), Duration::from_secs(10), probes.clone());
    // A second ask while it runs starts nothing.
    watch_setup_with(ProviderId::ClaudeCode, Duration::from_millis(20), Duration::from_secs(10), probes);
    let deadline = Instant::now() + Duration::from_secs(10);
    while setup_watched(ProviderId::ClaudeCode) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!setup_watched(ProviderId::ClaudeCode), "the watch stopped once the status moved");
    assert_eq!(live_service().service.status(ProviderId::ClaudeCode).headline(), Headline::Connected);
    assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1, "one probe was enough");
}

#[test]
fn a_setup_watch_gives_up_at_its_limit() {
    let _env = sandbox();
    reset_live();
    let mut connected = ProviderStatus::checking(ProviderId::ClaudeCode);
    connected.installed = Installed::yes("2.1.276 (Claude Code)", "/bin/claude");
    connected.auth = Auth::SignedIn { email: Some("a@x.com".into()), plan: Some("Max".into()), method: None, source: None };
    connected.checked_at = Some(1);
    live_service().service.put(connected);
    // The status never moves (already Connected): the limit ends it.
    watch_setup_with(ProviderId::ClaudeCode, Duration::from_millis(20), Duration::from_millis(400), slow_claude(|| {}));
    let deadline = Instant::now() + Duration::from_secs(10);
    while setup_watched(ProviderId::ClaudeCode) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!setup_watched(ProviderId::ClaudeCode));
    wait_for_probes();
}

#[test]
fn a_published_probe_wakes_the_window() {
    let _env = sandbox();
    reset_live();
    let mut wake = status_wake();
    let before = status_generation();
    refresh_with(vec![ProviderId::ClaudeCode], slow_claude(|| {}));
    wait_for_probes();
    assert!(status_generation() > before);
    assert!(wake.try_recv().is_ok(), "the window was woken");
}

#[test]
fn cache_round_trips_every_field() {
    let env = sandbox();
    let mut service = Service::with_probes(Probes::never());
    let mut status = ProviderStatus::checking(ProviderId::Muse);
    status.checked_at = Some(1700000000);
    status.installed = Installed::yes("1.4.0", "/bin/muse");
    status.auth = Auth::SignedIn {
        email: Some("a@x.com".into()),
        plan: Some("Ultra".into()),
        method: Some("account".into()),
        source: None,
    };
    status.set_usage(UsageSnapshot { unofficial: false,
        provider: "muse".into(),
        plan: Some("Ultra".into()),
        windows: vec![UsageWindow {
            label: "weekly".into(),
            used_fraction: 0.02,
            resets_at: Some(1700003600),
        }],
        as_of: 1700000000,
    });
    service.put(status);
    service.save_cache();
    assert!(env.state_dir().join("provider-status.json").is_file());
    let mut reread = Service::with_probes(Probes::never());
    // A fresh service knows nothing until it overlays the cache —
    // that read is what boot does before any probe.
    reread.load_cache();
    let loaded = reread.status(ProviderId::Muse);
    assert_eq!(loaded.installed, Installed::yes("1.4.0", "/bin/muse"));
    assert_eq!(loaded.headline_text(), "Connected · a@x.com · Ultra");
    assert_eq!(loaded.usage.as_ref().unwrap().windows.len(), 1);
}

/// Every way a plan reaches a status, a wire id reads as its name
/// (docs/90 11.1, F-003): the probe, a lane's reading, and a cache an
/// older build wrote.
#[test]
fn a_wire_plan_id_reads_as_its_name_everywhere() {
    let env = sandbox();
    let mut versions = HashMap::new();
    versions.insert(ProviderId::Codex, ok_version("codex-cli 0.172.0"));
    let probe = provider_codex::probe::CodexProbe {
        account: provider_codex::probe::CodexAccount {
            signed_in: true,
            email: Some("a@x.com".into()),
            plan: Some("prolite".into()),
            method: Some("chatgpt".into()),
        },
        plan: Some("prolite".into()),
        windows: Vec::new(),
    };
    let mut service = scripted_service(versions, ok_version("x"), Ok(probe));
    service.probe_one(ProviderId::Codex);
    let plans = |service: &Service| {
        let status = service.status(ProviderId::Codex);
        let Auth::SignedIn { plan, .. } = status.auth else { panic!("signed in") };
        (plan, status.usage.and_then(|usage| usage.plan))
    };
    let named = (Some("Pro Lite".to_owned()), Some("Pro Lite".to_owned()));
    assert_eq!(plans(&service), named);
    let report = provider::UsageReport { unofficial: false, plan: Some("prolite".into()), windows: Vec::new(), observed_at: Some(9) };
    service.record_lane_usage(ProviderId::Codex, &report);
    assert_eq!(plans(&service), named);
    let cache = env.state_dir().join("provider-status.json");
    let old = std::fs::read_to_string(&cache).expect("written").replace("Pro Lite", "prolite");
    assert!(old.contains("prolite"));
    std::fs::write(&cache, old).expect("an older build's cache");
    let mut reread = Service::with_probes(Probes::never());
    reread.load_cache();
    assert_eq!(plans(&reread), named);
}

/// Last launch's failed check is not this launch's answer.
#[test]
fn a_cached_failed_check_boots_as_checking() {
    let _env = sandbox();
    let mut service = Service::with_probes(Probes::never());
    let mut status = ProviderStatus::checking(ProviderId::ClaudeCode);
    status.checked_at = Some(1);
    status.installed = Installed::yes("2.1.276", "/bin/claude");
    status.auth = Auth::Unverified;
    service.put(status);
    service.save_cache();
    assert_eq!(boot_statuses()[&ProviderId::ClaudeCode].headline(), Headline::Checking);
}

#[test]
fn muse_resolves_through_fallbacks_when_path_lacks_it() {
    // The Dock case: `PATH` names almost nothing, but `muse` sits in
    // `~/.local/bin`. The production resolver must still find it —
    // through the injected `resolve` surface the existing tests drive.
    let _lock = crate::store::test_env_lock();
    let old_path = std::env::var_os("PATH");
    let old_home = std::env::var_os("HOME");
    let old_muse = std::env::var_os("BAAZ_MUSE");
    let old_login = std::env::var_os(provider::env_path::LOGIN_PATH_ENV);
    let home = std::env::temp_dir().join(format!(
        "baaz-status-muse-home-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&home);
    let local_bin = home.join(".local/bin");
    std::fs::create_dir_all(&local_bin).expect("temp home");
    let expected = local_bin.join("muse");
    std::fs::write(&expected, b"fake").expect("seed muse");
    std::env::set_var("HOME", &home);
    std::env::set_var("PATH", "/usr/bin:/bin");
    std::env::remove_var("BAAZ_MUSE");
    std::env::set_var(provider::env_path::LOGIN_PATH_ENV, "/usr/bin:/bin");
    // The uncached login PATH: the process-wide one may already hold
    // the real HOME from an earlier test.
    let resolved = ProviderId::Muse.descriptor().resolve(crate::details::path_override(ProviderId::Muse).as_deref(), &provider::env_path::cli_search_uncached());
    match &old_path {
        Some(value) => std::env::set_var("PATH", value),
        None => std::env::remove_var("PATH"),
    }
    match &old_home {
        Some(value) => std::env::set_var("HOME", value),
        None => std::env::remove_var("HOME"),
    }
    match &old_muse {
        Some(value) => std::env::set_var("BAAZ_MUSE", value),
        None => std::env::remove_var("BAAZ_MUSE"),
    }
    match &old_login {
        Some(value) => std::env::set_var(provider::env_path::LOGIN_PATH_ENV, value),
        None => std::env::remove_var(provider::env_path::LOGIN_PATH_ENV),
    }
    let _ = std::fs::remove_dir_all(&home);
    let resolved = resolved.expect("the install directory is searched");
    assert_eq!(resolved.path, expected);
    assert_eq!(resolved.how, provider::env_path::Found::KnownDir);
}

#[test]
fn set_enabled_persists_through_the_cache() {
    let _env = sandbox();
    let mut service = Service::with_probes(Probes::never());
    service.set_enabled(ProviderId::Codex, false);
    assert!(!service.status(ProviderId::Codex).enabled);
    let mut reread = Service::with_probes(Probes::never());
    reread.load_cache();
    assert!(
        !reread.status(ProviderId::Codex).enabled,
        "the switch survives a restart through the cache"
    );
}

#[test]
fn recheck_probes_and_keeps_the_switch_off() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    let _env = sandbox();
    let runs = Arc::new(AtomicUsize::new(0));
    let counted = runs.clone();
    let probes = Probes {
        resolve: Arc::new(|_| Some(PathBuf::from("/bin/muse"))),
        run: Arc::new(move |_, _| {
            counted.fetch_add(1, Ordering::Relaxed);
            ok_version("1.4.0")
        }),
        codex_server: Arc::new(|_, _| Err("unused".into())),
    };
    let mut service = Service::with_probes(probes);
    service.set_muse_auth(Some(MuseAccount {
        email: Some("a@x.com".into()),
        plan: Some("Pro".into()),
    }));
    service.set_enabled(ProviderId::Muse, false);
    service.recheck(ProviderId::Muse);
    assert_eq!(runs.load(Ordering::Relaxed), 1, "re-check probes once");
    assert!(
        !service.status(ProviderId::Muse).enabled,
        "a re-probe never re-enables a disabled provider"
    );
}

#[test]
fn deterministic_mode_touches_nothing_and_reads_the_script() {
    let env = sandbox();
    env.set_deterministic(true);
    let script = r#"[{"provider":"codex","installed":{"Yes":{"version":"0.144.6","path":"/bin/codex"}},"auth":"SignedOut","enabled":true,"advisory":"None","checked_at":1,"usage":null}]"#;
    env.set_var("BAAZ_PROVIDER_STATUS_SCRIPT", script);
    let mut service = Service::with_probes(Probes::panicking());
    service.probe_all();
    assert_eq!(service.status(ProviderId::Codex).headline(), Headline::SignedOut);
    assert!(
        !env.state_dir().join("provider-status.json").exists(),
        "deterministic mode never writes the cache"
    );
}

#[test]
fn lane_readings_land_in_the_single_store_the_cards_render() {
    let _env = sandbox();
    let mut service = Service::with_probes(Probes::never());
    assert!(service.status(ProviderId::Codex).usage.is_none());
    assert!(service.record_lane_usage(
        ProviderId::Codex,
        &provider::UsageReport { unofficial: false,
            plan: Some("prolite".into()),
            windows: vec![provider::UsageWindow {
                label: "Weekly".into(),
                used_fraction: 0.85,
                resets_at: Some(1790588038),
                window_minutes: Some(10080),
            }],
            observed_at: None,
        },
    ));
    let snapshot = service.status(ProviderId::Codex).usage.expect("a reading was stored");
    assert_eq!(snapshot.plan.as_deref(), Some("Pro Lite"));
    assert_eq!(snapshot.windows.len(), 1);
    assert_eq!(snapshot.windows[0].label, "Weekly");
    assert!((snapshot.windows[0].used_fraction - 0.85).abs() < 1e-9);
    // Muse's weekly fraction is the Weekly window under the tier's
    // own plan label.
    assert!(service.record_muse_usage(Some("High Usage".into()), Some(0.02), None, None));
    let muse = service.status(ProviderId::Muse).usage.expect("muse stored");
    assert_eq!(muse.plan.as_deref(), Some("High Usage"));
    assert_eq!(muse.windows.len(), 1);
    assert_eq!(muse.windows[0].label, "Weekly");
}

#[test]
fn refreshed_claude_reading_persists_and_restores_from_cache() {
    // A `rate_limit_event` recording reaches the cache file with its
    // `as_of`: the next launch overlays it and the row shows its age.
    let env = sandbox();
    let before = crate::clock::unix_secs() as i64;
    record_refreshed_usage(
        &[(
            ProviderId::ClaudeCode,
            provider::UsageReport { unofficial: false,
                plan: None,
                windows: vec![provider::UsageWindow {
                    label: "Weekly".into(),
                    used_fraction: 0.42,
                    resets_at: None,
                    window_minutes: Some(10080),
                }],
                observed_at: None,
            },
        )],
        None,
    );
    let after = crate::clock::unix_secs() as i64;
    // The cache write runs off this thread: wait for it, bounded.
    let cache = env.state_dir().join("provider-status.json");
    let mut waited = 0;
    while !cache.is_file() && waited < 100 {
        std::thread::sleep(std::time::Duration::from_millis(50));
        waited += 1;
    }
    assert!(cache.is_file(), "the background write landed the cache");
    let cached: Vec<ProviderStatus> = read_cache();
    let claude =
        cached.iter().find(|status| status.provider == ProviderId::ClaudeCode).expect("cached");
    let usage = claude.usage.as_ref().expect("the reading was persisted");
    assert!((before..=after).contains(&usage.as_of), "the reading carries its landing time");
    assert_eq!(usage.windows.len(), 1);
    assert!((usage.windows[0].used_fraction - 0.42).abs() < 1e-9);
    // What boot does: a fresh service overlays the cache before any
    // probe, so the row renders from the persisted reading.
    let mut reread = Service::with_probes(Probes::never());
    reread.load_cache();
    let restored = reread.status(ProviderId::ClaudeCode).usage.expect("restored");
    assert_eq!(restored.as_of, usage.as_of);
    assert_eq!(restored.windows.len(), 1);
}

#[test]
fn menu_usage_refresh_runs_at_most_once_a_minute() {
    // Against the live throttle: the first menu open refreshes, the
    // second (seconds later) does not. No other test touches the
    // throttle, so the first call here owns the window.
    assert!(note_usage_refresh(), "the first open refreshes");
    assert!(!note_usage_refresh(), "the second open rides the first");
}

#[test]
fn a_turn_reading_is_persisted_and_wins_over_an_older_one() {
    // A reading that arrives with a turn reaches the cache file, and a
    // newer turn reading replaces an older held one: the menu shows
    // the newest reading with its true age.
    let env = sandbox();
    let mut service = Service::with_probes(Probes::never());
    service.put(ProviderStatus {
        provider: ProviderId::ClaudeCode,
        installed: Installed::yes("2.1.276", "/bin/claude"),
        auth: Auth::SignedIn { email: None, plan: None, method: None, source: None },
        enabled: true,
        advisory: Advisory::None,
        checked_at: Some(1_700_000_000),
        usage: Some(UsageSnapshot { unofficial: false,
            provider: "claude-code".into(),
            plan: Some("Max".into()),
            windows: vec![UsageWindow {
                label: "Weekly".into(),
                used_fraction: 0.10,
                resets_at: None,
            }],
            as_of: 1_700_000_000,
        }),
    });
    let before = crate::clock::unix_secs() as i64;
    assert!(service.record_lane_usage(
        ProviderId::ClaudeCode,
        &provider::UsageReport { unofficial: false,
            plan: Some("Max".into()),
            windows: vec![provider::UsageWindow {
                label: "Weekly".into(),
                used_fraction: 0.41,
                resets_at: None,
                window_minutes: Some(10080),
            }],
            observed_at: None,
        },
    ));
    service.save_cache();
    let stored = service.status(ProviderId::ClaudeCode).usage.expect("the turn reading was stored");
    assert!((before..=crate::clock::unix_secs() as i64).contains(&stored.as_of), "the reading carries its landing time");
    assert!((stored.windows[0].used_fraction - 0.41).abs() < 1e-9, "the newer reading wins");
    let cached: Vec<ProviderStatus> = read_cache();
    let claude = cached.iter().find(|status| status.provider == ProviderId::ClaudeCode).expect("cached");
    assert_eq!(claude.usage, Some(stored), "the turn reading survives a restart through the cache");
    let _ = env;
}

#[test]
fn the_usage_throttle_is_per_provider_not_global() {
    // Pure arm, no live state: a fresh refresh of one provider never
    // spends another's window.
    let now = Instant::now();
    let all = ProviderId::all();
    assert_eq!(usage_refresh_due(&HashMap::new(), &all, now), all, "never refreshed counts as due");
    let mut last = HashMap::new();
    last.insert(ProviderId::ClaudeCode, now);
    assert!(usage_refresh_due(&last, &[ProviderId::ClaudeCode], now).is_empty(), "seconds later it rides");
    assert_eq!(
        usage_refresh_due(&last, &[ProviderId::Codex], now),
        vec![ProviderId::Codex],
        "another provider is still due"
    );
    assert_eq!(
        usage_refresh_due(&last, &[ProviderId::ClaudeCode], now + Duration::from_secs(61)),
        vec![ProviderId::ClaudeCode],
        "past the minute it is due again"
    );
}

#[test]
fn menu_open_requests_every_provider_readable_without_a_model_turn() {
    // Three connected providers: all three are requested. Disabled and
    // signed-out providers have nothing to read, so they are not.
    let _env = sandbox();
    let connected = |id| {
        let mut status = ProviderStatus::checking(id);
        status.installed = Installed::yes("1.0", "/bin/x");
        status.auth = Auth::SignedIn { email: None, plan: None, method: None, source: None };
        status.checked_at = Some(1_700_000_000);
        status
    };
    let statuses = vec![connected(ProviderId::Muse), connected(ProviderId::ClaudeCode), connected(ProviderId::Codex)];
    assert_eq!(usage_refresh_targets(&statuses), ProviderId::all());
    let mut disabled = connected(ProviderId::Codex);
    disabled.enabled = false;
    let statuses = vec![connected(ProviderId::Muse), connected(ProviderId::ClaudeCode), disabled];
    assert!(!usage_refresh_targets(&statuses).contains(&ProviderId::Codex), "disabled is omitted");
    let mut signed_out = connected(ProviderId::Codex);
    signed_out.auth = Auth::SignedOut;
    let statuses = vec![connected(ProviderId::Muse), connected(ProviderId::ClaudeCode), signed_out];
    assert!(!usage_refresh_targets(&statuses).contains(&ProviderId::Codex), "signed out has nothing to read");
}

#[test]
fn focus_refresh_is_throttled_to_fifteen_seconds_per_provider() {
    let _env = sandbox();
    let mut service = Service::with_probes(Probes::never());
    let now = Instant::now();
    service.mark_probed(ProviderId::Muse, now);
    assert!(service.due_for_refresh(now).is_empty());
    assert!(service.due_for_refresh(now + Duration::from_secs(14)).is_empty());
    assert_eq!(
        service.due_for_refresh(now + Duration::from_secs(16)),
        vec![ProviderId::Muse]
    );
}

#[test]
fn an_observed_reading_keeps_its_age_and_an_unchanged_one_writes_nothing() {
    // A reading observed at T and persisted later keeps age T — the
    // persisting turn never re-stamps it "just now" — and persisting
    // the same reading again changes nothing (the caller skips its
    // write from the false return).
    let _env = sandbox();
    let mut service = Service::with_probes(Probes::never());
    let report = || provider::UsageReport { unofficial: false,
        plan: None,
        windows: vec![provider::UsageWindow {
            label: "Weekly".into(),
            used_fraction: 0.42,
            resets_at: None,
            window_minutes: Some(10080),
        }],
        observed_at: Some(1_700_000_000),
    };
    assert!(service.record_lane_usage(ProviderId::ClaudeCode, &report()));
    assert_eq!(
        service.status(ProviderId::ClaudeCode).usage.as_ref().expect("stored").as_of,
        1_700_000_000,
        "the reading keeps its observation time"
    );
    assert!(
        !service.record_lane_usage(ProviderId::ClaudeCode, &report()),
        "an unchanged reading reports no change, so no write follows"
    );
    assert_eq!(
        service.status(ProviderId::ClaudeCode).usage.as_ref().expect("stored").as_of,
        1_700_000_000,
        "re-persisting never re-stamps the age"
    );
    // A newer observation of the same values moves the age to it.
    let mut newer = report();
    newer.observed_at = Some(1_700_000_100);
    assert!(service.record_lane_usage(ProviderId::ClaudeCode, &newer));
    assert_eq!(
        service.status(ProviderId::ClaudeCode).usage.as_ref().expect("stored").as_of,
        1_700_000_100
    );
}

#[test]
fn an_empty_muse_read_keeps_the_good_numbers_and_notes_it() {
    // An unavailable/no-numbers Muse read never wipes the last good
    // snapshot: the numbers and their age stand, flagged so the row
    // reads "unavailable now" beside them. A good read clears the
    // flag again.
    let _env = sandbox();
    let mut service = Service::with_probes(Probes::never());
    assert!(service.record_muse_usage(Some("High Usage".into()), Some(0.02), None, Some(1_700_000_000)));
    assert!(!service.muse_unavailable_now());
    assert!(!service.record_muse_usage(Some("High Usage".into()), None, None, Some(1_700_000_100)));
    let held = service.status(ProviderId::Muse).usage.expect("the good snapshot stands");
    assert_eq!(held.windows.len(), 1, "the numbers are kept, not wiped");
    assert!((held.windows[0].used_fraction - 0.02).abs() < 1e-9);
    assert_eq!(held.as_of, 1_700_000_000, "their age is kept too");
    assert!(service.muse_unavailable_now(), "the row is told to say unavailable now");
    assert!(service.record_muse_usage(Some("High Usage".into()), Some(0.03), None, Some(1_700_000_200)));
    assert!(!service.muse_unavailable_now(), "a good read clears the note");
    let fresh = service.status(ProviderId::Muse).usage.expect("the good read lands");
    assert!((fresh.windows[0].used_fraction - 0.03).abs() < 1e-9);
    assert_eq!(fresh.as_of, 1_700_000_200);
}

#[test]
fn a_stuck_refreshing_row_settles_through_the_guard() {
    // A "Refreshing…" mark with a completion that never runs still
    // clears: the guard behind `mark_usage_refreshing` bounds the wait
    // (20 s in production; a short delay proves the mechanism here).
    let _env = sandbox();
    mark_usage_refreshing(&[ProviderId::Codex]);
    assert!(usage_refreshing().contains(&ProviderId::Codex), "the row reads Refreshing…");
    clear_usage_refreshing(&[ProviderId::Codex]);
    assert!(!usage_refreshing().contains(&ProviderId::Codex), "a landed read clears it");
    mark_usage_refreshing(&[ProviderId::Codex]);
    clear_usage_refreshing_after(&[ProviderId::Codex], Duration::from_millis(50));
    let mut waited = 0;
    while usage_refreshing().contains(&ProviderId::Codex) && waited < 100 {
        std::thread::sleep(Duration::from_millis(50));
        waited += 1;
    }
    assert!(
        !usage_refreshing().contains(&ProviderId::Codex),
        "the guard clears a never-completing read"
    );
}

#[test]
fn first_run_needs_no_flag_and_no_stored_sessions_or_projects() {
    let env = sandbox();
    assert!(is_first_run(), "an empty state dir is a first run");
    set_onboarding_completed();
    assert!(!is_first_run(), "the flag ends first run");
    std::fs::remove_file(onboarding_completed_path()).ok();
    let mut stored = crate::projects::Projects::default();
    stored.add(std::path::Path::new("/tmp/nowhere"));
    crate::projects::write(&stored);
    assert!(!is_first_run(), "a stored project ends first run");
    let _ = env;
}

/// docs/71 §3: the failure's raw words show only when they add to the
/// kind's sentence and the stderr well.
#[test]
fn a_failure_never_says_the_same_fact_twice() {
    let sentence = FailureKind::Crashed.sentence("Codex");
    let well: Vec<String> = vec![
        "Error: failed to load config: ~/.config/sample/config.toml".into(),
        "the sample process exited with status 1".into(),
    ];
    // The generic exit is the sentence's own fact: dropped, with or
    // without the seam's prefix, the "before answering" tail, a well.
    for generic in [
        "provider unavailable: the agent process exited before answering",
        "the agent process exited",
        "the agent process exited before answering",
        "the Claude Code process exited before the turn finished; send again to resume the session",
    ] {
        assert_eq!(failure_detail(generic, &sentence, &well), None, "{generic}");
        assert_eq!(failure_detail(generic, &sentence, &[]), None, "{generic} with no well");
    }
    // The child's words after the exit: dropped when the well has them…
    assert_eq!(
        failure_detail("the agent process exited: the sample process exited with status 1", &sentence, &well),
        None
    );
    // …and kept, without the generic part, when it does not.
    assert_eq!(
        failure_detail("the agent process exited: auth.json is unreadable", &sentence, &well).as_deref(),
        Some("auth.json is unreadable")
    );
    // Anything else that adds information stands, without the prefix.
    assert_eq!(
        failure_detail("provider unavailable: timed out after 30s waiting for initialize", &sentence, &well)
            .as_deref(),
        Some("timed out after 30s waiting for initialize")
    );
    // The wire method that failed is the adapter's: the exit under it
    // is still the sentence's own fact (QA 2026-10-30, a first spawn
    // that died: "model/list errored: the agent process exited before
    // answering").
    assert_eq!(
        failure_detail("provider unavailable: model/list errored: the agent process exited before answering", &sentence, &well),
        None
    );
    // A refusal whose reason is the sentence itself says it once.
    assert_eq!(failure_detail("Codex stopped before it could answer.", &sentence, &[]), None);
}

/// docs/71 §3: a failed open's kind comes from the refusal's hint
/// first, then the status, else a crash — and the kind decides the
/// action beside Retry.
#[test]
fn a_launch_failure_is_typed_from_its_hint_then_the_status() {
    let typed = |hint| provider::ProviderError::launch_refusal(hint, "t", "r");
    let id = ProviderId::Codex;
    assert_eq!(FailureKind::classify(id, Some(&typed(provider::RefusalHint::NotInstalled))), FailureKind::NotInstalled);
    assert_eq!(FailureKind::classify(id, Some(&typed(provider::RefusalHint::TooOld))), FailureKind::TooOld);
    assert_eq!(FailureKind::classify(id, Some(&typed(provider::RefusalHint::SignedOut))), FailureKind::SignedOut);
    assert_eq!(
        FailureKind::classify(id, Some(&typed(provider::RefusalHint::HeldElsewhere))),
        FailureKind::Refused(provider::RefusalHint::HeldElsewhere)
    );
    let mut status = ProviderStatus::checking(id);
    assert_eq!(FailureKind::from_status(Some(&status)), FailureKind::Crashed, "nothing known is a crash");
    status.checked_at = Some(1);
    status.installed = Installed::No;
    assert_eq!(FailureKind::from_status(Some(&status)), FailureKind::NotInstalled);
    status.installed = Installed::yes("codex-cli 0.1.0", "/bin/codex");
    status.advisory = Advisory::TooOld { need: "0.144.6".into() };
    assert_eq!(FailureKind::from_status(Some(&status)), FailureKind::TooOld);
    status.advisory = Advisory::None;
    status.auth = Auth::SignedOut;
    assert_eq!(FailureKind::from_status(Some(&status)), FailureKind::SignedOut);
    assert_eq!(FailureKind::from_status(None), FailureKind::Crashed);
    assert_eq!(FailureKind::NotInstalled.action(), Some(FailureAction::Install));
    assert_eq!(FailureKind::SignedOut.action(), Some(FailureAction::SignIn));
    assert_eq!(FailureKind::TooOld.action(), Some(FailureAction::Update));
    assert_eq!(FailureKind::Crashed.action(), None);
    assert!(FailureKind::Crashed.sentence("Codex").starts_with("Codex"));
}

/// docs/90 5.10 (F-126 addendum): an open in a folder that is gone
/// reads as the folder's — not "isn't installed", no Install, no raw
/// spawn line — while one in a folder that is there keeps its kind.
#[test]
fn an_open_in_a_folder_that_is_gone_says_so_not_a_missing_cli() {
    let spawn = provider::ProviderError::launch_refusal(
        provider::RefusalHint::NotInstalled,
        "Claude Code isn't installed",
        "could not spawn claude: No such file or directory (os error 2)",
    );
    let gone = std::env::temp_dir().join(format!("baaz-gone-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&gone);
    let kind = FailureKind::classify_in(ProviderId::ClaudeCode, Some(&spawn), &gone.to_string_lossy());
    assert_eq!(kind, FailureKind::FolderMissing);
    assert_eq!(kind.sentence("Claude Code"), "This session's folder was moved or deleted, so Claude Code can't start in it.");
    assert_eq!(kind.action(), None, "no Install");
    assert_eq!(kind.detail(&spawn.to_string(), &kind.sentence("Claude Code"), &[]), None, "no raw spawn line");
    let there = std::env::temp_dir();
    assert_eq!(FailureKind::classify_in(ProviderId::ClaudeCode, Some(&spawn), &there.to_string_lossy()), FailureKind::NotInstalled);
}

/// A reopen whose stored history is gone (a transcript or rollout no
/// longer on this Mac) says so in a plain sentence, with no raw
/// "no rollout found for thread id …" line under it, and offers no
/// install/sign-in action — Retry and Providers… only (QA 2026-10-30).
#[test]
fn a_missing_history_says_so_plainly() {
    let kind = FailureKind::classify(
        ProviderId::ClaudeCode,
        Some(&provider::ProviderError::launch_refusal(provider::RefusalHint::HistoryMissing, "t", "r")),
    );
    assert_eq!(kind, FailureKind::Refused(provider::RefusalHint::HistoryMissing));
    assert_eq!(
        kind.sentence("Claude Code"),
        "This session's history is not on this Mac any more, so Claude Code can't reopen it."
    );
    assert_eq!(kind.action(), None);
    let sentence = kind.sentence("Codex");
    assert_eq!(
        kind.detail("thread/resume errored: no rollout found for thread id 01a1490e", &sentence, &[]),
        None,
        "the sentence says it; the raw line adds only an id"
    );
    assert_eq!(
        FailureKind::Crashed.detail("timed out after 30s waiting for initialize", &sentence, &[]).as_deref(),
        Some("timed out after 30s waiting for initialize"),
        "other kinds keep their detail"
    );
}
