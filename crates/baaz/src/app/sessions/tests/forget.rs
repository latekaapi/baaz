//! One enumerator per way a session leaves: deleting forgets
//! everything Baaz keeps for it, on disk and live; archiving lets go of
//! what only a running session needs and keeps what Undo and a reopen
//! need; a provisional id's rename moves everything to the real id.

use super::*;
use crate::browser::{Owner, TabId};

/// A git repository outside the state folder, with one commit: where a
/// session's checkpoint refs live.
fn repo(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("baaz-forget-repo-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("repo dir");
    for args in [&["init", "-q"][..], &["-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-q", "--allow-empty", "-m", "start"][..]] {
        let status = std::process::Command::new("git").args(args).current_dir(&dir).status().expect("git");
        assert!(status.success(), "git {args:?}");
    }
    dir
}

fn git_refs(dir: &std::path::Path) -> String {
    let out = std::process::Command::new("git").args(["for-each-ref", "--format=%(refname)", "refs/baaz/"]).current_dir(dir).output().expect("git");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Open a scripted Codex session in `workspace`; answers its id.
fn open_codex(vc: &mut gpui::VisualTestContext, baaz: &Entity<Harness>) -> String {
    vc.update(|_, cx| {
        baaz.update(cx, |harness, _| {
            harness.providers = harness.providers.with_opens_of(&scripted_factory());
            mark_muse_up(harness);
        });
    });
    vc.update(|window, cx| {
        baaz.update(cx, |harness, cx| {
            let workspace = harness.workspace(cx);
            harness.open_on_provider(ProviderId::Codex, None, workspace, window, cx);
        });
    });
    vc.run_until_parked();
    vc.update(|_, cx| baaz.read(cx).active.clone().expect("the lane opened").read(cx).rt(cx).session_id.clone())
}

/// One session tab on a page, its page live and registered with the agent
/// tools, the agent's current tab.
fn session_tab(vc: &mut gpui::VisualTestContext, baaz: &Entity<Harness>, id: &str) -> TabId {
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            h.ensure_tabs_loaded(cx);
            let space = h.browser.read(cx).browse_space();
            let tab = h.browser.update(cx, |b, _| b.tabs.open(space, Owner::Session(id.to_owned()), "https://example.com/", None));
            h.browser.update(cx, |b, cx| b.tabs_changed(cx));
            h.ensure_tab_page(id, tab, window, cx);
            h.browser.update(cx, |b, _| b.agent.agent_tabs.insert(id.to_owned(), tab));
            h.terminal_service.page_tools.register_browser(id, h.browser.read(cx).pages.states.get(&tab).cloned().expect("the page"));
            tab
        })
    })
}

