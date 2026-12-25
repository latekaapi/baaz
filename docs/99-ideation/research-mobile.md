# Research: a mobile companion for Baaz (multi-Mac)

Date: 2026-12-15. Status: research notes, not a plan. Items marked **[unverified]** were not
confirmed from a primary source. Code-level facts about Happy come from reading shallow clones
(not running them) in `/private/tmp/claude-501/s/607352073858/scratchpad/mobile-clones/`.

## 1. First parties

### 1.1 Claude Code Remote Control (Anthropic)
Source: https://code.claude.com/docs/en/remote-control (fetched 2026-12-15), https://code.claude.com/docs/en/mobile

- **Model.** A local Claude Code process (CLI, Desktop app, VS Code) is the host; claude.ai/code
  and the Claude iOS/Android app are "a window into that local session". Execution and files
  never leave the Mac; the computer must stay on.
- **Transport.** "Your local Claude Code session makes outbound HTTPS requests only and never
  opens inbound ports." It registers with the Anthropic API and **polls for work**; when a
  device connects, the server routes messages over a streaming connection. Multiple
  short-lived, single-purpose credentials.
- **Encryption / what the relay sees.** TLS only, not E2EE: "the session transcript ... is
  stored on Anthropic servers" — that stored copy is what syncs devices and enables reconnect.
  Zero-Data-Retention orgs cannot enable it. So the relay is a full participant.
- **Pairing.** No device pairing; it is the **account**. A URL / QR code (spacebar in server
  mode) deep-links into the app; otherwise the session simply shows in the Code session list
  with a computer icon and green dot when online. API-key auth is not supported.
- **Trusted Devices (opt-in).** Per-device credential enrolled shortly after a full sign-in;
  biometric re-check (Face ID / passkey) once the sign-in is older than 18 h; only the device
  public key + metadata stored; per-device revocation in account settings; admin "sign out
  everywhere". This is the device-key model worth copying.
- **Multiple machines / sessions.** `claude remote-control` "server mode" accepts
  on-demand sessions from the phone, `--capacity` (default 32), `--spawn same-dir|worktree|session`.
  Any number of machines; each session is listed under the account. Cross-session messaging
  between machines rides the same connection.
- **Phone can:** send messages, answer permission prompts and questions, see subagents and
  workflows and stop them, see a **diff pane** (branch vs default branch incl. uncommitted
  edits), pick model and effort, fork a session, attach files (downloaded to the Mac as file
  references). Terminal-only slash commands (`/plugin`, `/resume`) do not work remotely.
- **Takeover semantics.** "Another connection took over this session" — one controlling
  connection at a time per session; the others are told and can take it back.
- **Offline.** Laptop sleep or network drop: reconnects automatically when back; the stored
  transcript lets it resume.
- **Push.** Two toggles in `/config`: "Push when Claude decides" (task done, or the model
  chooses to notify, incl. "notify me when tests finish") and "Push when actions required"
  (permission prompts, questions). No per-event config. Push token is registered by the app.
- Cloud sessions (claude.ai/code, "Claude Code on the web") run in Anthropic VMs instead;
  Remote Control and cloud share the same UI; "projects" mix both.

### 1.2 OpenAI Codex — ChatGPT mobile controlling a local Codex host
Sources: https://openai.com/index/work-with-codex-from-anywhere/ (May 2026),
https://learn.chatgpt.com/docs/remote-connections (redirect from developers.openai.com/codex/app/mobile),
https://9to5mac.com/2026/05/14/openai-brings-codex-control-to-chatgpt-for-iphone-and-android/

- **Pairing is explicit per host**: on the host, Settings > Connections > "Control this Mac or
  PC" shows a **QR code**; scanning it pairs *that phone with that host*. Each phone/desktop
  must be paired with each host. Same ChatGPT account + workspace required; admins may gate it.
  Setup cannot start from the Codex CLI or IDE extension (desktop app only).
- **Transport.** A "secure relay layer keeps authorized devices reachable without exposing
  hosts directly to the public internet". Encryption scheme not published **[E2EE unverified;
  assume TLS-to-relay]**.
- **Phone can:** start new chats in host projects, continue/steer, answer questions, approve
  commands, review outputs, **diffs, test results, terminal output, screenshots**, change models,
  get notifications on completion / needs-attention, **switch between hosts**.
