//! Browsing past the live list: pages by activity, scopes, queries, and
//! nothing the phone sends taken on trust.

use std::cell::RefCell;

use aui_protocol::Session;
use baaz_remote::command::{MacView, SessionFacts};
use baaz_remote::endpoint::{Applied, Endpoint, Model};
use baaz_remote::project::FRAME_CAP;
use baaz_remote::wire::*;

#[derive(Default)]
struct Mac {
    rows: Vec<Row>,
    /// Every query the Mac was asked to search, as it reached the model.
    asked: RefCell<Vec<String>>,
}

impl MacView for Mac {
    fn session(&self, _: &str) -> Option<SessionFacts> {
        None
    }
    fn project_folder_exists(&self, _: &str) -> Option<bool> {
        Some(true)
    }
    fn provider(&self, _: &str) -> Option<ProviderInfo> {
        None
    }
}

impl Model for Mac {
    fn mac_name(&self) -> String {
        "Studio".into()
    }
    fn rows(&self) -> Vec<Row> {
        self.rows.iter().filter(|row| !row.archived).cloned().collect()
    }
    fn browse_rows(&self) -> Vec<Row> {
        self.rows.clone()
    }
    fn search(&self, query: &str, limit: usize) -> Vec<String> {
        self.asked.borrow_mut().push(query.into());
        // Best match last in the list, so relevance order is visible.
        self.rows.iter().rev().filter(|row| row.title.contains(query)).take(limit).map(|row| row.id.clone()).collect()
    }
    fn projects(&self) -> Vec<Project> {
        Vec::new()
    }
    fn providers(&self) -> Vec<ProviderInfo> {
        Vec::new()
    }
    fn header(&self, _: &str) -> Option<SessHeader> {
        None
    }
    fn transcript(&self, _: &str) -> Option<&Session> {
        None
    }
    fn apply(&mut self, _: &Cmd, _: u64) -> Applied {
        Applied::Later
    }
}

fn row(n: u64, project: &str) -> Row {
    Row { id: format!("s-{n:04}"), title: format!("Session {n}"), project_id: Some(project.into()), updated: 1_000 + n, ..Row::default() }
}

fn page(mac: &mut Mac, browse: Browse) -> BrowsePage {
    let out = Endpoint::new(1).handle(mac, 7, PhoneMsg::Browse(browse), 0);
    match &out[..] {
        [(7, MacMsg::BrowsePage(page))] => {
            let bytes = serde_json::to_vec(&MacMsg::BrowsePage(page.clone())).expect("encodes").len();
            assert!(bytes <= FRAME_CAP, "a page fits one frame ({bytes} bytes)");
            page.clone()
        }
        other => panic!("one page back, to the asker: {other:?}"),
    }
}

/// A limit of 10,000 is clamped to 50; pages follow the cursor newest
/// first, and a session that starts meanwhile neither repeats nor hides
/// one.
#[test]
fn browse_pages_newest_first_with_a_cursor_that_new_sessions_do_not_shift() {
    let mut mac = Mac { rows: (0..120).map(|n| row(n, "p")).collect(), ..Mac::default() };
    let first = page(&mut mac, Browse { req: "r1".into(), limit: 10_000, ..Browse::default() });
    assert_eq!(first.req, "r1");
    assert_eq!(first.rows.len(), BROWSE_LIMIT as usize, "the limit is clamped");
    assert_eq!(first.total, Some(120));
    assert_eq!(first.rows[0].id, "s-0119");
    let mut seen: Vec<String> = first.rows.iter().map(|r| r.id.clone()).collect();

    // A new session arrives between pages.
    mac.rows.push(row(500, "p"));
    let mut after = first.next.clone();
    while let Some(cursor) = after {
        let next = page(&mut mac, Browse { req: "r2".into(), after: Some(cursor), limit: 50, ..Browse::default() });
        seen.extend(next.rows.iter().map(|r| r.id.clone()));
        after = next.next;
    }
    let expected: Vec<String> = (0..120).rev().map(|n| format!("s-{n:04}")).collect();
    assert_eq!(seen, expected, "every old session once, in order");

    // A limit of 0 still gets a row.
    assert_eq!(page(&mut mac, Browse { limit: 0, ..Browse::default() }).rows.len(), 1);
}