/// Every artefact Baaz keeps on disk for `id` of `provider`, planted: its
/// rows in both databases, its files, its memory mark, a checkpoint ref
/// under its row's uuid in `repo`. Answers that ref's name.
fn plant_disk(state: &std::path::Path, provider: &str, id: &str, repo: &std::path::Path) -> String {
    use baaz_core::sent::SentItem;
    let picture = crate::sent::save_picture(id, "png", b"png").expect("a sent picture");
    let attachment = aui_protocol::Attachment {
        name: "a.png".into(),
        kind: aui_protocol::AttachmentKind::Image,
        size_bytes: Some(3),
        meta: None,
        state: aui_protocol::UploadState::Ready,
        path: Some(picture),
        quote_of: None,
    };
    crate::sent::append(provider, id, SentItem { text: "look".into(), attachments: vec![attachment], turn_id: "u-1".into(), ..Default::default() });
    let (key, bare) = (provider.to_owned(), id.to_owned());
    let uuid = crate::db::call(crate::db::path(), move |db| {
        let conn = &db.conn;
        for sql in [
            "INSERT INTO goal(session, state, record, updated_at) VALUES (?1, 'running', json_object('session', ?1), 0)",
            "INSERT INTO branch(session, source, message, created_at) VALUES (?1, 'other-source', 'm', 0)",
            "INSERT INTO branch(session, source, message, created_at) VALUES ('other-branch', ?1, 'm', 0)",
            "INSERT INTO opened(session, opener, created_at) VALUES (?1, 'other-opener', 0)",
            "INSERT INTO opened(session, opener, created_at) VALUES ('other-opened', ?1, 0)",
            "INSERT INTO task(id, lead_session, worker_session, record, created_at, updated_at) VALUES ('t-lead', ?1, 'other-worker', json_object('lead_session', ?1), 0, 0)",
            "INSERT INTO task(id, lead_session, worker_session, record, created_at, updated_at) VALUES ('t-work', 'other-lead', ?1, json_object('worker_session', ?1), 0, 0)",
            "INSERT INTO task_outbox(task_id, effect) VALUES ('t-lead', json_object('to', ?1))",
            "INSERT INTO import_job(id, started_at) SELECT 'job-1', 0 WHERE ?1 IS NOT NULL",
            "INSERT INTO import_item(job_id, ordinal, provider_key, provider_session_id) VALUES ('job-1', 0, 'codex', ?1)",
            "INSERT INTO worktree(id, path, created_by_session) VALUES ('wt-1', '/elsewhere/wt-1', ?1)",
        ] {
            conn.execute(sql, [&bare]).unwrap_or_else(|error| panic!("{sql}: {error}"));
        }
        crate::db::sessions::exact_row(conn, &key, &bare).expect("read").expect("the session's row")
    })
    .expect("the writer answers");
    baaz_core::transcripts::with_store(state, |conn| {
        baaz_core::digest::save(conn, provider, id, "summary", 1, 0).unwrap();
        baaz_core::memory_lint::record_use(conn, &state.join("note.md"), id).unwrap();
        for sql in [
            "INSERT INTO session(provider, session_id, source, turns) VALUES ('codex', ?1, 's', 1)",
            "INSERT INTO turn(provider, session_id, seq, body) VALUES ('codex', ?1, 0, 'words of ' || ?1)",
            "INSERT INTO stopped(provider, session_id, turn_id, body) VALUES ('codex', ?1, 't', 'b')",
            "INSERT INTO sessions_fts(session_id, label, title, first_prompt, body, project, workspace) VALUES (?1, 'l', 't', 'f', 'b', 'p', 'w')",
            "INSERT INTO sessions_tri(session_id, words) VALUES (?1, 'words')",
            "INSERT INTO sessions_state(session_id, fts_rowid, fingerprint) VALUES (?1, 1, 1)",
            "INSERT INTO files_fts(path, session_id, kind, project, workspace) VALUES ('/a.rs', ?1, 'k', 'p', 'w')",
            "INSERT INTO files_seen(path, session_id) VALUES ('/a.rs', ?1)",
        ] {
            conn.execute(sql, [id]).unwrap_or_else(|error| panic!("{sql}: {error}"));
        }
    })
    .expect("the transcript store");
    let mcp = state.join("mcp");
    for path in [
        state.join(format!("handoff/{id}.json")),
        state.join(format!("notes/{id}.txt")),
        mcp.join(format!("{id}.json")),
        mcp.join(format!("{id}-own.json")),
        mcp.join(format!("{id}-added.json")),
        state.join(format!("session-previews/{id}.md")),
    ] {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        std::fs::write(&path, format!("for {id}")).expect("plant");
    }
    assert!(baaz_core::memory::set_mark(state, id, "stamp"));
    let name = baaz_core::checkpoints::turn_ref(&uuid, "turn-1");
    let status = std::process::Command::new("git").args(["update-ref", &name, "HEAD"]).current_dir(repo).status().expect("git");
    assert!(status.success());
    name
}