- **Multi-host.** A phone pairs with several hosts; a desktop can also "Control other devices".
  **Handoff** moves a chat + git state between hosts (creates/reuses a worktree on the target,
  interrupts a running response first; both hosts need a saved project for the same repo).
- **Offline.** Access stops when the host sleeps/closes the app; resumes when back. "Keep this
  Mac awake" option (plugged in; lid-closed needs an external display).
- **SSH remote projects** are a separate path: the desktop starts `codex app-server` over SSH;
  the docs warn never to expose an app-server listener unauthenticated on shared/public
  networks — use a VPN or mesh (i.e. Tailscale-style) for outside access.
- Codex cloud tasks (chatgpt.com/codex, ChatGPT app) are the older, separate cloud-VM flow.

### 1.3 Others (cloud-first; mostly not "drive my Mac")
- **Cursor** — web/PWA at cursor.com/agents (June 2025) and a native **iOS app, public beta,
  June 2026**: launch cloud agents on a repo, review diffs/screenshots/logs/demos, merge PRs,
  push notifications (finished / needs input / ready for review) and **Live Activities** for
  progress on the lock screen. Has a "Remote Control" to keep directing an agent running on
  your computer; mechanism undocumented **[unverified: relay design]**; a keep-awake setting.
  No editing/terminal on phone; no native Android (PWA). https://cursor.com/blog/ios-mobile-app,
  https://docs.cursor.com/background-agent/web-and-mobile. (Note: cursor.com/docs/cloud-agent/mobile.md
  308-redirected to docs.grok.com on 2026-12-15 — ownership/hosting change, not investigated.)
- **GitHub Copilot cloud agent on GitHub Mobile** (preview June 2025): assign an issue to
  Copilot, it opens a draft PR; track agent sessions; review via normal PR notifications.
  Pure cloud; the PR is the unit of review. https://docs.github.com/en/copilot/how-tos/use-copilot-agents/cloud-agent/use-cloud-agent-on-mobile
- **Google Jules** — web only (mobile browser), browser notifications on done/needs-input;
  plan approval with an **auto-approve timer** if you walk away. Native notifications were
  "being explored" (TechCrunch, Oct 2025). https://jules.google/docs/review-plan/
- **Replit mobile** — full native app; notifications "Agent needs your help" / "Agent is done";
  Live Activities + voice input (July 2026 changelog). https://docs.replit.com/platforms/mobile-app
- **Warp** — no phone app; cloud agents viewable at oz.warp.dev; phone users fall back to
  SSH+tmux. https://www.warp.dev/blog/agents-off-your-machine

**Pattern across first parties:** (a) the agent stays on the Mac, the phone is a remote view;
(b) outbound-only connection from the Mac to a vendor relay (no inbound ports); (c) account-based
identity, optionally hardened with per-device keys (Anthropic Trusted Devices) or explicit
per-host QR pairing (OpenAI); (d) relay sees plaintext in both Anthropic's and (probably)
OpenAI's design; (e) push is two classes — "needs you" (approval/question) and "done";
(f) the phone gets: transcript, reply/steer, approve, diff, model/effort, start new session in
a known project, pick the host; (g) host offline = greyed out, "keep awake" toggle.

## 2. Open-source companions

### 2.1 Happy (slopus) — the most relevant reference, read in depth
Repos: https://github.com/slopus/happy (monorepo, HEAD 285e019, 2026-12-14, **MIT**);
https://github.com/slopus/happy-cli and https://github.com/slopus/happy-server are older
standalone copies (last commits 2026-02-13, MIT in package.json, no LICENSE file); also
happy-desktop and happy-agent (not cloned). Site https://happy.engineering.

**Big recent change:** the React Native/Expo app has been **removed**; clients are now
**native Swift/UIKit (iOS 26, Swift 6.2, GRDB/SQLite)**, a native AppKit Mac client sharing
`HappyClientKit`, and **native Kotlin/Jetpack Compose Android** (docs/README.md,
packages/happy-ios/README.md). iOS 2.0.0 was the first native build on the same App Store
listing. Strongly "offline first": everything lives on the phone; server asked only for deltas.

Happy now has **two protocols side by side**:

**A. Legacy relay ("Happy CLI" accounts)** — docs/protocol.md, encryption.md, api.md
- Topology: `happy` CLI wraps Claude Code / Codex on the Mac; a **daemon** per machine
  (lock file, `daemon.state.json`, localhost control HTTP server with `/spawn-session`, `/stop`)
  keeps a `machine-scoped` socket; each session process keeps a `session-scoped` socket; the
  app keeps a `user-scoped` socket. All to **happy-server** (Node/Fastify, Prisma/Postgres,
  Redis streams adapter for multi-replica Socket.IO, S3 for uploads).