/// Equal activity times page by id, so a tie never repeats or skips a row.
#[test]
fn rows_with_the_same_time_page_by_id() {
    let mut mac = Mac { rows: (0..7).map(|n| Row { updated: 5, ..row(n, "p") }).collect(), ..Mac::default() };
    let one = page(&mut mac, Browse { limit: 4, ..Browse::default() });
    let two = page(&mut mac, Browse { limit: 4, after: one.next.clone(), ..Browse::default() });
    let ids: Vec<&str> = one.rows.iter().chain(&two.rows).map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["s-0000", "s-0001", "s-0002", "s-0003", "s-0004", "s-0005", "s-0006"]);
    assert_eq!(two.next, None, "the last page says so");
}

/// Archived sessions show only when asked for, and then only they; a
/// project scope holds only that project's sessions.
#[test]
fn archived_and_project_scopes_hold_only_their_rows() {
    let mut rows: Vec<Row> = (0..6).map(|n| row(n, if n % 2 == 0 { "a" } else { "b" })).collect();
    rows[0].archived = true;
    let mut mac = Mac { rows, ..Mac::default() };
    let ids = |page: BrowsePage| page.rows.into_iter().map(|r| r.id).collect::<Vec<_>>();
    assert_eq!(ids(page(&mut mac, Browse { project_id: Some("a".into()), limit: 50, ..Browse::default() })), ["s-0004", "s-0002"]);
    assert_eq!(
        ids(page(&mut mac, Browse { project_id: Some("a".into()), archived: true, limit: 50, ..Browse::default() })),
        ["s-0000"]
    );
    let b = page(&mut mac, Browse { project_id: Some("b".into()), limit: 50, ..Browse::default() });
    assert_eq!(b.total, Some(3));
    assert!(b.rows.iter().all(|r| r.project_id.as_deref() == Some("b")));
}

/// Rows too large for 50 to fit one frame are trimmed, and the cursor
/// starts the next page at the first one left out.
#[test]
fn a_page_of_long_titles_is_trimmed_to_one_frame_and_continues() {
    let long = "x".repeat(4_000);
    let mut mac = Mac { rows: (0..50).map(|n| Row { title: long.clone(), ..row(n, "p") }).collect(), ..Mac::default() };
    let one = page(&mut mac, Browse { limit: 50, ..Browse::default() });
    assert!(one.rows.len() < 50, "trimmed: {}", one.rows.len());
    let two = page(&mut mac, Browse { limit: 50, after: one.next.clone(), ..Browse::default() });
    assert_eq!(two.rows[0].updated, one.rows.last().expect("rows").updated - 1, "continues where it stopped");

    // A request id the size of a frame is not echoed whole.
    let huge = page(&mut mac, Browse { req: "r".repeat(90_000), limit: 50, ..Browse::default() });
    assert!(huge.req.len() <= 64);
}

/// A query reaches the model cut to 200 characters, its matches come back
/// best first within the scope, in one page.
#[test]
fn a_query_is_capped_and_answered_in_scope_best_first() {
    let mut rows: Vec<Row> = (0..5).map(|n| row(n, "p")).collect();
    rows[1].archived = true;
    let mut mac = Mac { rows, ..Mac::default() };
    let hits = page(&mut mac, Browse { query: Some("Session".into()), limit: 50, ..Browse::default() });
    assert_eq!(hits.rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["s-0004", "s-0003", "s-0002", "s-0000"], "archived left out");
    assert_eq!(hits.next, None);

    page(&mut mac, Browse { query: Some("q".repeat(10_000)), limit: 50, ..Browse::default() });
    assert_eq!(mac.asked.borrow().last().map(|q| q.chars().count()), Some(QUERY_CAP));

    // A blank query browses instead.
    let blank = page(&mut mac, Browse { query: Some("   ".into()), limit: 2, ..Browse::default() });
    assert!(blank.next.is_some());
    assert_eq!(mac.asked.borrow().len(), 2, "no search for a blank query");
}