/// Where `id` is still held live: the service's maps, the token, the
/// browser's tabs and pages, the window's maps.
fn live_holders(harness: &Harness, id: &str, token: &str, cx: &gpui::App) -> Vec<String> {
    let mut held: Vec<String> = harness.terminal_service.holders_of(id).into_iter().map(|map| format!("service {map}")).collect();
    if provider::bridge_token::verify(id, Some(token)) {
        held.push("bridge token".into());
    }
    let browser = harness.browser.read(cx);
    if browser.agent.agent_window.browser_handoffs.values().any(|(target, _, _)| target == id) {
        held.push("handoff target".into());
    }
    let owner = Owner::Session(id.to_owned());
    if !browser.tabs.tabs_of(&owner).is_empty() {
        held.push("tabs".into());
    }
    if browser.tabs.closed.iter().any(|tab| tab.owner == owner) {
        held.push("closed tabs".into());
    }
    if browser.agent.agent_tabs.contains_key(id) {
        held.push("agent_tabs".into());
    }
    let orchestra = &harness.registry.orchestra;
    for (field, present) in [
        ("workers", orchestra.workers.contains_key(id)),
        ("agent_opened", orchestra.agent_opened.contains(id)),
        ("ending", orchestra.ending.contains(id)),
        ("worker_offers", orchestra.worker_offers.contains_key(id)),
    ] {
        if present {
            held.push(field.into());
        }
    }
    if harness.registry.is_parked(id) {
        held.push("registry".into());
    }
    if crate::layout::Layout::get(cx).last_session.as_deref() == Some(id) {
        held.push("last session".into());
    }
    let list = harness.session_list.read(cx);
    if list.worker_leads.iter().any(|(worker, lead)| worker == id || lead == id) {
        held.push("worker lead".into());
    }
    if list.task_marks.all().contains_key(id) {
        held.push("task marks".into());
    }
    if list.provider_sessions.contains_key(id) || list.overrides.contains_key(id) || list.sessions.iter().any(|entry| entry.id == id) {
        held.push("session list".into());
    }
    held
}

/// Everything that names `id` under `state`, but for the one-generation
/// `.json.bak` a JSON store keeps of its previous write (the next write of
/// that store replaces it) and the log (diagnostics, rotated).
fn left_on_disk(state: &std::path::Path, id: &str) -> Vec<String> {
    baaz_core::sessions::holders_of(state, id)
        .into_iter()
        .filter(|place| !place.contains(".json.bak") && !place.contains("/logs/"))
        .collect()
}

