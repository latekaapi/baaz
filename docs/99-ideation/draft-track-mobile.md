# 99 · Track B — Phone companion: build track (draft for the owner, 2026-12-15)

For an Opus agent implementing autonomously. Order of authority: owner messages → §0.2 Forbidden →
[plan.md](plan.md) owner decisions → `CLAUDE.md` rules 1–16 + `CONTRIBUTING.md` → this file → the tracker (§6).
Background: [research-mobile.md](research-mobile.md). Format mirrors `docs/98-astra-fixes/01-handoff.md` +
`02-tracker.csv`: copy §6's CSV to `docs/99-mobile/02-tracker.csv`, keep a `STATUS.md` log beside it.

## 0. Ground rules

### 0.1 Where you work, and the merge line
- Worktree off `main`: `git -C ~/Projects/harness worktree add ~/Projects/c91-wt/m99/harness -b track/mobile main`
  (folder named `harness` so captures match baselines, as 98 §3). Astra works on `plan/98` (`~/Projects/c91-wt/p98`).
- **Pre-merge phase** (now): only new files — `crates/baaz-remote`, `crates/baaz-remote-sim`, `remote/` (relay, PWA,
  protocol vectors), plus the workspace `Cargo.toml` members line (the `Cargo.lock` churn is regenerated after the
  rebase, never hand-merged). No edit under `crates/baaz/src/{app,session,
  settings}*`, `crates/baaz-core`, provider crates, `Harness`, `SessionRuntime`, the registry or settings screens.
- **Post-merge phase**: after `plan/98` lands on `main`, `git rebase main`, re-run all pre-merge gates, then the
  integration rows. Never rebase onto `plan/98` itself.

### 0.2 Forbidden (adds to 98 §4, which applies in full: no fmt, no push, no owner state/bundle, no real CLI in tests …)
- `wrangler login`, `wrangler deploy` (except `--dry-run`), any Cloudflare API call, DNS, buying anything. Owner-gated (§6 `D*`).
- `npx playwright install` or any browser download: use the installed Google Chrome (`channel: 'chrome'`).
- `npm install` of anything not in §4.1's list without asking. Pin exact versions; commit `remote/package-lock.json`.
- Sending real Web Push to a real FCM endpoint before row MB-D3. Any Muse turn. Real turns beyond §7.3's budget.
- Logging plaintext frames, keys, tokens or push bodies anywhere (Rust `baaz_log!`, relay `console.log`, PWA console).
- Hand-rolling a primitive (AES, X25519, HKDF, HMAC, Ed25519). Compose `ring` / WebCrypto only.

## 1. Architecture

```
 Android Chrome (installed PWA, remote/pwa)        ─┐ one WS per paired Mac, E2E per (phone, Mac) pairing
   page: Preact app · IndexedDB cache + keys        │ SW: push → notification [Approve][Deny] → POST /cmd
 ───────────────────────────────────────────────────┤
 Relay (remote/relay): Worker + 1 Durable Object per Mac, WebSocket Hibernation; routes opaque sealed frames,
   presence, pairing slots, allow-list of token hashes, VAPID-signs Mac-encrypted pushes. Stores no content.
 ───────────────────────────────────────────────────┤
 Baaz on each Mac: RemoteBridge entity (crates/baaz/src/remote/) ⇄ relay thread (tungstenite)
   reads SessionList rows + runtimes' stores → projects baaz-remote/1; applies commands to runtime verbs
```

**Pure core, `crates/baaz-remote` (pre-merge).** Depends on `aui-protocol`, `provider`, `session-store`, `ring`,
`serde`. No gpui, no I/O. Holds: wire types (§1.1), the projection `aui_protocol::Turn → WireTurn` (§1.2), the
stream ring + seq logic (§1.3), command decoding/validation, the sealing and pairing state machines (§2), RFC 8291
push encryption (§2.6), the SAS emoji table. Everything the bridge does that can be pure lives here, so the
post-merge Baaz code is a thin adapter.

**Headless Mac, `crates/baaz-remote-sim` (pre-merge).** A binary (workspace member, never a `baaz` dependency) that
plays one or more "Macs" against a relay: folds fixtures through the providers' own `replay()` —
`ProviderDescriptor::replay` → `provider::Replay { events }` (crates/provider/src/registry.rs:187; Claude Code's at
crates/provider-claude-code/src/fold/stream.rs:123; Codex has none, default `None` at registry.rs:649) — into a
`session_store::SessionStore`, serves list/session streams, and applies commands to a scripted model (decide → the
card settles; send → user turn + canned reply; new_session → a new fixture session). It is the M0 test client's
peer, the PWA's dev backend, the Playwright backend, and the M4 "demo Mac" (MB42). `--state <dir>` keeps its identity
key and pairings in a JSON file (never the Keychain), so two `--state` dirs = two Macs.

### 1.1 Wire protocol `baaz-remote/1` (inner, encrypted bodies; JSON, `"t"` tag, snake_case)
Versioning: `hello{proto:"baaz-remote/1", min:1, max:1}` both ways; the highest common wins, none → `error{code:
"version"}` and the PWA says "Update Baaz or this app". Within `/1` changes are **additive only**: Rust
`#[serde(default)]`, TS ignores unknown fields; unknown `t` → ignored and counted; unknown block kind → `generic`
card. A breaking change is `/2` and the Mac speaks both for one release. Golden JSON for every message lives in
`remote/protocol/golden/` (written by a Rust test, parsed by a TS test — both must pass on the same files).

| Dir | `t` | Fields (all ids are strings) |
|---|---|---|
| M→P | `hello` | proto, min, max, mac{name, baaz_version}, `stream_epoch` (u64), `list_seq` (head) |
| M→P | `list_snapshot` | stream_epoch, seq, rows[Row], projects[{id,name}], providers[{id,label,enabled,caps}] |
| M→P | `list_delta` | stream_epoch, seq, ops[`row_upsert{row}` \| `row_removed{id}`] |
| M→P | `sess_snapshot` | sid, stream_epoch, sseq, header{title, provider, model, mode, plan, cwd_name, branch, busy}, turns[WireTurn] (paged: part, parts), asks[Ask] |
| M→P | `sess_delta` | sid, stream_epoch, sseq, ops[`turn_upsert{turn}` \| `turn_removed{id}` \| `header{…}` \| `asks{asks}`] |
| M→P | `diff_files` / `diff_file` | req, files[{path, kind, plus, minus}] / req, path, hunks[{header, lines[{k:"+"\|"-"\|" ", text}]}] (cap 2000 lines) |
| M→P | `ack` / `error` | cmd_id, ok, result? / cmd_id?, code, message (codes: `version`, `unknown_session`, `ask_settled`, `stale_command`, `duplicate`, `unsupported`, `folder_gone`, `mac_busy`, `bad_request`) |
| P→M | `hello` | proto, min, max, device{name}, `have`{list:{epoch,seq}} |
| P→M | `subscribe` / `unsubscribe` | sid, have{epoch, sseq}? / sid |
| P→M | `cmd` | cmd_id (uuid), issued_at (ms), op + args (below) |
| P→M | `push_sub` / `bye` | endpoint, p256dh, auth / — (phone forgets this Mac) |