- Wire: JSON over HTTP (`/v1`,`/v2`) + **Socket.IO** at `/v1/updates`. Server→client `update`
  (durable, has `seq`) and `ephemeral` (presence, usage, machine-status). Durable types:
  new/update/delete-session, new-message, new/update-machine, artifacts, kv. Per-user monotonic
  `seq` → reconnect = re-fetch with `changedSince`/cursor. Versioned fields use optimistic
  concurrency (`expectedVersion` → `version-mismatch`). **RPC** over the same socket: a daemon
  or session `rpc-register`s methods in room `rpc:<userId>:<method>`; the phone `rpc-call`s,
  the server forwards with an ack, short reconnect grace, fails fast if the target vanishes.
  That is how the phone spawns a session on a chosen machine, aborts, answers permissions.
- Encryption: client-side; server stores opaque base64. Legacy = NaCl secretbox
  (XSalsa20-Poly1305) with one 32-byte account secret; newer = **AES-256-GCM per-session /
  per-machine data key**, the key wrapped with `tweetnacl.box` to the account public key
  (ephemeral sender key). Encrypted: session metadata (path, host, summary…), agent state
  (pending permission `requests`, decisions), messages, machine metadata, daemon state,
  artifacts, KV. **Plaintext to server:** ids, seq, timestamps, active/online flags, usage
  (tokens/cost), push tokens; vendor/GitHub tokens are server-side-encrypted (not E2EE).
- Pairing: account = an Ed25519/NaCl keypair (challenge-signature auth → JWT). The CLI makes
  an ephemeral box keypair and shows `happy://terminal?<pubkey>` as a QR; the phone (holding the
  account secret) posts the secret (or a v2 `publicKey+machineKey` bundle) **boxed to the CLI's
  ephemeral key** via `/v1/auth/response`; the CLI polls `/v1/auth/request` and decrypts.
  So the relay brokers key transfer but never sees the key. Weakness: the account secret is
  copied to every machine (v2 moves toward per-machine keys).
- Push: the **CLI itself** sends pushes (kinds `done` / `permission` / `question`), fetching the
  user's push tokens from the server; payload title/body are **plaintext** ("Permission
  request" + session summary). Now routed via **happy-push-server**, a Cloudflare Worker (D1,
  Hono) delivering to APNs/FCM directly or forwarding to Expo; the opaque `HappyPushToken[...]`
  (~131 random bits) is itself the send capability, so self-hosted servers share it without
  credentials. Lesson: a push needs a server holding the APNs key; keep the payload contentless
  or decrypt in a Notification Service Extension (`mutableContent` is supported in the API).
- Self-host: `npm i -g happy happy-server-self-host && happy server` — embedded **PGlite** +
  local files, no Postgres/Redis/S3. A Rust rewrite `packages/happy-server-rs` exists (COMPAT.md).

**B. "Happy Protocol V2" — phone ↔ Happy Agent directly, no relay account**
(packages/happy-ios/docs/DIRECT-ACCOUNTS.md, packages/happy-android/AGENTS.md §Happy Protocol V2)
- Transport is **Tailcat** (`slopus/tailcat-swift`, tailcat-kotlin): an embedded userspace
  WireGuard-style tailnet client with **DERP relays** (default map `https://tailcat.dev/derpmap.json`)
  and STUN for direct-path discovery (they had to patch STUN to satisfy Tailscale's DERP
  servers), plus its own userspace TCP (NewReno, window scaling, paced DERP sends). The phone
  speaks plain **HTTP/1.1 over the tunnel** to the agent's API (`/v0/...`, event stream with a
  cursor). Several tunnel clients per computer by category (realtime event stream / queries /
  up to 8 for files) so a big download never stalls the event stream; 35 s query, 15 min file
  deadlines; reconnect 1–30 s backoff; wake/rekey after iOS suspension; network-move (Wi-Fi→LTE)
  resets the shared client and replays from cursor within a 30 s window.