/// Deleting a session forgets everything Baaz keeps for it: on disk
/// nothing under the state folder names it, its checkpoint refs are gone,
/// and live its token is refused, its tabs and their pages are gone and
/// the tool service holds nothing for it (nor for the request id it
/// opened under).
#[gpui::test]
fn deleting_a_session_leaves_nothing_keyed_by_its_id(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("forget-everything");
    let _disk = baaz_browser_core::tabs::DiskTabStore::enter();
    let repo = repo("delete");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let id = open_codex(vc, &baaz);
    let (token, alias_token) = (provider::bridge_token::token_for(&id), provider::bridge_token::token_for("req-forget"));
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.session_list.update(cx, |list, _| {
                if let Some(record) = list.provider_sessions.get_mut(&id) {
                    record.workspace = Some(repo.to_string_lossy().into_owned());
                }
            });
            h.persist_provider_sessions(cx);
            h.terminal_service.alias_session("req-forget", &id, cx);
            h.terminal_service.page_tools.set_worker_lead(&id, Some("other-lead"));
            h.session_list.update(cx, |list, cx| {
                list.set_worker_lead("other-worker", &id, cx);
                list.set_task_marks("other-lead", [(id.clone(), crate::sidebar::TaskMark::default())].into(), cx);
            });
            h.registry.orchestra.workers.insert(id.clone(), "t-work".into());
            h.registry.orchestra.agent_opened.insert(id.clone());
            h.registry.orchestra.ending.insert(id.clone());
            h.fold_lead(id.clone(), false, cx);
            h.browser.update(cx, |b, _| b.agent.agent_window.browser_handoffs.insert("chat".into(), (id.clone(), "session".into(), String::new())));
        })
    });
    let tab = session_tab(vc, &baaz, &id);
    crate::download_notes::push(&id, "a download".into());
    let checkpoint = plant_disk(&state.2, "codex", &id, &repo);
    let past = id.clone();
    crate::db::call(crate::db::path(), move |db| {
        db.conn.execute("INSERT INTO task(id, lead_session, worker_session, record, created_at, updated_at)
            VALUES ('other-task', 'other-lead', 'current-worker', json_object('past_workers', json_array('earlier-worker', ?1)), 0, 0)", [&past]).unwrap();
    });
    crate::db::flush();
    assert!(!left_on_disk(&state.2, &id).is_empty(), "planted");
    let planted = vc.update(|_, cx| live_holders(baaz.read(cx), &id, &token, cx));
    assert!(planted.len() >= 4 && planted.iter().any(|held| held == "task marks"), "planted live: {planted:?}");
    assert!(vc.update(|_, cx| crate::layout::Layout::get(cx).folded_leads.contains(&id)), "planted: its fold");

    vc.update(|_, cx| baaz.update(cx, |h, cx| h.delete_provider_session(&id, cx)));
    vc.run_until_parked();
    crate::db::flush();
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.browser.update(cx, |b, _| b.flush_tabs_save())));
    crate::sessions::flush();
    crate::provider_sessions::flush();

    let tab_backup = crate::store::backup_path(&baaz_browser_core::tabs::path());
    if let Ok(bytes) = std::fs::read(tab_backup) {
        assert!(!String::from_utf8_lossy(&bytes).contains(&id), "recovery cannot bring back its tabs");
    }
    let live = vc.update(|_, cx| live_holders(baaz.read(cx), &id, &token, cx));
    assert_eq!(left_on_disk(&state.2, &id), Vec::<String>::new(), "nothing under the state folder names it (live holders: {live:?})");
    assert!(!git_refs(&repo).contains(&checkpoint), "its checkpoint refs left the repository");
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert_eq!(live_holders(h, &id, &token, cx), Vec::<String>::new(), "nothing live holds it");
        let layout = crate::layout::Layout::get(cx);
        assert!(!layout.folded_leads.iter().chain(&layout.opened_leads).any(|one| *one == id), "no fold is kept for it");
        assert!(!provider::bridge_token::verify("req-forget", Some(&alias_token)), "nor the request id it opened under");
        assert_eq!(h.terminal_service.holders_of("req-forget"), Vec::<&str>::new());
        assert!(!h.browser.read(cx).pages.states.contains_key(&tab), "its page is gone");
        assert!(h.browse_session_groups(cx).iter().all(|(session, _, _)| *session != id), "no task folder in Browse");
    });
    assert!(crate::download_notes::take(&id).is_empty(), "no download note waits for it");
    let _ = std::fs::remove_dir_all(&repo);
    restore_state(state);
}