`Row` = {id, title, project_id, provider, state: `working|needs_you|done_unread|failed|idle`, need: `approval|question|plan|null`,
last_ask, updated (ms), pinned, archived} — projected from `baaz_core::sidebar::SessionEntry` (crates/baaz-core/src/
sidebar.rs:98) and `SessionState` (:51). Hidden/side rows are never sent (same filter as `attention::counted`,
crates/baaz/src/attention.rs:61). Titles come from the row's `label` (one title rule, `titles::shown_title`).

`Ask` = {id, kind: approval|question|plan, headline, detail (≤2 KB: the command / diff summary / question text),
options[{answer: once|this_session|always_here|deny, choice}] for approvals (via `ApprovalOption::of_choices`,
crates/provider/src/approval.rs:147), choices[{label}] + multi for questions}. Derived from the session's pending
cards in its store (what the view draws), not from private `Asks` maps.

Commands (`op`) and the Baaz verb each maps to — the window's own paths, nothing parallel:

| op | args | Baaz path (post-merge) |
|---|---|---|
| `send` | sid, text | `SessionRuntime::send_or_queue` (crates/baaz/src/session/commands.rs:149; the browser chat's verb) |
| `decide` | sid, ask_id, choice | `SessionRuntime::decide` (session/approvals.rs:403), feedback `None` |
| `answer` | sid, ask_id, selected[idx] | lift `SessionView::answer_question` (session/questions.rs:229) to a runtime verb over `gather_answer` (:271); the view calls it too |
| `plan` | sid, ask_id, accept\|reject | lift `SessionView::plan_action` (commands.rs:1556) minus focus into a runtime verb; Refine = the phone's reply box |
| `stop` | sid | `SessionRuntime::person_interrupt` (commands.rs:769) |
| `new_session` | project_id, provider, model?, prompt | background open like `Harness::open_worker` (app/sessions/provider_open.rs:479: parked live, never activated) then `send_or_queue` |
| `diff_files` / `diff_file` | sid, turn_id?, path? | `baaz_core::checkpoints::diff_files`/`diff_file` (checkpoints.rs:288/:314) between `pre_ref`/`turn_ref` (:193/:188), off the UI thread |

Rules: the Mac is the source of truth — before `decide/answer/plan` it checks the card is still pending, else
`error{ask_settled}` ("Answered on the Mac"); `cmd_id` LRU (1024) dedupes (`duplicate` replays the first ack);
`issued_at` older than 10 min or >2 min ahead → `stale_command`; capability-gated ops (plan, stop, models) follow the
lane's `CapabilitySet` and are absent from `providers[].caps` when unsupported (rule 13). A session with no live
runtime: `subscribe` serves the stored transcript read-only from `baaz_core::transcripts::read` (transcripts.rs:235);
`send` to it first resumes it in the background (row MB35), never by switching the window's centre.

### 1.2 Projection (why not raw `Delta`s)
`aui_protocol::Delta` is serde-ready (agentic-ui crates/aui-protocol/src/delta.rs:24) but positional, unbounded
(full tool output) and moves with every aui tag. The wire carries **whole projected turns**, upserted by id:
`WireTurn{id, role, at, finished, failed, blocks[WireBlock]}` with kinds `text`(markdown) · `thinking`(first 400
chars) · `tool`{verb, title, status, output_tail ≤4 KB} · `tool_group` · `approval` · `question` · `plan` · `todo` ·
`error` · `marker` · `file_changes`{files} · `goal` · `generic`{title}. Plaintext frame cap 96 KiB; a bigger turn
truncates its largest tool outputs first and sets `truncated:true` ("Full output on the Mac").
Change detection without touching the view's `take_dirty` (session-store/src/lib.rs:236, single consumer — the
bridge must never call it): the bridge keeps `turn_id → hash(projected JSON)` per subscribed session; on any
`RuntimeEvent` (session/runtime.rs:160) it marks the session dirty; a 250 ms coalescing tick re-projects the last 8
turns plus any turn holding a pending card (full pass on `EntriesRemoved` or at most every 5 s) and emits upserts
for changed hashes. Budget: one tick over a 300-turn synthetic session (the shape of `fixtures/msp/make-stress-300.py`) ≤ 2 ms (unit-timed in `baaz-remote`).

### 1.3 Sequencing, replay, gaps
- Mac `stream_epoch` = random u64 per bridge start. Streams: one list stream (`seq`) + one per subscribed session
  (`sseq`). Each stream keeps a ring of its last 256 ops or 2 MiB.
