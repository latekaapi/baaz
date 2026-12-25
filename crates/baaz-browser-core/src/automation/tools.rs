//! The tools of, one `async fn` each. The service chooses the tab,
//! checks URLs and owns tab lifecycle; everything here talks to one page.

use std::time::Duration;

use serde_json::{json, Value};

use super::measure::PHONE;
use super::policy::{self, Reason, Target};
use super::snapshot::{self, FrameTree, SnapshotOptions};
use super::{Ctx, PersonAsk};

/// How long `browser_navigate` waits for the load event.
const LOAD_TIMEOUT: Duration = Duration::from_secs(20);
/// How long an action waits for the page to go quiet before reporting.
const SETTLE_MAX: Duration = Duration::from_secs(3);
/// No request in flight for this long counts as settled.
const QUIET: Duration = Duration::from_millis(400);
const POLL: Duration = Duration::from_millis(50);

/// Turns on what the log reads, once per tab.
pub async fn ensure_domains(ctx: &Ctx) -> Result<(), String> {
    if ctx.tab.borrow().domains_on {
        return Ok(());
    }
    for domain in ["Page", "Runtime", "Network", "Log", "DOM", "Accessibility"] {
        ctx.call(&format!("{domain}.enable"), json!({})).await?;
    }
    // A session's tab usually isn't on screen; the page should behave as if it were.
    let _ = ctx.call("Emulation.setFocusEmulationEnabled", json!({"enabled": true})).await;
    ctx.tab.borrow_mut().domains_on = true;
    Ok(())
}

pub(super) async fn evaluate(ctx: &Ctx, body: &str) -> Result<Value, String> {
    let expression = format!("(async () => {{\n{body}\n}})()");
    let answer = ctx
        .call(
            "Runtime.evaluate",
            json!({"expression": expression, "awaitPromise": true, "returnByValue": true, "userGesture": true}),
        )
        .await?;
    if let Some(details) = answer.get("exceptionDetails") {
        let message = details
            .pointer("/exception/description")
            .or_else(|| details.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("the script failed");
        return Err(message.lines().next().unwrap_or(message).to_owned());
    }
    Ok(answer.pointer("/result/value").cloned().unwrap_or(Value::Null))
}

async fn page_url(ctx: &Ctx) -> Result<String, String> {
    Ok(evaluate(ctx, "return location.href").await?.as_str().unwrap_or("").to_owned())
}

/// Reads every frame's tree and renders it.
async fn read_tree(ctx: &Ctx, options: &SnapshotOptions) -> Result<snapshot::Rendered, String> {
    let tree = ctx.call("Page.getFrameTree", json!({})).await?;
    let mut frames: Vec<(Option<String>, Option<i64>)> = Vec::new();
    collect_frames(tree.get("frameTree").unwrap_or(&Value::Null), true, &mut frames);
    let mut owned = Vec::with_capacity(frames.len());
    for (frame_id, _) in &frames {
        let params = match frame_id {
            Some(id) => json!({"frameId": id}),
            None => json!({}),
        };
        // A frame that went away (or lives in another process) is left out, never fatal.
        let nodes = ctx.call("Accessibility.getFullAXTree", params).await;
        let owner = match (&frame_id, nodes.is_ok(), frames.first().map(|first| &first.0 == frame_id)) {
            (Some(id), true, Some(false)) => ctx
                .call("DOM.getFrameOwner", json!({"frameId": id}))
                .await
                .ok()
                .and_then(|answer| answer.get("backendNodeId").and_then(Value::as_i64)),
            _ => None,
        };
        let is_main = frames.first().map(|first| &first.0 == frame_id).unwrap_or(true);
        if let Ok(answer) = nodes {
            if is_main || owner.is_some() {
                let list = answer.get("nodes").and_then(Value::as_array).cloned().unwrap_or_default();
                owned.push((list, owner));
            }
        } else if is_main {
            return Err(nodes.err().unwrap_or_default());
        }
    }
    let views: Vec<FrameTree<'_>> = owned.iter().map(|(nodes, owner)| FrameTree { nodes, owner: *owner }).collect();
    let mut agent = ctx.tab.borrow_mut();
    Ok(snapshot::render(&views, &mut agent.refs, options))
}

fn collect_frames(tree: &Value, main: bool, out: &mut Vec<(Option<String>, Option<i64>)>) {
    let id = tree.pointer("/frame/id").and_then(Value::as_str).map(str::to_owned);
    if main || id.is_some() {
        out.push((id, None));
    }
    if let Some(children) = tree.get("childFrames").and_then(Value::as_array) {
        for child in children {
            collect_frames(child, false, out);
        }
    }
}

/// `browser_snapshot`.
pub async fn snapshot(ctx: Ctx, params: Value) -> Result<Value, String> {
    ensure_domains(&ctx).await?;
    let options = SnapshotOptions {
        interactive: params.get("interactive").and_then(Value::as_bool).unwrap_or(false),
        scope: params.get("scope").and_then(Value::as_str).map(str::to_owned),
        max_chars: params.get("max_chars").and_then(Value::as_u64).unwrap_or(0) as usize,
        cursor: params.get("cursor").and_then(Value::as_u64).unwrap_or(0) as usize,
    };
    let delta = params.get("delta").and_then(Value::as_bool).unwrap_or(false);
    let shot = read_tree(&ctx, &options).await?;
    let previous = std::mem::replace(&mut ctx.tab.borrow_mut().last_snapshot, shot.lines.clone());
    let body = if delta { snapshot::diff(&previous, &shot.lines).join("\n") } else { shot.text };
    let mut out = json!({"snapshot": snapshot::fence(&body)});
    if let Some(cursor) = shot.next_cursor.filter(|_| !delta) {
        out["next_cursor"] = json!(cursor);
    }
    // docs/90 6.6: a page that wants the person to sign in says so.
    if let Ok(page) = evaluate(&ctx, PAGE_FACTS).await {
        mark_login_wall(&mut out, &page);
    }
    Ok(out)
}

/// The landed page's address, title and whether it has a password field.
const PAGE_FACTS: &str = "return {url: location.href, title: document.title, password: !!document.querySelector('input[type=password]')}";

/// docs/90 6.6: add `login_wall: true` and the hand-over to `out`
/// when `page` (the [`PAGE_FACTS`]) is a login wall.
fn mark_login_wall(out: &mut Value, page: &Value) {
    let text = |key: &str| page.get(key).and_then(Value::as_str).unwrap_or_default();
    let password = page.get("password").and_then(Value::as_bool).unwrap_or(false);
    if policy::is_login_wall(text("url"), text("title"), password) {
        out["login_wall"] = json!(true);
        out["next"] = json!(policy::LOGIN_WALL_NEXT);
    }
}

/// `browser_navigate`, after the service has checked the URL.
pub async fn navigate(ctx: Ctx, url: String) -> Result<Value, String> {
    // Opening another page goes through the same gate as acting on one.
    if let Some(stopped) = gate_open(&ctx, &url).await {
        return Ok(stopped);
    }
    load(&ctx, &url).await?;
    let page = evaluate(&ctx, PAGE_FACTS).await?;
    let mut info = json!({"url": page.get("url").cloned().unwrap_or(Value::Null), "title": page.get("title").cloned().unwrap_or(Value::Null)});
    mark_login_wall(&mut info, &page);
    Ok(info)
}

/// Opens `url` and waits for its load event.
pub(super) async fn load(ctx: &Ctx, url: &str) -> Result<(), String> {
    ensure_domains(ctx).await?;
    // A dev server rarely says how long a page keeps, so the browser guesses
    // from the file's age: a page edited since, or another folder's at the
    // same address, came back as it was (live, 25 Dec: a walk's "after" was
    // its "before").
    ctx.call("Network.setCacheDisabled", json!({"cacheDisabled": policy::is_local(url)})).await?;
    let before = ctx.tab.borrow().log.loads();
    let answer = ctx.call("Page.navigate", json!({"url": url})).await?;
    if let Some(error) = answer.get("errorText").and_then(Value::as_str) {
        return Err(format!("could not open {url}: {error}"));
    }
    // A same-document navigation fires no load event: there is no loader to wait for.
    let same_document = answer.get("loaderId").is_none();
    let started = ctx.now();
    while !same_document && ctx.tab.borrow().log.loads() == before {
        if ctx.now().duration_since(started) > LOAD_TIMEOUT {
            return Err(format!("{url} did not finish loading in {} s", LOAD_TIMEOUT.as_secs()));
        }
        ctx.sleep(POLL).await;
    }
    Ok(())
}

/// Waits until no request has been in flight for [`QUIET`], at most [`SETTLE_MAX`].
pub(super) async fn settle(ctx: &Ctx) {
    let started = ctx.now();
    let mut quiet_since = None;
    loop {
        ctx.sleep(POLL).await;
        let now = ctx.now();
        if ctx.tab.borrow().log.in_flight() > 0 {
            quiet_since = None;
        } else if now.duration_since(*quiet_since.get_or_insert(now)) >= QUIET {
            return;
        }
        if now.duration_since(started) >= SETTLE_MAX {
            return;
        }
    }
}

/// Where an action lands: a ref's centre, or the caller's `x`,`y`.
async fn point_of(ctx: &Ctx, node: Option<i64>, params: &Value) -> Result<(f64, f64), String> {
    if let Some(node) = node {
        // Best effort: a node that cannot scroll may still have a box.
        let _ = ctx.call("DOM.scrollIntoViewIfNeeded", json!({"backendNodeId": node})).await;
        let answer = ctx.call("DOM.getBoxModel", json!({"backendNodeId": node})).await?;
        let quad: Vec<f64> = answer
            .pointer("/model/content")
            .and_then(Value::as_array)
            .map(|quad| quad.iter().filter_map(Value::as_f64).collect())
            .unwrap_or_default();
        if quad.len() != 8 {
            return Err(String::from("that element has no box on the page"));
        }
        let x = (quad[0] + quad[2] + quad[4] + quad[6]) / 4.0;
        let y = (quad[1] + quad[3] + quad[5] + quad[7]) / 4.0;
        return Ok((x, y));
    }
    // x, y are read off the last viewport screenshot, which was shrunk:
    // scaled back to the page's own pixels.
    let scale = ctx.tab.borrow().shot_scale.unwrap_or(1.0);
    match (params.get("x").and_then(Value::as_f64), params.get("y").and_then(Value::as_f64)) {
        (Some(x), Some(y)) => Ok((x * scale, y * scale)),
        _ => Err(String::from("this action needs a ref, or x and y")),
    }
}

async fn mouse(ctx: &Ctx, kind: &str, x: f64, y: f64, button: &str, clicks: i64) -> Result<(), String> {
    let buttons = i64::from(kind == "mousePressed" && button != "none");
    ctx.call(
        "Input.dispatchMouseEvent",
        json!({"type": kind, "x": x, "y": y, "button": button, "buttons": buttons, "clickCount": clicks}),
    )
    .await?;
    Ok(())
}

async fn click_at(ctx: &Ctx, x: f64, y: f64) -> Result<(), String> {
    mouse(ctx, "mouseMoved", x, y, "none", 0).await?;
    mouse(ctx, "mousePressed", x, y, "left", 1).await?;
    mouse(ctx, "mouseReleased", x, y, "left", 1).await
}

/// The modifier bits of `Input.dispatchKeyEvent`.
const ALT: i64 = 1;
const CONTROL: i64 = 2;
const META: i64 = 4;
const SHIFT: i64 = 8;

/// A key an agent asked for: its name, and the modifiers held with it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Key {
    name: String,
    modifiers: i64,
}

