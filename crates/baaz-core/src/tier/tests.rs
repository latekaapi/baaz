use super::*;

#[test]
fn the_weekly_fraction_feeds_the_footer_meter() {
    let sub = |weekly_pct| Tier::Subscription {
        plan: "High Usage".into(),
        current_pct: None,
        weekly_pct,
        resets: vec![],
        usage_unavailable: false,
    };
    let frac = sub(Some(12)).weekly_fraction().unwrap();
    assert!((frac - 0.12).abs() < 1e-6, "{frac}");
    assert_eq!(sub(None).weekly_fraction(), None);
    assert_eq!(Tier::PayAsYouGo.weekly_fraction(), None);
    assert_eq!(Tier::Unavailable("no".into()).weekly_fraction(), None);
}

#[test]
fn a_subscription_card_yields_the_plan_and_both_percentages() {
    let card = "\u{1b}[2J\u{1b}[1;1H\u{2502} You are currently subscribed to the Muse Code High Usage \
                    plan. \u{2502}\n\u{2502} Current 2% used \u{b7} Resets at 3:00 PM \u{2502}\n\
                    \u{2502} Weekly 7% used \u{b7} Resets Monday \u{2502}\n";
    let Some(Tier::Subscription { plan, current_pct, weekly_pct, resets, usage_unavailable }) =
        parse_card(card)
    else {
        panic!("expected a subscription");
    };
    assert_eq!(plan, "Muse Code High Usage");
    assert_eq!(current_pct, Some(2));
    assert_eq!(weekly_pct, Some(7));
    assert_eq!(
        resets,
        vec![ResetClause::from("Resets at 3:00 PM"), ResetClause::from("Resets Monday")]
    );
    assert!(resets.iter().all(|clause| clause.resets_at_ms.is_none()), "the probe path carries words only");
    assert!(!usage_unavailable);
}

/// The card this machine's `muse` actually draws, flattened. Its wording is
/// not what a reasonable person would guess: the plan's name arrives with
/// the template's own "usage" glued to it, the two windows run together
/// with no separator, and a footer line follows the second reset.
#[test]
fn the_card_this_muse_really_draws_parses() {
    let card = "You are currently subscribed to the Muse Code High Usage usage plan. \
                    Current 0% used \u{b7} Resets at 5:17 PM Weekly 2% used \u{b7} \
                    Resets Sep 14 at 5:30 AM as of 3:27 PM Manage your plan in Account Center";
    let Some(Tier::Subscription { plan, current_pct, weekly_pct, resets, usage_unavailable }) =
        parse_card(card)
    else {
        panic!("expected a subscription");
    };
    assert_eq!(plan, "Muse Code High Usage");
    assert_eq!(current_pct, Some(0));
    assert_eq!(weekly_pct, Some(2));
    assert_eq!(
        resets,
        vec![ResetClause::from("Resets at 5:17 PM"), ResetClause::from("Resets Sep 14 at 5:30 AM")]
    );
    assert!(!usage_unavailable);
}

/// The wording this build reads the card by, pinned (finding
/// `support-11`).
///
/// `parse_card` matches these sentences literally and anything else falls
/// through to `Unavailable`, which only warns — so a `muse` that rewords
/// the card would silently stop reporting the plan. Changing either
/// constant has to fail here first.
#[test]
fn the_cards_wording_is_pinned() {
    assert_eq!(CARD_SUBSCRIBED, "subscribed to the");
    assert_eq!(
        CARD_PAY_AS_YOU_GO,
        [
            "pay-as-you-go",
            "pay as you go",
            "subscriptions aren't currently available",
            "subscriptions are not currently available",
        ]
    );
    assert_eq!(CARD_USAGE_UNAVAILABLE, "usage currently unavailable");
    assert_eq!(CARD_USAGE_UNAVAILABLE, CARD_USAGE_UNAVAILABLE.to_lowercase());
    // Every one of them is lowercase, because the matcher lowercases the
    // card before looking; a capital here would never match.
    for sentence in CARD_PAY_AS_YOU_GO {
        assert_eq!(sentence, sentence.to_lowercase());
        assert_eq!(parse_card(&format!("Some heading. {sentence} today.")), Some(Tier::PayAsYouGo));
    }
    assert!(matches!(
        parse_card(&format!("You are currently {CARD_SUBSCRIBED} Team plan.")),
        Some(Tier::Subscription { .. })
    ));
    assert_eq!(CARD_SUBSCRIBED_UNNAMED, "subscribed to a usage plan");
    assert_eq!(CARD_SUBSCRIBED_UNNAMED, CARD_SUBSCRIBED_UNNAMED.to_lowercase());
}

#[test]
fn an_unnamed_usage_plan_is_a_subscription_under_the_generic_label() {
    // muse 1.4.9's sentence for a plan it does not name.
    let card = "Upgrade You are currently subscribed to a usage plan. Current 3% used · Resets 4pm \
                    Weekly 12% used · Resets Oct 20";
    match parse_card(card) {
        Some(Tier::Subscription { plan, current_pct, weekly_pct, .. }) => {
            assert_eq!(plan, GENERIC_PLAN_LABEL);
            assert_eq!(current_pct, Some(3));
            assert_eq!(weekly_pct, Some(12));
        }
        other => panic!("expected a subscription, got {other:?}"),
    }
    // It is not mistaken for a plan called "a".
    assert_eq!(plan_name("subscribed to a usage plan."), Some(GENERIC_PLAN_LABEL.to_owned()));
}

#[test]
fn a_named_plan_wins_over_the_unnamed_sentence() {
    let card = "You are currently subscribed to a usage plan. \
                    You are currently subscribed to the Muse Code High Usage usage plan.";
    assert_eq!(plan_name(card), Some("Muse Code High Usage".to_owned()));
}

#[test]
fn the_pay_as_you_go_card_muse_1_4_9_draws_parses() {
    // Flattened from a live probe on 2026-10-16.
    let card = "No active subscription — you're on pay-as-you-go. Subscribe in Account Center \
                    (https://accountscenter.meta.com/muse_code/?ep=payg) Voice input ❯";
    assert_eq!(parse_card(card), Some(Tier::PayAsYouGo));
}

#[test]
fn either_pay_as_you_go_wording_is_pay_as_you_go() {
    assert_eq!(parse_card("Sorry — you're on pay-as-you-go."), Some(Tier::PayAsYouGo));
    assert_eq!(
        parse_card("Subscriptions aren't currently available for your account"),
        Some(Tier::PayAsYouGo)
    );
}

#[test]
fn a_card_that_has_not_arrived_is_not_guessed_at() {
    assert_eq!(parse_card(""), None);
    assert_eq!(parse_card("\u{1b}[?25l\u{1b}[2J   Muse   ready"), None);
}

#[test]
fn a_missing_percentage_is_absent_rather_than_borrowed() {
    let Some(Tier::Subscription { current_pct, weekly_pct, .. }) =
        parse_card("You are currently subscribed to the Team plan. Weekly 4% used")
    else {
        panic!("expected a subscription");
    };
    assert_eq!(current_pct, None);
    assert_eq!(weekly_pct, Some(4));
}

/// Owner screenshot 2026-09-16: the status card read "Current usage:
/// unavailable" while the footer meter read 0%. Neither surface
/// misreads muse 1.3.0's card — the probe parses the two windows and
/// the unavailable sentence independently, so one consistent parse
/// carries all three facts: the current window unreported, the sentence
/// present, and a reported weekly zero. The status card names the first
/// two, the meter draws the third. (A stale-cache race between the
/// footer's paint and the card's open could split them the same way;
/// both read `self.tier` on their own frames, so only the card's own
/// bytes — pinned here in `parse_card`'s style, not copied — would close
/// it. Do not "fix" either surface: each reports what it parsed.)
#[test]
fn an_unavailable_current_window_keeps_a_reported_weekly_zero() {
    let card = "You are currently subscribed to the Team plan. \
                    Usage currently unavailable. Weekly 0% used";
    let Some(tier @ Tier::Subscription { current_pct, weekly_pct, usage_unavailable, .. }) =
        parse_card(card)
    else {
        panic!("expected a subscription");
    };
    assert_eq!(current_pct, None);
    assert_eq!(weekly_pct, Some(0));
    assert!(usage_unavailable);
    assert!(tier.status_lines().contains("Current usage: unavailable"));
    assert!(tier.status_lines().contains("Weekly usage: 0% used"));
    assert_eq!(tier.weekly_fraction(), Some(0.0));
}