- Phone `hello.have` / `subscribe.have`: same epoch and `seq ≥ ring_tail − 1` → Mac replays ops after it; otherwise
  a snapshot. Phone sees `seq ≠ last+1` or a new epoch → drops that stream's state and re-subscribes (snapshot).
  Ops are idempotent upserts, so a duplicate never corrupts. (Remodex's lesson: no partial tail — gap = snapshot.)
- Phone caches the last list snapshot and each opened session's turns in IndexedDB, so an offline Mac stays readable.

### 1.4 Multiple Macs, presence, offline
Each pairing is independent: the phone holds `[{mac_id, name, pair_id, relay_url, keys}]` and one socket per Mac.
Inbox = union of rows with `state=needs_you` (then `working`, then `done_unread`) across Macs, newest first, Mac
name on each row. Presence is relay-visible plaintext: `presence{mac_online, last_seen}` from the DO; an offline Mac
shows "Asleep since 14:02" (or "Offline since …"), its cached sessions read-only, compose and asks disabled. The relay
never queues commands for an absent Mac beyond 60 s of reconnect grace (a stale approval must not land hours later).

## 2. Crypto and pairing

### 2.1 Choices
| Need | Mac (Rust) | Phone (WebCrypto, Android Chrome) | Relay (workerd WebCrypto) |
|---|---|---|---|
| Pairing key agreement | `ring::agreement::X25519` (ephemeral) | `X25519` (Chrome ≥133) | — |
| Mac identity (relay auth, pairing signature) | `ring::signature::Ed25519KeyPair` (PKCS#8 seed) | verify `Ed25519` (Chrome ≥137) | verify `Ed25519` |
| KDF / MAC / hash | `ring::hkdf` HKDF-SHA256, `ring::hmac`, `ring::digest` | HKDF / HMAC / SHA-256 | SHA-256 |
| Frame AEAD | `ring::aead::AES_256_GCM` | AES-GCM 256 | — |
| Web Push body (RFC 8291 aes128gcm) | `ring::agreement::ECDH_P256` + HKDF + `AES_128_GCM` | browser decrypts | VAPID ES256 sign only |

`ring 0.17.14` is already in `Cargo.lock` (via rustls), so no second crypto family and `cargo tree -d` does not
grow. Feature check at PWA start: if `X25519`/`Ed25519` are missing, the pair screen says "Update Chrome" (no polyfill).

### 2.2 Keys and where they live
- **Mac identity**: Ed25519 seed, generated once. `mac_id` = base32(SHA-256(pub))[..26]. Stored with the existing
  `SecretStore`/`Keychain` (crates/baaz-core/src/mcp_servers.rs:130/:163), service `sh.baaz.remote` (check build:
  `sh.baaz.check.remote`), account `identity`; captures/tests use `MemorySecrets` (:142). Note the architecture
  "Known limits": the `security` CLI path is same-user readable — accepted, same as MCP secrets.
- **Per pairing** (Mac): `K_pair` (32 B) and the phone's push subscription in Keychain account `pair:<pair_id>`;
  non-secret metadata (`pair_id`, device name, paired_at, last_seen, revoked) in state root `remote.json` via
  `JsonStore` (one file, isolated under `BAAZ_STATE_DIR`, so a capture never sees the owner's devices).
- **Phone**: per Mac, `K_pair` imported as a **non-extractable** HKDF base `CryptoKey` (stored by structured clone
  in IndexedDB), the per-direction AES keys derived non-extractable from it; `relay_token` (32 B, a routing bearer,
  not a content key) and metadata as plain values. `navigator.storage.persist()` requested at first pairing.
- Frame keys: `K_m2p = HKDF(K_pair, salt=pair_id, info="baaz-remote/1 m2p")`, `K_p2m` likewise. No key ever
  reaches the relay.

### 2.3 Pairing (QR + commit/reveal + 4-emoji SAS)
1. Settings › Devices › **Pair a phone**: the bridge makes `slot_id` (16 B), `token` (32 B), `exp` = now + 5 min, sends
   the relay `open_slot{slot_id, SHA256(token), exp}`, and shows a QR of
   `https://<pwa-origin>/pair#v1.<b64url JSON{r:relay_url, m:mac_id, k:mac_pub, s:slot_id, t:token, e:exp}>`
   (fragment: never sent to any server). A "Copy link" button beside it serves desktop testing.
2. Phone (camera app opens the link, or in-app scan via `BarcodeDetector`): checks `e`, opens
   `wss://…/v1/m/<mac_id>/pair/<slot_id>` with `token`, sends `p1{commit=SHA256(eP_pub‖nP), device_name}`.
3. Mac → `p2{eM_pub, nM, sig=Ed25519(mac, "baaz-pair/1"‖slot‖commit‖eM_pub‖nM)}`. Phone verifies `sig` against `k`
   from the QR — **the relay cannot impersonate the Mac**; failure aborts.
4. Phone → `p3{eP_pub, nP}`; Mac checks the commit. Both: `th = SHA256("baaz-pair/1"‖mac_id‖slot‖commit‖eM_pub‖nM‖eP_pub‖nP)`,
   `ss = X25519(…)`, `K_pair = HKDF(ss, th, "baaz-remote/1 pair")`, `K_conf = HKDF(ss, th, "confirm")`,
   `sas = HKDF(ss, th, "sas", 4 B)` → 4 emoji from a 256-entry table (`remote/protocol/sas-emoji.txt`, written
   fresh: distinct, nameable, no skin tones/ZWJ; Rust `include_str!`s the same file). The commit stops a relay
   posing as the phone from grinding `eP` to hit the Mac's emoji (32 bits, one try).
5. Both screens: the 4 emoji + **These match** / **They don't match**. Phone "match" sends `p4{HMAC(K_conf,"phone"‖th)}`.
   The Mac persists only when its own button was pressed **and** `p4` verifies; it then sends sealed
   `p5{HMAC(K_conf,"mac"‖th), pair_id, relay_token, mac_name}` and uploads allow-list v+1 containing
   `SHA256(relay_token)`. "Don't match", timeout, or close → both discard; the slot is single-use.
6. Phone sends `push_sub` (§2.6) on its first session connection.

### 2.4 Frames and replay protection
Sealed frame (WS text): `{"s":"<b64u hdr>.<b64u nonce>.<b64u ct>"}`; `hdr` = JSON `{v:1,p:pair_id,d:"m2p"|"p2m",e:epoch,c:ctr}`
is the AEAD's AAD; nonce = 12 random bytes. `epoch` = unix_ms (48 bits) ‖ random (16 bits), new per sender process
(each page load and each SW wake are senders). Receiver keeps per (pair, dir) up to 64 epochs with their max `ctr`;
accepts only `ctr > max` for a known epoch, a new epoch only if its timestamp is within 24 h and newer than the
oldest remembered; otherwise drops and counts `replay`. Commands also carry `issued_at` + `cmd_id` (§1.1). The Mac
persists its p2m window in `remote.json` so a restart cannot be replayed into.

### 2.5 Revocation
Mac › Devices › **Remove**: delete `K_pair` + push sub, mark revoked in `remote.json`, upload allow-list v+1 without
it; the DO closes that socket with 4401 and the PWA shows "This phone was removed from <Mac>" and deletes the keys.
Even if a relay ignored the allow-list, the Mac has no key and drops the frames (`unknown_pair`). Phone **Forget this
Mac** sends `bye`, then deletes; the Mac marks it revoked. Re-pairing creates a new `pair_id`.

### 2.6 Push, encrypted end to end
The phone subscribes with the relay's VAPID public key (`GET /v1/vapid`) and sends `{endpoint, p256dh, auth}` to
the Mac **sealed** — the relay never learns `p256dh/auth`. To notify, the Mac builds the payload JSON
`{mac_id, pair_id, sid, title, body, ask?:{id, kind, approve_choice, deny_choice}, tag}`, encrypts it with RFC 8291
(aes128gcm, its own ephemeral P-256; unit-tested against RFC 8291 Appendix A), and sends the relay
`push{pair_id, endpoint, ttl, urgency:"high", topic:<hash(sid)>, body}`. The relay adds the VAPID JWT (ES256, its
secret in a Worker secret) and POSTs; 404/410 → the Mac drops that subscription. FCM and the relay see only
ciphertext and the endpoint. Setting "Hide details on the lock screen" sends title "Baaz" and body "A session
needs you" instead.

### 2.7 What the relay stores and sees
| Stores (DO storage) | Sees in transit | Never |
|---|---|---|
| `mac_pub`; allow-list {version, pair_id → SHA256(relay_token)}; open slot {slot_id, SHA256(token), exp}; `last_seen`; ≤64 queued M→P frames per pair (10 min TTL) | ids, epochs/ctrs, sizes, timing, presence, push endpoints, pairing frames `p1–p4` (public values only) | keys, tokens in clear (hashes only), titles, paths, prompts, diffs, push text, `p256dh/auth` |

## 3. Relay (`remote/relay`, TypeScript, Cloudflare Worker + Durable Object)

- **One DO per Mac** (`idFromName(mac_id)`): a phone's pairings with several Macs are several DOs, so one Mac's
  traffic, storage and failure never touch another's. Routes (all under `/v1`):
  `GET /vapid` · WS `/m/<mac_id>/mac` · WS `/m/<mac_id>/phone/<pair_id>` · WS `/m/<mac_id>/pair/<slot_id>` ·
  `POST /m/<mac_id>/phone/<pair_id>/cmd` (the SW's notification action: one sealed frame in, the Mac's sealed `ack`
  out, 10 s timeout → 504; Mac absent → 409 `mac_offline`).
- **Auth.** Mac: server challenge (32 B) → `{mac_pub, sig}` over `"baaz-relay/1"‖mac_id‖challenge`; first claim binds
  `mac_pub` if `mac_id` matches its hash **and** the request carries the owner's enrollment secret
  (`RELAY_ENROLL_SECRET`, a Worker secret, entered once in Settings › Devices › Relay and kept in Keychain) — stops
  strangers minting DOs. Phone: `Authorization: Bearer <relay_token>`, checked by hash against the allow-list.
  Pairing socket: the slot token, once, before `exp`; it carries only `p1–p5`.
- **Hibernation API**: `ctx.acceptWebSocket(ws, [role, pair_id])`, auth state in `serializeAttachment`, handlers
  `webSocketMessage/Close`; no timers while idle (`setWebSocketAutoResponse` for ping/pong), so idle Macs cost nothing.
- **Mac control frames** (plain JSON, relay-readable by design): `set_allow{version, entries, sig}` (rejects
  `version ≤ current`), `open_slot` / `close_slot`, `push{…}` → `push_result{status}`, `presence` (DO → phones on
  connect/disconnect). Everything else is a sealed frame routed by `pair_id`, never parsed.
- **Limits**: frame ≤ 128 KiB (close 1009); 50 msg/s per socket, burst 200 (close 4429); ≤16 pairings; one open slot;
  M→P queue 64 frames or 1 MiB per pair, 10 min TTL, oldest dropped first (the phone's resubscribe repairs it);
  P→M frames held ≤60 s while the Mac reconnects, then `mac_offline`. A newer socket for the same role+pair
  replaces the older (close 4409).
- **Logging**: ids, sizes, close codes only. A test greps the relay source for `console.log(` of a frame body.
- **Local dev**: `cd remote && npm ci && npm run relay:dev` → `wrangler dev --local --port 8787` (workerd, no
  account). `remote/relay/.dev.vars` (git-ignored) holds a dev VAPID pair + enroll secret made by
  `npm run relay:dev-keys`. A local **mock push service** (`remote/relay/test/mock-push.ts`) receives pushes, checks
  the VAPID JWT and decrypts with a test subscription's private key.
- **Tests**: `vitest` + `@cloudflare/vitest-pool-workers` (real workerd): auth, slot single-use/expiry, allow-list
  versioning, revocation close 4401, limits, hibernation round-trip, queue/TTL, VAPID JWT shape, the no-content-at-rest
  canary (§7.2).
- **Deploy (owner-gated, D2)**: `wrangler.toml` names the Worker `baaz-relay`, a DO class `MacRoom` with SQLite
  storage, a route on the owner's domain, and **static assets = the PWA build** (one origin for app + relay: no CORS,
  the SW posts same-origin).

## 4. PWA (`remote/pwa`)

### 4.1 Stack: Preact + `@preact/signals` + TypeScript + Vite; hand-written CSS
Why: ~5 KB runtime, JSX the agent writes fluently, no framework service-worker magic, and a tiny dependency surface
to audit (a compromised dependency could exfiltrate keys). Svelte is comparable but adds a compiler; React is 10×
the bytes; a UI kit fights the flat design. Allowed npm devDeps (pinned): `typescript`, `vite`, `preact`,
`@preact/signals`, `@preact/preset-vite`, `vitest`, `wrangler`, `@cloudflare/vitest-pool-workers`,
`@playwright/test`, `idb-keyval`.
No runtime dependency besides `preact`, `@preact/signals`, `idb-keyval`. Budget: initial JS ≤ 60 KB gzip (gate).
Colours/sizes: `remote/pwa/src/tokens.css` is **generated** from aui-tokens by `remote/scripts/tokens.py`
(dark + light, `prefers-color-scheme`); `remote/scripts/pwa-lint.py` fails on any hex/px literal outside it
(the PWA's rule 16).

### 4.2 Screens (one column, thumb reach; every control has a role + `aria-label`, tested by axe in Playwright)
1. **Macs** — each paired Mac: name, dot (online / "Asleep since 14:02"), count waiting; **Pair a Mac**.
2. **Inbox** (home) — across Macs: *Needs you* (asks inline: Approve · Deny · Open), *Working*, *Finished*. Pull to refresh.
3. **Session** — header (title, Mac, provider badge, mode), transcript of WireBlocks (tools folded like Baaz),
   ask cards (approval answers as offered, question choices, plan Accept/Reject), composer (Send; Stop while busy),
   "Changes" → Diff. Offline Mac: read-only banner.
4. **Diff** — files with +/−, tap → hunks (monospace, horizontal scroll), read-only.
5. **New session** — Mac → project (Mac's list) → provider (enabled only, labels from the Mac) → prompt → Start;
   lands in the new Session view.
6. **Pair** — link/scan → "Connecting to <mac name hint>" → 4 emoji + These match / They don't match → done.
7. **Settings** — per Mac: mute, hide details on lock screen, forget; app: version + build hash.

### 4.3 Service worker (`src/sw.ts`, hand-written, ~200 lines)
Precache the built shell (Vite manifest), network-first for nothing else (all data comes over the socket).
`push`: payload already decrypted by the browser → `showNotification(title, {body, tag:sid, renotify:true,
data, actions: ask.kind==="approval" ? [{action:"approve",title:"Approve"},{action:"deny",title:"Deny"}] : []})`.
`notificationclick`: with an action → load keys from IndexedDB, seal `cmd{decide, choice: approve_choice
(always the **Once** answer, never This session/Always here) | deny_choice}`, POST `/cmd`, then replace the
notification with "Approved" / "Denied" / "Answered on the Mac" / "Mac unreachable — tap to open"; without an
action → focus or open `/s/<mac_id>/<sid>`. The SW is a separate sender epoch (§2.4). No inline reply (accepted).

### 4.4 Offline and storage
IndexedDB: pairings, keys, last list snapshot per Mac, last 10 opened sessions' turns (LRU, 20 MB cap). Storage
evicted → the Macs screen says "This phone forgot its pairings — pair again".

### 4.5 Testing
- `vitest`: crypto against shared vectors (`remote/protocol/vectors/*.json`, written by `baaz-remote` tests: pairing
  transcript, SAS, frame seal/open, RFC 8291), wire golden parsing, reducers (snapshot/delta/gap), SW handlers with a
  fake `self`.
- Playwright (`devices['Pixel 7']`, `channel:'chrome'`, headless): against `wrangler dev` + `baaz-remote-sim`
  (two sims = two Macs). Journeys: pair (emoji match, and mismatch abort), inbox across two Macs, approve, answer a
  question, accept a plan, reply, diff, new session, Mac goes offline/online, revoked phone. Push: CDP
  `ServiceWorker.deliverPushMessage` with a payload the sim encrypted; notification clicks via the unit-tested handler.
  Installability: manifest valid, SW controls the page, `beforeinstallprompt` criteria met.
- Screenshots of each screen saved under `~/Projects/c91-wt/m99/evidence/` and **looked at** (exit 0 is not evidence).

## 5. Baaz side (post-merge)

### 5.1 `RemoteBridge`, a new owner (rule 9: no field on `Harness`/`SessionView`)
- `crates/baaz/src/remote/{mod.rs, transport.rs, store.rs, push.rs}`. `RemoteBridge` is an `Entity` held in a gpui
  `Global` (`RemoteGlobal(Entity<RemoteBridge>)`), the way `attention::Notifier` keeps its state off `Harness`
  (attention.rs:139). The `fields.Harness: 26` ratchet (fixtures/architecture-ratchets.json) must not move.
- Wiring in a new `app/remote_boot.rs`, shaped like `TerminalService::attach` (app/terminal_boot.rs): hooks hold the
  Harness **weakly** and `cx.defer` into it; subscriptions are `detach()`ed (app-lifetime entities). It
  (a) observes `session_list` for the list stream and push decisions, (b) is told the live runtimes after every
  `SessionRegistry::resubscribe` (app/registry.rs:261) through one call `RemoteBridge::sync_runtimes(&[Entity<SessionRuntime>])`
  — the bridge diffs its own `cx.subscribe` map, so no enumeration lives in two places, (c) runs commands on the
  UI thread through Harness methods (`find_runtime`, registry.rs:242; `open_worker`-style open; `run_on_main` when a
  `Window` is needed).
- `transport.rs`: one thread per relay connection with blocking `tungstenite` (rustls, webpki roots; plain `ws://`
  allowed only for `127.0.0.1`), crossbeam channels both ways, a UI-thread pump (TerminalService's thread model,
  terminal/service.rs:1–25); reconnect backoff 1 → 30 s with jitter; on wake, reconnect at once.
- `crate::runtime` seam (baaz-core/src/runtime.rs): add `remote_relay() -> Option<Url>`; `None` in captures and tests
  (no network, ever), an in-memory loopback relay for probe fixtures. No `deterministic()` check (CLAUDE.md).
- Push decisions reuse `attention::transitions` (attention.rs:73) with the bridge's own `before` map: on a move to
  *needs you* (with the ask's options), *finished* or *failed*, per pairing not muted, and only when the person is not
  at the Mac (Baaz not frontmost, or no input for 2 min via `HIDIdleTime`). Collapse per session (`tag`, `topic`).
- **Rule 10 — holders keyed by session id** (list in every commit touching them): bridge `streams: sid → ring/sseq/turn
  hashes`, `subs: sid → Subscription`, `pushed: sid → last state`, phone-side `subscribe` sets (per pairing). **Enumerators
  touched**: `SessionRegistry::runtimes` (via `sync_runtimes`), `SessionList.sessions` (list projection), the forget
  path (`app/list.rs` window side) must call `RemoteBridge::forget(sid)` → `row_removed` + drop stream; a provisional
  id renamed on open (`terminal_service.alias_session`, provider_open.rs ≈:510 / `SessionStore::rename`) must re-key
  the stream (emit `row_removed{old}` + `row_upsert{new}`, phone re-subscribes).
- **Remote actions are visible on the Mac**: a toast "Approved from <device>" / "Sent from <device>", and the log line
  `remote: <op> from <pair_id>` (no content).

### 5.2 Settings › Devices
New section `("devices", "Devices")` in `SETTINGS_SECTIONS` (settings.rs:185) after Notifications, file
`settings/devices.rs`. Contents: **Pair a phone** (QR drawn as a module grid from the `qrcode` crate — MIT/Apache, new
dep — in token colours, with "Copy link"; a 5-minute countdown; then the 4 emoji large with **These match** / **They
don't match**); **Paired phones** list (name, paired date, last seen, **Remove** with confirm); **Keep this Mac awake
while sessions run** switch (default off); **Relay** row (URL + enrollment secret field, stored in Keychain; status
Connected / Can't reach). Copy is provider-neutral (rule 14). Every control: role + label (rule 15; `a11y_ratchet`).
Tokens only (rule 16; `flat-gate.py`).
**Keep-awake offer**: right after the first pairing, an inline line on the Devices page: "Your phone can only reach this
Mac while it's awake. Keep it awake while sessions run?" [Keep awake] [Not now]. Implementation: widen the existing
predicate — `goals.rs:390 work_under_way` → also true when the setting is on, a pairing exists and any runtime is
busy (`SessionRegistry::iter_running`, registry.rs:253); `keep_awake::hold` (keep_awake.rs:16) stays the one holder.
Copy says closing the lid still sleeps the Mac.

### 5.3 New uiprobe entries (`scripts/uiprobe.py` + `fixtures/uiprobe-entries.txt` + a new CLAUDE.md group `devices-*`)
`settings-devices` (empty, relay not set) · `settings-devices-qr` (frozen slot, fixed seed) · `settings-devices-emoji`
(SAS showing) · `settings-devices-list` (two phones, one last-seen yesterday) · `settings-devices-remove-confirm` ·
`settings-devices-keep-awake-offer` · `settings-devices-light`. Step verbs `devices:*` are `#[cfg(feature="probe")]`
and return `Err` when they change nothing (CLAUDE.md "What the probe still cannot see"). Baselines only on `main`.

## 6. Stages and tracker

| Stage | Merge | Done when |
|---|---|---|
| **M0 wire + sim** | pre | `baaz-remote` + `baaz-remote-sim`; an in-process test client replays a fixture session, misses frames, catches up by replay and by snapshot, approves an ask (plan.md M0). |
| **M1 crypto + relay** | pre | Rust↔TS vectors agree; pairing, sealing, replay, revocation pass in workerd; two sims pair with one test phone. |
| **M2 PWA** | pre | Every screen works in Playwright (Pixel 7) against local relay + two sims; screenshots looked at. |
| **M3 Baaz bridge** | post | The real app (check build, scratch state, local relay) pairs, streams, answers commands; Settings › Devices captured. |
| **M4 push, awake, live** | post | Mac-encrypted push via mock push service; keep-awake; ≤10 Codex turns of live journeys pass. |
| **D owner-gated** | — | Deployed on the owner's domain; installed on the owner's Android; approve from the lock screen. |

Copy this block to `docs/99-mobile/02-tracker.csv` (statuses `TODO → VERIFIED | BLOCKED-OWNER | DEFERRED`; a row is
`VERIFIED` only with the failing-first test named in `evidence` plus its live/visual check, as 98 §1).

```csv
id,tier,stage,merge,behaviour,failing_test_first,live_or_visual,status,commit,evidence,notes
MB01,MUST,M0,pre,New crate baaz-remote: wire types for every §1.1 message; serde round-trip; golden JSON written to remote/protocol/golden,unit: golden_files_round_trip (no files → red),—,TODO,,,
MB02,MUST,M0,pre,"Projection Turn→WireTurn for all Block kinds; tool output tail 4KB; 96KiB frame cap truncates largest outputs first",unit per kind over claude-code/{permission;edit;todo;ask-user-question}.jsonl replays + an oversized synthetic turn,—,TODO,,,
MB03,MUST,M0,pre,Row projection from SessionEntry; hidden/archived/side rows never sent; state+need mapping,unit: hidden_and_side_rows_absent; needs_you_approval_maps,—,TODO,,,
MB04,MUST,M0,pre,"Ask extraction from pending cards incl. ApprovalOption::of_choices; settled cards are not asks",unit over permission.jsonl before/after the decide frame,—,TODO,,,
MB05,MUST,M0,pre,"Streams: epoch+seq; ring 256 ops/2MiB; have→replay or snapshot; new epoch→snapshot",unit: gap_forces_snapshot; replay_after_seq; restart_epoch_snapshots,—,TODO,,,
MB06,MUST,M0,pre,"Command validation: cmd_id dedupe, issued_at window, ask_settled, unsupported-by-caps",unit per error code,—,TODO,,,
MB07,MUST,M0,pre,"Turn-hash change detection (no take_dirty); tick ≤2ms on a 300-turn session",unit: only_changed_turns_upserted + timing test,—,TODO,,,
MB08,MUST,M0,pre,"baaz-remote-sim: folds fixtures via ProviderDescriptor::replay into SessionStore; scripted decide/send/answer/plan/new_session; --state dir",integration: sim_approves_fixture_ask (in-process loopback transport),—,TODO,,,
MB09,MUST,M0,pre,In-process test client: misses frames; catches up by replay and by snapshot; approves an ask,integration: client_catches_up_then_approves,—,TODO,,,plan.md M0 done-when
MB10,MUST,M1,pre,"Sealing: AES-256-GCM, hdr as AAD, per-direction keys; tamper of hdr/nonce/ct rejected",unit: tampered_header_rejected etc.; vectors file,—,TODO,,,
MB11,MUST,M1,pre,Replay window per §2.4 (64 epochs; 24h; ctr monotonic; persisted),unit: replayed_frame_rejected; old_epoch_rejected; two_live_epochs_ok,—,TODO,,,
MB12,MUST,M1,pre,Pairing state machine p1–p5 with commit/reveal + SAS + HMAC confirms; nothing persisted before both confirms,unit: wrong_emoji_persists_nothing; bad_mac_sig_aborts; commit_mismatch_aborts,—,TODO,,,
MB13,MUST,M1,pre,SAS emoji table (256; fresh) shared file; Rust and TS derive identical emoji,vectors test both sides,—,TODO,,,
MB14,MUST,M1,pre,RFC 8291 aes128gcm push encryption in Rust,unit: RFC 8291 Appendix A vector,—,TODO,,,
MB15,MUST,M1,pre,"Relay: Worker+DO per Mac; Mac challenge auth + enroll secret; phone bearer by hash; pairing slot single-use+expiry",vitest-pool-workers: unauth_phone_rejected; slot_reused_rejected; slot_expired_rejected,—,TODO,,,
MB16,MUST,M1,pre,"Relay: allow-list versioning; revocation closes 4401; limits (frame size, rate, queue, TTL); replace-older socket",vitest per limit,—,TODO,,,
MB17,MUST,M1,pre,Relay: hibernation round-trip (DO evicted between messages keeps auth + routing),vitest: survives_hibernation,—,TODO,,,
MB18,MUST,M1,pre,Relay: VAPID JWT + forward Mac-encrypted body; 410 → push_result; mock push service decrypts with test key,vitest: mock_push_receives_decryptable_body,—,TODO,,,
MB19,MUST,M1,pre,Sim speaks to relay over real WS (tungstenite); two --state dirs = two Macs on one wrangler dev,script: remote/scripts/two-macs.sh exits 0 with both online,—,TODO,,,
MB20,MUST,M2,pre,"PWA scaffold: Vite+Preact+TS; tokens.css generated; pwa-lint; manifest; SW precache; JS ≤60KB gz",vitest + size gate fails on an over-budget planted import,Playwright: installable criteria,TODO,,,
MB21,MUST,M2,pre,PWA crypto + pairing (link/scan; emoji; mismatch abort); keys non-extractable in IndexedDB,vitest vectors; Playwright pair_mismatch_aborts,Screenshots: pair + emoji,TODO,,,
MB22,MUST,M2,pre,Macs + Inbox across two Macs; presence; asleep-since,Playwright inbox_merges_two_macs; mac_offline_shows_asleep,Screenshots,TODO,,,
MB23,MUST,M2,pre,"Session view: WireBlocks, ask cards, reply, stop; gap→snapshot reducer",vitest reducer_gap_resubscribes; Playwright approve_from_session,Screenshots each block kind,TODO,,,
MB24,MUST,M2,pre,Diff screen (files + hunks; read-only),Playwright diff_shows_hunks over edit.jsonl,Screenshot,TODO,,,
MB25,MUST,M2,pre,New session flow Mac→project→provider→prompt (enabled providers only),Playwright new_session_lands_in_view,Screenshot,TODO,,,
MB26,MUST,M2,pre,"SW push + actions; Approve sends Once choice, Deny sends deny; result replaces notification",vitest sw_handlers (fake self); Playwright via CDP deliverPushMessage,—,TODO,,,
MB27,MUST,M2,pre,Offline cache: last list + 10 sessions readable with Mac offline; storage-evicted message,Playwright offline_mac_readable,Screenshot,TODO,,,
MB28,SHOULD,M2,pre,a11y: axe clean on every screen; every control labelled,Playwright axe per screen,—,TODO,,,
MB29,MUST,M3,post,"Rebase on merged main; all pre-merge gates green again",re-run §7.1,—,TODO,,,After plan/98 merges
MB30,MUST,M3,post,"RemoteBridge entity in a Global + app/remote_boot.rs; no Harness field; runtime seam remote_relay() None in captures/tests",unit: capture_runtime_has_no_relay; check-architecture fields.Harness stays 26,—,TODO,,,rule 9
MB31,MUST,M3,post,"Transport thread (tungstenite+rustls); UI pump; backoff; keys in Keychain (MemorySecrets in tests)",unit with loopback relay; no_key_logged test,—,TODO,,,
MB32,MUST,M3,post,"sync_runtimes after resubscribe; list stream from session_list; forget + id re-key handled",unit: forgotten_session_emits_row_removed; alias_rekeys_stream,—,TODO,,,rule 10: list holders/enumerators in commit
MB33,MUST,M3,post,Lift answer_question and plan_action cores to SessionRuntime verbs; view calls them (behaviour unchanged),existing questions/plan tests stay green + new runtime-level test without a view,Tier V plan-approval-card; approval-vocabulary,TODO,,,Fix comments made false (rule 12)
MB34,MUST,M3,post,Commands map to verbs (§1.1 table); ask_settled when answered on Mac first,gpui tests with scripted lanes per op,—,TODO,,,
MB35,MUST,M3,post,"Background resume for send to a non-live session, never activating it (modelled on open_worker)",gpui test: remote_send_keeps_centre,—,TODO,,,
MB36,MUST,M3,post,"new_session via background open + send; row appears; centre unchanged",gpui test: remote_new_session_parks_live,—,TODO,,,
MB37,MUST,M3,post,Settings › Devices (pair QR+emoji; list; remove; relay row); a11y + tokens,a11y_ratchet + copy_ratchet + flat-gate on planted literal,Tier V devices-* entries (§5.3) looked at,TODO,,,
MB38,MUST,M3,post,Toast + log line for each remote action (no content),gpui test: remote_decide_toasts_device_name,—,TODO,,,
MB39,MUST,M4,post,"Push decisions via attention::transitions; muted pairings; not when person at Mac; hide-details setting",unit: no_push_when_frontmost_active; muted_pair_skipped,mock push service decrypts title/body,TODO,,,
MB40,MUST,M4,post,Keep-awake offer + switch; widens work_under_way; lid copy,unit: busy_runtime_with_pairing_holds_when_on; off_by_default,Tier V settings-devices-keep-awake-offer,TODO,,,
MB41,MUST,M4,post,"Live journeys L1–L4 (§7.3) on the check build, local relay, Playwright phone",—,"evidence: screenshots + run.log, ≤10 Codex turns",TODO,,,
MB42,SHOULD,M4,post,Demo Mac: baaz-remote-sim --demo serves fixture sessions to a paired phone,integration: demo_mode_never_runs_a_turn,Screenshot,TODO,,,
MB43,SHOULD,M4,post,PWA build hash shown in phone Settings and on Mac Devices page (detect altered app code),unit: hash_matches_build_manifest,Screenshot,TODO,,,
MB44,SHOULD,M4,post,Require device unlock for approvals (WebAuthn); when on notifications carry no actions,Playwright with virtual authenticator,—,TODO,,,
MB-D1,MUST,D,—,"Owner: Cloudflare account + domain; set Worker secrets",—,—,BLOCKED-OWNER,,,See §6.1
MB-D2,MUST,D,—,Owner: deploy relay + PWA,—,"curl https://<host>/v1/vapid → key",BLOCKED-OWNER,,,See §6.1
MB-D3,MUST,D,—,Owner: install PWA on Android; pair with two Macs; approve a Codex ask from the lock screen,—,owner confirms + Mac log line,BLOCKED-OWNER,,,See §6.1
MB-D4,SHOULD,D,—,Owner uses it a week without re-pair (plan.md M3),—,owner report,BLOCKED-OWNER,,,
```

### 6.1 Owner-gated steps (exact instructions the agent hands the owner)
- **D1**: create/choose a Cloudflare account (Workers Paid, $5/mo, needed for Durable Objects with SQLite at volume —
  the free plan may suffice; owner's call) and a hostname, e.g. `baaz.<domain>`. In `remote/`: `npx wrangler login`;
  `npm run relay:keys` prints a VAPID pair and an enroll secret; then `npx wrangler secret put VAPID_PRIVATE`,
  `VAPID_PUBLIC`, `VAPID_SUBJECT` (a `mailto:` of the owner's choosing), `RELAY_ENROLL_SECRET`. Put the hostname in
  `remote/relay/wrangler.toml` `routes` (the agent leaves a `TODO-OWNER-HOST` placeholder that the deploy script refuses).
- **D2**: `npm run deploy` (= PWA build + `wrangler deploy`). Then in each Mac's Baaz: Settings › Devices › Relay →
  `https://<host>` and the enroll secret.
- **D3**: on the Android phone in Chrome open `https://<host>`, menu › **Install app**; in Baaz › Devices › Pair a
  phone scan the QR with the phone camera, compare the emoji, tap **These match** on both; allow notifications;
  repeat on the second Mac; start a Codex session from the phone in *On request* mode asking it to run `ls`, lock
  the phone, wait for "Waiting for your approval", tap **Approve** on the notification.

## 7. Gates

### 7.1 Per stage (all must be green before a stage is closed; record in STATUS.md)
- **M0/M1 Rust**: `cargo test -p baaz-remote -p baaz-remote-sim`; `cargo clippy -p baaz-remote -p baaz-remote-sim
  --all-targets -- -D warnings`; `RUSTDOCFLAGS="-D warnings" cargo doc -p baaz-remote --no-deps`; `cargo tree -d`
  (still one `gpui-pre`, one `gpui-kit`; note any new duplicate in the commit); `cargo test -p provider
  --test no_real_cli` (the sim spawns no CLI).
- **M1/M2 JS** (in `remote/`): `npm run typecheck`, `npm test` (vitest, relay in workerd), `npm run lint`
  (`pwa-lint.py` + relay no-body-logging grep), `npm run build` (size gate), `npm run e2e` (Playwright, Chrome
  channel), `npx wrangler deploy --dry-run --outdir /tmp/x` (bundles; no network write).
- **M3/M4 Baaz**: the full CONTRIBUTING gate set (`cargo test --workspace`, both clippys, doc, `check-architecture.py`,
  `flat-gate.py --no-pixels`, `uiprobe.py --check-docs`, perf store budget), then `cargo build -p baaz` **after**
  tests, then Tier V: `devices-*` entries + `settings-general settings-notifications plan-approval-card
  approval-vocabulary signed-in` — open every image. Baselines for new entries only on `main` after merge, own commit.
- CI: add a `remote` job to `.github/workflows/ci.yml` (Node, `npm ci && npm run typecheck test lint build`);
  Playwright stays local (needs Chrome).

### 7.2 Security tests (each MUST exist, fail on a planted defect, then pass)
1. **Relay can't read content**: sim sends canary strings (`CANARY-…` as a session title, a prompt, a path, a diff line,
   push title/body) through every message kind; dump DO storage + every byte the Worker handled (test hook) → no
   canary, no `p256dh/auth`, no key. Plant: log a frame body → test red.
2. **Revoked phone rejected**: after Remove, the old bearer gets 4401; a sealed command replayed by a test "malicious
   relay" that skips the allow-list reaches the Mac and is dropped `unknown_pair`; the Mac applies nothing.
3. **Replayed frames rejected**: capture a valid `cmd decide` and resend it (same epoch/ctr; and as an old epoch;
   and after Mac restart) → rejected, ask stays pending. Also a fresh frame with a reused `cmd_id` → `duplicate`, applied once.
4. **Wrong-emoji pairing aborts**: Mac taps "They don't match" (and separately: phone p4 HMAC wrong; relay swaps
   `eP` after commit; relay substitutes Mac `p2` signature) → nothing in Keychain/`remote.json`/IndexedDB; slot closed.
5. **Tampering**: any bit flipped in hdr/nonce/ct → dropped; a frame with `pair_id` of another phone → dropped.
6. **Stale/forged commands**: `issued_at` −11 min → `stale_command`; P→M frame for an absent Mac is not delivered
   after 60 s.
7. **Push confidentiality**: the relay's push path holds no decrypt key; the mock push service decrypts only with the
   subscription's private key; with "hide details" the plaintext carries no title.
8. **No key or token in logs**: run a pairing + session with `BAAZ_TRACE=1`; grep logs for key/token/base64 of known
   test keys → none.
9. **Notification approve is `Once`**: SW never sends This session / Always here.
10. **Unauthenticated DO creation**: Mac claim without enroll secret → 403; no DO storage written.

### 7.3 Live journeys (post-merge; check build via `scripts/baaz-check.sh`, scratch `BAAZ_STATE_DIR`, local relay,
Playwright phone; Codex only; **budget 10 real turns**, log each in STATUS.md)
- **L1** start a Codex session from the phone (project → Codex → "run `ls` and stop"), *On request* mode → approval in
  the phone inbox → Approve → turn finishes; the Mac transcript shows it and the toast names the device (2 turns).
- **L2** reply while the Mac view of that session is evicted (the runtime parked with no view) → turn runs (2 turns).
- **L3** answer on the Mac first, then tap Approve on the phone → "Answered on the Mac" (1 turn).
- **L4** quit Baaz mid-session → phone shows offline; relaunch → snapshot heals the session view (1 turn).
Screen etiquette and focus rules as 98 §5 (`wait-idle`, `owner-gate`, never `open_application` the check build).

## 8. Risks and open questions

**Risks**
- **Shared-seam conflicts with Astra**: approvals/questions/commands and the registry are hot in `plan/98`. Mitigation:
  zero edits there before the merge; MB33–MB36 are small lifts reviewed against the merged code.
- **aui-protocol drift**: the projection insulates the phone; golden tests catch a renamed block. A new `Block` variant
  falls to `generic` until projected.
- **Altered PWA code** (whoever controls the Cloudflare account can ship JS that reads keys): accepted for owner-only
  (plan.md); MB43 makes an altered build visible; native app later if shared.
- **No forward secrecy**: `K_pair` is static; a stolen phone storage + recorded traffic reveals past frames. Mitigation:
  re-pair rotates; optional later: per-connection ephemeral X25519 mixed into the frame keys.
- **Android delivery**: battery optimisation can delay pushes (`Urgency: high`, TTL 10 min); storage eviction forces
  re-pair (`storage.persist()`).
- **Main-thread cost**: projection on the UI thread for long transcripts; MB07 budget, coalescing tick.
- **Lock-screen approve of an agent-written headline** (prompt injection): the notification body shows the command
  itself (first 120 chars), not the agent's summary; only `Once`; WebAuthn option MB44.
- **Mac sleep**: `caffeinate -i` stops idle sleep only; lid-close and low battery still sleep — the copy says so.

**Open questions for the owner**
1. Approve from the notification **without** unlocking the phone by default (fast), or require unlock (MB44 on)?
2. One origin for PWA + relay (recommended) or separate hosts?
3. Push on *finished* and *failed* too, or *needs you* only? (Default: all three, per-Mac mute.)
4. Should a phone see archived sessions? (Default: no.)
5. Is the `qrcode` crate (new dependency) acceptable, or draw from a vendored minimal encoder?
6. `Harness` rule 9's "touching Harness must remove a field" — does `app/remote_boot.rs` (an `impl Harness` file, no new
   field) count as touching it? If yes, which field should this track retire?