/// What a key press may name, for the answer to one that is not a key.
const KEYS_HELP: &str = "Enter, Tab, Escape, Space, Backspace, Delete, ArrowUp, ArrowDown, ArrowLeft, ArrowRight, PageUp, PageDown, Home, End, F1 to F12 or one character, with Shift+, Control+, Alt+ or Meta+ before it";

/// `text` as a key: a name in any case (`PageDown`, `page down`, `esc`), one
/// character, or either after modifiers (`Shift+Tab`, `Meta+a`). Every way
/// to write Enter is `Enter`, so the gate on it cannot be spelled around.
fn parse_key(text: &str) -> Result<Key, String> {
    let unknown = || format!("\u{201c}{text}\u{201d} is not a key. Use {KEYS_HELP}.");
    let (held, last) = match text.char_indices().rev().find(|(ix, c)| *c == '+' && *ix > 0 && ix + 1 < text.len()) {
        Some((ix, _)) => (&text[..ix], &text[ix + 1..]),
        None => ("", text),
    };
    let mut modifiers = 0;
    for word in held.split('+').filter(|word| !word.trim().is_empty()) {
        modifiers |= match word.trim().to_lowercase().as_str() {
            "shift" => SHIFT,
            "control" | "ctrl" => CONTROL,
            "alt" | "option" => ALT,
            "meta" | "cmd" | "command" | "super" => META,
            _ => return Err(unknown()),
        };
    }
    if matches!(last, "\r" | "\n" | "\r\n") {
        return Ok(Key { name: "Enter".into(), modifiers });
    }
    if last == " " {
        return Ok(Key { name: "Space".into(), modifiers });
    }
    let mut chars = last.chars();
    if let (Some(one), None) = (chars.next(), chars.next()) {
        return if one.is_control() { Err(unknown()) } else { Ok(Key { name: last.to_owned(), modifiers }) };
    }
    let plain = last.to_lowercase().replace([' ', '-', '_'], "");
    let name = match plain.as_str() {
        "enter" | "return" | "numpadenter" => "Enter",
        "tab" => "Tab",
        "escape" | "esc" => "Escape",
        "space" | "spacebar" => "Space",
        "backspace" => "Backspace",
        "delete" | "del" => "Delete",
        "arrowup" | "up" => "ArrowUp",
        "arrowdown" | "down" => "ArrowDown",
        "arrowleft" | "left" => "ArrowLeft",
        "arrowright" | "right" => "ArrowRight",
        "pageup" | "pgup" => "PageUp",
        "pagedown" | "pgdn" | "pgdown" => "PageDown",
        "home" => "Home",
        "end" => "End",
        other => {
            let number = other.strip_prefix('f').and_then(|number| number.parse::<u8>().ok()).filter(|number| (1..=12).contains(number));
            return number.map(|number| Key { name: format!("F{number}"), modifiers }).ok_or_else(unknown);
        }
    };
    Ok(Key { name: name.into(), modifiers })
}

/// `key` as `Input.dispatchKeyEvent` takes it.
fn key_event(key: &Key) -> Value {
    let (code, vk, text) = match key.name.as_str() {
        "Enter" => ("Enter", 13, "\r"),
        "Tab" => ("Tab", 9, ""),
        "Escape" => ("Escape", 27, ""),
        "Backspace" => ("Backspace", 8, ""),
        "Delete" => ("Delete", 46, ""),
        "ArrowUp" => ("ArrowUp", 38, ""),
        "ArrowDown" => ("ArrowDown", 40, ""),
        "ArrowLeft" => ("ArrowLeft", 37, ""),
        "ArrowRight" => ("ArrowRight", 39, ""),
        "PageUp" => ("PageUp", 33, ""),
        "PageDown" => ("PageDown", 34, ""),
        "End" => ("End", 35, ""),
        "Home" => ("Home", 36, ""),
        "Space" => return json!({"key": " ", "code": "Space", "windowsVirtualKeyCode": 32, "text": " ", "modifiers": key.modifiers}),
        other => {
            let mut event = json!({"key": other, "modifiers": key.modifiers});
            if let Some(number) = other.strip_prefix('F').and_then(|number| number.parse::<i64>().ok()) {
                event["code"] = json!(other);
                event["windowsVirtualKeyCode"] = json!(111 + number);
            } else {
                if let Some(letter) = other.chars().next().filter(char::is_ascii_alphanumeric) {
                    event["windowsVirtualKeyCode"] = json!(u32::from(letter.to_ascii_uppercase()));
                }
                // A held Control or Meta is a command, never a typed letter.
                if key.modifiers & (CONTROL | META) == 0 {
                    event["text"] = json!(other);
                } else if other.eq_ignore_ascii_case("a") {
                    event["commands"] = json!(["selectAll"]);
                }
            }
            return event;
        }
    };
    json!({"key": code, "code": code, "windowsVirtualKeyCode": vk, "text": text, "modifiers": key.modifiers})
}

async fn press(ctx: &Ctx, key: &Key) -> Result<(), String> {
    let mut event = key_event(key);
    event["type"] = json!("keyDown");
    ctx.call("Input.dispatchKeyEvent", event.clone()).await?;
    event["type"] = json!("keyUp");
    event.as_object_mut().map(|fields| fields.remove("text"));
    ctx.call("Input.dispatchKeyEvent", event).await?;
    Ok(())
}

/// The page's element under a point, through open shadow roots and the
/// frames this page may read.
const ELEMENT_AT: &str = r#"((x, y) => {
  let el = document.elementFromPoint(x, y);
  for (let n = 0; el && n < 8; n++) {
    let inner = el.shadowRoot ? el.shadowRoot.elementFromPoint(x, y) : null;
    if (!inner && /^i?frame$/.test(el.localName)) {
      let doc = null;
      try { doc = el.contentDocument; } catch (e) {}
      const box = el.getBoundingClientRect();
      x -= box.left + el.clientLeft;
      y -= box.top + el.clientTop;
      inner = doc ? doc.elementFromPoint(x, y) : null;
    }
    if (!inner || inner === el) break;
    el = inner;
  }
  return el;
})"#;

/// The element an action is on: `node`; the one under `point` for a click
/// there (docs/90 it was judged by whatever had the focus, so a Pay
/// button pressed by its place asked nobody); else the focused one.
async fn object_of(ctx: &Ctx, node: Option<i64>, point: Option<(f64, f64)>) -> Option<String> {
    let (answer, at) = match (node, point) {
        (Some(node), _) => (ctx.call("DOM.resolveNode", json!({"backendNodeId": node})).await, "/object/objectId"),
        (None, Some((x, y))) => {
            (ctx.call("Runtime.evaluate", json!({"expression": format!("{ELEMENT_AT}({x}, {y})")})).await, "/result/objectId")
        }
        (None, None) => (ctx.call("Runtime.evaluate", json!({"expression": "document.activeElement"})).await, "/result/objectId"),
    };
    answer.ok().and_then(|answer| answer.pointer(at).and_then(Value::as_str).map(str::to_owned))
}

/// What a key does in a closed dropdown, done in the page; with no such key,
/// only its options. Answers the options and what stands chosen.
const DROPDOWN: &str = r#"function (key) {
  const all = Array.from(this.options);
  const at = this.selectedIndex;
  const walk = (i, step) => { while (all[i] && all[i].disabled) i += step; return all[i] ? i : at; };
  let to = at;
  if (key === 'ArrowDown' || key === 'ArrowRight') to = walk(at + 1, 1);
  else if (key === 'ArrowUp' || key === 'ArrowLeft') to = walk(at - 1, -1);
  else if (key === 'Home') to = walk(0, 1);
  else if (key === 'End') to = walk(all.length - 1, -1);
  else if (key && key.length === 1) {
    const next = all.map((_, i) => (at + 1 + i) % all.length)
      .find((i) => !all[i].disabled && all[i].label.trim().toLowerCase().startsWith(key.toLowerCase()));
    if (next !== undefined) to = next;
  }
  this.focus();
  if (to !== at) {
    this.selectedIndex = to;
    this.dispatchEvent(new Event('input', {bubbles: true}));
    this.dispatchEvent(new Event('change', {bubbles: true}));
  }
  return {chosen: all[to] ? all[to].label : '', options: all.slice(0, 40).map((o) => o.label + (o.value === o.label ? '' : ' (value ' + o.value + ')'))};
}"#;