/// Archiving keeps what Undo and a reopen need and lets go of what only a
/// running session holds: while archived its token is refused, the service
/// holds nothing for it and Browse shows no task folder for it, but its
/// tabs, rows, pictures and checkpoint refs stay; Undo brings the task
/// folder back, and reopening it trusts it again.
#[gpui::test]
fn archive_then_undo_brings_back_its_tabs_and_its_token(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("forget-archive");
    let repo = repo("archive");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let id = open_codex(vc, &baaz);
    vc.update(|_, cx| baaz.read(cx).session_list.clone().update(cx, |list, _| list.provider_sessions.get_mut(&id).unwrap().turns = 1));
    let token = provider::bridge_token::token_for(&id);
    let tab = session_tab(vc, &baaz, &id);
    let checkpoint = plant_disk(&state.2, "codex", &id, &repo);
    crate::db::flush();
    let shown = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.read(cx).browse_session_groups(cx).iter().any(|(session, _, _)| *session == id));
    assert!(shown(vc), "a task folder in Browse");

    vc.update(|window, cx| baaz.update(cx, |h, cx| h.archive_session(id.clone(), Some(window), cx)));
    vc.run_until_parked();
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert!(!provider::bridge_token::verify(&id, Some(&token)), "an archived session's token is refused");
        assert_eq!(h.terminal_service.holders_of(&id), Vec::<&str>::new(), "the service holds nothing for it");
        assert!(!h.browser.read(cx).pages.states.contains_key(&tab), "its page is let go");
        assert_eq!(h.browser.read(cx).tabs.tabs_of(&Owner::Session(id.clone())).len(), 1, "its tab is kept for Undo");
    });
    assert!(!shown(vc), "no task folder while it is archived");
    for kept in [format!("sent/{id}"), format!("handoff/{id}.json"), format!("notes/{id}.txt")] {
        assert!(state.2.join(&kept).exists(), "{kept} is kept for Undo");
    }
    for gone in [format!("mcp/{id}-own.json"), format!("mcp/{id}.json"), format!("session-previews/{id}.md")] {
        assert!(!state.2.join(&gone).exists(), "{gone} goes: rewritten when it runs again");
    }
    assert!(git_refs(&repo).contains(&checkpoint), "its checkpoint refs stay");

    vc.update(|_, cx| baaz.update(cx, |h, cx| h.undo_newest(cx)));
    vc.run_until_parked();
    assert!(shown(vc), "Undo brings its task folder back");
    // Observe the new child's environment at the resume request itself.
    let dir = state.2.clone();
    let child = dir.join("stand-in-server");
    std::fs::write(&child, r#"#!/usr/bin/env python3
import json, os, pathlib, sys
if "--version" in sys.argv:
    print("codex-cli 0.200.0")
    sys.exit(0)
for line in sys.stdin:
    frame = json.loads(line)
    if "id" not in frame or "method" not in frame:
        continue
    answer = {}
    if frame["method"] == "thread/resume":
        sid = frame["params"]["threadId"]
        pathlib.Path(__file__).with_suffix(".seen").write_text(os.environ.get("BAAZ_BRIDGE_TOKEN", ""))
        answer = {"thread": {"id": sid, "sessionId": sid, "turns": []}, "model": "scripted"}
    print(json.dumps({"id": frame["id"], "result": answer}), flush=True)
"#).unwrap();
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&child, std::fs::Permissions::from_mode(0o700)).unwrap();
    vc.update(|window, cx| baaz.update(cx, |h, cx| {
        let socket = h.terminal_service.socket_path().to_owned();
        h.providers = h.providers.with_test_open(move |_| {
            use provider::ProviderAdapter as _;
            let mut adapter = provider_codex::CodexAdapter::new(child.to_str().unwrap()).with_home(dir.join("owner"));
            adapter.set_state_dir(dir.clone());
            adapter.set_use_own_mcp(true);
            adapter.set_terminal_relay(provider_codex::TerminalRelay { bridge: dir.join("scripted-bridge"), socket: socket.clone() });
            adapter.connect(&crate::conn::connect_info())?;
            Ok(provider::Provider::new(adapter))
        });
        h.resume(id.clone(), window, cx);
    }));
    vc.run_until_parked();
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert!(h.terminal_service.session_root(&id).is_some(), "reopened, it is trusted again");
        assert!(!provider::bridge_token::verify(&id, Some(&token)), "under a fresh token, never the revoked one");
        let fresh = std::fs::read_to_string(state.2.join("stand-in-server.seen")).expect("the new child received thread/resume");
        assert!(provider::bridge_token::verify(&id, Some(&fresh)), "the resumed child's own token is accepted");
        assert_eq!(h.browser.read(cx).tabs.tabs_of(&Owner::Session(id.clone())).len(), 1, "its tab is back");
    });
    let _ = std::fs::remove_dir_all(&repo);
    restore_state(state);
}