- Pairing: QR `happy://direct?<base64url JSON>` (token, port, display name, expiry) →
  **X25519 commit/reveal, HKDF-SHA-256, HMAC confirmations, 4 emoji SAS from a 333-emoji
  table**, confirmed on both screens; nothing stored until the daemon's MAC checks out. Each
  pairing gets a **device id + device token** in Keychain/Keystore; 401/403 marks it revoked
  and stops retries; device tokens cannot reach connector-management routes. Each pairing is an
  "account" in the app beside relay accounts — i.e. **multi-computer = a list of paired agents**,
  each connected independently, health-checked every 10 min.
- Why it matters for Baaz: Happy, after a year in production with a relay, went **direct
  (tailnet + DERP fallback) with per-device pairing** for its new desktop product, keeping the
  relay only as legacy and for Happy Cloud. Relay costs, server-side state and trust were the
  pressures **[motive inferred, not stated]**.

### 2.2 Remodex (Emanuele-web04) — closest analogue to Baaz's Codex lane
https://github.com/Emanuele-web04/remodex — HEAD c06dcb1 (2026-11-03), **Apache-2.0**. Review:
https://www.macstories.net/reviews/remodex-codex-remote-mobile-app-ios/
- Shape: native **SwiftUI iOS app** (`CodexMobile/`) ⇄ dumb **WebSocket relay** (`relay/`, Node)
  ⇄ **bridge** on the Mac (`phodex-bridge/`, Node, run as a `launchd` LaunchAgent via
  `remodex up`) ⇄ `codex app-server` over stdio JSON-RPC (and OpenCode). The bridge also does
  git (commit/push/pull/branch) and follows the Codex desktop app's IPC so threads stay shared.
- Relay: `/relay/{sessionId}`; pairs **one Mac with one live mobile client** per session;
  in-memory room; newer Mac socket replaces older (close 4001), newer phone replaces older
  (4003); phone gets 4002 if the Mac is gone. Logs only metadata and sizes. Keeps a per-Mac index
  so a previously trusted phone can **resolve the Mac's current live session via a signed
  request** (no re-scan after the bridge restarts).
- E2EE (`phodex-bridge/src/secure-transport.js`): QR v2 carries relay URL, sessionId,
  `macDeviceId`, **Mac identity public key (Ed25519)**, expiry (5 min), display name. Handshake
  modes `qr_bootstrap` and `trusted_reconnect`; ephemeral **X25519**, transcript signed by both
  identity keys, **HKDF-SHA256** (salt = SHA-256 of transcript) → **AES-256-GCM** per-direction
  keys with key epochs; replayed envelopes rejected. The relay sees the handshake control
  messages and metadata, never app payloads.
- Reconnect catch-up: the bridge keeps an **outbound replay buffer (≤500 msgs / 10 MB)** keyed by
  `bridgeOutboundSeq`, namespaced by a random per-process `bridgeReplayEpoch`; the phone acks the
  highest seq; on reconnect the bridge replays from the ack, or sends an explicit **gap marker**
  ("a partial historical tail is worse than no replay") so the phone refetches the thread.
- Push: relay optionally hosts `/v1/push/session/register-device` and
  `/v1/push/session/notify-completion` with an APNs client; endpoints only work while a live Mac
  session exists (per-session notification secret). Self-hosters must bring their own APNs key.
- Self-host recommendation in its own docs: run the relay on a box **on Tailscale**; plain LAN
  `ws://` pairing is "best-effort" on iOS. Official App Store build points at a private hosted relay.

### 2.3 Others (not cloned; from READMEs/search, details **[unverified]**)
| Project | Shape | Transport | License |
|---|---|---|---|
| Omnara (omnara-ai/omnara) | Was CLI wrapper + cloud API (Postgres, push/email/SMS) + RN mobile; wrapper now unmaintained, moved to hosted platform on the Claude Agent SDK ("wrapping the CLI became unfeasible ... constant updates") | hosted cloud, not E2EE | web+mobile apps Apache-2.0 |
| CloudCLI / claudecodeui (siteboon) | Node server on your machine + responsive web UI (Claude Code, Codex, Cursor CLI, OpenCode) | you expose it (LAN/Tailscale/tunnel) | AGPL-3.0 (secondhand) |
| Vibe Kanban (BloopAI) | Kanban of agent tasks in worktrees; local web UI | Cloudflare Tunnel/ngrok; `VK_ALLOWED_HOSTS` | Apache-2.0 |
| opcode (winfunc) | Tauri desktop GUI for Claude Code; quiet lately | n/a (desktop) | AGPL-3.0 |
| Crystal (stravu) | Electron, parallel Claude Code sessions in worktrees | desktop only | MIT **[unverified]** |
| Codex Remote (RealDyllon), Litter (iOS+Android, `codex app-server --listen`), codlink (Android), Cloudex (SwiftUI, LAN/Tailscale) | phone clients for `codex app-server` | bridge+relay or tailnet | various |
| ttyd / tmux + Tailscale + Blink/Termius | terminal mirroring | tailnet SSH/HTTP | — |