/// A click or a key on a closed dropdown: opening it puts up
/// a menu of macOS's own that only the person can close, and the page
/// answers nothing until they do. A key that moves the choice moves it in
/// the page (`None`: go on and read what changed); one that would open the
/// list, and a click, answer its options instead.
async fn on_dropdown(ctx: &Ctx, object: &str, key: Option<&Key>) -> Result<Option<Value>, String> {
    let moving = key.map(|key| key.name.as_str()).filter(|name| name.chars().count() == 1 || matches!(*name, "ArrowDown" | "ArrowUp" | "ArrowLeft" | "ArrowRight" | "Home" | "End"));
    let answer = ctx
        .call("Runtime.callFunctionOn", json!({"objectId": object, "arguments": [{"value": moving}], "functionDeclaration": DROPDOWN, "returnByValue": true}))
        .await?;
    if moving.is_some() {
        return Ok(None);
    }
    let value = answer.pointer("/result/value").cloned().unwrap_or_default();
    let options: Vec<&str> = value["options"].as_array().map(|all| all.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    let words = format!("chosen: {}\noptions: {}", value["chosen"].as_str().unwrap_or(""), options.join(", "));
    Ok(Some(json!({"effect": "none", "navigated": false, "changes": snapshot::fence(&words),
        "note": "This is a dropdown, and its list does not open for you. Choose with action select, its ref and an option's value."})))
}

/// What the policy needs about `object` ([`object_of`]).
async fn inspect(ctx: &Ctx, object: Option<&str>, snapshot_name: &str) -> Target {
    let Some(object) = object else {
        return Target { name: snapshot_name.to_owned(), ..Target::default() };
    };
    let answer = ctx
        .call(
            "Runtime.callFunctionOn",
            json!({"functionDeclaration": policy::INSPECT_FUNCTION, "objectId": object, "returnByValue": true}),
        )
        .await;
    match answer.ok().as_ref().and_then(|answer| answer.pointer("/result/value")) {
        Some(value) => policy::target_from(value, snapshot_name),
        None => Target { name: snapshot_name.to_owned(), ..Target::default() },
    }
}

/// Stops for the person when [`policy::decide`] says so. `None` means go on.
///
/// Settings › Browser › Agents (R3) shapes it: a site's Never refuses
/// outright and its Always never asks; under Ask every action asks, under
/// Auto only the always-ask kinds. The
/// person's own tabs ask nothing for being used.
async fn gate(ctx: &Ctx, target: &Target) -> Option<Value> {
    let url = page_url(ctx).await.unwrap_or_default();
    let action = policy::Action::Page(policy::classify(target));
    gate_on(ctx, &url, action, &target.name).await.map(|reason| match reason {
        Some(reason) => policy::stopped_answer(reason, target),
        None => policy::refused_answer(&policy::host_of(&url)),
    })
}

/// [`gate`] for opening `url` (navigation, a cookie-bearing fetch).
async fn gate_open(ctx: &Ctx, url: &str) -> Option<Value> {
    gate_on(ctx, url, policy::Action::Open, url).await.map(|reason| match reason {
        Some(reason) => policy::stopped_answer(reason, &Target { name: url.to_owned(), ..Target::default() }),
        None => policy::refused_answer(&policy::host_of(url)),
    })
}

/// The shared half: `None` goes on; `Some(None)` is a site refusal;
/// `Some(Some(reason))` is the person declining. One question at most.
async fn gate_on(ctx: &Ctx, url: &str, action: policy::Action, detail: &str) -> Option<Option<Reason>> {
    let prefs = baaz_core::browser_prefs::agents::current();
    let host = policy::host_of(url);
    match policy::decide(&prefs, &host, policy::is_local(url), action) {
        policy::Decision::Go => None,
        policy::Decision::Refuse => Some(None),
        policy::Decision::Ask(reason) => (!ask(ctx, reason, detail).await).then_some(Some(reason)),
    }
}

async fn ask(ctx: &Ctx, reason: Reason, detail: &str) -> bool {
    ctx.ask_person(PersonAsk { kind: reason.word().to_owned(), detail: detail.to_owned(), approval: true }).await
}

/// `browser_act`: one trusted input by ref or x,y, then the settled diff.
pub async fn act(ctx: Ctx, params: Value) -> Result<Value, String> {
    ensure_domains(&ctx).await?;
    let action = params.get("action").and_then(Value::as_str).unwrap_or("click").to_owned();
    let reference = params.get("ref").and_then(Value::as_str);
    let node = match reference {
        Some(reference) => Some(
            ctx.tab
                .borrow()
                .refs
                .node_for(reference)
                .ok_or_else(|| format!("unknown ref {reference}: take a new snapshot (refs end when the page navigates)"))?,
        ),
        None => None,
    };
    let key = match params.get("key").and_then(Value::as_str) {
        Some(key) if action == "press" => Some(parse_key(key)?),
        None if action == "press" => return Err("press needs key".into()),
        _ => None,
    };
    let before = ctx.tab.borrow().last_snapshot.clone();
    // What asks is what would commit: a click, a value going into a sensitive field,
    // a key press that could submit, or a file input.
    let check = matches!(action.as_str(), "click" | "press" | "type" | "fill" | "select");
    let mut dropdown = None;
    if check {
        let point = match action.as_str() {
            "click" if node.is_none() => point_of(&ctx, None, &params).await.ok(),
            _ => None,
        };
        let object = object_of(&ctx, node, point).await;
        let mut target = inspect(&ctx, object.as_deref(), "").await;
        dropdown = object.filter(|_| target.dropdown);
        // Enter in a field presses its form's submit button, so it is judged
        // as that button's click; Space presses what has the focus when that
        // can be pressed. Any other key commits nothing.
        match key.as_ref().map(|key| key.name.as_str()) {
            Some("Enter") => {
                if !target.pressable && !target.submits_with.is_empty() {
                    target.name = target.submits_with.clone();
                }
            }
            Some("Space") if target.pressable => {}
            Some(_) => target = Target::default(),
            None => {}
        }
        // Typing into an ordinary field commits nothing; only the field's own kind can.
        if matches!(action.as_str(), "type" | "fill" | "select")
            && !matches!(target.input_type.as_str(), "password" | "file")
        {
            target = Target::default();
        }
        if let Some(stopped) = gate(&ctx, &target).await {
            return Ok(stopped);
        }
    }
    {
        // What the action did is judged from here: an earlier navigation is not its own.
        let mut agent = ctx.tab.borrow_mut();
        agent.log.take_navigated();
        agent.log.mark_action();
    }
    // Where the agent cursor goes: an action on a ref lands on
    // its box; one on a point lands there. A ref with no box keeps the last.
    let mark = |x: f64, y: f64| ctx.tab.borrow_mut().last_point = Some((x, y));
    match action.as_str() {
        "click" => {
            let (x, y) = point_of(&ctx, node, &params).await?;
            mark(x, y);
            if let Some(object) = dropdown {
                if let Some(answer) = on_dropdown(&ctx, &object, None).await? {
                    return Ok(answer);
                }
            } else {
                click_at(&ctx, x, y).await?;
            }
        }
        "hover" => {
            let (x, y) = point_of(&ctx, node, &params).await?;
            mark(x, y);
            mouse(&ctx, "mouseMoved", x, y, "none", 0).await?;
        }
        "type" | "fill" => {
            let text = params.get("text").and_then(Value::as_str).ok_or("this action needs text")?.to_owned();
            if let Some(node) = node {
                if let Ok((x, y)) = point_of(&ctx, Some(node), &params).await {
                    mark(x, y);
                }
                ctx.call("DOM.focus", json!({"backendNodeId": node})).await?;
            }
            if action == "fill" {
                let select_all = json!({"type": "keyDown", "key": "a", "code": "KeyA", "windowsVirtualKeyCode": 65,
                    "modifiers": 4, "commands": ["selectAll"]});
                ctx.call("Input.dispatchKeyEvent", select_all).await?;
                ctx.call("Input.dispatchKeyEvent", json!({"type": "keyUp", "key": "a", "code": "KeyA", "modifiers": 4})).await?;
            }
            ctx.call("Input.insertText", json!({"text": text})).await?;
        }
        "press" => {
            let key = key.ok_or("press needs key")?;
            if let Some(node) = node {
                ctx.call("DOM.focus", json!({"backendNodeId": node})).await?;
            }
            // Tab, Escape and the like do in a dropdown what they do elsewhere.
            let opens = key.name.chars().count() == 1 || matches!(key.name.as_str(), "ArrowDown" | "ArrowUp" | "ArrowLeft" | "ArrowRight" | "Home" | "End" | "Space" | "Enter");
            match dropdown.filter(|_| opens && key.modifiers & (CONTROL | META) == 0) {
                Some(object) => {
                    if let Some(answer) = on_dropdown(&ctx, &object, Some(&key)).await? {
                        return Ok(answer);
                    }
                }
                None => press(&ctx, &key).await?,
            }
        }
        "select" => {
            let value = params.get("value").and_then(Value::as_str).ok_or("select needs value")?.to_owned();
            let node = node.ok_or("select needs a ref")?;
            let object = ctx.call("DOM.resolveNode", json!({"backendNodeId": node})).await?;
            let object = object.pointer("/object/objectId").and_then(Value::as_str).ok_or("that element is gone")?.to_owned();
            ctx.call(
                "Runtime.callFunctionOn",
                json!({"objectId": object, "arguments": [{"value": value}], "functionDeclaration":
                    "function (v) { this.value = v; this.dispatchEvent(new Event('input', {bubbles:true})); this.dispatchEvent(new Event('change', {bubbles:true})); }"}),
            )
            .await?;
        }
        "scroll" => {
            let (x, y) = point_of(&ctx, node, &params).await.unwrap_or((200.0, 200.0));
            mark(x, y);
            let delta_x = params.get("delta_x").and_then(Value::as_f64).unwrap_or(0.0);
            let delta_y = params.get("delta_y").and_then(Value::as_f64).unwrap_or(400.0);
            ctx.call(
                "Input.dispatchMouseEvent",
                json!({"type": "mouseWheel", "x": x, "y": y, "deltaX": delta_x, "deltaY": delta_y}),
            )
            .await?;
        }
        "drag" => {
            let (x, y) = point_of(&ctx, node, &params).await?;
            let to = params.get("to").cloned().unwrap_or(Value::Null);
            let to_node = to.get("ref").and_then(Value::as_str).and_then(|r| ctx.tab.borrow().refs.node_for(r));
            let (to_x, to_y) = point_of(&ctx, to_node, &to).await?;
            mark(to_x, to_y);
            mouse(&ctx, "mouseMoved", x, y, "none", 0).await?;
            mouse(&ctx, "mousePressed", x, y, "left", 1).await?;
            mouse(&ctx, "mouseMoved", to_x, to_y, "left", 0).await?;
            mouse(&ctx, "mouseReleased", to_x, to_y, "left", 1).await?;
        }
        other => return Err(format!("unknown action {other}")),
    }
    settle(&ctx).await;
    let shot = read_tree(&ctx, &SnapshotOptions::default()).await?;
    let changes = snapshot::diff(&before, &shot.lines);
    // What it landed on, by name: the first of the page's own words.
    let landed = reference.and_then(|reference| named_element(&before, reference));
    let (navigated, wrote, requests) = {
        let mut agent = ctx.tab.borrow_mut();
        agent.last_snapshot = shot.lines;
        (agent.log.take_navigated(), agent.log.wrote_since_action(), agent.log.requests_since_action())
    };
    let effect = if navigated || wrote {
        "committed"
    } else if changes.is_empty() && requests == 0 {
        "none"
    } else {
        "unknown"
    };
    let words: Vec<String> = landed.map(|landed| format!("on {landed}")).into_iter().chain(changes).collect();
    Ok(json!({"effect": effect, "navigated": navigated, "changes": snapshot::fence(&words.join("\n"))}))
}

/// The role and name of `reference` in a snapshot's lines
/// (`textbox "Full name"`).
fn named_element(lines: &[String], reference: &str) -> Option<String> {
    let mark = format!("[ref={reference}]");
    let line = lines.iter().find(|line| line.contains(&mark))?;
    let line = line.trim_start_matches([' ', '-']);
    let name = line.find('"')? + 1;
    let end = name + line[name..].find('"')?;
    Some(line[..=end].to_owned())
}

/// `browser_read`.
pub async fn read(ctx: Ctx, params: Value) -> Result<Value, String> {
    // docs/90 2.9: by default a summary, capped; the whole text
    // only when asked for (`detail`, or a format or length named).
    let detailed = params.get("detail").and_then(Value::as_bool).unwrap_or(false) || params.get("format").is_some() || params.get("max_chars").is_some();
    if !detailed {
        let raw = evaluate(&ctx, READ_SUMMARY).await?;
        return Ok(read_summary(&raw));
    }
    let format = params.get("format").and_then(Value::as_str).unwrap_or("text");
    let max = params.get("max_chars").and_then(Value::as_u64).unwrap_or(8000);
    let body = match format {
        "links" => "return Array.from(document.links).slice(0, 500).map((a) => ({href: a.href, text: (a.innerText || '').trim().slice(0, 200)}))".to_owned(),
        "markdown" => format!("return {READ_MARKDOWN}"),
        _ => "return (document.body && document.body.innerText) || ''".to_owned(),
    };
    let answer = evaluate(&ctx, &body).await?;
    let info = evaluate(&ctx, "return {url: location.href, title: document.title}").await?;
    if format == "links" {
        return Ok(json!({"url": info["url"], "links": answer}));
    }
    let text: String = answer.as_str().unwrap_or("").chars().take(max as usize).collect();
    Ok(json!({"url": info["url"], "title": info["title"], "text": snapshot::fence(&text)}))
}

/// How much of the page's text a default `browser_read` carries.
pub const READ_SUMMARY_TEXT: usize = 1500;
/// How many headings it names.
pub const READ_SUMMARY_HEADINGS: usize = 12;
/// How many links it names.
pub const READ_SUMMARY_LINKS: usize = 10;
/// The ceiling on a default `browser_read`'s whole answer, in characters of
/// its JSON: what every everyday read costs at most (docs/90 2.9).
pub const READ_SUMMARY_CAP: usize = 6000;

/// The page's outline for a default `browser_read`: title, headings, links
/// and the start of the text, with the counts that say how much more there
/// is. The page answers it; [`read_summary`] caps it whatever the page says.
const READ_SUMMARY: &str = r#"const clip = (s, n) => (s || '').replace(/\s+/g, ' ').trim().slice(0, n);
const body = (document.body && document.body.innerText) || '';
const heads = Array.from(document.querySelectorAll('h1,h2,h3')).slice(0, 12).map((h) => h.tagName.toLowerCase() + ': ' + clip(h.innerText, 96));
const links = Array.from(document.links).slice(0, 10).map((a) => ({text: clip(a.innerText, 60), href: (a.href || '').slice(0, 120)}));
return {url: location.href, title: clip(document.title, 200), headings: heads, links: links, link_count: document.links.length, text: body.slice(0, 1500), text_chars: body.length};"#;

fn clipped(text: &str, n: usize) -> String {
    text.chars().take(n).collect()
}

/// [`READ_SUMMARY`]'s answer, capped here too (a page's script is the
/// page's): at most [`READ_SUMMARY_HEADINGS`] headings and
/// [`READ_SUMMARY_LINKS`] links, each short,
/// and [`READ_SUMMARY_TEXT`] characters of text, with how to get the rest.
fn read_summary(raw: &Value) -> Value {
    let text = raw["text"].as_str().unwrap_or("");
    let total = raw["text_chars"].as_u64().unwrap_or(text.chars().count() as u64);
    let shown = clipped(text, READ_SUMMARY_TEXT);
    let headings: Vec<Value> = raw["headings"].as_array().into_iter().flatten().take(READ_SUMMARY_HEADINGS).filter_map(Value::as_str).map(|h| json!(clipped(h, 100))).collect();
    let links: Vec<Value> = raw["links"]
        .as_array()
        .into_iter()
        .flatten()
        .take(READ_SUMMARY_LINKS)
        .map(|link| json!({"text": clipped(link["text"].as_str().unwrap_or(""), 60), "href": clipped(link["href"].as_str().unwrap_or(""), 120)}))
        .collect();
    let mut answer = json!({
        "url": clipped(raw["url"].as_str().unwrap_or(""), 300),
        "title": clipped(raw["title"].as_str().unwrap_or(""), 200),
        "headings": headings,
        "links": links,
        "text": snapshot::fence(&shown),
    });
    let more_text = total > shown.chars().count() as u64;
    let more_links = raw["link_count"].as_u64().unwrap_or(0) > READ_SUMMARY_LINKS as u64;
    if more_text || more_links {
        answer["more"] = json!(format!("A summary: {total} characters of text and {} links on the page. browser_read with detail: true gives the text (format: markdown or links for those).", raw["link_count"].as_u64().unwrap_or(0)));
    }
    answer
}

const READ_MARKDOWN: &str = r#"(function walk(n) {
  if (n.nodeType === 3) return n.textContent.replace(/\s+/g, ' ');
  if (n.nodeType !== 1 || /^(SCRIPT|STYLE|NOSCRIPT|SVG)$/.test(n.tagName)) return '';
  const inner = Array.from(n.childNodes).map(walk).join('');
  const t = n.tagName;
  if (/^H[1-6]$/.test(t)) return '\n\n' + '#'.repeat(+t[1]) + ' ' + inner.trim() + '\n\n';
  if (t === 'A' && n.href) return '[' + inner.trim() + '](' + n.href + ')';
  if (t === 'LI') return '\n- ' + inner.trim();
  if (t === 'P' || t === 'DIV' || t === 'SECTION' || t === 'TR') return '\n' + inner.trim() + '\n';
  if (t === 'TD' || t === 'TH') return inner.trim() + ' | ';
  return inner;
})(document.body || document.documentElement).replace(/\n{3,}/g, '\n\n').trim()"#;