#[gpui::test]
fn a_worker_can_read_its_leads_page_after_archive_and_undo(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("archived-lead");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let lead = open_codex(vc, &baaz);
    let tab = session_tab(vc, &baaz, &lead);
    vc.update(|window, cx| baaz.update(cx, |h, cx| {
        h.terminal_service.page_tools.set_worker_lead("worker", Some(&lead));
        h.session_list.update(cx, |list, cx| list.set_worker_lead("worker", &lead, cx));
        h.archive_session(lead.clone(), Some(window), cx);
    }));
    vc.run_until_parked();
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.undo_newest(cx)));
    vc.update(|window, cx| baaz.update(cx, |h, cx| {
        h.resume(lead.clone(), window, cx);
    }));
    vc.run_until_parked();
    vc.update(|window, cx| baaz.update(cx, |h, cx| {
        let page = h.ensure_tab_page(&lead, tab, window, cx);
        let borrowed = h.terminal_service.page_tools.page_for("worker", None).unwrap().expect("the worker can read its lead's page");
        assert_eq!(borrowed, page);
        assert_eq!(borrowed.read(cx).url().as_ref(), "https://example.com/");
    }));
    restore_state(state);
}

#[gpui::test]
fn reopened_muse_accepts_the_token_its_loaded_bridge_received(cx: &mut gpui::TestAppContext) {
    use provider::ProviderAdapter as _;
    use std::io::{BufRead as _, Write as _};
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("archive-muse-relay");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let log = state.2.join("requests.log");
    let (id, socket) = vc.update(|window, cx| baaz.update(cx, |h, cx| {
        let socket = h.terminal_service.socket_path().to_owned();
        let hub = starting_client_with_relay(&state.2, &state.2, &log, None, Some(&socket));
        hub.lane().connect(&crate::conn::connect_info()).expect("scripted handshake");
        h.providers.install_test_hub(hub);
        adopt_for_muse(h, &state.2, cx);
        h.new_session(window, cx);
        (h.active.as_ref().unwrap().read(cx).rt(cx).session_id.clone(), socket)
    }));
    vc.run_until_parked();
    let request = |method: &str| std::fs::read_to_string(&log).unwrap().lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|frame| frame["method"] == method && frame["params"]["sessionId"] == id)
        .expect("the scripted child received the session request");
    vc.update(|_, cx| baaz.read(cx).session_list.clone().update(cx, |list, _| list.provider_sessions.get_mut(&id).unwrap().turns = 1));
    let started = request("session/start");
    let token = started.pointer("/params/config/mcpServers/baaz/env/BAAZ_BRIDGE_TOKEN").unwrap().as_str().unwrap();
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.archive_session(id.clone(), Some(window), cx)));
    vc.run_until_parked();
    vc.update(|_, cx| assert!(baaz.read(cx).terminal_service.session_root(&id).is_none()));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.undo_newest(cx)));
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.resume(id.clone(), window, cx)));
    vc.run_until_parked();
    request("session/resume");
    // Drive the socket pump on the test scheduler's thread. Its normal wake
    // arrives from the socket thread, which the deterministic executor rejects.
    vc.update(|_, cx| baaz.update(cx, |h, _| h.tasks.clear()));
    vc.run_until_parked();
    let mut stream = std::os::unix::net::UnixStream::connect(socket).expect("test socket");
    stream.set_read_timeout(Some(std::time::Duration::from_millis(10))).unwrap();
    writeln!(stream, "{}", serde_json::json!({"id":1,"session":id,"token":token,"tool":"terminal_list","params":{}})).unwrap();
    let mut reader = std::io::BufReader::new(stream);
    let mut response = String::new();
    for _ in 0..100 {
        vc.update(|_, cx| {
            baaz.update(cx, |h, cx| h.drain_agent_tools(cx));
        });
        match reader.read_line(&mut response) {
            Ok(_) => break,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => {}
            Err(e) => panic!("scripted bridge: {e}"),
        }
    }
    let reply: serde_json::Value = serde_json::from_str(&response).expect("tool reply");
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(reply["result"]["tabs"].is_array());
    restore_state(state);
}

#[gpui::test]
fn forgetting_a_draft_with_no_record_finds_its_provider_rows(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("provisional-forget");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let id = "provisional-without-record";
    crate::sent::append("codex", id, baaz_core::sent::SentItem { text: "words".into(), turn_id: "u".into(), ..Default::default() });
    crate::db::flush();
    baaz_core::transcripts::with_store(&state.2, |conn| baaz_core::transcripts::write_from(conn, "codex", id, "source", &[], 0)).unwrap().unwrap();
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.forget_sessions(&[id.into()], crate::app::list::Leave::Delete, cx)));
    vc.run_until_parked();
    assert_eq!(left_on_disk(&state.2, id), Vec::<String>::new());
    restore_state(state);
}

