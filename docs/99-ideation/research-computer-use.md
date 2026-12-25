# Research: computer use for Baaz

Date: 2026-12-15. Status: research only, nothing built. Sources cited inline; anything marked
**[unverified]** was not confirmed from a primary source.

Scope: how others let an agent see and drive desktop apps (screenshots, clicks, typing, the
accessibility tree), and what Baaz (native macOS, Rust/gpui, multi-provider harness with its own
CEF browser that agents already drive) should borrow.

## 1. OpenAI Codex app (macOS) — computer use

Sources: [Codex for (almost) everything](https://openai.com/index/codex-for-almost-everything/) (16 Apr 2026),
[ChatGPT/Codex computer-use docs](https://learn.chatgpt.com/docs/computer-use) (developers.openai.com/codex/app/computer-use now 308-redirects here),
[MacRumors, locked Mac](https://www.macrumors.com/2026/05/22/codex-use-mac-apps-when-locked/) (22 May 2026),
[third-party technical write-up](https://codex.danielvaughan.com/2026/04/17/codex-app-computer-use-macos-background-gui-automation/).

- **Shipped** 16 Apr 2026 in the Codex desktop app (v26.415 per the third-party write-up), macOS first,
  EU/UK/CH later. Wikipedia says the Codex app merged into the ChatGPT desktop app on 9 Jul 2026
  **[unverified from OpenAI]**; the docs now live under learn.chatgpt.com and cover macOS + Windows.
- **Form:** a **plugin** inside the app ("Computer use" / "Any App" in Settings; `@Computer Use` mention or
  implicit). Not exposed to `codex exec` / the CLI **[per third-party write-up]**. OS-level, acts on the real desktop, not a VM.
- **Mechanism:** "seeing, clicking, and typing with its own cursor" (OpenAI). Needs **Screen Recording + Accessibility**
  TCC grants. Third-party analysis says it reads the AX tree as well as screenshots and dispatches actions through AX
  APIs **[unverified; OpenAI does not document the AX/pixel split]**.
- **Background:** on macOS a scoped task runs **in the background while you work elsewhere**; each agent thread has its
  own cursor context and **multiple agents can run in parallel on different apps** (not two on the same app). On Windows
  it is foreground only and takes the screen (VM suggested).
- **Per-app approval:** asks before each app: allow once / **Always allow** (persisted list under "Always-allowed apps",
  removable). Admins can restrict apps and whether approvals may be saved. Windows stores approvals in
  `$CODEX_HOME/config.toml` `[computer_use.windows]`.
- **Hard refusals:** cannot automate **terminal apps or itself** ("could bypass security policies"), cannot authenticate
  as admin or approve OS security/privacy prompts. File edits/shell still go through the normal Codex sandbox; GUI
  actions are **not** sandboxed. Browser actions run as the signed-in user (no separate profile).
- **Locked Mac (May 2026, opt-in "locked use"):** installs an **Apple authorization plug-in** and briefly unlocks the Mac
  during trusted turns; shows a full-screen "Codex is Using Your Mac" overlay covering all displays; relocks and
  requires manual unlock if local keyboard/pointer input is detected.
- **Model:** launch used GPT-5.4's computer-use capability (75% OSWorld claimed) **[third-party]**; current docs recommend
  "GPT-6.3 Astra" for hard, screenshot-dependent tasks.
- **Routing rule:** a dedicated plugin/connector for an app wins; computer use is the fallback.

## 2. Anthropic

### 2a. Claude Code CLI + Claude Desktop/Cowork computer use (the `computer-use` MCP server)

Sources: [Claude Code docs: computer use](https://code.claude.com/docs/en/computer-use),
[Help centre: Let Claude use your computer](https://support.claude.com/en/articles/14128542-let-claude-use-your-computer),
plus the tool schemas of the `computer-use` MCP server as exposed in this very session (first-hand, Dec 2026).

- **Form:** a **built-in MCP server named `computer-use`**, off by default, enabled in `/mcp` (CLI) or Settings (Desktop).
  Same engine in CLI and Desktop; CLI macOS 14+ only, Desktop macOS + Windows. Interactive sessions only (not `-p`).
  Pro/Max/Ultra; Team/Enterprise beta behind an Owner toggle. Not available via Bedrock/Vertex/Foundry.
- **Routing:** MCP for the service > Bash > browser (Claude in Chrome / built-in) > computer use ("broadest and slowest").
- **Per-app grants, per session:** `request_access(apps[], reason, clipboardRead?, clipboardWrite?, systemKeyCombos?)` shows
  ONE dialog for the whole set; it lasts the session (Desktop: until 2 h idle or 24 h max). A user **denylist** auto-denies;
  some app categories (music/video/e-book) are off-limits by default. **Sentinel warnings** on apps with broad reach:
  terminals/IDEs ("can run commands"), Finder ("can open, change, or delete any file"), System Settings.
- **Tiers by app category** (enforced by a frontmost-app check on each action):
  - browsers and trading/crypto apps → **read** (visible in screenshots, no click/type) — web goes through browser tools;
  - terminals/IDEs → **click** (left-click + scroll; no typing, keys, right-click, drag, menu bar);
  - everything else → **full**.
- **Two control modes** (Desktop, macOS 15+): **background (default)** — the `app_*` tools act on one granted app's window
  "without bringing it to the front", user keeps working; Claude "generally waits if you're typing". **Full control** —
  `screenshot`/`left_click`/`type`/`computer_batch`, takes the screen, needs a separate `request_full_control` approval
  per session; other apps are **hidden** while it works and restored at turn end; the terminal running Claude is
  **excluded from screenshots** so Claude never sees its own output.
- **`app_*` tool shape (first-hand):** `app_screenshot(app=bundle id, window_id?, scale?)` captures one window *even if
  minimized, hidden or on another Space* and returns the image **plus a compact AX summary of interactive elements
  with `[N]` indices**; `app_ax_find(role?, title_contains?)` searches that captured tree; `app_click/app_type/app_scroll/
  app_drag/app_key` target by `coordinate`, `element_index` (from the AX summary) or `target:"focused"`
  (AXFocusedUIElement, for canvas apps like Pages); `app_menu` drives the menu bar; `app_list_windows`, `app_focus`,
  `app_zoom`, `app_batch`. Every acting call carries an `action_summary` (shown to the user). Guard rails visible in the
  schemas: menu-presenting controls and context menus are **refused** in background mode (opening them would steal
  focus) — use `app_menu`; `app_type` **refuses to replace existing text** unless `overwrite_existing`/`mode:"replace"`
  and returns up to 500 chars of what it replaced; coordinates are invalidated when you come back to an app ("take a
  fresh app_screenshot first"); background clicks on Chromium/Electron may leak a Command modifier (reported).
  Element-index clicks are refused if a different embedded page is now at that spot (anti-clickjacking).
- **Lock:** one session at a time holds the computer (lock file, released on session exit or dead-pid detection).
- **Screenshots** are downscaled before sending (3456×2234 Retina → ~1372×887). `Esc` anywhere stops (full control);
  Stop button in background mode.
- **Safety:** "no sandbox between Claude and your apps". Model trained not to trade, enter passwords/cards; confirm
  sends/submits. Prompt-injection classifier scans screenshots; on-screen text is data. Screenshots persist in the chat.
  Locked Mac: background mode can *see* approved apps until display sleep but cannot click/type.

### 2b. Claude for Chrome

A Chrome extension exposing `mcp__claude-in-chrome__*` tools (navigate, read_page accessibility tree with `ref_N`
handles, find, form_input, computer (screenshot/click), javascript_tool, console/network reads, tabs, gif recording).
Acts in the user's real Chrome profile with site-level permissions. It is the preferred route for websites; desktop
computer use treats browsers as read-only. (First-hand from this session's tool list; see
[code.claude.com/docs/en/chrome](https://code.claude.com/docs/en/chrome.md).)

### 2c. The API computer-use tool

Source: [platform.claude.com computer-use tool](https://platform.claude.com/docs/en/agents-and-tools/tool-use/computer-use-tool).

- Current: **`computer_toolset_20260801`** (no beta header) for Claude 5-family models: 17 member tools —
  `screenshot`, `zoom(region)`, `left/right/middle/double/triple_click(coordinate?, text=modifiers)`, `left_click_drag`,
  `mouse_move`, `left_mouse_down/up`, `cursor_position`, `scroll(direction, amount, coordinate?)`, `type`,
  `key(text, repeat)`, `hold_key`, `wait`. Coordinates are in the pixel space of the screenshots *you* return.
  Older: `computer_20251124` (beta, `enable_zoom`, display_width/height_px) and `computer_20250124`.
- **The client implements the actions**; Anthropic only defines the schema. Recommended 1024×768–1280×800; never above
  1920×1080; Opus 4.7+ accepts up to 2576 px long edge / ~3.75 MP. The API does not downscale — the client must scale
  screenshots and map coordinates back (Retina = 2×).
- Safety guidance: run in a **VM/container**, allowlist network, no secrets, human-in-the-loop for consequential
  actions; server-side classifiers scan returned screenshots for prompt injection.

## 3. Other products (short table)

| Product | Where it acts | Mechanism / grounding | Isolation & permissions | Source |
|---|---|---|---|---|
| **ChatGPT agent / Operator** | Remote cloud VM with its own browser + terminal | Screenshots + CUA model (pixels) | Cloud sandbox; "takeover mode" for logins; confirmations before consequential actions | openai.com (Jul 2025) **[from memory, not re-fetched]** |
| **Perplexity Comet / Personal Computer** | Comet = AI browser (tabs); *Personal Computer* = Mac desktop app (GA to all Mac users May 2026), recommends a dedicated Mac mini | Browser agent + local files; pairs with Comet for web | Pro/Max only | [TechCrunch](https://techcrunch.com/2026/05/07/perplexitys-personal-computer-is-now-available-everyone-on-mac/), [Perplexity blog](https://perplexity.ai/hub/blog/introducing-perplexity-computer) |
| **Manus "My Computer" / Manus Studio** | User's own machine via desktop app; remote control from phone | Terminal commands + "Computer Use" add-on | Every terminal command needs explicit approval; user picks shared folders; permission modes | [manus.im blog](https://www.manus.im/blog/manus-my-computer-desktop), [docs](https://manus.im/docs/features/desktop) |
| **Cursor** | **Cloud agents each get an isolated VM**; user can take over the remote desktop; videos/screenshots as PR artifacts (Feb 2026). Self-hosted workers: helper app on macOS/Linux. Local whole-desktop control reported Oct 2026 **[unverified]** | Screenshots in a VM desktop + in-app browser | VM per agent ("local agents compete with each other and with you") | [Cursor blog](https://cursor.com/blog/agent-computer-use), [docs](https://cursor.com/docs/cloud-agent/self-hosted/computer-use) |
| **Google Gemini** | Gemini 2.5 Computer Use (Oct 2025, browser-optimised, client executes actions); built-in tool in Gemini 3.x and **3.5 Flash (Jun 2026)** covering browser, mobile, desktop. Project Mariner = research prototype browser agent | Screenshot + function-call actions (normalised 0–999 grid **[from memory]**); per-step safety service can require user confirmation | Client-side execution, developer sandboxes | [Google blog](https://blog.google/technology/google-deepmind/gemini-computer-use-model/), [3.5 Flash](https://blog.google/innovation-and-ai/models-and-research/gemini-models/introducing-computer-use-gemini-3.5-flash/), [API docs](https://ai.google.dev/gemini-api/docs/computer-use) |
| **Microsoft Windows** | **Agent workspace**: a separate contained Windows session under a **separate standard "agent account"**, runs in background while user works; Copilot Actions is the first agent (Insiders Nov 2025). **MCP on Windows**: agent connectors registered in an on-device registry, all traffic via an OS MCP proxy | Vision + UI Automation | OS identity separation (agent account), ACLs on known folders, signed agents, audit | [MS support](https://support.microsoft.com/en-us/windows/ai/ai-features/experimental-agentic-features), [Securing AI agents on Windows](https://learn.microsoft.com/en-us/windows/security/book/operating-system-agentic-security). 2026 GA status **[unverified]** |
| **Simular (Agent S / Simular Pro)** | Local macOS app + cloud computers | Agent S: hierarchical planner + grounding model (UI-TARS/own) over screenshots; open source | Local | [simular.ai](https://www.simular.ai/articles/codex-computer-use) |
| **Orca (stablyai/orca, MIT)** — a coding-agent harness, closest analogue to Baaz | User's own apps, **background by default** | `orca computer` CLI + `orca-computer-use` skill; AX-tree snapshots with element indexes + optional screenshot; native Swift helper (macOS), UIA (Windows), AT-SPI (Linux) | Separate signed helper app "Orca Computer Use" holds the TCC grants; socket peer must be signed by same Team ID; refuses quit/logout/lock shortcuts | [repo](https://github.com/stablyai/orca), docs/site/content/docs/cli/computer-use.mdx; see §4.1 |
| **Claude / Codex** | see §1, §2 | | | |

Pattern across the market: (a) **cloud VM per agent** (OpenAI Operator, Cursor cloud, Manus cloud) vs (b) **the user's own
desktop, background, per-app grants** (Claude Desktop, Codex app, Orca) vs (c) **OS-level separate identity/session**
(Windows agent workspace). Coding harnesses (Codex, Claude Code, Orca, Cursor) all converged on "computer use is the
last resort after MCP/CLI/browser".

## 4. Open source — survey and deep reads

Clones (shallow, read only, nothing run) in `/private/tmp/claude-501/s/607352073858/scratchpad/cu-clones/`:
`cua`, `orca`, `Peekaboo`, `terminator`, `UI-TARS-desktop`.

### 4.1 stablyai/orca — `native/computer-use-macos` (MIT, Swift) — a coding harness's own driver

The closest product analogue to Baaz: an agent-harness IDE that ships computer use as a CLI (`orca computer …`) plus a
skill, with native helpers per OS (`native/computer-use-{macos,windows,linux}`). Key files read:
`Sources/OrcaComputerUseMacOSCore/BackgroundInputTransport.swift`, `StableElementIndexes.swift`, `ForegroundDelivery.swift`,
`TrustedOrcaApplication.swift`, `main.swift` (~6k lines), docs `docs/site/content/docs/cli/computer-use.mdx`.

- **Loop:** snapshot → act → snapshot. `get-app-state --app <bundle id>` returns an **AX tree as indented text with
  sparse element indexes** + (optionally) a screenshot saved to a file path (not inlined). Action results return only the
  **tree diff** since the last state (`~` changed, `+` added, `-` removed); `StableElementIndexes` keeps an element's index
  across snapshots when its AX identity matches so diffs stay small. `--query <text>` returns only matching elements and
  ancestors; `--max-elements` caps. `wait --text/--enabled/--window-title` replaces sleeps.
- **Actions:** `click`, `set-value` (AXValue write; also used for popups and web `<select>` instead of opening a menu),
  `type-text`, `paste-text`, `press-key`, `hotkey`, `scroll`, `drag`, `perform-secondary-action` (any AX action name).
  "Prefer semantic actions … they survive focus changes that keyboard input doesn't." Secrets via `--value-stdin`.
- **Capture:** `SCScreenshotManager.captureImage` with `SCContentFilter(desktopIndependentWindow:)` (one window, even
  occluded / other Space), `CGWindowListCreateImage(.optionIncludingWindow)` as fallback. Options `--screenshot-scale 1`
  (1 px per point instead of Retina 2×), `--screenshot-max-edge`, JPEG.
- **Background input on macOS (the interesting part):** `CGEvent.postToPid(pid)` with the target **window number stamped
  in event field 51** and window-local coordinates via private `CGEventSetWindowLocation` — "AppKit drops pid-posted mouse
  events unless field 51 carries the window number". For keys and WebKit clicks, a temporary **key-window scope without
  raising**: private `SLPSPostEventRecordTo` with yabai's focus/make-key byte records (0xF8-byte record, window id at 0x3C),
  then defocus afterwards. Private symbols resolved once with `dlsym` ("SIP stays on"); feature reports
  `missingSymbols` if Apple removes them. Pacing: 28 ms between down/up (WindowServer drops too-fast mouseUp).
  Unicode text rides key-down only (else Electron inserts twice). Chromium reads hardware button state so background
  drags fail → `--restore-window` (bring forward, real pointer, put pointer back) which the skill forbids the agent to
  add on its own: it must **ask the user first**.
- **Enabling AX in Chromium/Electron:** sets `AXManualAccessibility` (and the older `AXEnhancedUserInterface` only when
  needed) on the app element so web content exposes a tree.
- **Every result reports `action.delivery` = background|foreground**, decided from what happened, not what was asked.
- **Safety:** refuses quit/logout/lock/force-quit shortcuts (`system_shortcut_blocked`); the helper is a separately
  signed app ("Orca Computer Use") that holds TCC; its socket only accepts peers **signed by the same Team ID**
  (`TrustedOrcaApplication`, `AgentPeerSigningPolicy`).

### 4.2 trycua/cua — `libs/cua-driver` (MIT, **Rust**) + Lume (VMs) — the best thing to study or embed

`cua-driver` v0.76.3: "Background computer-use driver for any agents. Speaks MCP over stdio; drives native macOS apps
without stealing focus." A Cargo workspace (`libs/cua-driver/rust`): `cua-driver` (CLI + MCP daemon), `cua-driver-core`
(protocol, tool models, policy), `platform-macos|windows|linux`, `cursor-overlay` (agent cursor renderer),
`cua-perception` (optional, see licence note). Uses `screencapturekit` 8 crate, `objc2`, `core-graphics`. Linux fixes in it
came from **T3 Code** (which embeds Cua Driver). Its macOS focus-without-raise code credits **yabai** (MIT) — Orca uses the
same records.

- **Tools (MCP):** `list_apps`, `list_windows`, `launch_app` (background launch; never `open`, which always activates via
  LaunchServices), `get_window_state({pid, window_id, query, max_elements, since:"latest"})` (~2K chars targeted vs ~42K
  full), `click`/`type_text`/`set_value` by **`element_token` = `<snapshot_id>:N`** (session-scoped; a fresh snapshot
  invalidates old tokens and lists `invalidated_snapshot_ids`), pixel `x,y` only on a fresh capture of the same target,
  `invoke_menu`, **`run_steps({steps, observe:{}})`** (batch, stop at first failure, return only the diff),
  **`run_script`** (sandboxed QuickJS over a `cua` API with time/call limits, for loops/branches in one round-trip),
  `verify_state({expect})`, `get_desktop_state`, browser tools (`get_browser_state`, `browser_prepare` via CDP), recording
  (`start_recording`/`stop_recording`), `agent_display`, `end_session`.
- **Capture:** ScreenCaptureKit `SCScreenshotManager::capture_image` with a desktop-independent window filter, PNG in
  memory; 2 s warm cache of filter/config plans; fallback `/usr/sbin/screencapture -l <windowID>`. Documents a macOS 15+
  trap: the **first** non-picker capture raises a replayd alert ("…requesting to bypass the system private window
  picker…") that *takes key focus*; every capture API triggers it; recorded in
  `~/Library/Group Containers/group.com.apple.replayd/ScreenCaptureApprovals.plist` keyed by bundle URL — so surface it
  during setup, not mid-task (`capture_consent.rs`).
- **Background input:** `input/skylight.rs` (activate-without-raise), pid-routed CGEvents, AX actions, `focus_arbiter.rs` +
  `focus_steal.rs` + `key_focus_guard.rs` (watchers that **put the user's app back in front** if a target self-activates,
  but never undo a switch the user just made — checked via recent mouse/modifier input).
- **`agent_display`** (macOS only): creates a **virtual display** via private CoreGraphics classes, the agent moves the
  target window there so it (and anything it pops up) stays off the user's screen; journaled so windows return to their
  frames after a crash. 1:1 pixels (not Retina) — cheaper screenshots.
- **Security prompts:** `security_prompt.rs` refuses any input whose target pid or screen point owns a system
  security/permission prompt.
- **Permission modes** (`docs/driver-permission-modes-and-consent-plan.md`, draft Jul 2026): `standard` (one approval per
  high-risk resource, then per consequential action), `autonomous` (one session-start approval, then a declared capability
  envelope), `unrestricted`; YAML/Rego **policy evaluated before each tool, deny-unmentioned by default**; hard invariants
  no mode lifts. Threat model explicitly includes an agent that types `APPROVE` into a PTY or forges approval files —
  approval must come through a channel the agent cannot drive.
- **Embedding (`Skills/cua-driver/EMBEDDING.md`) — directly applicable to Baaz:** TCC attributes Accessibility/Screen
  Recording to the **responsible process** (top of the launch chain), not the binary path. If the host app spawns the
  driver as a **direct child** (`posix_spawn`/`Process`, *not* `open`/NSWorkspace, and without
  `responsibility_spawnattrs_setdisclaim`), the driver uses the **host's** grants and any prompt names the host. So Baaz
  would get **one** pair of TCC rows ("Baaz") for every provider. Wrong wiring: spawning from a gateway/Node daemon
  inherits the gateway's identity. Pattern: `YourApp.app ├─ cua-driver serve --embedded` + `cua-driver mcp --embedded
  --socket <private path>` (stdio MCP proxy per agent). `health_report(include=["bundle_identity"])` checks it.
- **Licence:** driver MIT. **`cua-perception` is not MIT: its OmniParser icon detector is AGPL-3.0-only** — do not
  bundle. Lume: macOS/Linux VMs on Apple Virtualization.framework (`lume create … --ipsw … --unattended tahoe`), the
  route for full isolation (note: Apple's licence caps concurrent macOS VMs per Mac at 2 **[from memory]**).

### 4.3 steipete/Peekaboo (now `openclaw/Peekaboo`, MIT, Swift 6.2, macOS 15+)

CLI + menu-bar app + MCP server (`npx -y @steipete/peekaboo`), v4.9.x. Includes **AXorcist** (its own Swift AX
wrapper, MIT) and a "Tachikoma" model layer so it can also run its *own* agent (`peekaboo agent "…"`).
- **Observe:** `peekaboo see --app X --json [--annotate --path f.png]` → UI map with **opaque element IDs**, bounds,
  labels and a **snapshot id**; `--annotate` draws numbered boxes on the screenshot (**set-of-marks**).
- **Act:** `click "<label or id>" --app --window-id`, `type`, `press`, `scroll`, `drag`, `set-value`, `action`, plus
  first-class `menu`, `menubar`, `dock`, `dialog` (Open/Save panels), `space`, `window` commands. Agent/MCP policy is
  **background-only by default**: background input requires an exact window selector *and* a fresh snapshot;
  app-only or targetless chords require **explicit foreground consent** (`--allow-foreground`).
- **Permissions:** Screen Recording + Accessibility required; **Event Synthesizing** (the PostEvent TCC service,
  `CGRequestPostEventAccess`) optional, needed for background *keyboard* chords, wheel to WebKit and drags; background
  clicks use Accessibility only. Clipboard read on macOS 15.4+ has its own per-caller policy.
- **Bridge host** (`docs/bridge-host.md`): a socket-based **TCC broker** — CLI/MCP clients drive automation through a
  host app (Peekaboo.app or a daemon) that already holds the grants; auth/peer checks on the socket. Same idea as cua's
  embedding and Orca's helper.
- **Visualizer:** Peekaboo.app draws quiet visual feedback (cursor, HUD) for *foreground/untargeted* operations; targeted
  background input deliberately draws nothing.
- Lesson in its changelog: re-signing under a new Team ID made macOS treat it as a new TCC client → all users had to
  re-grant. **Pick Baaz's signing identity once.**

### 4.4 mediar-ai/terminator (MIT, Rust) — Playwright-style selectors over UIA

"Computer Use MCP that controls your entire desktop" (`terminator-mcp-agent`). The current tree is **Windows-only**
(`crates/terminator/src/platforms/windows*`; macOS is offered as a hosted app). Worth borrowing the *shape*, not code:
- **Selector language** (`selector.rs`): role+name, accessibility id, native automation id, text, XPath-like, attributes,
  chain, visibility, process — `"role:Button && name:Save"` style locators with waits, like Playwright for desktop.
- `ui_tree_diff.rs` (diffs between trees, same idea as Orca/cua), `tree_formatter.rs` (compact text tree for the model),
  a **workflow recorder** crate (record a human's run → replayable steps), and a `gemini_computer_use` path that runs the
  Gemini CU model over window captures.

### 4.5 bytedance/UI-TARS-desktop (Apache-2.0, TypeScript/Electron)

Pure **vision** approach. `packages/ui-tars/operators/nut-js` grabs the whole screen with nut.js, sends it to the UI-TARS
VLM, parses `click(start_box='(x,y)')`-style text actions (`action-parser`, smart-resize to multiples of a 28 px image
factor), then moves the **real global mouse/keyboard** (types long text by clipboard paste + Ctrl/Cmd+V). It takes over the
screen — no background mode, no AX. Also ships `browser-operator`, `adb` (Android) and remote operators, and Agent TARS
(MCP-based general agent). Useful as the reference for a "no-AX app" fallback path and coordinate scaling; not a model for
Baaz's UX.

### 4.6 Wider survey (not cloned)

| Project | Licence | What it is | Take-away for Baaz |
|---|---|---|---|
| Agent S / S2 / S3 (simular-ai) | Apache-2.0 **[from memory]** | Research agent: planner + separate **grounding model** over screenshots; strong OSWorld scores | Two-model split (reasoner + cheap grounder) for pixel targets |
| browser-use | MIT | Python browser agent: DOM → indexed interactive elements + screenshot | Indexed-element prompt format; Baaz's CEF browser already covers this lane |
| macOS-use (browser-use org) | MIT **[from memory]** | browser-use's idea on the macOS AX tree | AX-tree-as-indexed-list on macOS |
| OmniParser v2 (Microsoft) | icon detector **AGPL-3.0** (confirmed by cua's notice), caption model MIT **[from memory]** | Screenshot → set-of-marks boxes + captions for AX-less UIs | Idea only; **do not bundle** the AGPL detector |
| Open Interpreter "OS mode" | AGPL-3.0 since 2024 **[from memory]** | Screenshot + pyautogui + OCR, takes the screen | Ideas only |
| Windows-MCP (CursorTouch) | MIT **[from memory]** | UIA tree + pyautogui MCP for Windows | Irrelevant until Baaz ships on Windows |
| Rust building blocks | `screencapturekit` crate (used by cua, MIT/Apache), `objc2-*` (MIT), `core-graphics` (MIT/Apache), `accessibility`/`accessibility-sys` (MIT/Apache **[from memory]**), `enigo` (MIT, global input only), `xcap` (Apache-2.0) | — | Everything needed for a native Rust driver exists with permissive licences; cua-driver proves it |

**Pick to study:** (1) **cua-driver** (Rust, MIT, MCP, embedding guide — the strongest candidate to embed or fork as a
reference); (2) **Orca's Swift helper** (same problem solved inside a coding harness, compact, readable); (3) **Peekaboo**
(menu/dialog/space coverage, TCC broker, consent rules). All three are MIT, so code can be borrowed with notice — unlike
Zed/OmniParser-AGPL/Open Interpreter.

**Convergent design across all three macOS-native drivers** (independently arrived at): AX tree first, rendered as
compact indented text with per-snapshot element handles; pixels only as a fallback on a fresh capture of the *same
window*; window-scoped ScreenCaptureKit captures; pid-routed CGEvents with the window number stamped (field 51) plus the
yabai SkyLight focus-without-raise records for keys; `set-value`/AX actions preferred over synthesized keys; diffs instead
of full re-reads; batching (`run_steps`/`app_batch`); explicit, user-approved escalation to foreground; a host process
that owns TCC grants and brokers for clients over an authenticated socket.

## 5. Ideas for Baaz

Context that shapes these: Baaz already has `crates/mcp-bridge` — a provider-agnostic stdio MCP bridge whose relays
(terminal, browser, memory, pane, orchestra, own_session) forward `tools/call` to **Baaz's own socket**, with one
classification for every tool (`classes.rs`). Every provider (Claude Code, Codex, Muse, ACP) already gets those tools.
Baaz's CEF browser already covers the web lane.

### 5.1 The five best ideas

1. **One `desktop` relay in mcp-bridge; the driver runs inside Baaz (or as Baaz's direct child).** Add a desktop relay
   next to `browser`/`terminal`, so all four providers get identical tools. Execute in the Baaz process (or a
   `posix_spawn`ed direct child — never `open`, never disclaim responsibility; standing rule 5 already forbids
   `pre_exec`). Then TCC attributes Accessibility + Screen Recording to **Baaz** (cua `EMBEDDING.md`): one pair of rows in
   System Settings, one onboarding card, regardless of which provider asks. Avoid each provider's own computer use
   (Claude's `computer-use` MCP, Codex's plugin) as the primary path: they differ per provider, need their own grants
   and subscriptions, and Codex refuses `codex exec`. Option: embed **cua-driver** (Rust, MIT) as that child via its
   `--embedded` mode, or write a slim Baaz-native driver using the same crates (`screencapturekit`, `objc2`,
   `core-graphics`) and the patterns in §4.1–4.3.

2. **AX-tree-first, window-scoped, background by default; pixels and foreground are escalations.** Tool shape (the
   convergent design): `desktop_apps`, `desktop_windows`, `desktop_read(app, window_id, query?, since?, screenshot?)` →
   compact indented AX text with `snapshot:N` handles + optional window capture (SCK desktop-independent window,
   1 px/pt, capped edge, JPEG); `desktop_act(steps[], observe)` batching click/set_value/type/key/scroll/menu with a
   diff back; `desktop_wait(text|enabled|window)`. Stamp-window pid-routed CGEvents + AX actions keep the user's
   front app, pointer and keyboard untouched; return `delivery: background|foreground` on every result. Foreground
   (`--restore-window`-style) only after a user approval card. Saves tokens: a targeted AX read is ~2K chars vs one
   ~1.5K-token screenshot per step, and diffs shrink further.

3. **Per-app grants with tiers, approved in Baaz's own UI (not by the agent).** Mirror Claude's model: one card per
   batch of apps, "for this session" or "always", persisted per project; tiers **read** (browsers — route web to the
   Baaz browser instead), **click** (terminals/IDEs — never type into a shell; use the terminal tool), **full** (rest);
   default-deny list (password managers, banking/trading, System Settings privacy panes, Baaz itself). The approval
   must come through a channel the agent cannot drive (cua's threat model: an agent can type "APPROVE" into a PTY) —
   a gpui card in the Baaz window, which the desktop tools refuse to target. Refuse input to any window owning a
   system security prompt (cua `security_prompt.rs`), and quit/logout/lock chords (Orca). Lock: one session drives a
   given app at a time (Codex: not two agents on one app; Claude: one session holds the computer).

4. **Make it visible: live view in the right pane + an agent cursor.** Baaz has a right pane with kinds
   (`browser`, `terminal`, …). Add a `desktop` kind that streams the target window (SCStream at low fps) with the
   agent's cursor and each action's `action_summary` drawn over it, plus a Stop control; a status chip in the session
   row while it drives an app. Background actions are otherwise invisible to the user (Peekaboo deliberately draws
   nothing for targeted background input; cua ships a `cursor-overlay` crate for the visible case). For long or
   messy runs, offer cua-style `agent_display`: move the target window to a **virtual display** so popups stay off the
   user's screen and captures are 1:1 (private CG API — treat as optional).

5. **Make it a verification tool first (Tier V for any app).** The highest-value use in a coding harness is what
   Claude Code's docs lead with: build the app, launch it, click through, screenshot, compare. Baaz already has a
   capture/probe culture (`uiprobe/1`, relay Tier V). A `desktop` relay lets *any* provider verify a native app the
   user is building (including Baaz itself via a scripted check build launched by pid, never `open_application` —
   standing rule 6), and records each run as a replayable step list (terminator's recorder idea) attached to the
   transcript.

### 5.2 Other ideas worth keeping

- **Routing hint in tool descriptions:** "MCP/connector > shell > Baaz browser > desktop" (every vendor ships this rule).
- **Isolation tier for risky jobs:** a Lume/Virtualization.framework macOS VM (cua) or "do it on a dedicated Mac" as an
  advanced mode; Cursor and Operator use VM-per-agent precisely because local agents fight each other and the user.
- **Set-value over typing**, `wait` over sleep, `verify_state` at checkpoints rather than screenshot-after-every-action.
- **Write guard:** refuse to replace existing field text unless asked, and return what was replaced (Claude's `app_type`).
- **Secrets never through tool args**: no password fields; if ever needed, stdin/Keychain, never logs (Orca).
- **Exclude Baaz's own windows from captures** (`SCContentFilter` excluding Baaz's windows) so the agent never sees its
  own transcript (Claude Code excludes its terminal for this reason).
- **Batch/script in one round-trip** (`run_steps`, sandboxed `run_script`) to cut latency and tokens.

### 5.3 Risks

- **Prompt injection from screen content.** Any text in a captured window is attacker-controllable (mail, chat, web).
  Mitigations: treat captured text as data in tool results (wrap/label it), per-app tiers, confirmation for
  send/submit/delete, provider-side classifiers where available (Anthropic scans screenshots; others do not say).
  Approvals only via Baaz UI. "Defenses are early and imperfect" — Anthropic's own words.
- **Focus stealing.** Apps self-activate; macOS 15+ shows a one-time replayd "bypass the private window picker" alert on
  the **first** capture that takes key focus — surface it during onboarding (cua `capture_consent.rs`). Baaz itself has
  form here (`cx.activate(true)` on launch; check `HIDIdleTime`). Need a focus watcher that restores the user's front
  app but never undoes a switch the user just made (cua `focus_arbiter.rs`).
- **TCC UX.** Accessibility + Screen Recording (+ optionally PostEvent/"Event Synthesizing" for background keys);
  Screen Recording often needs an app restart; grants are tied to signing identity (Peekaboo had to ask every user to
  re-grant after a Team ID change); the probe/check builds and the shipped bundle are different TCC clients. The
  shipped bundle is built `--no-default-features` — decide which build carries the driver.
- **Private APIs.** Real background input relies on private SkyLight symbols (`SLPSPostEventRecordTo`,
  `CGEventSetWindowLocation`) via `dlsym`; can break on any macOS release — detect missing symbols and fall back to
  AX-only or ask for foreground. Not App Store compatible (Baaz is not sandboxed, so fine).
- **Speed and cost.** Each screenshot ≈ 1–1.6K input tokens at ~1.2 MP (Anthropic limits: 1568 px / 1.15 MP older,
  2576 px / ~3.75 MP newer); a 30-step task with a capture per step is ~50K tokens of images plus latency of one model
  turn per action. AX text + diffs + batching cut this by an order of magnitude; downscale captures (1 px/pt) and let
  the model `zoom` a region when it needs detail.
- **Electron/Chromium/WebKit quirks** (background drags ignored, WebKit drops clicks into non-key windows, double text
  insertion) — all three drivers carry special cases; budget for them.
- **Liability surface:** the agent acts as the signed-in user in every approved app; screenshots persist in transcripts
  (privacy) — consider not persisting images by default.

## Sources (primary)

- OpenAI: <https://openai.com/index/codex-for-almost-everything/>, <https://learn.chatgpt.com/docs/computer-use>
- Anthropic: <https://code.claude.com/docs/en/computer-use>, <https://support.claude.com/en/articles/14128542-let-claude-use-your-computer>,
  <https://platform.claude.com/docs/en/agents-and-tools/tool-use/computer-use-tool>
- Google: <https://blog.google/technology/google-deepmind/gemini-computer-use-model/>, <https://ai.google.dev/gemini-api/docs/computer-use>
- Microsoft: <https://support.microsoft.com/en-us/windows/ai/ai-features/experimental-agentic-features>,
  <https://learn.microsoft.com/en-us/windows/security/book/operating-system-agentic-security>
- Cursor: <https://cursor.com/blog/agent-computer-use>; Manus: <https://www.manus.im/blog/manus-my-computer-desktop>;
  Perplexity: <https://techcrunch.com/2026/05/07/perplexitys-personal-computer-is-now-available-everyone-on-mac/>
- Repos: <https://github.com/trycua/cua> (libs/cua-driver, libs/lume), <https://github.com/stablyai/orca>
  (native/computer-use-macos), <https://github.com/openclaw/Peekaboo>, <https://github.com/mediar-ai/terminator>,
  <https://github.com/bytedance/UI-TARS-desktop>