/// `browser_screenshot`: viewport, full page or one element.
pub async fn screenshot(ctx: Ctx, params: Value) -> Result<Value, String> {
    ensure_domains(&ctx).await?;
    let mut request = json!({"format": "png"});
    let mut long_edge = SHOT_LONG_EDGE;
    let mut cut = None;
    if let Some(reference) = params.get("ref").and_then(Value::as_str) {
        let node = ctx.tab.borrow().refs.node_for(reference).ok_or_else(|| format!("unknown ref {reference}"))?;
        let _ = ctx.call("DOM.scrollIntoViewIfNeeded", json!({"backendNodeId": node})).await;
        let model = ctx.call("DOM.getBoxModel", json!({"backendNodeId": node})).await?;
        let quad: Vec<f64> = model
            .pointer("/model/border")
            .and_then(Value::as_array)
            .map(|quad| quad.iter().filter_map(Value::as_f64).collect())
            .unwrap_or_default();
        if quad.len() != 8 {
            return Err(String::from("that element has no box on the page"));
        }
        request["clip"] = json!({"x": quad[0], "y": quad[1], "width": quad[2] - quad[0], "height": quad[5] - quad[1], "scale": 1});
    } else if params.get("full").and_then(Value::as_bool).unwrap_or(false) {
        request["captureBeyondViewport"] = json!(true);
        let metrics = ctx.call("Page.getLayoutMetrics", json!({})).await?;
        let size = metrics.get("cssContentSize").cloned().unwrap_or(Value::Null);
        let (width, height) = (size["width"].as_f64().unwrap_or(0.0), size["height"].as_f64().unwrap_or(0.0));
        // Shrunk whole, a long page is a strip nobody can read (a 25,000 px
        // one came back 77 px wide): its top, and how much is below.
        let shown = height.min(width * FULL_SHOT_RATIO);
        if shown < height {
            cut = Some((shown.round(), height.round()));
        }
        long_edge = FULL_SHOT_LONG_EDGE;
        request["clip"] = json!({"x": 0, "y": 0, "width": width, "height": shown, "scale": 1});
    }
    let viewport = request.get("clip").is_none();
    let answer = ctx.call("Page.captureScreenshot", request).await?;
    let captured = answer.get("data").and_then(Value::as_str).unwrap_or_default();
    if captured.is_empty() {
        return Err(String::from("the page returned no image"));
    }
    // Downscaled to SHOT_LONG_EDGE: a Retina viewport is
    // ~2,560 px across and costs the model several times the tokens for
    // detail it does not use.
    let (data, width) = match fit_png(captured, long_edge) {
        Some((data, width)) => (data, Some(width)),
        None => (captured.to_owned(), png_width(captured)),
    };
    let data = data.as_str();
    if viewport {
        let css_width = evaluate(&ctx, "return window.innerWidth").await.ok().and_then(|value| value.as_f64());
        ctx.tab.borrow_mut().shot_scale = match (css_width, width) {
            (Some(css), Some(px)) if css > 0.0 && px > 0 => Some(css / px as f64),
            _ => None,
        };
    }
    let hash = {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        data.hash(&mut hasher);
        hasher.finish()
    };
    let unchanged = {
        let mut agent = ctx.tab.borrow_mut();
        agent.last_shot.replace(hash) == Some(hash)
    };
    if unchanged && params.get("if_changed").and_then(Value::as_bool).unwrap_or(false) {
        return Ok(json!({"unchanged": true}));
    }
    // The person sees what the agent saw: the picture is kept as a file the
    // transcript can link to (an image path opens the image view). The
    // provider's own transcript keeps no image a person can open.
    let saved = save_shot(&crate::store::support_dir().join(SHOT_DIR), data);
    let mut result = json!({"image_base64": data});
    if let Some((shown, height)) = cut {
        result["note"] = json!(format!("The page is {height} px tall; this is its first {shown}. Scroll and take the viewport for the rest."));
    }
    if let Some(path) = saved {
        result["url"] = json!(file_url(&path));
        result["path"] = json!(path.to_string_lossy());
    }
    Ok(result)
}

/// `path` as a `file://` URL: the support dir has a space (`Application
/// Support`), and the transcript only links a path with no whitespace in it.
pub fn file_url(path: &std::path::Path) -> String {
    let mut url = String::from("file://");
    for byte in path.to_string_lossy().bytes() {
        if byte.is_ascii_alphanumeric() || b"/-_.~".contains(&byte) {
            url.push(byte as char);
        } else {
            url.push_str(&format!("%{byte:02X}"));
        }
    }
    url
}

/// The longest edge an agent screenshot keeps, in pixels.
pub const SHOT_LONG_EDGE: u32 = 1400;
/// The longest edge a whole-page screenshot keeps: 800 px across at
/// [`FULL_SHOT_RATIO`], which still reads.
const FULL_SHOT_LONG_EDGE: u32 = 2000;
/// How tall a whole-page screenshot is at most, in page widths.
const FULL_SHOT_RATIO: f64 = 2.5;

/// A base64 PNG as an agent gets it, and its width: its longest edge at most
/// `long_edge`, and white where the page has no background of its own, as a
/// person sees it (a full page came see-through, and its black text unreadable). `None` when it already is both, or does not decode.
pub fn fit_png(data: &str, long_edge: u32) -> Option<(String, u32)> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).ok()?;
    let image = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png).ok()?;
    let (width, height) = (image.width(), image.height());
    let see_through = image.color().has_alpha() && image.to_rgba8().pixels().any(|pixel| pixel[3] < 255);
    if width.max(height) <= long_edge && !see_through {
        return None;
    }
    let image = if see_through {
        let mut ground = image::RgbaImage::from_pixel(width, height, image::Rgba([255; 4]));
        image::imageops::overlay(&mut ground, &image.to_rgba8(), 0, 0);
        image::DynamicImage::ImageRgb8(image::DynamicImage::ImageRgba8(ground).to_rgb8())
    } else {
        image
    };
    let scale = (f64::from(long_edge) / f64::from(width.max(height))).min(1.0);
    let (new_w, new_h) = (((f64::from(width) * scale).round() as u32).max(1), ((f64::from(height) * scale).round() as u32).max(1));
    let small = image.resize_exact(new_w, new_h, image::imageops::FilterType::Triangle);
    let mut out = std::io::Cursor::new(Vec::new());
    small.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some((base64::engine::general_purpose::STANDARD.encode(out.into_inner()), new_w))
}

/// A base64 PNG's width, from its header: the first 24 bytes are the first
/// 32 base64 characters, and the width is bytes 16..20 (big-endian).
fn png_width(data: &str) -> Option<u32> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD.decode(data.get(..32)?).ok()?;
    (&bytes[1..4] == b"PNG").then(|| u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]))
}

/// Where agent screenshots are kept, under the support dir. Not the
/// person's screenshot dir, which is cleared at quit.
pub const SHOT_DIR: &str = "agent-shots";
/// How many agent screenshots are kept; the oldest go first.
pub const SHOTS_KEPT: usize = 200;

/// Write one base64 PNG into `dir` as `shot-<ms>.png` and prune the dir to
/// [`SHOTS_KEPT`] files. `None` when the data or the write fails: the image
/// still reaches the agent, only the link is missing.
pub fn save_shot(dir: &std::path::Path, data: &str) -> Option<std::path::PathBuf> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).ok()?;
    std::fs::create_dir_all(dir).ok()?;
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_millis();
    let mut path = dir.join(format!("shot-{ms}.png"));
    let mut n = 1;
    while path.exists() {
        path = dir.join(format!("shot-{ms}-{n}.png"));
        n += 1;
    }
    std::fs::write(&path, bytes).ok()?;
    if let Ok(entries) = std::fs::read_dir(dir) {
        let mut shots: Vec<(std::time::SystemTime, std::path::PathBuf)> = entries
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("shot-"))
            .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
            .collect();
        if shots.len() > SHOTS_KEPT {
            shots.sort();
            let extra = shots.len() - SHOTS_KEPT;
            for (_, old) in shots.into_iter().take(extra) {
                if old != path {
                    let _ = std::fs::remove_file(old);
                }
            }
        }
    }
    Some(path)
}