#[gpui::test]
fn deleting_before_loading_tabs_removes_the_sessions_pages(cx: &mut gpui::TestAppContext) {
    deleted_tab_store(cx, false);
}

#[gpui::test]
fn deleting_with_only_closed_tabs_updates_the_store_and_backup(cx: &mut gpui::TestAppContext) {
    deleted_tab_store(cx, true);
}

fn deleted_tab_store(cx: &mut gpui::TestAppContext, closed: bool) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("delete-tab-store");
    let _disk = baaz_browser_core::tabs::DiskTabStore::enter();
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let owner = Owner::Session("forgotten-page".into());
    let mut tabs = baaz_browser_core::tabs::Tabs::default();
    tabs.ensure_spaces();
    tabs.open(None, Owner::Person, "https://kept.example/", None);
    let id = tabs.open(None, owner.clone(), "https://removed.example/", None);
    if closed { tabs.close(id); }
    baaz_browser_core::tabs::write(&tabs);
    vc.update(|_, cx| baaz.update(cx, |h, cx| {
        assert!(!h.browser.read(cx).tabs_loaded);
        if closed { h.ensure_tabs_loaded(cx); }
        h.forget_sessions(&["forgotten-page".into()], crate::app::list::Leave::Delete, cx);
    }));
    vc.run_until_parked();
    baaz_browser_core::tabs::flush();
    let check = || {
        let saved = baaz_browser_core::tabs::load();
        assert!(saved.tabs_of(&owner).is_empty() && !saved.closed.iter().any(|t| t.owner == owner));
        assert_eq!(saved.tabs_of(&Owner::Person)[0].url, "https://kept.example/");
    };
    check();
    std::fs::write(baaz_browser_core::tabs::path(), "{broken").unwrap();
    check();
    restore_state(state);
}

