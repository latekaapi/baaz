# 99 · Computer use + phone app — plan (draft, 2026-12-15)

Research behind this: [research-computer-use.md](research-computer-use.md), [research-mobile.md](research-mobile.md).
Owner decisions (2026-12-15) are marked **[owner]**. Reverses N-66 (docs/95-findings.md:82) **[owner]**.

Both tracks run **in parallel** after Astra's fixes land **[owner]**. They touch different code: computer use lives
in `mcp-bridge` + the terminal service's tool relay; the phone app lives in a new bridge owner + an outside relay +
a web client. The only shared file is likely `TerminalService` dispatch, so the lanes need to agree on that seam.

---

## Track A — Computer use ("the agent can use Mac apps")

**What it is for first:** testing the native apps you build **[owner]** — build, launch, click through, screenshot,
keep a replayable step list. General "use any app" comes later, on the same tools.
**Where it acts:** your real Mac, in the background, one app window at a time **[owner]**. Taking the foreground /
whole screen is a separate approval. No VM in v1.
**Driver:** embed or fork **cua-driver** (MIT, Rust) **[owner]**. Keep its MIT notice. Do NOT include cua's
OmniParser icon detector (AGPL).

### How it works (simple)
1. The agent asks for an app's **accessibility tree** — the app's own list of buttons/fields as text, each with a
   number. Cheap and exact.
2. It acts by number ("click 14", "type into 7"). Clicks go to that window without bringing it to the front.
3. Only when the tree is empty or wrong does it take a **screenshot of that one window** (~1–1.6K tokens).
4. After each batch it gets back **only what changed**.

### Stages
| Stage | What lands | Done when |
|---|---|---|
| **CU0 spike** | cua-driver builds inside the Baaz workspace (crate or a direct child process so macOS grants go to Baaz). Read an AX tree + one window shot of TextEdit from a test binary. | AX tree + window PNG of a real app, from code we control; licence notice in place. |
| **CU1 tools** | New `desktop_*` tools in `mcp-bridge` (beside `browser.rs`, `orchestra.rs`), served through `TerminalService` with the existing bridge token → reaches Claude Code, Codex, Muse, ACP with no per-provider work. Codex's own `computer-use` server stays silenced (docs/19-codex.md:336). | One Codex and one Claude Code session each list apps, read a tree, click a button in a test app. |
| **CU2 grants + safety** | Per-app grant card in the transcript (agent cannot click Baaz's own window). Tiers: browsers read-only, terminals/IDEs click-only, rest full. Hard refusals: Baaz itself, system security/password prompts, quit/lock/log-out shortcuts. One session drives an app at a time. First-run setup screen asks for Screen Recording + Accessibility (the macOS 15+ one-time alert must happen here, not mid-task). | Grants persist per session; refusals return `Err`; setup screen has probe entries. |
| **CU3 live view** | Right-pane "Desktop" view: the agent's cursor, a one-line summary per action, a **Stop** button. Reuses the browser's agent-cursor idea. | Owner watches a run and stops it mid-way. |
| **CU4 app testing** | A `desktop_launch_app(path)` for a built `.app`, a step log you can replay, screenshots attached to the transcript. A skill that does build → launch → walk → report. | An agent walks one of the owner's own native apps end to end and reports with images. |

### Risks to design for
- **Prompt injection:** anything on screen can be text aimed at the agent. Screen text is data; grants and
  irreversible actions are confirmed on Baaz's card.
- **Permissions follow the signature:** the check build and the shipped bundle are two different apps to macOS;
  changing the signing identity makes the user grant again. Pick one stable signing identity before CU2.
- **Background clicks use private macOS APIs** (as cua, Orca, Codex do) → can break on an OS update; keep a
  foreground fallback that asks first.
- **Focus:** never take focus without a grant (standing rule 6 for our own testing still applies).

---

## Track B — Phone app ("run Baaz from my phone, across my Macs")

**Who:** just the owner, their own Macs, no accounts **[owner]**. Each Mac pairs with the phone by QR.
**Phone:** Android first, as an **installable web app (PWA)** **[owner]**. Same code later works on iPhone; can be
wrapped for the Play Store later (Trusted Web Activity) with almost no new code.
**Connection:** our own tiny relay that only forwards encrypted data **[owner]**.
**v1 can:** see every Mac, one inbox of what waits on you, approve/deny (also from the notification), reply, read
transcripts, view diffs read-only, **and start a new session** (Mac → project → provider → prompt) **[owner]**.

### The three pieces (simple)
1. **Bridge inside Baaz** — a new owner (not a `Harness` field; standing rule 9) that turns what Baaz already knows
   into one feed: the session list, each session's transcript (`aui_protocol` deltas from `TranscriptBuilder`),
   and pending asks (`Asks`). Phone commands map onto what the window already calls: `send_or_queue`, `decide`,
   `answer_question`, `plan_action`, new session. Every message carries a sequence number so a phone that was
   offline catches up; if it missed too much, it gets a fresh snapshot.
2. **Relay** — a small Cloudflare Worker + Durable Object (near-free when idle). It sees only scrambled bytes and a
   Mac/phone id. It queues messages for whoever is offline and sends Web Push.
3. **Phone web app** — served over HTTPS, installs to the home screen, decrypts everything locally.

### Security (simple)
- Each Mac and each phone has its own key pair. Pairing = scan a QR shown by Baaz Settings › Devices, then compare
  4 emoji on both screens.
- Everything (including notification text) is encrypted on the Mac and decrypted on the phone. The relay can't read
  code, prompts or session names.
- Revoke a phone in Settings › Devices; that Mac stops talking to it.
- Approvals can require fingerprint on the phone (WebAuthn).
- Known PWA weakness: whoever controls the web server could ship altered app code. Acceptable while it's owner-only;
  revisit (native app or pinned build) before anyone else uses it.

### Stages
| Stage | What lands | Done when |
|---|---|---|
| **M0 feed** | The bridge owner + a versioned message format (`baaz-remote/1`), tested locally against `--replay` fixtures with no network. Sessions keyed by id → list every holder/enumerator (standing rule 10). | A test client replays a fixture session, misses messages, catches up, approves an ask. |
| **M1 relay + pairing** | Relay deployed; Settings › Devices with QR, emoji check, list, revoke; encryption end to end. | Phone browser pairs with two Macs (or two state dirs) and sees both. |
| **M2 phone web app** | Mac list, inbox across Macs, session view, reply, approve/deny, diff view, new session, Web Push with Approve/Deny buttons. | Owner approves a real Codex ask from the lock screen (Codex for test turns). |
| **M3 polish** | Offline Mac states ("asleep since 14:02"), optional keep-awake while sessions run, demo Mac built from replay fixtures, Play Store wrap if wanted. | Owner uses it for a week without a re-pair. |

### What the phone web app can't do (accepted)
No typed reply inside the notification (tap through); no always-on "running" notification or widget; Android may
clear its storage → re-pair by QR. If these annoy, go native Android (Kotlin) later on the same relay and format.

---

## Decided after the plan (owner, 2026-12-15)
- Domain + Cloudflare account: the owner will provide them (blocks M1 deploy, not M0).
- Mac sleep: Baaz **offers to keep the Mac awake while sessions run** (M3; default off until accepted); a sleeping
  Mac shows as offline on the phone.
- docs/85-plan.md:455 and docs/96-astra/30-product.md:137 get updated **after Astra finishes**, not before.

## Still open
1. One stable signing identity for Baaz so macOS permissions survive updates (matters for CU2).