/// `browser_wait`: `ms`, `text`, `selector`, or `idle` (no requests in flight).
pub async fn wait(ctx: Ctx, params: Value) -> Result<Value, String> {
    ensure_domains(&ctx).await?;
    let timeout = Duration::from_millis(params.get("timeout_ms").and_then(Value::as_u64).unwrap_or(10_000));
    if let Some(ms) = params.get("ms").and_then(Value::as_u64) {
        ctx.sleep(Duration::from_millis(ms.min(30_000))).await;
        return Ok(json!({"waited": true}));
    }
    if params.get("idle").and_then(Value::as_bool).unwrap_or(false) {
        settle(&ctx).await;
        return Ok(json!({"waited": true}));
    }
    let body = if let Some(text) = params.get("text").and_then(Value::as_str) {
        format!("return (document.body && document.body.innerText || '').includes({})", Value::String(text.to_owned()))
    } else if let Some(selector) = params.get("selector").and_then(Value::as_str) {
        format!("return !!document.querySelector({})", Value::String(selector.to_owned()))
    } else {
        return Err(String::from("browser_wait needs ms, text, selector or idle"));
    };
    let started = ctx.now();
    loop {
        if evaluate(&ctx, &body).await?.as_bool().unwrap_or(false) {
            return Ok(json!({"waited": true}));
        }
        if ctx.now().duration_since(started) > timeout {
            return Err(format!("not there after {} ms", timeout.as_millis()));
        }
        ctx.sleep(Duration::from_millis(200)).await;
    }
}