#[test]
fn the_footer_row_names_the_plan_and_warns_on_anything_else() {
    let plan = Tier::Subscription {
        plan: "Muse Code High Usage".into(),
        current_pct: Some(1),
        weekly_pct: Some(2),
        resets: vec![],
        usage_unavailable: false,
    };
    // D5: the label is the plan's name and nothing else. The weekly
    // percentage belongs to the meter row under it, which reads the same
    // number from `weekly_fraction`; printing it twice said one fact in
    // two places and made the row look like two readings.
    assert_eq!(plan.footer_label(), "High Usage");
    assert_eq!(plan.weekly_fraction(), Some(0.02), "the number moved to the meter, it did not vanish");
    assert!(!plan.is_warning());
    assert_eq!(Tier::PayAsYouGo.footer_label(), "Pay-as-you-go");
    assert!(Tier::PayAsYouGo.is_warning());
    assert_eq!(Tier::Unavailable("no tty".into()).footer_label(), "Plan unknown");
    assert!(Tier::Unavailable("no tty".into()).is_warning());
}

/// A plan with no percentages reads as "—" (still drawing) unless the
/// card said usage is unavailable, in which case `/status` says so
/// plainly instead of a dash that looks like a bug.
#[test]
fn the_status_line_distinguishes_still_drawing_from_the_cards_own_word() {
    let still_drawing = Tier::Subscription {
        plan: "Power Usage".into(),
        current_pct: None,
        weekly_pct: None,
        resets: vec![],
        usage_unavailable: false,
    };
    assert!(still_drawing.status_lines().contains("Current usage: — used"));
    let unavailable = Tier::Subscription {
        plan: "Power Usage".into(),
        current_pct: None,
        weekly_pct: None,
        resets: vec![],
        usage_unavailable: true,
    };
    assert!(unavailable.status_lines().contains("Current usage: unavailable"));
    assert!(unavailable.status_lines().contains("Weekly usage: unavailable"));
    assert!(!unavailable.status_lines().contains("unavailable used"));
    // Naming the plan either way — this is what keeps a known plan from
    // ever reading as the generic "Muse did not say which plan" banner.
    assert!(unavailable.status_lines().contains("Plan: Power Usage"));
}