/// A provisional id's rename moves everything Baaz keeps for it: nothing
/// is left under the provisional id, on disk or live, and everything is
/// under the real one — the pictures sent while opening with their paths,
/// the tabs (saved, not only moved), the agent's tab, the rows.
#[gpui::test]
fn a_renamed_session_leaves_nothing_under_its_provisional_id(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("forget-rekey");
    let _disk = baaz_browser_core::tabs::DiskTabStore::enter();
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let (old, new) = ("req-rekey-1", "thread-rekey-9");
    let tab = session_tab(vc, &baaz, old);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.browser.update(cx, |b, _| b.flush_tabs_save())));
    vc.update(|_, cx| baaz.read(cx).browser.clone().update(cx, |b, _| b.agent.agent_window.browser_handoffs.insert("chat".into(), (old.into(), "session".into(), String::new()))));
    crate::download_notes::push(old, "a download".into());
    let picture = crate::sent::save_picture(old, "png", b"png").expect("a picture");
    let attachment = aui_protocol::Attachment {
        name: "a.png".into(),
        kind: aui_protocol::AttachmentKind::Image,
        size_bytes: Some(3),
        meta: None,
        state: aui_protocol::UploadState::Ready,
        path: Some(picture),
        quote_of: None,
    };
    crate::sent::append("codex", old, baaz_core::sent::SentItem { text: "look".into(), attachments: vec![attachment], turn_id: "u-1".into(), ..Default::default() });
    baaz_core::transcripts::with_store(&state.2, |conn| {
        baaz_core::transcripts::write_from(conn, "codex", old, "source", &[], 0).unwrap();
        baaz_core::digest::save(conn, "codex", old, "summary", 1, 0).unwrap();
        baaz_core::memory_lint::record_use(conn, &state.2.join("note.md"), old).unwrap();
    }).unwrap();
    let bare = old.to_owned();
    crate::db::call(crate::db::path(), move |db| {
        db.conn.execute("INSERT INTO goal(session, state, record, updated_at) VALUES (?1, 'running', json_object('session', ?1), 0)", [&bare]).expect("goal");
        db.conn.execute("INSERT INTO task(id, lead_session, record, created_at, updated_at) VALUES ('wake-task', ?1, '{}', 0, 0)", [&bare]).unwrap();
        db.conn.execute("INSERT INTO task_outbox(task_id, effect) VALUES ('wake-task', json_object('kind', 'wake_lead', 'lead_session', ?1))", [&bare]).unwrap();
    });
    for path in [state.2.join(format!("handoff/{old}.json")), state.2.join(format!("notes/{old}.txt"))] {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        std::fs::write(&path, "kept").expect("plant");
    }
    assert!(baaz_core::memory::set_mark(&state.2, old, "stamp"));
    crate::db::flush();
    assert!(!left_on_disk(&state.2, old).is_empty(), "planted");

    vc.update(|_, cx| baaz.update(cx, |h, cx| h.rekey_session(old, new, cx)));
    vc.run_until_parked();
    crate::db::flush();
    baaz_browser_core::tabs::flush();

    let (handoff, page) = vc.update(|_, cx| {
        let h = baaz.read(cx);
        (h.browser.read(cx).agent.agent_window.browser_handoffs["chat"].0.clone(), h.terminal_service.page_tools.page_for(new, Some(tab.0)).ok().flatten().is_some())
    });
    assert_eq!(left_on_disk(&state.2, old), Vec::<String>::new(), "nothing on disk names the provisional id (handoff {handoff}, registered page {page})");
    baaz_core::transcripts::with_store(&state.2, |conn| {
        assert!(baaz_core::transcripts::stored(conn, "codex", new).unwrap().is_some());
        assert!(baaz_core::digest::load(conn, "codex", new).unwrap().is_some());
        assert_eq!(conn.query_row("SELECT count(*) FROM note_use WHERE session_id = ?1", [new], |r| r.get::<_, i64>(0)).unwrap(), 1);
    }).unwrap();
    let tabs = std::fs::read_to_string(state.2.join("Browser/tabs.json")).expect("the tabs were saved");
    assert!(tabs.contains(new) && !tabs.contains(old), "the saved tabs are the real id's: {tabs}");
    let sent = crate::sent::load("codex", new);
    let path = sent.first().and_then(|item| item.attachments.first()).and_then(|a| a.path.clone()).expect("the picture moved");
    assert!(path.contains(&format!("/sent/{new}/")) && std::path::Path::new(&path).is_file(), "its picture is under the real id: {path}");
    for moved in [format!("handoff/{new}.json"), format!("notes/{new}.txt")] {
        assert!(state.2.join(&moved).is_file(), "{moved}");
    }
    assert_eq!(baaz_core::memory::mark(&state.2, new).as_deref(), Some("stamp"));
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert_eq!(h.browser.read(cx).agent.agent_window.browser_handoffs["chat"].0, new);
        assert_eq!(h.terminal_service.page_tools.page_for(new, Some(tab.0)).unwrap(), h.browser.read(cx).pages.states.get(&tab).cloned(),
            "the agent can still read its named tab");
        assert_eq!(h.browser.read(cx).agent.agent_tabs.get(new), Some(&tab), "the agent's tab follows");
        assert!(!h.browser.read(cx).agent.agent_tabs.contains_key(old));
        assert_eq!(h.browser.read(cx).tabs.tabs_of(&Owner::Session(new.to_owned())).len(), 1);
    });
    assert_eq!(crate::download_notes::take(new), vec!["a download".to_owned()], "the note waits for the real id");
    let goal = crate::db::call(crate::db::path(), |db| db.conn.query_row("SELECT record FROM goal WHERE session = ?1", ["thread-rekey-9"], |row| row.get::<_, String>(0)).ok()).flatten();
    assert!(goal.is_some_and(|record| record.contains(new)), "the goal is the real id's");
    restore_state(state);
}