/// `browser_run`: JS with `page`-side access for 30 s. On a page that isn't this
/// machine's it asks first: a script could do anything an approval guards.
pub async fn run(ctx: Ctx, params: Value) -> Result<Value, String> {
    let code = params.get("code").and_then(Value::as_str).ok_or("browser_run needs code")?.to_owned();
    let url = page_url(&ctx).await?;
    let host = policy::host_of(&url);
    match baaz_core::browser_prefs::agents::current().site(&host) {
        Some(baaz_core::browser_prefs::agents::SiteRule::Never) => return Ok(policy::refused_answer(&host)),
        Some(baaz_core::browser_prefs::agents::SiteRule::Always) => {}
        None if !policy::is_local(&url) && !ask(&ctx, Reason::Script, &url).await => {
            return Ok(policy::stopped_answer(Reason::Script, &Target { name: url, ..Target::default() }));
        }
        None => {}
    }
    let answer = ctx
        .call(
            "Runtime.evaluate",
            json!({"expression": format!("(async () => {{\n{code}\n}})()"), "awaitPromise": true, "returnByValue": true, "userGesture": true, "timeout": 30_000}),
        )
        .await?;
    if let Some(details) = answer.get("exceptionDetails") {
        return Err(details
            .pointer("/exception/description")
            .or_else(|| details.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("the script failed")
            .to_owned());
    }
    let value = answer.pointer("/result/value").cloned().unwrap_or(Value::Null);
    let mut result = json!({"result": snapshot::fence(&value.to_string())});
    if answer.pointer("/result/type").and_then(Value::as_str) == Some("undefined") {
        result["note"] = "The script ran and returned nothing. Its code is a function's body: end it with `return <value>` to get an answer.".into();
    }
    Ok(result)
}

/// Why a `browser_fetch` of another site failed, for the agent: the fetch runs in the page, so a site that does not let
/// other pages read it refuses it, and the browser's own words ("Failed to
/// fetch") say nothing about that. `None` when the page is on `url`'s site.
pub fn other_site_refusal(page: &str, url: &str) -> Option<String> {
    let origin = |address: &str| {
        let (scheme, rest) = address.split_once("://")?;
        Some(format!("{scheme}://{}", rest.split(['/', '?', '#']).next()?).to_lowercase())
    };
    // A relative address is the page's own site.
    let wanted = origin(url)?;
    let here = origin(page).unwrap_or_else(|| "a blank page".to_owned());
    (wanted != here).then(|| format!("{wanted} does not let a page on {here} read it. browser_fetch reads the open page's own site; open {url} with browser_navigate and read it with browser_read."))
}

/// `browser_fetch`: a GET with the page's cookies, opening no tab. It runs
/// in the page, under the page's origin rules.
pub async fn fetch(ctx: Ctx, params: Value) -> Result<Value, String> {
    let url = params.get("url").and_then(Value::as_str).ok_or("browser_fetch needs url")?;
    // A fetch carries the page's cookies: the same gate as opening the page.
    if let Some(stopped) = gate_open(&ctx, url).await {
        return Ok(stopped);
    }
    let max = params.get("max_chars").and_then(Value::as_u64).unwrap_or(20_000);
    let body = format!(
        "const r = await fetch({}, {{credentials: 'include'}}); const t = await r.text(); return {{status: r.status, type: r.headers.get('content-type'), text: t.slice(0, {max})}}",
        Value::String(url.to_owned())
    );
    let answer = match evaluate(&ctx, &body).await {
        Ok(answer) => answer,
        Err(why) => {
            let page = page_url(&ctx).await.unwrap_or_default();
            return Err(other_site_refusal(&page, url).unwrap_or(why));
        }
    };
    Ok(json!({"status": answer["status"], "type": answer["type"],
        "text": snapshot::fence(answer["text"].as_str().unwrap_or(""))}))
}

fn since_action(params: &Value) -> bool {
    params.get("since").and_then(Value::as_str) == Some("last_action")
}

/// `browser_console`.
pub async fn console(ctx: Ctx, params: Value) -> Result<Value, String> {
    ensure_domains(&ctx).await?;
    let errors_only = params.get("errors_only").and_then(Value::as_bool).unwrap_or(false);
    Ok(ctx.tab.borrow().log.console_json(since_action(&params), errors_only))
}

/// `browser_errors`.
pub async fn errors(ctx: Ctx, params: Value) -> Result<Value, String> {
    ensure_domains(&ctx).await?;
    Ok(ctx.tab.borrow().log.errors_json(since_action(&params)))
}

/// `browser_network`. With `body_of`, one response's body.
pub async fn network(ctx: Ctx, params: Value) -> Result<Value, String> {
    ensure_domains(&ctx).await?;
    if let Some(id) = params.get("body_of").and_then(Value::as_str) {
        let answer = ctx.call("Network.getResponseBody", json!({"requestId": id})).await?;
        let body = answer.get("body").and_then(Value::as_str).unwrap_or("");
        return Ok(json!({"body": snapshot::fence(&body.chars().take(20_000).collect::<String>()),
            "base64": answer.get("base64Encoded")}));
    }
    let failed_only = params.get("failed_only").and_then(Value::as_bool).unwrap_or(false);
    Ok(ctx.tab.borrow().log.network_json(since_action(&params), failed_only))
}

/// The height a window gets when only its width is named: a phone's under
/// [`PHONE`].
pub(super) fn height_at(width: u32) -> i32 {
    if width < PHONE { 844 } else { 900 }
}

/// `browser_emulate`: viewport or device, dark, offline; `reset` clears them.
pub async fn emulate(ctx: Ctx, params: Value) -> Result<Value, String> {
    if params.get("reset").and_then(Value::as_bool).unwrap_or(false) {
        ctx.call("Emulation.clearDeviceMetricsOverride", json!({})).await?;
        ctx.call("Emulation.setEmulatedMedia", json!({"features": []})).await?;
        ctx.call("Network.emulateNetworkConditions", json!({"offline": false, "latency": 0, "downloadThroughput": -1, "uploadThroughput": -1})).await?;
        ctx.tab.borrow_mut().viewport_width = None;
        return Ok(json!({"reset": true}));
    }
    let device = params.get("device").and_then(Value::as_str);
    let preset = match device {
        Some("phone") => Some((390, 844, 3.0, true)),
        Some("tablet") => Some((820, 1180, 2.0, true)),
        Some("desktop") => Some((1440, 900, 2.0, false)),
        Some(other) => return Err(format!("unknown device {other}: phone, tablet or desktop")),
        None => None,
    };
    let width = params.get("width").and_then(Value::as_i64);
    let height = params.get("height").and_then(Value::as_i64);
    if preset.is_none() && width.is_none() && height.is_some() {
        return Err("browser_emulate needs width with height".into());
    }
    if preset.is_some() || width.is_some() {
        let w = width.unwrap_or(0) as i32;
        let h = height.map_or_else(|| height_at(w as u32), |h| h as i32);
        let (w, h, scale, mobile) = preset.unwrap_or((w, h, 1.0, false));
        ctx.call(
            "Emulation.setDeviceMetricsOverride",
            json!({"width": w, "height": h, "deviceScaleFactor": scale, "mobile": mobile}),
        )
        .await?;
        ctx.tab.borrow_mut().viewport_width = Some(w.into());
    }
    if let Some(dark) = params.get("dark").and_then(Value::as_bool) {
        let scheme = if dark { "dark" } else { "light" };
        ctx.call("Emulation.setEmulatedMedia", json!({"features": [{"name": "prefers-color-scheme", "value": scheme}]})).await?;
    }
    if let Some(offline) = params.get("offline").and_then(Value::as_bool) {
        ctx.call("Network.enable", json!({})).await?;
        ctx.call("Network.emulateNetworkConditions", json!({"offline": offline, "latency": 0, "downloadThroughput": -1, "uploadThroughput": -1})).await?;
    }
    Ok(json!({"emulating": true}))
}

/// `browser_ask`: the person does what only they can (login, captcha, OTP, confirm),
/// and this answers when they press Done.
pub async fn ask_tool(ctx: Ctx, params: Value) -> Result<Value, String> {
    let message = params.get("message").and_then(Value::as_str).unwrap_or("Needs you").to_owned();
    let kind = params.get("kind").and_then(Value::as_str).unwrap_or("confirm").to_owned();
    let approval = kind == "confirm";
    let done = ctx.ask_person(PersonAsk { kind, detail: message, approval }).await;
    Ok(json!({"done": done}))
}

/// `browser_upload`: always asks.
pub async fn upload(ctx: Ctx, params: Value) -> Result<Value, String> {
    let reference = params.get("ref").and_then(Value::as_str).ok_or("browser_upload needs ref")?;
    let node = ctx.tab.borrow().refs.node_for(reference).ok_or_else(|| format!("unknown ref {reference}"))?;
    let files: Vec<String> = params
        .get("files")
        .and_then(Value::as_array)
        .map(|files| files.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default();
    if files.is_empty() {
        return Err(String::from("browser_upload needs files"));
    }
    let detail = files.join(", ");
    if !ask(&ctx, Reason::Upload, &detail).await {
        return Ok(policy::stopped_answer(Reason::Upload, &Target { name: detail, ..Target::default() }));
    }
    ctx.call("DOM.setFileInputFiles", json!({"backendNodeId": node, "files": files})).await?;
    Ok(json!({"uploaded": files.len()}))
}

#[cfg(test)]
mod tests {
    use super::super::script::{run as run_job, run_deciding};
    use super::super::{Job, TabAgent, TabHandle};
    use super::*;

    fn tab() -> TabHandle {
        TabHandle::default()
    }

    fn checkout_tree() -> Value {
        json!({"nodes": [
            {"nodeId":"1","role":{"value":"RootWebArea"},"name":{"value":""},"childIds":["2","3"],"backendDOMNodeId":1},
            {"nodeId":"2","parentId":"1","role":{"value":"button"},"name":{"value":"Pay €97"},"childIds":[],"backendDOMNodeId":2},
            {"nodeId":"3","parentId":"1","role":{"value":"button"},"name":{"value":"Next"},"childIds":[],"backendDOMNodeId":3},
        ]})
    }

    /// A page that answers everything an action needs.
    fn page(method: &str, params: &Value) -> Result<Value, String> {
        Ok(match method {
            "Page.getFrameTree" => json!({"frameTree": {"frame": {"id": "main"}}}),
            "Accessibility.getFullAXTree" => checkout_tree(),
            "DOM.getBoxModel" => json!({"model": {"content": [10.0, 10.0, 30.0, 10.0, 30.0, 30.0, 10.0, 30.0]}}),
            "DOM.resolveNode" => {
                json!({"object": {"objectId": format!("node-{}", params["backendNodeId"])}})
            }
            "Runtime.callFunctionOn" => {
                let name = if params["objectId"] == "node-2" { "Pay €97" } else { "Next" };
                json!({"result": {"value": {"name": name}}})
            }
            "Runtime.evaluate" => json!({"result": {"value": {"url": "http://localhost/", "title": "T"}}}),
            _ => json!({}),
        })
    }

    /// docs/90 11.8: a fetch another site refuses says so, and what
    /// to do instead; on the page's own site the real failure stands.
    /// a page with no background of its own is white in its picture.
    #[test]
    fn a_see_through_picture_gets_a_white_ground() {
        use base64::Engine as _;
        let engine = base64::engine::general_purpose::STANDARD;
        let png = |fill: image::Rgba<u8>| {
            let mut page = image::RgbaImage::from_pixel(4, 2, fill);
            page.put_pixel(0, 0, image::Rgba([0, 0, 0, 255]));
            let mut out = std::io::Cursor::new(Vec::new());
            page.write_to(&mut out, image::ImageFormat::Png).expect("writes");
            engine.encode(out.into_inner())
        };
        let (fixed, width) = fit_png(&png(image::Rgba([0, 0, 0, 0])), 100).expect("it is redrawn");
        let fixed = image::load_from_memory(&engine.decode(fixed).expect("base64")).expect("a picture").to_rgba8();
        assert_eq!((width, fixed.height()), (4, 2), "at its own size");
        assert_eq!((fixed.get_pixel(0, 0).0, fixed.get_pixel(3, 1).0), ([0, 0, 0, 255], [255; 4]));
        assert!(fit_png(&png(image::Rgba([9, 9, 9, 255])), 100).is_none(), "one that is whole stays as it is");
    }

    #[test]
    fn a_fetch_of_another_site_says_why_it_failed() {
        let failing = |method: &str, params: &Value| {
            let expression = params["expression"].as_str().unwrap_or_default();
            Ok(match method {
                "Runtime.evaluate" if expression.contains("await fetch(") => json!({"exceptionDetails": {"exception": {"description": "TypeError: Failed to fetch"}}}),
                "Runtime.evaluate" => json!({"result": {"value": "https://news.example/show"}}),
                _ => json!({}),
            })
        };
        let fetch_of = |url: &str| run_job(Job::new(tab(), { let url = url.to_owned(); move |ctx| fetch(ctx, json!({"url": url})) }), failing).1.expect_err("failed");
        let other = fetch_of("https://other.example/a?b");
        assert!(other.contains("https://other.example does not let a page on https://news.example read it") && other.contains("browser_navigate"), "{other}");
        assert_eq!(fetch_of("https://news.example/api"), "TypeError: Failed to fetch");
        assert_eq!(fetch_of("/api/items"), "TypeError: Failed to fetch", "a relative address is the page's own site");
        assert!(other_site_refusal("about:blank", "https://a.example/").expect("another site").contains("a blank page"));
    }

    #[test]
    fn a_click_is_a_real_pointer_sequence_at_the_elements_centre() {
        let agent = tab();
        let (_, result) = run_job(Job::new(agent.clone(), |ctx| snapshot(ctx, json!({}))), page);
        assert!(result.unwrap()["snapshot"].as_str().unwrap().contains("[ref=e2]"));
        let (calls, result) = run_job(Job::new(agent, |ctx| act(ctx, json!({"action":"click","ref":"e2"}))), page);
        assert_eq!(result.unwrap()["effect"], "none");
        let pointer: Vec<_> = calls.iter().filter(|(method, _)| method == "Input.dispatchMouseEvent").collect();
        let kinds: Vec<_> = pointer.iter().map(|(_, params)| params["type"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["mouseMoved", "mousePressed", "mouseReleased"]);
        assert_eq!(pointer[1].1["x"], 20.0);
        assert_eq!(pointer[1].1["y"], 20.0);
    }

    /// the agent cursor's point is where the action landed —
    /// the element's centre — and an action the person refused moves it
    /// nowhere.
    #[test]
    fn the_cursor_point_is_where_the_action_landed() {
        let agent = tab();
        let _ = run_job(Job::new(agent.clone(), |ctx| snapshot(ctx, json!({}))), page);
        assert_eq!(agent.borrow().last_point, None, "a snapshot acts nowhere");
        let _ = run_deciding(Job::new(agent.clone(), |ctx| act(ctx, json!({"action":"click","ref":"e1"}))), page, |_| false);
        assert_eq!(agent.borrow().last_point, None, "a refused Pay moves nothing");
        let _ = run_job(Job::new(agent.clone(), |ctx| act(ctx, json!({"action":"click","ref":"e2"}))), page);
        assert_eq!(agent.borrow().last_point, Some((20.0, 20.0)), "the click's point");
        let _ = run_job(Job::new(agent.clone(), |ctx| act(ctx, json!({"action":"scroll","x":120.0,"y":300.0}))), page);
        assert_eq!(agent.borrow().last_point, Some((120.0, 300.0)), "a scroll lands where it wheels");
    }

    #[test]
    fn pay_stops_for_the_person_and_nothing_is_clicked_when_they_say_no() {
        let agent = tab();
        let _ = run_job(Job::new(agent.clone(), |ctx| snapshot(ctx, json!({}))), page);
        let outcome = run_deciding(Job::new(agent, |ctx| act(ctx, json!({"action":"click","ref":"e1"}))), page, |_| false);
        assert_eq!(outcome.asks.len(), 1);
        assert_eq!(outcome.asks[0].kind, "Pay");
        assert_eq!(outcome.asks[0].detail, "Pay €97");
        let answer = outcome.result.unwrap();
        assert_eq!(answer["stopped"], "needs_approval");
        assert!(!outcome.calls.iter().any(|(method, _)| method == "Input.dispatchMouseEvent"), "not one input event");
    }

    #[test]
    fn pay_goes_through_when_they_allow_it() {
        let agent = tab();
        let _ = run_job(Job::new(agent.clone(), |ctx| snapshot(ctx, json!({}))), page);
        let outcome = run_deciding(Job::new(agent, |ctx| act(ctx, json!({"action":"click","ref":"e1"}))), page, |_| true);
        assert_eq!(outcome.asks.len(), 1);
        assert!(outcome.calls.iter().any(|(method, _)| method == "Input.dispatchMouseEvent"));
    }

    /// Owner 2026-11-29: acting in, or navigating, a tab of the person's
    /// asks nothing; a Pay there asks once, not twice.
    #[test]
    fn the_persons_tab_asks_nothing_and_a_pay_there_asks_once() {
        let agent = tab();
        let _ = run_job(Job::new(agent.clone(), |ctx| snapshot(ctx, json!({}))), page);
        let click = run_deciding(Job::new(agent.clone(), |ctx| act(ctx, json!({"action":"click","ref":"e2"}))), page, |_| false);
        assert!(click.asks.is_empty(), "{:?}", click.asks.iter().map(|a| &a.kind).collect::<Vec<_>>());
        assert!(click.calls.iter().any(|(method, _)| method == "Input.dispatchMouseEvent"));
        let away = run_deciding(Job::new(agent.clone(), |ctx| navigate(ctx, "https://elsewhere.example/".into())), page, |_| false);
        assert!(away.asks.is_empty());
        let pay = run_deciding(Job::new(agent, |ctx| act(ctx, json!({"action":"click","ref":"e1"}))), page, |_| true);
        assert_eq!(pay.asks.len(), 1, "one question");
        assert_eq!(pay.asks[0].kind, "Pay");
    }

    #[test]
    fn an_ordinary_button_asks_nothing() {
        let agent = tab();
        let _ = run_job(Job::new(agent.clone(), |ctx| snapshot(ctx, json!({}))), page);
        let outcome = run_deciding(Job::new(agent, |ctx| act(ctx, json!({"action":"click","ref":"e2"}))), page, |_| false);
        assert!(outcome.asks.is_empty());
    }

    #[test]
    fn typing_in_a_plain_field_asks_nothing_but_a_password_field_does() {
        let agent = tab();
        let _ = run_job(Job::new(agent.clone(), |ctx| snapshot(ctx, json!({}))), page);
        let plain = run_deciding(
            Job::new(agent.clone(), |ctx| act(ctx, json!({"action":"fill","ref":"e2","text":"hi"}))),
            page,
            |_| false,
        );
        assert!(plain.asks.is_empty());
        assert!(plain.calls.iter().any(|(method, params)| method == "Input.insertText" && params["text"] == "hi"));
        let password = |method: &str, params: &Value| {
            if method == "Runtime.callFunctionOn" {
                return Ok(json!({"result": {"value": {"name": "Password", "input_type": "password"}}}));
            }
            page(method, params)
        };
        let stopped = run_deciding(
            Job::new(agent, |ctx| act(ctx, json!({"action":"fill","ref":"e2","text":"secret"}))),
            password,
            |_| false,
        );
        assert_eq!(stopped.asks[0].kind, "Sign in");
        assert!(!stopped.calls.iter().any(|(method, _)| method == "Input.insertText"));
    }

    /// docs/90 2.5 (AT I3): filling a five-field form and pressing
    /// Submit asks the person once — the Submit, as Send — and typing into
    /// the ordinary fields asks nothing.
    #[test]
    fn a_form_with_five_fields_asks_once_for_its_submit() {
        const FIELDS: [&str; 5] = ["Name", "Email", "Phone", "Company", "Message"];
        let form = |method: &str, params: &Value| -> Result<Value, String> {
            Ok(match method {
                "Accessibility.getFullAXTree" => {
                    let mut nodes = vec![json!({"nodeId":"1","role":{"value":"RootWebArea"},"name":{"value":""},"childIds":["2","3","4","5","6","7"],"backendDOMNodeId":1})];
                    for (n, name) in FIELDS.iter().enumerate() {
                        let id = n + 2;
                        nodes.push(json!({"nodeId": id.to_string(),"parentId":"1","role":{"value":"textbox"},"name":{"value":name},"childIds":[],"backendDOMNodeId":id}));
                    }
                    nodes.push(json!({"nodeId":"7","parentId":"1","role":{"value":"button"},"name":{"value":"Submit"},"childIds":[],"backendDOMNodeId":7}));
                    json!({"nodes": nodes})
                }
                "Runtime.callFunctionOn" => {
                    let node: usize = params["objectId"].as_str().and_then(|id| id.strip_prefix("node-")).and_then(|n| n.parse().ok()).unwrap_or(0);
                    match FIELDS.get(node.wrapping_sub(2)) {
                        Some(name) => json!({"result": {"value": {"name": name, "input_type": "text", "in_form": true}}}),
                        None => json!({"result": {"value": {"name": "Submit", "input_type": "submit", "in_form": true}}}),
                    }
                }
                _ => return page(method, params),
            })
        };
        let agent = tab();
        let _ = run_job(Job::new(agent.clone(), |ctx| snapshot(ctx, json!({}))), form);
        let mut asks = Vec::new();
        for (n, text) in ["Ada", "ada@example.com", "555 0100", "Acme", "Hello"].into_iter().enumerate() {
            let reference = format!("e{}", n + 1);
            let fill = run_deciding(Job::new(agent.clone(), move |ctx| act(ctx, json!({"action":"fill","ref":reference,"text":text}))), form, |_| true);
            assert!(fill.calls.iter().any(|(method, params)| method == "Input.insertText" && params["text"] == text), "field {n} typed");
            asks.extend(fill.asks);
        }
        let submit = run_deciding(Job::new(agent, |ctx| act(ctx, json!({"action":"click","ref":"e6"}))), form, |_| true);
        assert!(submit.calls.iter().any(|(method, _)| method == "Input.dispatchMouseEvent"), "the Submit is pressed once allowed");
        asks.extend(submit.asks);
        assert_eq!(asks.iter().map(|ask| ask.kind.as_str()).collect::<Vec<_>>(), ["Send"], "one card, for the Submit");
    }

    /// docs/90 a click by its place is judged by the element there,
    /// never by the one that has the focus.
    #[test]
    fn a_pay_button_pressed_by_its_place_asks() {
        let there = |method: &str, params: &Value| {
            let expression = params["expression"].as_str().unwrap_or_default();
            if method == "Runtime.evaluate" && expression.contains("elementFromPoint") {
                assert!(expression.ends_with("(300, 200)"), "{expression}");
                return Ok(json!({"result": {"objectId": "node-2"}}));
            }
            if method == "Runtime.evaluate" && expression == "document.activeElement" {
                return Ok(json!({"result": {"objectId": "node-1"}}));
            }
            page(method, params)
        };
        let outcome = run_deciding(Job::new(tab(), |ctx| act(ctx, json!({"action":"click","x":300,"y":200}))), there, |_| false);
        assert_eq!(outcome.asks[0].kind, "Pay");
        assert!(!outcome.calls.iter().any(|(method, _)| method == "Input.dispatchMouseEvent"), "not pressed");
    }

    /// docs/90 a dropdown's own list is a macOS menu that stops the
    /// page, so no click or key opens it: a click answers the options, an
    /// arrow moves the choice in the page, Tab stays a key.
    #[test]
    fn a_dropdown_never_opens_its_native_list() {
        let select = |method: &str, params: &Value| {
            if method == "Runtime.evaluate" && params["expression"] == "document.activeElement" {
                return Ok(json!({"result": {"objectId": "node-9"}}));
            }
            if method == "Runtime.callFunctionOn" {
                return Ok(if params["functionDeclaration"] == DROPDOWN {
                    json!({"result": {"value": {"chosen": "All habits", "options": ["All habits (value all)", "Read"]}}})
                } else {
                    json!({"result": {"value": {"name": "All habits", "dropdown": true}}})
                });
            }
            page(method, params)
        };
        let native = |calls: &[(String, Value)]| calls.iter().any(|(method, params)| method == "Input.dispatchKeyEvent" || (method == "Input.dispatchMouseEvent" && params["type"] == "mousePressed"));
        let (calls, answer) = run_job(Job::new(tab(), |ctx| act(ctx, json!({"action":"click","x":30,"y":20}))), |method: &str, params: &Value| {
            if method == "Runtime.evaluate" && params["expression"].as_str().is_some_and(|e| e.contains("elementFromPoint")) {
                return Ok(json!({"result": {"objectId": "node-9"}}));
            }
            select(method, params)
        });
        let answer = answer.expect("answered");
        assert!(answer["changes"].as_str().unwrap().contains("All habits (value all), Read") && answer["note"].as_str().unwrap().contains("select"), "{answer}");
        assert!(!native(&calls));
        for (key, moved) in [("ArrowDown", json!("ArrowDown")), ("r", json!("r")), ("Space", Value::Null)] {
            let (calls, answer) = run_job(Job::new(tab(), move |ctx| act(ctx, json!({"action":"press","key":key}))), select);
            answer.expect("answered");
            assert!(!native(&calls), "{key}");
            let asked = calls.iter().find(|(_, params)| params["functionDeclaration"] == DROPDOWN).expect("in the page");
            assert_eq!(asked.1["arguments"][0]["value"], moved, "{key}");
        }
        let (calls, _) = run_job(Job::new(tab(), |ctx| act(ctx, json!({"action":"press","key":"Tab"}))), select);
        assert!(native(&calls), "Tab is a key");
    }

    #[test]
    fn enter_in_a_payment_form_asks_because_it_submits() {
        let agent = tab();
        let form = |method: &str, params: &Value| {
            if method == "Runtime.evaluate" && params["expression"] == "document.activeElement" {
                return Ok(json!({"result": {"objectId": "focused"}}));
            }
            if method == "Runtime.callFunctionOn" {
                return Ok(json!({"result": {"value": {"name": "Coupon", "form_has_card": true}}}));
            }
            page(method, params)
        };
        let outcome = run_deciding(Job::new(agent, |ctx| act(ctx, json!({"action":"press","key":"Enter"}))), form, |_| false);
        assert_eq!(outcome.asks[0].kind, "Pay");
        assert!(!outcome.calls.iter().any(|(method, _)| method == "Input.dispatchKeyEvent"));
    }

    /// docs/90 2.9: a default `browser_read` of a long page is a
    /// capped outline — title, headings, links, the start of the text and
    /// how much more there is — whatever the page answers; `detail: true`
    /// gives the text, up to `max_chars`.
    #[test]
    fn a_default_read_is_a_capped_summary_and_detail_reads_the_text() {
        let long = "lorem ipsum dolor sit amet ".repeat(4000);
        let page = move |method: &str, params: &Value| -> Result<Value, String> {
            if method != "Runtime.evaluate" {
                return page(method, params);
            }
            let expression = params["expression"].as_str().unwrap_or("");
            let value = if expression.contains("querySelectorAll('h1,h2,h3')") {
                // A page that ignores the script's own limits.
                let headings: Vec<Value> = (0..500).map(|n| json!(format!("h2: Section {n} {}", "x".repeat(300)))).collect();
                let links: Vec<Value> = (0..500).map(|n| json!({"text": format!("link {n} {}", "y".repeat(300)), "href": format!("https://example.com/{n}/{}", "z".repeat(400))})).collect();
                json!({"url": "https://example.com/long", "title": "A long page", "headings": headings, "links": links, "link_count": 500, "text": long.clone(), "text_chars": long.len()})
            } else if expression.contains("innerText") {
                json!(long.clone())
            } else {
                json!({"url": "https://example.com/long", "title": "A long page"})
            };
            Ok(json!({"result": {"value": value}}))
        };
        let (_, summary) = run_job(Job::new(tab(), |ctx| read(ctx, json!({}))), page.clone());
        let summary = summary.unwrap();
        let size = summary.to_string().chars().count();
        assert!(size <= READ_SUMMARY_CAP, "{size} characters");
        assert_eq!(summary["title"], "A long page");
        assert_eq!(summary["headings"].as_array().unwrap().len(), READ_SUMMARY_HEADINGS);
        assert_eq!(summary["links"].as_array().unwrap().len(), READ_SUMMARY_LINKS);
        assert!(summary["text"].as_str().unwrap().contains("lorem ipsum"));
        assert!(summary["more"].as_str().unwrap().contains("detail: true"), "{summary}");
        let (_, full) = run_job(Job::new(tab(), |ctx| read(ctx, json!({"detail": true}))), page);
        let full = full.unwrap();
        assert!(full["text"].as_str().unwrap().chars().count() > 8000 - 1, "the text, up to the default 8000");
        assert!(full.get("headings").is_none());
    }

    #[test]
    fn a_navigation_before_the_action_is_not_the_actions_effect() {
        let agent = tab();
        let _ = run_job(Job::new(agent.clone(), |ctx| snapshot(ctx, json!({}))), page);
        agent.borrow_mut().log.absorb("Page.frameNavigated", &json!({"frame": {"id": "main"}}));
        let (_, result) = run_job(Job::new(agent, |ctx| act(ctx, json!({"action":"hover","ref":"e2"}))), page);
        assert_eq!(result.unwrap()["navigated"], false);
    }

    #[test]
    fn an_unknown_ref_says_to_take_a_new_snapshot() {
        let (_, result) = run_job(Job::new(tab(), |ctx| act(ctx, json!({"action":"click","ref":"e9"}))), page);
        assert!(result.unwrap_err().contains("new snapshot"));
    }

    #[test]
    fn navigate_waits_for_the_load_event() {
        let agent = tab();
        let log_owner = agent.clone();
        let (calls, result) = run_job(Job::new(agent, |ctx| navigate(ctx, "http://localhost:5173/".into())), move |method, params| {
            if method == "Page.navigate" {
                log_owner.borrow_mut().log.absorb("Page.loadEventFired", &json!({}));
                return Ok(json!({"loaderId": "l1"}));
            }
            page(method, params)
        });
        assert_eq!(result.unwrap()["url"], "http://localhost/");
        assert!(calls.iter().any(|(method, params)| method == "Page.navigate" && params["url"] == "http://localhost:5173/"));
    }

    /// docs/90 6.6: landing on a sign-in page, navigate and
    /// snapshot say `login_wall` and how to hand over; a normal page says
    /// nothing of it.
    #[test]
    fn a_login_wall_is_reported_by_navigate_and_snapshot() {
        let landed = |url: &'static str, title: &'static str, password: bool| {
            let agent = tab();
            let log_owner = agent.clone();
            let answer = move |method: &str, params: &Value| {
                if method == "Page.navigate" {
                    log_owner.borrow_mut().log.absorb("Page.loadEventFired", &json!({}));
                    return Ok(json!({"loaderId": "l1"}));
                }
                if method == "Runtime.evaluate" {
                    return Ok(json!({"result": {"value": {"url": url, "title": title, "password": password}}}));
                }
                page(method, params)
            };
            let (_, navigated) = run_job(Job::new(agent.clone(), |ctx| navigate(ctx, url.into())), answer.clone());
            let (_, read) = run_job(Job::new(agent, |ctx| snapshot(ctx, json!({}))), answer);
            (navigated.unwrap(), read.unwrap())
        };
        let (navigated, read) = landed("https://github.com/login?return_to=%2Fsettings", "Sign in to GitHub · GitHub", true);
        for out in [&navigated, &read] {
            assert_eq!(out["login_wall"], true, "{out}");
            assert_eq!(out["next"], "call browser_ask kind=login; the person signs in here");
        }
        assert_eq!(navigated["title"], "Sign in to GitHub · GitHub");
        assert!(navigated.get("password").is_none(), "only the url, the title and the wall");
        let (navigated, read) = landed("https://github.com/latekaapi/baaz/pull/7", "Fix the export · Pull Request #7", false);
        for out in [&navigated, &read] {
            assert!(out.get("login_wall").is_none() && out.get("next").is_none(), "{out}");
        }
    }

    /// A page on this Mac is never the one the browser kept; the web's is.
    #[test]
    fn a_page_on_this_mac_is_loaded_afresh() {
        for (url, afresh) in [("http://localhost:60990/calm.html", true), ("https://example.com/", false)] {
            let answer = |method: &str, params: &Value| if method == "Page.navigate" { Ok(json!({})) } else { page(method, params) };
            let (calls, _) = run_job(Job::new(tab(), move |ctx| navigate(ctx, url.into())), answer);
            let at = |name: &str| calls.iter().position(|(method, _)| method == name).unwrap_or_else(|| panic!("{name}: {calls:?}"));
            assert_eq!(calls[at("Network.setCacheDisabled")].1["cacheDisabled"], afresh, "{url}");
            assert!(at("Network.enable") < at("Network.setCacheDisabled") && at("Network.setCacheDisabled") < at("Page.navigate"));
        }
    }

    /// `browser_emulate` with a width alone set nothing and answered that it had.
    #[test]
    fn a_width_alone_is_emulated() {
        for (params, size) in [(json!({"width": 390}), (390, 844)), (json!({"width": 1280}), (1280, 900)), (json!({"width": 390, "height": 600}), (390, 600))] {
            let (calls, result) = run_job(Job::new(tab(), move |ctx| emulate(ctx, params)), page);
            result.expect("set");
            let set = &calls.iter().find(|(method, _)| method == "Emulation.setDeviceMetricsOverride").expect("the metrics").1;
            assert_eq!((set["width"].as_i64(), set["height"].as_i64()), (Some(size.0), Some(size.1)));
        }
        let (calls, result) = run_job(Job::new(tab(), |ctx| emulate(ctx, json!({"height": 600}))), page);
        assert!(result.unwrap_err().contains("width") && calls.is_empty());
    }

    #[test]
    fn a_failed_navigation_says_why() {
        let answer = |method: &str, params: &Value| {
            if method == "Page.navigate" {
                return Ok(json!({"errorText": "net::ERR_CONNECTION_REFUSED"}));
            }
            page(method, params)
        };
        let (_, result) = run_job(Job::new(tab(), |ctx| navigate(ctx, "http://localhost:1/".into())), answer);
        assert!(result.unwrap_err().contains("ERR_CONNECTION_REFUSED"));
    }

    #[test]
    fn console_and_errors_read_the_tabs_log() {
        let agent = tab();
        agent.borrow_mut().log.absorb("Runtime.consoleAPICalled", &json!({"type":"error","args":[{"value":"boom"}]}));
        let (_, result) = run_job(Job::new(agent, |ctx| console(ctx, json!({}))), page);
        assert_eq!(result.unwrap()["lines"][0]["text"], "boom");
    }

    #[test]
    fn a_script_on_someone_elses_page_asks_and_on_localhost_does_not() {
        let at = |url: &'static str| {
            move |method: &str, params: &Value| {
                if method == "Runtime.evaluate" && params["expression"].as_str().unwrap_or("").contains("location.href") {
                    return Ok(json!({"result": {"value": url}}));
                }
                page(method, params)
            }
        };
        let local = run_deciding(Job::new(tab(), |ctx| run(ctx, json!({"code":"return 1"}))), at("http://localhost:5173/"), |_| false);
        assert!(local.asks.is_empty());
        let remote = run_deciding(Job::new(tab(), |ctx| run(ctx, json!({"code":"return 1"}))), at("https://shop.example/"), |_| false);
        assert_eq!(remote.asks[0].kind, "Run a script");
        assert_eq!(remote.result.unwrap()["stopped"], "needs_approval");
    }

    #[test]
    fn a_saved_shot_is_a_file_and_the_dir_stays_bounded() {
        let dir = std::env::temp_dir().join(format!("baaz-shots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            file_url(std::path::Path::new("/Users/a/Library/Application Support/baaz/shot-1.png")),
            "file:///Users/a/Library/Application%20Support/baaz/shot-1.png"
        );
        let first = save_shot(&dir, "QUJD").expect("saved");
        assert_eq!(std::fs::read(&first).unwrap(), b"ABC");
        assert!(save_shot(&dir, "not base64!").is_none(), "bad data writes nothing");
        for _ in 0..SHOTS_KEPT + 5 {
            save_shot(&dir, "QUJD").expect("saved");
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), SHOTS_KEPT);
        let _ = std::fs::remove_dir_all(&dir);
    }


    #[test]
    fn a_screenshot_says_unchanged_only_when_asked_and_only_when_it_is() {
        let agent = tab();
        let image = |method: &str, params: &Value| {
            if method == "Page.captureScreenshot" {
                return Ok(json!({"data": "QUJD"}));
            }
            page(method, params)
        };
        let (_, first) = run_job(Job::new(agent.clone(), |ctx| screenshot(ctx, json!({"if_changed": true}))), image);
        assert_eq!(first.unwrap()["image_base64"], "QUJD");
        let (_, second) = run_job(Job::new(agent.clone(), |ctx| screenshot(ctx, json!({"if_changed": true}))), image);
        assert_eq!(second.unwrap()["unchanged"], true);
        let (_, third) = run_job(Job::new(agent, |ctx| screenshot(ctx, json!({}))), image);
        assert_eq!(third.unwrap()["image_base64"], "QUJD");
    }

    /// a Retina-sized viewport shot comes back with its long
    /// edge at 1,400 px, and a click at a point read off that picture lands
    /// on the page where the picture showed it: a button drawn at
    /// (700, 400) in a 1,400-px-wide shot of a 1,280-CSS-px page is at
    /// (640, 365.7) on the page.
    #[test]
    fn a_shot_is_downscaled_and_a_click_on_it_lands_where_it_showed() {
        use base64::Engine as _;
        let big = image::DynamicImage::new_rgb8(2560, 1600);
        let mut png = std::io::Cursor::new(Vec::new());
        big.write_to(&mut png, image::ImageFormat::Png).expect("png");
        let data = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
        let agent = tab();
        let viewport = move |method: &str, params: &Value| match method {
            "Page.captureScreenshot" => Ok(json!({"data": data.clone()})),
            "Runtime.evaluate" => Ok(json!({"result": {"value": 1280}})),
            _ => page(method, params),
        };
        let (_, shot) = run_job(Job::new(agent.clone(), |ctx| screenshot(ctx, json!({}))), viewport);
        let shot = shot.expect("a shot");
        let bytes = base64::engine::general_purpose::STANDARD.decode(shot["image_base64"].as_str().unwrap()).unwrap();
        let small = image::load_from_memory(&bytes).expect("decodes");
        assert_eq!((small.width(), small.height()), (1400, 875), "the long edge is 1,400 px");
        let (calls, _) = run_job(Job::new(agent, |ctx| act(ctx, json!({"action": "click", "x": 700.0, "y": 400.0}))), page);
        let pressed = calls
            .iter()
            .find(|(method, params)| method == "Input.dispatchMouseEvent" && params["type"] == "mousePressed")
            .expect("a press");
        assert!((pressed.1["x"].as_f64().unwrap() - 640.0).abs() < 1e-9, "{:?}", pressed.1);
        assert!((pressed.1["y"].as_f64().unwrap() - 400.0 * 1280.0 / 1400.0).abs() < 1e-9, "{:?}", pressed.1);
    }

    /// A long page's whole shot came back as a strip 77 px wide.
    #[test]
    fn a_whole_shot_of_a_long_page_is_its_top_and_says_so() {
        let sized = |height: f64| {
            move |method: &str, params: &Value| match method {
                "Page.getLayoutMetrics" => Ok(json!({"cssContentSize": {"width": 1280.0, "height": height}})),
                "Page.captureScreenshot" => Ok(json!({"data": "QUJD"})),
                _ => page(method, params),
            }
        };
        let (calls, shot) = run_job(Job::new(tab(), |ctx| screenshot(ctx, json!({"full": true}))), sized(25_000.0));
        let clip = &calls.iter().find(|(method, _)| method == "Page.captureScreenshot").expect("a capture").1["clip"];
        assert_eq!((clip["width"].as_f64(), clip["height"].as_f64()), (Some(1280.0), Some(3200.0)));
        assert!(shot.expect("a shot")["note"].as_str().expect("a note").contains("25000 px tall; this is its first 3200"));
        let (calls, shot) = run_job(Job::new(tab(), |ctx| screenshot(ctx, json!({"full": true}))), sized(2000.0));
        assert_eq!(calls.iter().find(|(method, _)| method == "Page.captureScreenshot").expect("a capture").1["clip"]["height"], 2000.0);
        assert!(shot.expect("a shot").get("note").is_none(), "a page that fits is whole");
    }

    #[test]
    fn an_element_is_named_from_the_snapshot() {
        let lines = ["- textbox \"Full name\" [required] [ref=e1]".to_owned(), "  - combobox \"Topic\" value=\"Choose\" [ref=e4]".to_owned()];
        assert_eq!(named_element(&lines, "e1").as_deref(), Some("textbox \"Full name\""));
        assert_eq!(named_element(&lines, "e4").as_deref(), Some("combobox \"Topic\""));
        assert_eq!(named_element(&lines, "e9"), None);
    }

    #[test]
    fn a_key_is_read_by_any_of_its_names() {
        let key = |text: &str| parse_key(text).map(|key| (key.name, key.modifiers));
        assert_eq!(key("PageDown"), Ok(("PageDown".into(), 0)));
        assert_eq!(key("page down"), Ok(("PageDown".into(), 0)));
        assert_eq!(key("Shift+Tab"), Ok(("Tab".into(), SHIFT)));
        assert_eq!(key("cmd+a"), Ok(("a".into(), META)));
        assert_eq!(key("+"), Ok(("+".into(), 0)));
        assert_eq!(key("f5"), Ok(("F5".into(), 0)));
        for enter in ["Enter", "Return", "\r", "\n", "NumpadEnter", "Meta+Enter"] {
            assert_eq!(key(enter).expect(enter).0, "Enter", "{enter:?}");
        }
        assert!(key("Print Screen").expect_err("no such key").contains("PageDown"));
        assert_eq!(key_event(&parse_key("PageDown").unwrap())["windowsVirtualKeyCode"], 34);
        assert_eq!(key_event(&parse_key("x").unwrap())["text"], "x");
        assert!(key_event(&parse_key("Meta+a").unwrap()).get("text").is_none(), "a command types nothing");
    }

    /// Enter in a contact form is its Submit, and Space on a button is a
    /// click on it; a space typed in a field is only a space.
    #[test]
    fn a_key_that_presses_a_button_is_judged_as_the_button() {
        let on = |focused: Value| {
            move |method: &str, params: &Value| match method {
                "Runtime.evaluate" if params["expression"] == "document.activeElement" => Ok(json!({"result": {"objectId": "focused"}})),
                "Runtime.callFunctionOn" => Ok(json!({"result": {"value": focused.clone()}})),
                _ => page(method, params),
            }
        };
        let asks = |focused: Value, key: &str| {
            let key = key.to_owned();
            run_deciding(Job::new(tab(), move |ctx| act(ctx, json!({"action": "press", "key": key}))), on(focused), |_| false).asks.len()
        };
        let field = json!({"name": "Your name", "input_type": "text", "in_form": true, "submits_with": "Send message"});
        assert_eq!(asks(field.clone(), "Enter"), 1);
        assert_eq!(asks(field.clone(), "\r"), 1);
        assert_eq!(asks(field.clone(), "Space"), 0);
        assert_eq!(asks(field, "PageDown"), 0);
        assert_eq!(asks(json!({"name": "q", "input_type": "search", "in_form": true, "submits_with": "Search"}), "Enter"), 0);
        assert_eq!(asks(json!({"name": "Delete account", "input_type": "button", "pressable": true}), "Space"), 1);
    }

    #[test]
    fn the_domains_turn_on_once() {
        let agent = TabHandle::new(std::cell::RefCell::new(TabAgent::default()));
        let (first, _) = run_job(Job::new(agent.clone(), |ctx| console(ctx, json!({}))), page);
        assert_eq!(first.iter().filter(|(method, _)| method.ends_with(".enable")).count(), 6);
        let (second, _) = run_job(Job::new(agent, |ctx| console(ctx, json!({}))), page);
        assert!(second.is_empty());
    }
}