Links: https://github.com/omnara-ai/omnara, https://github.com/siteboon/claudecodeui,
https://github.com/BloopAI/vibe-kanban, https://github.com/winfunc/opcode,
https://github.com/RealDyllon/codex-remote, https://github.com/technoplato/litter

**Takeaways from OSS:** (1) terminal mirroring is the cheap baseline and everyone outgrows it —
structured events (tool cards, approvals, diffs) are the product; (2) wrapping a CLI's TUI is a
maintenance trap (Omnara quit; Happy wrote a unified session protocol instead) — Baaz already
consumes structured provider protocols, which is the right layer to expose; (3) the serious
projects converged on **QR pairing + per-device public keys + E2EE over a dumb relay**, with a
**seq/ack replay buffer** for reconnect; (4) Happy's newest step is **direct tailnet + DERP
fallback**, no relay account.

## 3. Transport options

Hard constraint first: **iOS suspends a backgrounded app within seconds and will not keep a
socket open**, so whatever the live transport is, "the phone learns a session needs you" must go
through **APNs, which needs a provider server holding the team's APNs auth key (.p8)**. There is
no serverless path to push on iOS except CloudKit subscriptions (below). So every option below
is "live channel + a small push sender".

| Option | How | NAT / reliability | Cost (small team) | E2EE | Notes |
|---|---|---|---|---|---|
| **A. Hosted dumb relay (WebSocket) + E2EE** | Mac and phone both dial out to `wss://relay/…`; relay forwards opaque frames; same service sends pushes | Always works (outbound 443 from both ends); one extra hop of latency | Tiny. Cloudflare Workers + Durable Objects with the **WebSocket Hibernation API**: idle sockets bill no duration; $0.15/M requests (messages) after 1 M, $12.50/M GB-s (https://developers.cloudflare.com/durable-objects/platform/pricing). A $5–10/mo VPS also works. | Yes, app-level (Remodex: X25519+HKDF+AES-GCM; Happy legacy: NaCl box + AES-GCM) | What Anthropic, OpenAI (probably), Happy-legacy and Remodex ship. Relay still sees metadata (who, when, sizes, online). You operate an always-on service and its uptime. |
| **B. Tailscale (user's tailnet)** | Baaz listens on its tailnet IP; phone uses the Tailscale app | Excellent NAT traversal, DERP fallback | Free for the user (Personal plan: 6 users, non-commercial; https://tailscale.com/blog/pricing-v4) | WireGuard end to end | Requires every user to install and sign in to Tailscale on Mac and phone; **iOS allows one active VPN**, so it collides with work VPNs; can't ship as a default for strangers. Fine as a power-user/"no cloud" mode. |
| **C. Embedded tailnet/WireGuard in the app** (Happy V2's Tailcat) | Userspace WireGuard + DERP + STUN inside both apps, no system VPN | As B, without the VPN slot or a Tailscale account | DERP relays (can reuse public Tailscale DERPs **[ToS unverified]** or run your own `derper`) | Yes (Noise/WireGuard) | Most private; most engineering (Happy wrote its own userspace TCP and still patches STUN/DERP edge cases). tsnet is Go; embedding Go in an iOS app is possible but heavy **[unverified for App Store size/perf]**. |
| **D. WebRTC data channel** | Signalling server (can be the relay) + STUN; TURN when symmetric NAT | P2P ~80–90% of the time **[industry rule of thumb, unverified]**; TURN for the rest | TURN bandwidth is the cost (Cloudflare Calls TURN, Twilio) | DTLS (+ app E2EE if TURN untrusted) | libwebrtc adds ~10+ MB and a big C++ dependency **[approx.]**; you still need the signalling server and push. Gains: latency and relay bandwidth — neither matters for chat-sized traffic. Poor fit. |
| **E. iCloud / CloudKit private DB** | Mac writes session/ask records to the user's private DB; phone subscribes (`CKQuerySubscription` → APNs silent/alert push) | Apple runs it; seconds of latency, throttled | Free to the developer (user's iCloud quota) | Only with `encryptedValues` fields / Advanced Data Protection **[verify]** | Zero servers, push included, same Apple ID on Mac+phone = natural multi-Mac device list. Not a live stream: fine as a **mailbox** ("session X needs you", approve/deny result), bad for token streaming. Apple-only. |
| **F. Bonjour / Network.framework on LAN** | `_baaz._tcp` advertised; phone connects directly | LAN only | Free | TLS-PSK or Noise | Needs the iOS Local Network permission prompt. Good as an opportunistic fast path when on the same Wi-Fi, never as the only path. |

**App Store review notes.** Companion/remote-control apps for a desktop agent are an
established category (Happy, Remodex, Codex Relay, Claude, ChatGPT all ship one). Watch:
4.2 minimum functionality (needs useful UI beyond a web view); 5.1.1(v) account deletion if
you create accounts; 4.8 Sign in with Apple if you offer third-party login; export-compliance
declaration for the E2EE (`ITSAppUsesNonExemptEncryption`) **[exact obligation unverified]**;
reviewers need a working demo — ship a **demo Mac/fixture mode** (Baaz already has
`--replay` fixtures) or a hosted demo agent; the Local Network prompt needs a purpose string.
Code runs on the user's Mac, so 2.5.2 (downloaded executable code) is not engaged.

**Push mechanics worth using.** (1) Keep APNs payloads contentless ("A session needs you")
*or* send ciphertext with `mutable-content: 1` and decrypt in a **Notification Service
Extension** with the device key from a shared Keychain group — the relay then never sees the
ask's text. (2) **Actionable notifications**: Approve / Deny / Reply categories, with
`.authenticationRequired` so approving from the lock screen needs Face ID. (3) **Live
Activities** (Cursor, Replit do this) for a running turn; updated by ActivityKit push tokens
→ also needs the push sender. (4) Collapse IDs per session so a flurry of asks is one banner.

## 4. Client stack options

| Stack | Pros | Cons | Fit |
|---|---|---|---|
| **Native SwiftUI (iOS) + shared Rust core via UniFFI** | Best feel, Live Activities/widgets/NSE/App Intents/Keychain are first-class; Rust core can reuse Baaz's crates (`transcript-core` fold, provider event types, crypto, sync/replay) so the phone renders the *same* model as the desktop | iOS only until an Android UI exists; UniFFI build plumbing (xcframework, async bridging) | **Strongest.** Precedents: Element X on matrix-rust-sdk via UniFFI (E2EE sync client, iOS+Android), Firefox application-services, Bitwarden SDK. Happy itself abandoned RN for native. |
| React Native / Expo | iOS+Android from one TS codebase; Expo push/EAS make v1 fast | Duplicates Baaz's Rust model in TS; NSE/Live Activities need native modules anyway; Happy moved off it (removed Expo app and expo-tailcat for native Swift/Kotlin, Nov 2026) | OK for a quick prototype; not where the reference project ended up. |
| PWA / web client served by Baaz or the relay | No App Store; works on any device; good for a laptop browser too | iOS web push only for home-screen PWAs (iOS 16.4+), no actionable buttons, no Live Activities, no NSE decryption, background limits; WebCrypto E2EE is doable | Good **secondary** client (desktop browser, Android stopgap), weak primary on iPhone. |
| Kotlin/Compose Android + same Rust core | Same core via UniFFI's Kotlin bindings | Second UI to build | Later. |
| gpui on iOS | One UI codebase with Baaz | gpui has no supported iOS backend **[unverified as of Dec 2026]**; touch/accessibility/system integrations missing | No. |

## 5. Ideas for Baaz

### 5.0 Why Baaz needs its own companion (can't borrow the first parties')
- Claude Code Remote Control only covers sessions where `claude` itself registered with
  Anthropic; it copies the transcript to Anthropic's servers, needs a claude.ai subscription
  (no API keys), and would show Baaz's Claude lanes in the Claude app with none of Baaz's
  other providers, worktrees or Asks. Codex's phone control is tied to the ChatGPT **desktop
  app** as host ("setup cannot start from the CLI"); Baaz runs `codex app-server` itself, so
  it is not a host. Muse and ACP lanes have no phone path at all.
- Baaz already has the right layer: providers are folded into one model (`ProviderEvent`,
  `Command`, lane capabilities, `transcript-core`'s `TranscriptBuilder`, the runtime's `Asks`,
  `PlanMode`, `TurnFlow`, `Notices`). The phone should consume *that*, not any provider's
  protocol and never a terminal mirror (the OSS lesson: TUI wrapping is a maintenance trap).

### 5.1 Recommended architecture
```
 iPhone (SwiftUI + baaz-mobile-core via UniFFI)
   │  one wss to relay, multiplexing N Macs;  E2EE per (phone, Mac) pair
   ▼
 relay.baaz… (Cloudflare Worker + Durable Object per Mac, hibernating WebSockets)
   │  routes opaque frames by mac_id/device_id; presence; APNs sender; sees no content
   ▼
 Baaz on Mac A / Mac B / Mac C — a `RemoteBridge` owner (entity) inside the app
   └─ projects runtime state → versioned mobile event stream; applies phone commands as `Command`s
```
- **`RemoteBridge` inside Baaz, not a separate daemon** for v1: Baaz is already the long-lived
  process that owns the lanes; a daemon only matters if sessions must outlive the window
  (Happy's daemon exists because its CLI dies with the terminal). New state goes to this owner,
  not `Harness` (standing rule 9). If later Baaz splits a headless core, the bridge moves with it.
- **Versioned wire schema, separate from internal types.** `baaz-wire` crate (serde, `v` field,
  additive changes only — Happy's "add, don't mutate" rule) with a projection from
  `ProviderEvent`/transcript blocks → wire blocks. Keep Happy's session-protocol idea: a flat
  event list (`text`, `tool-start/end`, `ask-open/closed`, `turn-start/end`, `file`, `notice`)
  with stable ids, so a client is one `match`. Capabilities travel in `hello` so the phone shows
  a control only if the lane supports it (rule 13).
- **Sync = snapshot + seq'd deltas.** Per session: monotonic `seq` + a random per-process
  `epoch` (Remodex's fix for "seq 1 after restart"). Phone sends `subscribe(session, epoch, seq)`;
  the Mac replays from a bounded ring buffer or sends `gap` → phone fetches a snapshot of the
  settled turns (from `transcript.db`) plus the live turn. Phone keeps a local SQLite cache so
  offline Macs remain readable.
- **Commands as RPC with ids and versions:** `send_message`, `answer_ask{ask_id, decision,
  ask_version}`, `approve_plan`, `stop_turn`, `start_session{project, provider, model, prompt}`,
  `list_projects`. The Mac is the source of truth: first answer wins; a stale `ask_version`
  is rejected and the phone shows "answered on Mac". Desktop shows "Approved from <device>".
  Unlike Claude RC's single-controller takeover, Baaz can allow concurrent drivers because it
  owns ordering.

### 5.2 Pairing, keys, multiple Macs, revocation
- Each Mac: an identity keypair in the login Keychain, a random `mac_id`, a display name.
  Each phone: a device keypair (CryptoKit; Secure Enclave can hold a P-256 signing key but not
  X25519, so use P-256 ECDH in the SE or X25519 in the Keychain — pick one suite for both ends).
- **Pair** from Baaz Settings › Devices: QR = `{v, relay, mac_id, mac_pub, one-time secret,
  expiry ≤5 min, name}`. Phone dials the relay, handshake = ephemeral X25519 + both identity
  signatures over a transcript, HKDF → AES-256-GCM/ChaCha20-Poly1305 keys (Remodex's scheme),
  then a **4-emoji SAS shown on both screens** (Happy V2) before either side persists the other's
  key. Same-LAN pairing can skip the relay.
- **Multi-Mac** = repeat pairing per Mac; the phone holds a list of `(mac_id, mac_pub, name,
  last_seen)`; no account needed in v1 (Happy V2 and Codex both pair per host). Optional later:
  a Mac can vouch for a phone to its siblings (signed introduction) so pairing a 3rd Mac is one
  tap; or an account for the device list.
- **Relay auth** without accounts: Mac and phone each authenticate to the relay with a
  signature over a challenge by their keys; the relay stores only `mac_id → [device_pub]`
  allow-lists the Mac uploads (signed). Revocation: remove the device in Settings › Devices →
  Mac drops the key locally (effective even if the relay misbehaves) and pushes a new
  allow-list. Phone can "forget this Mac" likewise. Expire idle pairings (Anthropic: unused
  credentials drop off).
- **What the relay may see:** random ids, online/offline, timing, sizes, push tokens. Never
  titles, paths, project names, prompts, diffs, tool args. Push bodies encrypted, decrypted in
  the NSE.
- **Dangerous actions:** require Face ID on the phone for approvals in Auto/Full-access sessions
  and for anything that runs a shell command; a per-device scope (`read-only` vs `drive`);
  every remote action logged in the session transcript with the device name.
- **Sleep:** an IOPMAssertion "keep awake while a turn runs and a phone is paired" toggle (Codex
  has "Keep this Mac awake"); offline Macs show last-seen and their cached sessions read-only.

### 5.3 Minimum lovable v1
1. Pair a Mac (QR + emoji); list of Macs with online dot and last-seen.
2. **Inbox across all Macs**: sessions waiting on you (permission ask, question, plan approval)
   on top, then running, then finished-since-you-looked.
3. **Push** with actions: Approve / Deny / Reply on the notification; "turn finished" push;
   per-Mac mute; collapse per session.
4. Session view: transcript rendered from the same block model (tool calls folded, as Baaz
   does), reply/steer, stop, answer asks, approve plans.
5. Read-only **diff of the turn / session changes** (Claude RC, Codex and Cursor all have this;
   it is the thing people check before approving).
6. A demo/fixture Mac (from the `--replay` fixtures) for App Review and for tests that never
   reach a real CLI (rule 4).

**v1.1–v2:** start a new session on a chosen Mac/project/provider/model; Live Activity for a
running turn; attachments/photos from the phone; LAN fast path; Android (Compose on the same
core); a web client served by the relay for any browser; "continue on another Mac" handoff
(Codex does it with git state + worktree).

**Defer / probably never on phone:** terminal (read-only tail at most), the in-app browser,
file editing, Settings/accounts management, skills editing, worktree/branch ops beyond
commit/push buttons, voice, multiplayer sharing.

### 5.4 Risks and open questions
- Running the relay is an ongoing operational commitment (uptime, abuse, APNs key custody).
  Mitigate: keep it stateless except presence + allow-lists; publish it; allow self-hosting and a
  "direct over your Tailscale" mode that bypasses it (Remodex's documented path).
- Notification relevance: Baaz's existing "needs you" rules (sidebar needs-you) should drive
  push, or the phone will be noisy.
- Concurrency semantics when the owner types on the Mac and phone at once (define in wire v1).
- App Store: demo mode, account-free pairing (no 5.1.1 deletion burden), encryption declaration.
- Unverified items above: Cursor remote-control mechanism; OpenAI relay encryption; gpui iOS;
  WebRTC P2P success rate; CloudKit encrypted-field guarantees; reuse of Tailscale's DERPs.

## Sources (fetched or searched 2026-12-15)
- https://code.claude.com/docs/en/remote-control · https://code.claude.com/docs/en/mobile
- https://openai.com/index/work-with-codex-from-anywhere/ · https://learn.chatgpt.com/docs/remote-connections · https://9to5mac.com/2026/05/14/openai-brings-codex-control-to-chatgpt-for-iphone-and-android/
- https://cursor.com/blog/ios-mobile-app · https://docs.cursor.com/background-agent/web-and-mobile
- https://docs.github.com/en/copilot/how-tos/use-copilot-agents/cloud-agent/use-cloud-agent-on-mobile
- https://jules.google/docs/review-plan/ · https://techcrunch.com/2025/10/02/googles-jules-enters-developers-toolchains-as-ai-coding-agent-competition-heats-up
- https://docs.replit.com/platforms/mobile-app · https://www.warp.dev/blog/agents-off-your-machine
- https://github.com/slopus/happy (docs/protocol.md, encryption.md, api.md, realtime-sync-and-rpc.md, desktop-pairing.md, session-protocol.md; packages/happy-ios/docs/DIRECT-ACCOUNTS.md; packages/happy-android/AGENTS.md; packages/happy-push-server/README.md; packages/happy-cli/src/ui/auth.ts, src/api/pushNotifications.ts)
- https://github.com/Emanuele-web04/remodex (relay/README.md, SELF_HOSTING_MODEL.md, phodex-bridge/src/secure-transport.js) · https://www.macstories.net/reviews/remodex-codex-remote-mobile-app-ios/
- https://github.com/omnara-ai/omnara · https://github.com/siteboon/claudecodeui · https://github.com/BloopAI/vibe-kanban · https://github.com/winfunc/opcode · https://github.com/RealDyllon/codex-remote · https://github.com/technoplato/litter
- https://developers.cloudflare.com/durable-objects/platform/pricing · https://tailscale.com/blog/pricing-v4