/// `--print-tier` prints the card's own word, `unavailable`, with no
/// "used" glued onto it — unlike a real percentage or the still-drawing
/// dash, both of which are a measurement and read naturally as "N% used"
/// / "— used".
/// muse 1.4.x writes `subs_active` beside the credential; Baaz reads
/// only that flag, and an early pay-as-you-go card on a login muse marks
/// subscribed never raises the blocking banner (owner, 2026-10-29).
#[test]
fn subs_active_overrides_only_an_early_pay_as_you_go() {
    let auth = r#"{"schema_version":1,"providers":{"meta":{"mechanism":"oauth","subs_active":true}}}"#;
    assert_eq!(subs_active_in(auth), Some(true));
    assert_eq!(subs_active_in(r#"{"providers":{"meta":{"mechanism":"oauth"}}}"#), None);
    assert_eq!(subs_active_in("not json"), None);
    let reconciled = reconcile_with_auth(Tier::PayAsYouGo, Some(true));
    assert!(matches!(&reconciled, Tier::Subscription { plan, .. } if plan == GENERIC_PLAN_LABEL), "{reconciled:?}");
    assert!(complete(&reconciled), "a reconciled subscription is a complete answer");
    assert_eq!(reconcile_with_auth(Tier::PayAsYouGo, Some(false)), Tier::PayAsYouGo);
    assert_eq!(reconcile_with_auth(Tier::PayAsYouGo, None), Tier::PayAsYouGo);
    let named = Tier::Subscription {
        plan: "Muse Code High Usage".into(),
        current_pct: Some(3),
        weekly_pct: Some(5),
        resets: Vec::new(),
        usage_unavailable: false,
    };
    assert_eq!(reconcile_with_auth(named.clone(), Some(false)), named, "the flag never demotes a named plan");
}

#[test]
fn print_tier_field_does_not_append_used_to_unavailable() {
    assert_eq!(print_tier_field(None, true), "unavailable");
    assert_eq!(print_tier_field(None, false), "\u{2014} used");
    assert_eq!(print_tier_field(Some(42), true), "42% used");
    assert_eq!(print_tier_field(Some(0), false), "0% used");
}

/// The probe's own `--workspace` is always run with `--trust-workspace`:
/// without it, muse 1.3.0's trust gate eats the probe's keystrokes and
/// the card never draws (v0.1 prep task 2).
#[test]
fn the_probe_trusts_its_own_scratch_workspace() {
    let command = probe_command(Path::new("/tmp/stand-in"));
    let args: Vec<String> = command.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    assert!(args.contains(&"--trust-workspace".to_owned()), "{args:?}");
    assert!(args.contains(&"--workspace".to_owned()), "{args:?}");
}

#[test]
fn the_probe_spawns_with_a_repaired_path() {
    // A Dock launch cannot run the probe's child on the inherited
    // `PATH`, so the command carries the login-shell `PATH` itself —
    // and no other env var is added here beyond the pre-existing
    // TERM/LINES/COLUMNS.
    let command = probe_command(Path::new("/tmp/stand-in"));
    let path = command
        .get_envs()
        .find(|(key, _)| *key == "PATH")
        .and_then(|(_, value)| value)
        .expect("the probe sets PATH");
    assert!(!path.is_empty(), "PATH is never emptied");
}

#[test]
fn an_explicit_muse_file_wins_as_is() {
    let dir = std::env::temp_dir().join(format!(
        "baaz-tier-muse-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let file = dir.join("muse");
    std::fs::write(&file, b"fake").expect("seed muse");
    assert_eq!(crate::providers::shared_program(crate::providers::ProviderId::shared_child(), &file.to_string_lossy()).unwrap(), file);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn escapes_and_box_drawing_never_reach_the_matcher() {
    assert_eq!(flatten("\u{1b}[31m\u{2502} a \u{2502}\u{1b}[0m\r\n b"), "a b");
    assert_eq!(flatten("\u{1b}]0;title\u{7}x"), "x");
}

#[test]
fn the_pid_file_parses_or_it_is_ignored() {
    assert_eq!(parse_probe_pid("1234\n"), Some(1234));
    assert_eq!(parse_probe_pid("1234"), Some(1234));
    assert_eq!(parse_probe_pid(""), None);
    assert_eq!(parse_probe_pid("nope"), None);
    assert_eq!(parse_probe_pid("12x4"), None);
    // Pid 1 and below are never someone to kill.
    assert_eq!(parse_probe_pid("1"), None);
    assert_eq!(parse_probe_pid("0"), None);
}

#[test]
fn any_orphaned_probe_is_swept_and_nothing_else() {
    let table = "\
            1     0 /sbin/launchd
          32272     1 /Users/me/.local/bin/muse-bin-1.4.4-R5419.1 --workspace /var/folders/h8/T//bz.cQBu/tier-probe --trust-workspace
          32957     1 /Users/me/.local/bin/muse --workspace /Users/me/Library/Application Support/baaz/tier-probe --trust-workspace
          40001  3999 /Users/me/.local/bin/muse-bin-1.4.9-R6297.1 --workspace /tmp/st/tier-probe --trust-workspace
          40002     1 /Users/me/.local/bin/muse-bin-1.4.9-R6297.1 serve
          40003     1 /Users/me/.local/bin/muse-bin-1.4.9-R6297.1 --workspace /Users/me/code/app --trust-workspace
          40004     1 /Users/me/.local/bin/muse-bin-1.4.9-R6297.1 --workspace /Users/me/tier-probe --trust-workspace --yolo
          40005     1 /usr/bin/vim --workspace /tmp/tier-probe --trust-workspace
          40006     1 grep /tier-probe --trust-workspace
          40007     1 /bin/zsh -c ps | grep muse --workspace /x/tier-probe --trust-workspace
        ";
    // The two orphans, in two state directories; never a probe whose Baaz
    // is alive (40001), `muse serve`, the person's own sessions, another
    // program, or a shell line that merely mentions the words.
    assert_eq!(orphaned_probes(table), vec![32272, 32957]);
    let own = format!("{} 1 /bin/muse --workspace /t/tier-probe --trust-workspace", std::process::id());
    assert!(orphaned_probes(&own).is_empty(), "never this process");
}

#[test]
fn only_a_live_probe_is_swept_never_a_pid_alone() {
    let killed = std::cell::RefCell::new(Vec::new());
    let kill = |pid: u32| killed.borrow_mut().push(pid);
    // A pid whose command line is still a probe's is killed.
    sweep_stale_with(Some(4242), &|_| true, &kill);
    assert_eq!(*killed.borrow(), vec![4242]);
    // A recycled pid — same number, some other command line — is not.
    killed.borrow_mut().clear();
    sweep_stale_with(Some(4242), &|_| false, &kill);
    assert!(killed.borrow().is_empty());
    // No pid file at all sweeps nothing.
    sweep_stale_with(None, &|_| true, &kill);
    assert!(killed.borrow().is_empty());
}

/// The verbatim 1.2.1 card, captured and
/// redacted: the plan name still arrives glued to the template's own
/// "usage", and both windows carry percentages — `Current 13%`,
/// `Weekly 36%` in the fixture. The parser takes both, not the first
/// partial draw.
#[test]
fn the_1_2_1_card_parses_with_its_percentages() {
    let card = "Muse Code 1.2.1 Model set to muse-spark-1.3-contributor \
                    /upgrade Show your subscription plan \
                    You are currently subscribed to the Muse Code Power Usage usage plan. \
                    Current 13% used · Resets at 7:14 PM Weekly 36% used · \
                    Resets Sep 14 at 5:30 AM as of 3:29 PM Manage your plan in Account Center";
    let Some(Tier::Subscription { plan, current_pct, weekly_pct, resets, usage_unavailable }) =
        parse_card(card)
    else {
        panic!("expected a subscription");
    };
    assert_eq!(plan, "Muse Code Power Usage");
    assert_eq!(current_pct, Some(13));
    assert_eq!(weekly_pct, Some(36));
    assert_eq!(
        resets,
        vec![ResetClause::from("Resets at 7:14 PM"), ResetClause::from("Resets Sep 14 at 5:30 AM")]
    );
    assert!(!usage_unavailable);
    assert!(complete(&Tier::Subscription {
        plan,
        current_pct,
        weekly_pct,
        resets,
        usage_unavailable,
    }));
}

/// The verbatim 1.3.0 card captured live against this login (v0.1 prep
/// task 2), while its quota sat fully spent (exhausted until
/// 2026-09-21): no percentages at all, on either window — the card says
/// so outright rather than drawing zeroes. Nothing sensitive in it: a
/// plan name and a public account-center URL, same as every other
/// pinned card fixture in this file.
#[test]
fn the_1_3_0_exhausted_card_names_the_plan_with_no_percentages() {
    let card = "You are currently subscribed to the Muse Code Power Usage usage plan. \
                    Usage currently unavailable Manage your plan in Account Center \
                    (https://accountscenter.meta.com/muse_code)";
    let Some(Tier::Subscription { plan, current_pct, weekly_pct, resets, usage_unavailable }) =
        parse_card(card)
    else {
        panic!("expected a subscription");
    };
    assert_eq!(plan, "Muse Code Power Usage");
    assert_eq!(current_pct, None);
    assert_eq!(weekly_pct, None);
    assert!(resets.is_empty());
    assert!(usage_unavailable, "the card's own words, not a still-drawing guess");
    // The missing numbers are the card's final word, not a partial
    // draw: the probe must not spend its whole deadline waiting for
    // percentages that are never coming (a fully-spent quota printed
    // dashes forever under the old rule).
    assert!(complete(&Tier::Subscription { plan, current_pct, weekly_pct, resets, usage_unavailable }));
}

/// A plan sentence on its own parses — and reads as still drawing, not
/// as an answer. 1.2.1 lays the sentence before the usage windows, and
/// accepting the early match is what printed the dashes.
#[test]
fn a_plan_without_its_percentages_is_still_drawing() {
    let partial = parse_card("You are currently subscribed to the Muse Code Power Usage usage plan.")
        .expect("the plan parses early");
    assert!(
        matches!(partial, Tier::Subscription { current_pct: None, weekly_pct: None, .. }),
        "percentages absent, not borrowed: {partial:?}"
    );
    assert!(!complete(&partial), "a plan without percentages is not an answer");
    let full = parse_card(
        "You are currently subscribed to the Muse Code Power Usage usage plan. \
             Current 1% used · Resets soon Weekly 32% used · Resets later",
    )
    .expect("the full card parses");
    assert!(complete(&full));
    assert!(complete(&Tier::PayAsYouGo));
}

/// A lock whose holder died is stolen; one whose holder lives is waited
/// on; garbage is nobody's.
#[test]
fn a_dead_lock_is_stolen_and_a_live_one_waits() {
    let dir = std::env::temp_dir().join(format!("baaz-lock-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let lock = dir.join("probe.lock");
    // A pid that cannot exist holds nothing.
    std::fs::write(&lock, u32::MAX.to_string()).expect("write lock");
    assert!(lock_is_stale(&lock), "a dead holder is stolen");
    // This process holds it: wait.
    std::fs::write(&lock, std::process::id().to_string()).expect("write lock");
    assert!(!lock_is_stale(&lock), "a live holder is waited on");
    // Garbage holds nothing either.
    std::fs::write(&lock, "nope").expect("write lock");
    assert!(lock_is_stale(&lock), "garbage is nobody's");
    // Missing is takeable, which reads as stale.
    std::fs::remove_file(&lock).expect("remove lock");
    assert!(lock_is_stale(&lock), "a missing lock is takeable");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(pid_alive(std::process::id()));
    assert!(!pid_alive(1));
    assert!(!pid_alive(u32::MAX));
}

/// `usage/read` with an observation builds the subscription directly —
/// plan, both percentages and both reset clauses — with the numbers
/// verbatim, including an over-quota weekly above 100. The meter clamps;
/// the status lines print the true number.
#[test]
fn usage_read_some_builds_the_subscription_verbatim() {
    // Through what production runs: the hub's decode of the read, then
    // the admitting arm (`tier_from_report_current`) the app calls — a
    // helper pinned below the arm would keep passing with the arm
    // reverted to `None`. The credential predates the observation.
    let result = serde_json::json!({
        "usage": {
            "observedAtMs": 1_786_000_000_000u64,
            "tier": "Muse Code High Usage",
            "weekly": { "resetsAtMs": 1_786_012_200_000u64, "usedPercent": 137 },
            "window": {
                "resetsAtMs": 1_786_003_020_000u64,
                "usedPercent": 12,
                "windowDurationMins": 300,
            },
        },
    });
    let report = provider_muse::usage::report_from_read(&result).expect("Some(usage) is a reading");
    let tier = tier_from_report_current(&report, Some(1_785_999_000)).expect("Some(usage) is an answer, not a fallback");
    let Tier::Subscription { plan, current_pct, weekly_pct, resets, usage_unavailable } = &tier else {
        panic!("expected a subscription, got {tier:?}");
    };
    assert_eq!(plan, "Muse Code High Usage");
    assert_eq!(*current_pct, Some(12));
    // Over-quota values above 100 are valid and carried verbatim.
    assert_eq!(*weekly_pct, Some(137));
    assert!(!usage_unavailable);
    assert_eq!(resets.len(), 2, "{resets:?}");
    assert!(resets[0].text.starts_with("Resets at "), "{resets:?}");
    assert!(resets[1].text.starts_with("Resets ") && resets[1].text.contains(" at "), "{resets:?}");
    // The meter clamps; the status lines print the true number.
    assert_eq!(tier.weekly_fraction(), Some(1.0));
    assert!(tier.status_lines().contains("Weekly usage: 137% used"), "{}", tier.status_lines());
    assert!(tier.status_lines().contains("Current usage: 12% used"), "{}", tier.status_lines());
}

/// `usage/read` on a cold host answers `{}` — the `usage` key absent,
/// never `null` — and that is "not known yet", not `Unavailable`: it
/// falls through to the pty fallback rather than settling for unknown.
#[test]
fn usage_read_empty_falls_through_to_the_fallback() {
    let cold: serde_json::Value = serde_json::json!({});
    // The reading the hub hands over: nothing observed.
    let report = provider_muse::usage::report_from_read(&cold);
    assert_eq!(report, None);
    // ...so the decision falls through to the card rather than settling
    // for unknown.
    let mtime = 1_786_000_000u64;
    let mut scraped = false;
    let tier = probe_primary_confirmed(
        report.as_ref(),
        Some(mtime),
        mtime + 3600,
        || {
            scraped = true;
            Ok(test_subscription())
        },
        || {},
    )
    .expect("the fallback answers");
    assert!(scraped, "the {{}} case falls through, it is not Unavailable");
    assert_eq!(tier, test_subscription());
}

/// A `usage/changed` notification replaces an already-known tier in place
/// — the footer meter stops being a boot-time snapshot. A malformed frame
/// never clears what was known.
#[test]
fn usage_changed_updates_an_already_known_tier() {
    let known = Tier::Subscription {
        plan: "Muse Code High Usage".into(),
        current_pct: Some(2),
        weekly_pct: Some(2),
        resets: vec!["Resets at 3:00 PM".into()],
        usage_unavailable: false,
    };
    let params = serde_json::json!({
        "observedAtMs": 1_786_000_000_000u64,
        "tier": "Muse Code High Usage",
        "weekly": { "resetsAtMs": 1_786_012_200_000u64, "usedPercent": 9 },
        "window": { "resetsAtMs": 1_786_003_020_000u64, "usedPercent": 4, "windowDurationMins": 300 },
    });
    let mtime = Some(1_785_999_000);
    let updated = provider_muse::usage::report_from_changed(&params)
        .and_then(|report| tier_from_report_current(&report, mtime))
        .expect("a well-formed notification is an answer");
    assert_ne!(updated, known, "the notification moves the tier it found");
    let Tier::Subscription { current_pct, weekly_pct, .. } = &updated else {
        panic!("expected a subscription, got {updated:?}");
    };
    assert_eq!(*current_pct, Some(4));
    assert_eq!(*weekly_pct, Some(9));
    // A frame that does not decode keeps the known tier: the caller only
    // replaces on `Some`.
    for malformed in [serde_json::json!({"tier": 7}), serde_json::json!({})] {
        assert_eq!(provider_muse::usage::report_from_changed(&malformed).and_then(|report| tier_from_report_current(&report, mtime)), None);
    }
}

/// The wire's reset clauses speak the card's register, in local time:
/// `Resets at …` for the window, `Resets <date> at …` for the weekly
/// block, so the two stay apart exactly as the card's two clauses do.
#[test]
fn wire_reset_clauses_follow_the_card() {
    let window = format_reset(1_786_003_020_000, false).expect("a representable stamp formats");
    let weekly = format_reset(1_786_012_200_000, true).expect("a representable stamp formats");
    assert!(window.starts_with("Resets at "), "{window}");
    assert!(weekly.starts_with("Resets ") && weekly.contains(" at "), "{weekly}");
    assert_ne!(window, weekly);
}

/// One `usage/read` result object with a chosen arrival stamp, for
/// driving the decision ([`probe_primary_confirmed`]) without a live
/// connection.
fn test_read(observed_at_ms: u64) -> serde_json::Value {
    serde_json::json!({
        "usage": {
            "observedAtMs": observed_at_ms,
            "tier": "Muse Code High Usage",
            "weekly": { "resetsAtMs": 1_786_012_200_000u64, "usedPercent": 9 },
            "window": {
                "resetsAtMs": 1_786_003_020_000u64,
                "usedPercent": 12,
                "windowDurationMins": 300,
            },
        },
    })
}

/// A fresh observation answers from the wire and the scrape never runs.
///
/// This drives the decision ([`probe_primary_confirmed`]), not the pure
/// builders below it: deleting the primary-oracle path fails here first.
#[test]
fn primary_fresh_observation_answers_without_the_scrape() {
    let mtime = 1_786_000_000u64;
    let read = test_read((mtime + 120) * 1000);
    let mut scraped = false;
    let tier = probe_primary_confirmed(
        provider_muse::usage::report_from_read(&read).as_ref(),
        Some(mtime),
        mtime + 3600,
        || {
            scraped = true;
            Ok(Tier::PayAsYouGo)
        },
        || {},
    )
    .expect("a current observation is an answer, not a fallback");
    assert!(!scraped, "the fallback must not run when the wire answers");
    let Tier::Subscription { plan, current_pct, weekly_pct, .. } = &tier else {
        panic!("expected a subscription, got {tier:?}");
    };
    assert_eq!(plan, "Muse Code High Usage");
    assert_eq!(*current_pct, Some(12));
    assert_eq!(*weekly_pct, Some(9));
}

/// The regression guard: an observation older than the installed
/// credential belongs to a previous login and falls through to the
/// scrape, which stays the only oracle that can say pay-as-you-go.
///
/// The shape of the real incident: a subscription turn observed, then a
/// sign-out and sign-in on pay-as-you-go over the same connection, with
/// the host still serving the previous account's window. Trusting it
/// would hide the blocking banner while every turn bills API rates.
#[test]
fn primary_stale_observation_falls_through_to_the_scrape() {
    let mtime = 1_786_000_000u64;
    let read = test_read((mtime - 60) * 1000);
    let mut scraped = false;
    let tier = probe_primary_confirmed(
        provider_muse::usage::report_from_read(&read).as_ref(),
        Some(mtime),
        mtime + 3600,
        || {
            scraped = true;
            Ok(Tier::PayAsYouGo)
        },
        || {},
    )
    .expect("the fallback answers");
    assert!(scraped, "a previous login's observation must not be trusted");
    assert_eq!(tier, Tier::PayAsYouGo);
}

/// The tie goes to distrust: an observation stamped in the same whole
/// second as the credential falls through, and with no `auth.json` at
/// all nothing is trusted.
#[test]
fn primary_same_second_observation_falls_through() {
    let mtime = 1_786_000_000u64;
    let mut scraped = false;
    let read = test_read(mtime * 1000 + 500);
    let tier = probe_primary_confirmed(
        provider_muse::usage::report_from_read(&read).as_ref(),
        Some(mtime),
        mtime + 3600,
        || {
            scraped = true;
            Ok(Tier::PayAsYouGo)
        },
        || {},
    )
    .expect("the fallback answers");
    assert!(scraped, "same-second is not strictly newer, so it falls through");
    assert_eq!(tier, Tier::PayAsYouGo);
    let mut scraped = false;
    let read = test_read((mtime + 120) * 1000);
    let tier = probe_primary_confirmed(
        provider_muse::usage::report_from_read(&read).as_ref(),
        None,
        mtime + 3600,
        || {
            scraped = true;
            Ok(Tier::PayAsYouGo)
        },
        || {},
    )
    .expect("the fallback answers");
    assert!(scraped, "no credential trusts nothing");
    assert_eq!(tier, Tier::PayAsYouGo);
}

/// No observation (the `{}` cold host) falls through to the scrape.
#[test]
fn primary_no_observation_falls_through_to_the_scrape() {
    let mut scraped = false;
    let tier = probe_primary_confirmed(
        None,
        Some(1_786_000_000),
        1_786_003_600,
        || {
            scraped = true;
            Ok(Tier::PayAsYouGo)
        },
        || {},
    )
    .expect("the fallback answers");
    assert!(scraped, "nothing observed means the scrape decides");
    assert_eq!(tier, Tier::PayAsYouGo);
}

/// A `usage/changed` stamped before the installed credential belongs to a
/// previous login and must not move the tier; a current one still does.
#[test]
fn usage_changed_for_a_stale_credential_does_not_update() {
    let mtime = 1_786_000_000u64;
    let stale = serde_json::json!({
        "observedAtMs": (mtime - 60) * 1000,
        "tier": "Muse Code High Usage",
        "weekly": { "resetsAtMs": 1_786_012_200_000u64, "usedPercent": 9 },
        "window": { "resetsAtMs": 1_786_003_020_000u64, "usedPercent": 4, "windowDurationMins": 300 },
    });
    // Decoding still works; admission is the gate.
    let stale = provider_muse::usage::report_from_changed(&stale).expect("a stale notification still decodes");
    assert!(tier_from_report(&stale).is_some());
    assert_eq!(
        tier_from_report_current(&stale, Some(mtime)),
        None,
        "a previous login's notification must not update the tier"
    );
    let fresh = serde_json::json!({
        "observedAtMs": (mtime + 60) * 1000,
        "tier": "Muse Code High Usage",
        "weekly": { "resetsAtMs": 1_786_012_200_000u64, "usedPercent": 9 },
        "window": { "resetsAtMs": 1_786_003_020_000u64, "usedPercent": 4, "windowDurationMins": 300 },
    });
    let fresh = provider_muse::usage::report_from_changed(&fresh).expect("a fresh notification decodes");
    let updated = tier_from_report_current(&fresh, Some(mtime))
        .expect("a current notification is an answer");
    let Tier::Subscription { current_pct, weekly_pct, .. } = &updated else {
        panic!("expected a subscription, got {updated:?}");
    };
    assert_eq!(*current_pct, Some(4));
    assert_eq!(*weekly_pct, Some(9));
    assert_eq!(tier_from_report_current(&fresh, None), None, "no credential trusts nothing");
}

/// A plan string fit to show names the plan in words. The wire (muse
/// 1.4.0) sends an opaque numeric id in the reading's `tier`
/// instead — observed live as `27681631238169137` — and anything without
/// a letter is such an id, never a name.
#[test]
fn id_shaped_plan_names_are_never_human() {
    assert!(!is_human_plan_name("27681631238169137"));
    assert!(!is_human_plan_name(""));
    assert!(!is_human_plan_name("   "));
    assert!(!is_human_plan_name("123-456"));
    assert!(is_human_plan_name("Power Usage"));
    assert!(is_human_plan_name("Muse Code High Usage"));
    assert_eq!(resolve_plan_name("Power Usage", None), "Power Usage");
    assert_eq!(resolve_plan_name("27681631238169137", Some("Power Usage")), "Power Usage");
    assert_eq!(resolve_plan_name("27681631238169137", None), "Subscription");
    assert_eq!(resolve_plan_name("27681631238169137", Some("123")), "Subscription");
    for (raw, words) in [
        ("prolite", "Pro Lite"),
        ("pro", "Pro"),
        ("plus", "Plus"),
        ("team", "Team"),
        ("self_serve_business_usage_based", "Self Serve Business Usage Based"),
        ("Claude Max", "Claude Max"),
        ("Muse Code High Usage", "Muse Code High Usage"),
        ("27681631238169137", "27681631238169137"),
        ("", ""),
    ] {
        assert_eq!(plan_words(raw), words);
        assert_eq!(plan_words(words), words, "already a name");
    }
}

/// One wire observation with fixed stamps, for driving the builders
/// without a live connection.
fn wire_usage(tier: &str) -> serde_json::Value {
    serde_json::json!({
        "observedAtMs": 1_786_000_000_000u64,
        "tier": tier,
        "weekly": {"resetsAtMs": 1_786_012_200_000u64, "usedPercent": 9},
        "window": {"resetsAtMs": 1_786_003_020_000u64, "usedPercent": 4, "windowDurationMins": 300},
    })
}

/// A numeric wire plan with no previous reading reads as the generic
/// label everywhere — never the raw id — while the reset instants still
/// ride along for the duration rows.
#[test]
fn a_numeric_wire_plan_falls_back_to_the_generic_label() {
    let tier = tier_from_usage(&wire_usage("27681631238169137"));
    let Tier::Subscription { plan, resets, .. } = &tier else {
        panic!("expected a subscription, got {tier:?}");
    };
    assert_eq!(plan, "Subscription");
    assert_eq!(tier.footer_label(), "Subscription");
    assert!(tier.status_lines().contains("Plan: Subscription"), "{}", tier.status_lines());
    assert!(!tier.status_lines().contains("27681631238169137"), "{}", tier.status_lines());
    assert_eq!(resets.len(), 2);
    assert!(resets.iter().all(|clause| clause.resets_at_ms.is_some()), "{resets:?}");
    assert_eq!(resets[0].resets_at_ms, Some(1_786_003_020_000));
    assert_eq!(resets[1].resets_at_ms, Some(1_786_012_200_000));
}

/// A numeric wire reading keeps the last human plan name for this login:
/// first launch read "Power Usage" from the probe, and the usage
/// notification that follows must not switch the menu to the id.
#[test]
fn a_numeric_wire_reading_keeps_the_last_human_plan() {
    let _sandbox = crate::provider_status::TestSandbox::hold();
    let mtime = 1_786_000_000u64;
    let prev = Cached {
        auth_mtime: Some(mtime),
        tier: Some(Tier::Subscription {
            plan: "Muse Code Power Usage".into(),
            current_pct: Some(0),
            weekly_pct: Some(2),
            resets: vec![ResetClause::from("Resets at 5:17 PM")],
            usage_unavailable: false,
        }),
        last_human_plan: Some("Muse Code Power Usage".into()),
        probed_at_secs: Some(mtime),
        kind_confirmed: true,
        ..Default::default()
    };
    crate::store::write_atomic(&cache_path(), &serde_json::to_vec_pretty(&prev).expect("seed"))
        .expect("seed tier.json");
    let params = serde_json::json!({
        "observedAtMs": (mtime + 60) * 1000,
        "tier": "27681631238169137",
        "weekly": { "resetsAtMs": 1_786_012_200_000u64, "usedPercent": 9 },
        "window": { "resetsAtMs": 1_786_003_020_000u64, "usedPercent": 4, "windowDurationMins": 300 },
    });
    let tier = provider_muse::usage::report_from_changed(&params)
        .and_then(|report| tier_from_report_current(&report, Some(mtime)))
        .expect("a current notification is an answer");
    let Tier::Subscription { plan, current_pct, weekly_pct, .. } = &tier else {
        panic!("expected a subscription, got {tier:?}");
    };
    assert_eq!(plan, "Muse Code Power Usage");
    assert_eq!(tier.footer_label(), "Power Usage");
    assert_eq!(*current_pct, Some(4));
    assert_eq!(*weekly_pct, Some(9));
}

/// `remember` persists the last human name alongside the tier and never a
/// numeric id: a numeric wire reading for the same login keeps the probe's
/// name, and with no history at all the file holds the generic label. A
/// failed probe never erases the established name.
#[test]
fn remember_persists_the_last_human_plan_and_never_a_numeric_id() {
    let _sandbox = crate::provider_status::TestSandbox::hold();
    let human = Tier::Subscription {
        plan: "Muse Code Power Usage".into(),
        current_pct: Some(0),
        weekly_pct: Some(2),
        resets: vec![ResetClause::from("Resets at 5:17 PM")],
        usage_unavailable: false,
    };
    let numeric = Tier::Subscription {
        plan: "27681631238169137".into(),
        current_pct: Some(4),
        weekly_pct: Some(9),
        resets: vec![ResetClause::timed("Resets at 5:17 PM".into(), 1_786_003_020_000)],
        usage_unavailable: false,
    };
    remember(&human);
    remember(&numeric);
    let back: Cached = crate::store::read_json(&cache_path());
    assert_eq!(back.auth_mtime, auth_mtime());
    assert_eq!(back.last_human_plan.as_deref(), Some("Muse Code Power Usage"));
    let Tier::Subscription { plan, .. } = back.tier.expect("a tier was remembered") else {
        panic!("expected a subscription");
    };
    assert_eq!(plan, "Muse Code Power Usage");
    // A failed probe keeps the established name.
    remember(&Tier::Unavailable("no tty".into()));
    let back: Cached = crate::store::read_json(&cache_path());
    assert_eq!(back.last_human_plan.as_deref(), Some("Muse Code Power Usage"));
    // No history at all: the generic label, never the id.
    std::fs::remove_file(cache_path()).expect("clear tier.json");
    remember(&numeric);
    let back: Cached = crate::store::read_json(&cache_path());
    assert_eq!(back.last_human_plan, None);
    let Tier::Subscription { plan, .. } = back.tier.expect("a tier was remembered") else {
        panic!("expected a subscription");
    };
    assert_eq!(plan, "Subscription");
}

fn high_usage() -> Tier {
    Tier::Subscription {
        plan: "Muse Code High Usage".into(),
        current_pct: Some(2),
        weekly_pct: Some(2),
        resets: vec![],
        usage_unavailable: false,
    }
}

/// The owner's Baaz, 2026-11-04: a subscribed login, one probe with no
/// verdict, and a banner saying nobody knows the plan. A failure says
/// nothing about the login: the known plan stands and the file is left
/// alone, so the next boot still asks.
#[test]
fn a_probe_with_no_verdict_keeps_what_the_login_is_known_to_be() {
    for answer in [
        Err("the /upgrade card did not answer in time".to_owned()),
        Ok(Tier::Unavailable("the /upgrade card did not give the same answer twice".to_owned())),
    ] {
        let settled = settle_probe(answer, Some(high_usage()));
        assert_eq!(settled.tier, high_usage());
        assert!(settled.unanswered.is_some(), "another probe is owed");
        assert!(!settled.remember, "a failure is not an answer to cache");
    }
    let payg = settle_probe(Err("no card".into()), Some(Tier::PayAsYouGo));
    assert_eq!(payg.tier, Tier::PayAsYouGo, "a billing answer does not fade to unknown");
}

/// Never confirmed: the banner's case, as it always was.
#[test]
fn a_login_never_confirmed_stays_unknown() {
    let settled = settle_probe(Err("no card".into()), None);
    assert_eq!(settled.tier, Tier::Unavailable("no card".into()));
    assert!(settled.unanswered.is_some() && settled.remember);
}

/// A verdict is a verdict: pay-as-you-go lands over a known subscription.
#[test]
fn a_verdict_always_replaces_what_was_known() {
    let payg = settle_probe(Ok(Tier::PayAsYouGo), Some(high_usage()));
    assert_eq!(payg, Settled { tier: Tier::PayAsYouGo, unanswered: None, remember: true });
    let sub = settle_probe(Ok(high_usage()), Some(Tier::PayAsYouGo));
    assert_eq!(sub.tier, high_usage());
    assert_eq!(sub.unanswered, None);
}

/// What counts as knowing, from the file. `kind_confirmed` alone does
/// not: a remembered unknown carried it, which is how the owner's
/// `tier.json` looked while the banner stood.
#[test]
fn known_for_login_reads_the_confirmed_kind_and_nothing_weaker() {
    let confirmed = Cached { tier: Some(high_usage()), kind_confirmed: true, ..Default::default() };
    assert_eq!(known_for_login(&confirmed, None, None), Some(high_usage()));
    assert_eq!(known_for_login(&confirmed, None, Some(true)), Some(high_usage()));
    assert_eq!(known_for_login(&confirmed, None, Some(false)), None, "muse says the subscription lapsed");

    let unconfirmed = Cached { tier: Some(high_usage()), kind_confirmed: false, ..Default::default() };
    assert_eq!(known_for_login(&unconfirmed, None, None), None, "numbers are not a plan kind");

    let unknown = Cached {
        tier: Some(Tier::Unavailable("no card".into())),
        kind_confirmed: true,
        last_human_plan: Some("Muse Code High Usage".into()),
        ..Default::default()
    };
    assert_eq!(known_for_login(&unknown, None, None), None, "a name kept across a pay-as-you-go is no evidence");

    let payg = Cached { tier: Some(Tier::PayAsYouGo), kind_confirmed: true, ..Default::default() };
    assert_eq!(known_for_login(&payg, None, Some(true)), Some(Tier::PayAsYouGo));

    assert_eq!(known_for_login(&Cached::default(), None, None), None);
}

/// The account is what `known_for_login` keys on, not the token.
#[test]
fn another_account_inherits_nothing() {
    let cached = Cached {
        tier: Some(high_usage()),
        kind_confirmed: true,
        login_email: Some("a@example.com".into()),
        ..Default::default()
    };
    assert_eq!(known_for_login(&cached, Some("a@example.com"), None), Some(high_usage()));
    assert_eq!(known_for_login(&cached, Some("b@example.com"), None), None);
    assert_eq!(known_for_login(&cached, None, None), Some(high_usage()), "no address to compare");
    assert_eq!(
        login_email_in(r#"{"providers":{"meta":{"user_email":"a@example.com","subs_active":true}}}"#).as_deref(),
        Some("a@example.com")
    );
}

/// A numeric-id reading under a refreshed token is not confirmed by
/// itself, and it must not erode what was: the routine sequence between
/// the card and the next failed boot probe.
#[test]
fn a_numeric_reading_after_a_token_refresh_keeps_the_confirmed_plan() {
    let _sandbox = crate::provider_status::TestSandbox::hold();
    let taken = crate::clock::wall_secs();
    remember_at(&high_usage(), Some(1_000), taken);
    let numbers = Tier::Subscription {
        plan: "27681631238169137".into(),
        current_pct: Some(9),
        weekly_pct: Some(9),
        resets: vec![],
        usage_unavailable: false,
    };
    remember_with(&numbers, Some(2_000), taken + 60, false);
    let back: Cached = crate::store::read_json(&cache_path());
    assert!(!back.kind_confirmed, "the reading itself confirms nothing");
    assert_eq!(known_for_login(&back, None, None), Some(high_usage()));

    // A pay-as-you-go verdict ends it, though the name stays on file.
    remember_at(&Tier::PayAsYouGo, Some(3_000), taken + 120);
    remember_with(&numbers, Some(4_000), taken + 180, false);
    let back: Cached = crate::store::read_json(&cache_path());
    assert_eq!(back.last_human_plan.as_deref(), Some("Muse Code High Usage"));
    assert_eq!(known_for_login(&back, None, None), None);
}

/// `tier.json` as it stood on the owner's disk reads as known: the
/// fields this change added are absent from it.
#[test]
fn a_file_from_before_the_confirmed_plan_field_reads_as_known() {
    let text = r#"{"authMtime":1,"tier":{"tier":"subscription","plan":"Muse Code High Usage","currentPct":2,"weeklyPct":2,"resets":[],"usageUnavailable":false},"lastHumanPlan":"Muse Code High Usage","probedAtSecs":1,"kindConfirmed":true}"#;
    let cached: Cached = serde_json::from_str(text).expect("the older shape reads");
    assert!(matches!(known_for_login(&cached, Some("a@example.com"), None), Some(Tier::Subscription { .. })));
}

/// A remembered unknown is never served, so a boot re-asks.
#[test]
fn a_remembered_unknown_is_not_an_answer() {
    let _sandbox = crate::provider_status::TestSandbox::hold();
    remember(&Tier::Unavailable("no card".into()));
    assert_eq!(cached(), None);
}

/// Never a loop: the delays are spent, then nothing runs until an
/// occasion, and an occasion is itself rate-limited.
#[test]
fn the_retry_backs_off_and_stops() {
    let mut retry = ProbeRetry::default();
    assert!(!retry.occasion_due(u64::MAX), "nothing owed, nothing due");
    let delays: Vec<_> = (0..6).map(|n| retry.failed(1_000 + n)).collect();
    assert_eq!(
        delays,
        vec![
            Some(Duration::from_secs(60)),
            Some(Duration::from_secs(300)),
            Some(Duration::from_secs(1800)),
            None,
            None,
            None,
        ]
    );
    assert!(!retry.occasion_due(1_005), "the failure just happened");
    assert!(!retry.occasion_due(1_005 + 299));
    assert!(retry.occasion_due(1_005 + 300), "still owed, the next Muse lane may ask");

    assert!(retry.woke(), "a wake starts the backoff over, and a probe is owed");
    assert_eq!(retry.failed(9_000), Some(Duration::from_secs(60)));

    retry.settled();
    assert!(!retry.woke(), "a verdict owes nothing");
    assert!(!retry.occasion_due(u64::MAX));
}

/// `tier.json` as older builds wrote it — string clauses, no
/// `lastHumanPlan`, possibly a numeric plan — still reads, and resolves
/// to words, never an id.
#[test]
fn old_tier_json_without_new_keys_still_reads() {
    let old = r#"{"authMtime":1,"tier":{"tier":"subscription","plan":"Muse Code Power Usage","currentPct":0,"weeklyPct":2,"resets":["Resets at 5:17 PM","Resets Sep 14 at 5:30 AM"],"usageUnavailable":false}}"#;
    let cached: Cached = serde_json::from_str(old).expect("old tier.json deserialises");
    assert_eq!(cached.last_human_plan, None);
    let Tier::Subscription { plan, resets, .. } = cached.tier.expect("a tier") else {
        panic!("expected a subscription");
    };
    assert_eq!(plan, "Muse Code Power Usage");
    assert_eq!(resets.len(), 2);
    assert!(resets.iter().all(|clause| clause.resets_at_ms.is_none()));
    // And a numeric plan from such a file never reaches a surface.
    let old_numeric = r#"{"authMtime":1,"tier":{"tier":"subscription","plan":"27681631238169137","currentPct":0,"weeklyPct":5,"resets":["Resets at 7:57 AM"],"usageUnavailable":false}}"#;
    let cached: Cached = serde_json::from_str(old_numeric).expect("old tier.json deserialises");
    let tier = cached.tier.expect("a tier");
    assert_eq!(tier.footer_label(), "Subscription");
    assert!(!tier.status_lines().contains("27681631238169137"), "{}", tier.status_lines());
}

/// Clauses round-trip through `tier.json`: timed clauses as maps carrying
/// the instant, probe-style clauses as the plain strings older builds
/// wrote — and those strings still read.
#[test]
fn reset_clauses_keep_their_instant_across_tier_json() {
    let clause = ResetClause::timed("Resets at 5:17 PM".into(), 1_786_003_020_000);
    let value = serde_json::to_value(&clause).expect("a timed clause serialises");
    assert_eq!(value, serde_json::json!({"text": "Resets at 5:17 PM", "resetsAtMs": 1_786_003_020_000_i64}));
    let back: ResetClause = serde_json::from_value(value).expect("a timed clause deserialises");
    assert_eq!(back, clause);
    let plain: ResetClause = serde_json::from_str("\"Resets at 5:17 PM\"").expect("a string clause reads");
    assert_eq!(plain, ResetClause::from("Resets at 5:17 PM"));
    assert_eq!(plain.resets_at_ms, None);
    let plain_value = serde_json::to_value(&plain).expect("a plain clause serialises");
    assert_eq!(plain_value, serde_json::Value::String("Resets at 5:17 PM".into()));
}

fn fork_violations(source: &str) -> impl Iterator<Item = usize> + '_ {
    // Split the needle so this test's own source never matches.
    let fork_hook = [".pre", "_exec("].concat();
    source.lines().enumerate().filter_map(move |(number, line)| {
        let code = line.split("//").next().unwrap_or("");
        code.contains(&fork_hook).then_some(number + 1)
    })
}

#[test]
fn the_ratchet_detects_a_planted_fork_hook() {
    let line = ["command.pre", "_exec(initialise);"].concat();
    let source = format!("// {line}\ncommand.spawn();\n{line}");
    assert_eq!(fork_violations(&source).collect::<Vec<_>>(), [3]);
}

/// No Baaz spawn may fork through `Command::pre_exec`: forking this
/// many-threaded process let its children die in libSystem's at-fork
/// handlers before exec (9 Nov). New sessions go through
/// `provider::session_spawn`. Every crate in the workspace is scanned,
/// so the provider crates and their runtime — which the app links and
/// which spawn most of its children — are covered, and so is any crate
/// added later.
#[test]
fn no_spawn_forks_through_pre_exec() {
    fn walk(dir: &Path, hits: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).expect("src dir").flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, hits);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let text = std::fs::read_to_string(&path).expect("source");
                hits.extend(fork_violations(&text).map(|line| format!("{}:{line}", path.display())));
            }
        }
    }
    let mut hits = Vec::new();
    let mut scanned = Vec::new();
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    for entry in std::fs::read_dir(&crates).expect("crates dir").flatten() {
        let src = entry.path().join("src");
        if src.is_dir() {
            walk(&src, &mut hits);
            scanned.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    // The scan must reach what the app links, not only the app itself.
    for krate in [
        "baaz",
        "baaz-core",
        "baaz-browser-core",
        "provider",
        "provider-runtime",
        "provider-muse",
        "provider-claude-code",
        "provider-codex",
        "provider-acp",
        "session-store",
        "transcript-core",
        "mcp-bridge",
    ] {
        assert!(scanned.iter().any(|name| name == krate), "the pre_exec scan missed {krate}: {scanned:?}");
    }
    assert!(hits.is_empty(), "pre_exec forks Baaz: {hits:?}");
}

/// The `Drop` kill path sends SIGKILL: `/bin/sleep` through the same
/// `spawn` the probe uses is gone — reaped, not a zombie — after drop.
/// It never opens the real `muse`.
#[test]
fn dropping_the_pty_sigkills_the_child() {
    let pty = Pty::spawn({
        let mut sleep = std::process::Command::new("/bin/sleep");
        sleep.arg("60");
        sleep
    })
    .expect("spawn /bin/sleep");
    let pid = pty.child.id() as libc::pid_t;
    // Signal 0 checks without killing: the child is alive.
    // SAFETY: `kill` with a pid and signal 0 neither reads nor writes.
    assert_eq!(unsafe { libc::kill(pid, 0) }, 0);
    drop(pty);
    // Gone, not a zombie: the drop SIGKILLed and reaped it.
    assert_ne!(unsafe { libc::kill(pid, 0) }, 0);
}

/// A scripted PTY fallback: `answers` in order, counting calls, so the
/// confirmation loop is driven with explicit timestamps and no live
/// connection, no pseudo-terminal, and no waits.
fn scripted_probe(
    answers: Vec<Result<Tier, String>>,
    calls: &std::cell::Cell<usize>,
) -> impl FnMut() -> Result<Tier, String> + '_ {
    let mut answers = answers.into_iter();
    move || {
        calls.set(calls.get() + 1);
        answers.next().expect("more PTY probes than scripted answers")
    }
}

/// One subscription answer for the confirmation tests.
fn test_subscription() -> Tier {
    Tier::Subscription {
        plan: "Muse Code High Usage".into(),
        current_pct: Some(2),
        weekly_pct: Some(2),
        resets: vec![],
        usage_unavailable: false,
    }
}

/// A one-off pay-as-you-go followed by a subscription resolves to the
/// subscription: the provisional answer is never surfaced and never
/// remembered.
#[test]
fn one_off_payg_then_subscription_resolves_to_subscription() {
    let _sandbox = crate::provider_status::TestSandbox::hold();
    let mtime = 1_786_000_000u64;
    let now = mtime + 3600;
    let calls = std::cell::Cell::new(0);
    let sleeps = std::cell::Cell::new(0);
    let tier = probe_primary_confirmed(
        None,
        Some(mtime),
        now,
        scripted_probe(vec![Ok(Tier::PayAsYouGo), Ok(test_subscription())], &calls),
        || sleeps.set(sleeps.get() + 1),
    )
    .expect("the subscription answers");
    assert!(matches!(tier, Tier::Subscription { .. }), "got {tier:?}");
    assert_eq!(calls.get(), 2, "the provisional answer re-probes once");
    assert_eq!(sleeps.get(), 1, "confirmation probes run apart, on the background path");
    // Remembering the decision persists the subscription, never the
    // provisional pay-as-you-go.
    remember_at(&tier, auth_mtime(), crate::clock::wall_secs());
    let back: Cached = crate::store::read_json(&cache_path());
    assert!(matches!(back.tier, Some(Tier::Subscription { .. })), "got {:?}", back.tier);
}

/// Two consecutive pay-as-you-go answers confirm pay-as-you-go.
#[test]
fn two_consecutive_payg_answers_confirm_payg() {
    let mtime = 1_786_000_000u64;
    let calls = std::cell::Cell::new(0);
    let sleeps = std::cell::Cell::new(0);
    let tier = probe_primary_confirmed(
        None,
        Some(mtime),
        mtime + 3600,
        scripted_probe(vec![Ok(Tier::PayAsYouGo), Ok(Tier::PayAsYouGo)], &calls),
        || sleeps.set(sleeps.get() + 1),
    )
    .expect("two agreeing probes are an answer");
    assert_eq!(tier, Tier::PayAsYouGo);
    assert_eq!(calls.get(), 2, "confirmation costs one re-probe");
    assert_eq!(sleeps.get(), 1);
}

/// A provisional pay-as-you-go whose re-probe fails settles as unknown,
/// never as pay-as-you-go.
#[test]
fn a_failed_reprobe_never_surfaces_payg() {
    let mtime = 1_786_000_000u64;
    let calls = std::cell::Cell::new(0);
    let result = probe_primary_confirmed(
        None,
        Some(mtime),
        mtime + 3600,
        scripted_probe(
            vec![Ok(Tier::PayAsYouGo), Err("the /upgrade card did not answer in time".into())],
            &calls,
        ),
        || {},
    );
    assert!(result.is_err(), "got {result:?}");
    assert_eq!(calls.get(), 2);
}

/// A card answer probed within a minute of a credential refresh is
/// provisional even when it names a subscription; an older credential's
/// subscription is still accepted at once.
#[test]
fn a_just_refreshed_credential_makes_a_subscription_provisional() {
    let mtime = 1_786_000_000u64;
    // Long after the refresh: one probe is the answer.
    let calls = std::cell::Cell::new(0);
    let tier = probe_primary_confirmed(
        None,
        Some(mtime),
        mtime + 3600,
        scripted_probe(vec![Ok(test_subscription())], &calls),
        || panic!("no re-probe past a refresh"),
    )
    .expect("a settled credential's subscription answers at once");
    assert!(matches!(tier, Tier::Subscription { .. }));
    assert_eq!(calls.get(), 1);
    // Seconds after the refresh: the same answer needs one agreeing read.
    let calls = std::cell::Cell::new(0);
    let sleeps = std::cell::Cell::new(0);
    let tier = probe_primary_confirmed(
        None,
        Some(mtime),
        mtime + 10,
        scripted_probe(vec![Ok(test_subscription()), Ok(test_subscription())], &calls),
        || sleeps.set(sleeps.get() + 1),
    )
    .expect("two agreeing probes are an answer");
    assert!(matches!(tier, Tier::Subscription { .. }));
    assert_eq!(calls.get(), 2, "a refresh just happened: re-probe once");
    assert_eq!(sleeps.get(), 1);
    assert!(is_auth_fresh(Some(mtime), mtime + 10));
    assert!(!is_auth_fresh(Some(mtime), mtime + 3600));
    assert!(!is_auth_fresh(None, mtime + 10));
}

/// A remembered `usage_unavailable` expires after about five minutes,
/// and a successful wire read always replaces it with numbers.
#[test]
fn an_unavailable_answer_expires_while_a_wire_read_replaces_it() {
    let _sandbox = crate::provider_status::TestSandbox::hold();
    let mtime = auth_mtime();
    let taken = crate::clock::wall_secs();
    let mut dark = test_subscription();
    let Tier::Subscription { usage_unavailable, current_pct, weekly_pct, .. } = &mut dark else {
        unreachable!();
    };
    *usage_unavailable = true;
    *current_pct = None;
    *weekly_pct = None;
    remember_at(&dark, mtime, taken);
    assert!(
        matches!(cached_at(taken + 240), Some(Tier::Subscription { .. })),
        "a four-minute-old unavailable is still trusted"
    );
    assert_eq!(cached_at(taken + 361), None, "past about five minutes it expires");
    assert!(unavailable_answer_stale(None, taken), "a file from before the stamp reads as stale");
    // ...and the re-read answers from the wire when it can: a current
    // observation builds numbers, replacing the dark card outright.
    // A fixed mtime here (like the pay-as-you-go override test):
    // `auth_mtime` reads the real config dir, which the sandbox does
    // not cover, so only a fixed stamp is a current observation.
    let mtime = 1_786_000_000u64;
    let changed = serde_json::json!({
        "observedAtMs": (mtime + 60) * 1000,
        "tier": "Muse Code High Usage",
        "weekly": { "resetsAtMs": 1_786_012_200_000u64, "usedPercent": 9 },
        "window": {
            "resetsAtMs": 1_786_003_020_000u64,
            "usedPercent": 4,
            "windowDurationMins": 300,
        },
    });
    let tier = provider_muse::usage::report_from_changed(&changed)
        .and_then(|report| tier_from_report_current(&report, Some(mtime)))
        .expect("a current wire read builds");
    let Tier::Subscription { current_pct, weekly_pct, usage_unavailable, .. } = &tier else {
        panic!("expected a subscription, got {tier:?}");
    };
    assert_eq!((*current_pct, *weekly_pct), (Some(4), Some(9)));
    assert!(!*usage_unavailable, "numbers replace the dark card");
}

/// A remembered pay-as-you-go older than ten minutes re-verifies on the
/// next boot; a remembered subscription keeps today's behaviour.
#[test]
fn a_stale_remembered_payg_reverifies_while_a_subscription_stays_trusted() {
    let _sandbox = crate::provider_status::TestSandbox::hold();
    let mtime = auth_mtime();
    let taken = crate::clock::wall_secs();
    remember_at(&Tier::PayAsYouGo, mtime, taken);
    assert_eq!(cached_at(taken + 30), Some(Tier::PayAsYouGo), "a fresh pay-as-you-go is still trusted");
    assert_eq!(cached_at(taken + 601), None, "older than ten minutes: the next boot re-probes");
    assert!(payg_answer_stale(None, taken), "a file from before the stamp reads as stale");
    remember_at(&test_subscription(), mtime, taken);
    assert!(
        matches!(cached_at(taken + 601), Some(Tier::Subscription { .. })),
        "a remembered subscription keeps today's behaviour"
    );
}

/// A current wire observation replaces a remembered pay-as-you-go
/// without any PTY probe — on `usage/read` and on `usage/changed`.
#[test]
fn a_current_wire_observation_overrides_a_remembered_payg_without_probing() {
    let _sandbox = crate::provider_status::TestSandbox::hold();
    // The cache does not satisfy a stale pay-as-you-go in the first
    // place: the next boot re-verifies instead of trusting it.
    remember_at(&Tier::PayAsYouGo, auth_mtime(), crate::clock::wall_secs().saturating_sub(3600));
    assert_eq!(
        cached_at(crate::clock::wall_secs()),
        None,
        "a pay-as-you-go remembered over ten minutes ago re-verifies"
    );
    // ...and the re-verification answers from the wire when it can.
    let mtime = 1_786_000_000u64;
    let read = test_read((mtime + 60) * 1000);
    let calls = std::cell::Cell::new(0);
    let tier = probe_primary_confirmed(
        provider_muse::usage::report_from_read(&read).as_ref(),
        Some(mtime),
        mtime + 3600,
        scripted_probe(vec![Ok(Tier::PayAsYouGo)], &calls),
        || panic!("the wire answers first: no PTY probe runs"),
    )
    .expect("a current observation is an answer");
    assert!(matches!(tier, Tier::Subscription { .. }), "got {tier:?}");
    assert_eq!(calls.get(), 0);
    let changed = serde_json::json!({
        "observedAtMs": (mtime + 60) * 1000,
        "tier": "Muse Code High Usage",
        "weekly": { "resetsAtMs": 1_786_012_200_000u64, "usedPercent": 9 },
        "window": {
            "resetsAtMs": 1_786_003_020_000u64,
            "usedPercent": 4,
            "windowDurationMins": 300,
        },
    });
    assert!(
        provider_muse::usage::report_from_changed(&changed).and_then(|report| tier_from_report_current(&report, Some(mtime))).is_some(),
        "a current usage/changed replaces a remembered pay-as-you-go"
    );
}

/// Remembering pay-as-you-go across a credential refresh keeps the last
/// human plan name instead of writing it away.
#[test]
fn remembering_payg_across_a_refresh_keeps_the_last_human_plan() {
    let _sandbox = crate::provider_status::TestSandbox::hold();
    let mtime = auth_mtime();
    let taken = crate::clock::wall_secs();
    remember_at(&test_subscription(), mtime, taken);
    // A refresh installs a new auth.json: the next remember lands under
    // a different mtime key.
    let refreshed = mtime.map(|m| m.saturating_add(120)).or(Some(taken));
    assert_ne!(refreshed, mtime);
    remember_at(&Tier::PayAsYouGo, refreshed, taken + 120);
    let back: Cached = crate::store::read_json(&cache_path());
    assert_eq!(back.tier, Some(Tier::PayAsYouGo));
    assert_eq!(
        back.last_human_plan.as_deref(),
        Some("Muse Code High Usage"),
        "a pay-as-you-go reading names no plan, so it must not erase the established one"
    );
}

/// B7 review: a deliberate sign-out forgets the plan, so another account
/// signing in next never inherits this one's name.
#[test]
fn sign_out_forgets_the_last_human_plan() {
    let _sandbox = crate::provider_status::TestSandbox::hold();
    remember_at(&test_subscription(), auth_mtime(), crate::clock::wall_secs());
    forget();
    let back: Cached = crate::store::read_json(&cache_path());
    assert_eq!(back.last_human_plan, None);
    assert_eq!(back.tier, None);
}

#[cfg(test)]
mod usage_fraction_tests {
    use super::*;

    #[test]
    fn a_current_window_only_read_still_has_a_usage_fraction() {
        let tier = Tier::Subscription {
            plan: "Power Usage".into(),
            current_pct: Some(40),
            weekly_pct: None,
            resets: Vec::new(),
            usage_unavailable: false,
        };
        assert_eq!(tier.weekly_fraction(), None);
        assert_eq!(tier.usage_fraction(), Some(0.4));
    }
}

/// A numeric-id wire reading (muse 1.4.x) is numbers, not a plan kind:
/// a pay-as-you-go login gets them too (muse 1.4.10 —
/// the card said pay-as-you-go, the first turn's frame flipped the
/// footer to "Subscription"). It refreshes a known subscription and
/// never decides the kind; a reading naming its plan still does.
#[test]
fn a_numeric_wire_reading_never_decides_the_plan_kind() {
    let numeric_wire = wire_usage("27681631238169137");
    let numeric = provider_muse::usage::report_from_changed(&numeric_wire).expect("a numeric reading decodes");
    let named = provider_muse::usage::report_from_changed(&wire_usage("Muse Code High Usage")).expect("a named reading decodes");
    assert!(!report_settles_kind(&numeric, Some(&Tier::PayAsYouGo)), "never over a pay-as-you-go");
    assert!(!report_settles_kind(&numeric, None), "never over an unknown plan");
    assert!(!report_settles_kind(&numeric, Some(&Tier::Unavailable("x".into()))));
    assert!(report_settles_kind(&numeric, Some(&test_subscription())), "it refreshes a known subscription");
    assert!(report_settles_kind(&named, Some(&Tier::PayAsYouGo)), "a named plan still settles the kind");
    let read = provider_muse::usage::report_from_read(&serde_json::json!({"usage": numeric_wire})).expect("the usage/read shape decodes");
    assert!(!report_names_plan(&read), "the usage/read shape too");
}

/// The probe's wire arm answers only for a reading that names its plan:
/// a numeric-id `usage/read` falls through to the card, which is what
/// says pay-as-you-go.
#[test]
fn a_numeric_usage_read_falls_through_to_the_card() {
    let mtime = 1_786_000_000u64;
    let mut read = test_read((mtime + 60) * 1000);
    read["usage"]["tier"] = serde_json::json!("27681631238169137");
    let calls = std::cell::Cell::new(0);
    let tier = probe_primary_confirmed(
        provider_muse::usage::report_from_read(&read).as_ref(),
        Some(mtime),
        mtime + 3600,
        scripted_probe(vec![Ok(Tier::PayAsYouGo), Ok(Tier::PayAsYouGo)], &calls),
        || {},
    );
    assert_eq!(tier, Ok(Tier::PayAsYouGo));
    assert_eq!(calls.get(), 2, "the card answered, confirmed once");
}

/// A subscription remembered from a numeric-id reading alone is not
/// served from the cache: the next boot asks the card. One that a
/// confirmed subscription stands behind keeps being served.
#[test]
fn an_unconfirmed_wire_subscription_is_not_served_from_the_cache() {
    let _sandbox = crate::provider_status::TestSandbox::hold();
    let numeric = tier_from_usage(&wire_usage("27681631238169137"));
    remember_observed(&numeric, false);
    assert_eq!(cached_at(crate::clock::wall_secs()), None, "the card decides the kind on the next boot");
    remember(&test_subscription());
    remember_observed(&numeric, false);
    assert!(
        matches!(cached_at(crate::clock::wall_secs()), Some(Tier::Subscription { .. })),
        "a confirmed subscription's numbers refresh and stay served"
    );
}
