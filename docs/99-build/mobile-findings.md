# 99 mobile lane — findings

New problems and decisions found while building (contract §5.7). One or two sentences each.

- **MB03, row filter copy (owner-approved 15 Dec).** The rule "hidden, archived and side rows are never sent" is
  `attention::counted` in `crates/baaz/src/attention.rs`, private and out of reach in Phase A. `baaz-remote` carries
  its own `rows::shown` with the same three conditions; MB32 makes them one function in baaz-core.
- **MB03, `need: plan`.** `SessionEntry` has no pending-plan flag (`NeedKind` is approval or question), so a row's
  `need` is never `plan` from the row alone; the bridge sets it from the session's asks.
- **MB02, file changes.** aui v0.7.42 has no file-changes block; `file_changes` is derived from a turn's Edit tool
  diffs and approval `changes`.
- **MB10, numbers wider than JavaScript holds.** The frame epoch (unix ms ‖ 16 random bits, §2.4) is ~2^57, above
  2^53, so it travels in the clear header as a decimal string. The same trap applies to `stream_epoch` (§1.3 "random
  u64"): since 50656060 `Stream::new` refuses an epoch past 2^53 − 1 (`fresh_epoch` draws one), and the phone
  reads a larger one as 0 and re-subscribes, so `have` is always echoed exactly.
- **MB15, bearer in a subprotocol.** A browser WebSocket cannot set `Authorization`, so the phone offers the token as
  the subprotocol `bearer.<token>` beside `baaz-relay.1`, and the relay answers `baaz-relay.1` (protocol/relay.md).
  The token is then visible to anything that logs WebSocket handshakes; the relay never does (relay-lint).
- **MB15, vitest pool.** `@cloudflare/vitest-pool-workers` 0.23 prints a deprecation notice but runs every relay test
  in real workerd; its successor is not in the spec §4.1 list, so it stays until Phase B is asked about it.
- **MB15, relay protocol doc.** `remote/protocol/relay.md` is the single description of what the Mac and the phone
  say to the relay itself (routes, auth, control frames, limits, close codes); the spec's §3 points at it.
- **M1 review, enrollment on the upgrade.** Spec §7.2.10 wants an unenrolled claim refused 403 with nothing stored,
  which a frame after the upgrade cannot do, so the secret moved to the upgrade header `X-Baaz-Enroll`.
- **M1 review, POST /cmd.** No row named the relay side of the notification action; it is built in f8c337c9 as
  `cmd_http` / `cmd_http_reply` so MB26 has a route to post to.
- **M1 review, declined: the pairing secret accessor.** `MacPairing::shared_secret_for_vectors` (doc-hidden) returns
  the X25519 secret only while confirming; it exposes nothing beyond `MacSide::k_pair`, which callers already
  hold, and the TS vectors need it. Phone↔Mac X25519 agreement is covered live by MB21's pairing journey.
- **MB21, scanning is opening a link.** The PWA has no camera scanner: the phone's camera app reads the QR and opens
  the `/pair#v1.…` link in the installed app. The link is read on load and on `hashchange`, then removed from the URL.
- **MB22, a killed Mac.** A Mac process that dies without a closing handshake reaches the relay as `webSocketError`,
  not `webSocketClose`; both now end in one `gone()`, so phones see "asleep" at once.
- **MB22, held frames before pong.** The relay hands a reconnecting Mac the frames phones sent while it was away
  right after `authed`, before its allow-list and pong; the sim (and the bridge to come) keeps them as a backlog and
  answers them once its socket is up.
- **MB23, inline approve.** Approving from the Inbox subscribes to that session first (the Mac answers a decide only
  for an ask it has sent), then unsubscribes.
- **MB24, the sim's diff.** The sim lists one `file_changes` entry per edit, so one path can appear twice; the phone
  merges them by path. The bridge should send one entry per path.
- **MB26, CORS on /cmd.** The service worker posts from the app's origin to the relay's, so `/v1/vapid` and `/cmd`
  answer CORS preflights (any origin: the bearer is the credential). The socket routes do not.
- **MB26, `ask.detail` in the push payload.** Spec §2.6's payload has no field for the command text; the worker needs
  the whole detail to judge "fits one line of ≤ 120 characters", so `ask.detail` is added (MB39 fills it).
- **MB28, New session opened cold.** Opened directly, New session rendered before the pairings loaded and never
  picked the only Mac; it now waits for them.
- **MB28a, one phone socket per pairing.** The relay replaces an older phone socket with a newer one (4409); a test
  that stands in for the phone must take the app off the page first.
- **MB28a, sim replay window.** The sim kept its replay window in memory, so a frame from before a restart was
  applied again; it now keeps the window per pairing in its state file and writes it before using a frame, as the
  Mac does in `remote.json`.
- **MB28a, misdirected cmd_http.** The sim opened a `cmd_http` frame by the frame's own `pair_id` but sealed its
  answer for the pairing the relay named; it now drops a frame whose `pair_id` is not the request's.
- **MB28a, hide details.** §7.2.7's "with hide details the plaintext carries no title" needs the Mac's payload
  builder and setting (MB39, post-merge); Phase A covers the relay holding no decrypt key and only the subscription's
  key opening the body. MB41a carries the rest.
- **M2 review (12 findings, all fixed).**
  - A pasted link now pairs (it never left the Macs screen).
  - The worker counts only the answer to its own `cmd_id` with `ok: true`.
  - The page keeps the Mac's m2p window per pairing, written before a frame is used, as §2.4 asks.
  - The phone subscribes to push and sends `push_sub` once notifications are allowed. A "Turn on notifications"
    button supplies the required tap; this is unit-tested only, since e2e cannot subscribe.
  - Commands and epochs use the Mac's clock from `hello.now`; the worker uses the offset the page stored.
  - A 4401 close deletes the key and says "This phone was removed from <Mac>".
  - Changes waits for the socket before asking.
  - Cache writes run one at a time, and only sessions the person opened are kept.
  - `ack{ok:false}` is not success.
  - The Once check opens the worker's real `/cmd` frame.
  - The content test also taps `/cmd`.
  - `/v1/vapid` answers GET only.
  - No row had named `push_sub`, the 4401 screen or clock skew: they were spec text between rows (§2.3.6, §2.5, §1.1).
- **M2 review, the sim's demo ask.** Folded from a Claude Code fixture, it offers only Once and Deny, so the e2e
  can show the worker sent the Once choice but not that it avoided a wider one; the worker unit test covers that.
- **M2, stale cargo binary after a plant run.** Restoring a planted file with `mv` gave it its old mtime, so cargo kept
  the planted build and a later full e2e ran a planted sim. The plant runner now touches restored files.
- **MB44, unlock guards the phone only.** "Require unlock to approve" asks the phone's screen lock (WebAuthn, user
  verification required) before an approval leaves, and removes notification actions. The Mac does not check an
  assertion, so a phone running altered app code could skip the check. That is the same trust as MB43's build hash.
  Making the Mac verify would mean registering the credential's public key at pairing; that is left for later.
  WebAuthn refuses an IP address as the site, so the e2e runs the app at `localhost`.
- **1ec5cbbd does not build** (short_build missing; fixed in the next commit). A python edit failed partway and the commit ran in the same chain. Since then each commit waits on a passing build.

## Phase B

- **Rule 9 (contract §8).** While the answer was pending I added no Harness field and used only existing ones. The owner
  then answered (see the last entry): methods only, nothing added or retired.
- **Notify ratchet (MB37).** The first wiring added 22 `cx.notify()` calls (311 > 289). The bridge now has one
  `publish` that notifies only when what the Devices page shows changed. The page's form state moved into the
  bridge, so `settings/devices.rs` no longer notifies. The count is back to 289.
- **Projects added quietly (MB41, live).** `list.projects` is written without a notify, so a phone paired to a fresh
  Mac saw no projects to start a session in. The bridge re-reads the catalog before each command and each flush.
- **The QR was drawn inverted and too small (MB37, Tier V).** Light modules on a dark page do not scan. It is now
  dark on light at 3× size with a quiet zone, and the captured code decodes to its link.
- **A reset Mac state is refused forever (`stale_allow`, live).** The Mac's remote identity is in the Keychain, keyed
  by state path. A deleted state dir restarts `remote.json`'s allow version below the relay's, and the relay then
  refuses every allow list. The live runs used a fresh state path each time. The owner's real state is never reset
  this way, but a "forget this Mac's pairings" action would hit it. **Not fixed; follow-up.**
- **A message sent from the phone showed twice, then out of place (MB41, live).** A sent message is drawn under the
  Mac's own id, then under the provider's. The quick tick never looked for gone turns, so both stayed. With that
  fixed, a phone-started session drew its prompt after the reply, because the phone appends ids it has not seen.
  The tracker now re-sends the tail in order after a rename. The order fix is proven by a unit test; the turn budget
  was spent by then, so it was not seen live again.
- **"Answered on the Mac" never showed (MB41, live).** The refusal was drawn in the ask's card, and the card goes as
  the news lands. The session now keeps it. An e2e with two phones (one's frames held) covers it.
- **The MB44 e2e had gone flaky.** The switch ticked on the tap, before the screen lock answered and the credential
  was stored. Leaving the page in that window lost the setting, and a redraw could put the box back. The switch now
  shows the value being set and is disabled until it is kept. A plant that left it enabled failed 1 run in 3 (a race).
- **Live journeys used the WebKit-only check build** (`BAAZ_CEF=0`). The bundle wants CEF 158.0.7. This Mac's shared
  copy is 154, and the only 158 copy is in another lane's worktree, which is off-limits.
- **Keychain test items.** Each live run made a `sh.baaz.remote (<scratch state path>)` item. All were deleted at the end.
- **`wrangler deploy --dry-run` refused** by the session's permission settings (Phase A gate); left out, not retried.
- **CLAUDE.md is git-ignored**, so this worktree has none; it was read from the main checkout.

## Phase B stage reviews (M3, M4)

Two fresh reviewers saw the spec, the rows and the stage diff, with no rationale. Each finding was checked in the
code before any fix; every fix was red first (or proven by a plant). Evidence is in `evidence/review-B/`.

- **M3 F1 + F9, the phone went deaf after a relay reconnect (fixed 81049371).** One sealing epoch per run, with
  counters restarting per reconnect, so the phone took every frame for a replay; a phone paired after a day got an
  epoch too old to accept. Each phone's frames now get a fresh epoch whenever its counter starts. The test phone now
  keeps the real replay window, and every earlier test still passes under it.
- **M3 F2, sessions not open on the Mac could not be read (fixed 5524d50e).** They are now served read-only from the
  transcript store, with no asks.
- **M3 F3 + F4, old turns and a second subscriber (fixed 7031baa3).** Added the spec's 5 s full pass, and pending
  changes go to existing subscribers before a newcomer's snapshot re-seeds the shared tracker. The 5 s trigger lives
  in the pump, which needs a live transport, and has no unit test of its own.
- **M3 F5, "Try again" while the relay was down (fixed 95b4a8fb).**
- **M3 F6 + F7, toasts (fixed 882cf043).** Toasts now fire only for what happened: background opens once they land,
  never for refusals or diff reads. The decide toast through a live lane is not driven by a test, because the
  fixture has no pending approval; every op's words are unit-tested.
- **M3 F8, `plan` from a phone (test c0e8c592).** It now goes through the gate and `live::run`.
- **M4 F1, push replies ignored (fixed 81049371).** A 404 or 410 drops the subscription.
- **M4 F2 + F10, plan Accept skipped the screen lock (fixed 1a4459d5).** Inbox Approve and approving after "off"
  are now tested.
- **M4 F3, build hash of the server's files (fixed 61f1df72).** The record, page and worker are now precached.
- **M4 F4, MB43's hash is self-reported: accepted limit, not fixed.** An altered app can report the genuine hash,
  and the Mac has no expected value to compare against, because it does not know what was deployed. The check
  catches accidental corruption and a stale build, not a deliberate attacker who controls the app's host. Closing
  it would need a hash published out of band (for example by the deploy script), which is left for later.
- **M4 F5, an empty hello build wiped the hash (fixed c8ed11bb).**
- **M4 F6, a turn inserted mid-list was appended on the phone (fixed ec26684f).**
- **M4 F7, follow ran half-written lines (fixed 4e3d250a).**
- **M4 F8, capture verbs answered Ok with no change (fixed dae663f7).**
- **M4 F9, keep-awake test (test 6c5fae56).** It now checks the hold itself, with plants for both call sites.
- **M4 F11, not a defect.** `transport_tests::no_key_logged` already checks every transport line, and the push
  path logs nothing.
- **Disk.** The worktree's `target/debug` grew to 92 GB and the disk filled mid-build (265 MB free). Removing
  `target/debug/incremental` freed 16 GB.


- **Rule 9 answered (owner, 2026-12-17): "No, methods only".** No Harness field was added or retired; fields.Harness stays 26. The phone work hangs off the bridge global and Harness methods.
- **The home path is in this branch's history.** Until 77ea9fd7, `mobile-tasks.json` row evidence fields named the full
  home folder (contract §4 forbids that in committed files). The current file uses `~`. The earlier commits still
  carry it, and rewriting them is not allowed in this lane, so a squash on merge (or leaving it as is) is the owner's
  call.

## Merge audit (17 Dec, on main c058641f)

- **A phone could wake a session in Full access (fixed eefb4e82).** A send to a session no runtime held reopened it in
  its kept mode, unclamped. It is now the narrower of the kept mode and a phone-started session's mode (the project's
  default for the provider, Full access turned into the default). A session live on the Mac keeps its mode.
- **Approving from the lock screen was the default (fixed a46b192d).** With "Require unlock to approve" off, which is
  the default, a notification carried Approve and Deny, and Android lets them be tapped on the lock screen. There is
  now a switch, "Approve from notifications", off on a fresh phone. Until it is on, or while unlock is required, a
  notification offers Open only. Unlock itself stays off by default, because it needs a screen-lock credential made
  by a tap. Spec §8 question 1 had proposed the opposite default; this is the stricter choice.
- **The unlock check is enforced only on the phone.** The Mac never sees a WebAuthn assertion, so a phone running
  altered app code can approve without the screen lock. It guards a lost, locked phone; it does not guard against
  whoever controls the app's code.
- **The build hash is a label, not tamper evidence (wording fixed 074d2b30).** The relay's Worker serves the app
  (`[assets]`), so whoever controls the Cloudflare deployment can ship altered JS, and that JS reports whatever hash
  it likes, to Settings and to the Mac. This residual risk is accepted for an owner-only tool (spec §9 risks). A
  native app, or a hash published out of band, would be needed to close it. A content security policy now keeps
  injected inline script from running. It does not help against an altered deployment.
- **A fresh clone had no install icons (fixed 5a2d4615).** The icons were git-ignored and drawn from the aui tokens
  checkout. They are now committed, and `npm run lint` checks they match the tokens. A fresh worktree builds an app
  Chrome will install.
- **Push e2e first-delivery retry.** The new fresh-phone push step, and `relay_cannot_read_content`, now deliver
  their first push once more if CDP's test plumbing dropped it, as the existing step already did. Before this, one
  run in three failed that way.


## Full client, M5 (wire and Mac)

- **Muse sessions on the phone (MC08 decision).** Baaz keeps a Muse session's turns in `transcript.db` once a turn
  settles there, fingerprinted `muse:<updated_at_us>`. The phone reads that copy, by range, while its fingerprint
  matches Muse's index, and no Muse turn or Muse process runs. A Muse session Baaz never kept, or one that moved on
  in another client since, has `readable: false`; the phone says "Open it on the Mac to read it here". Reading a stale
  copy would show a conversation that has since moved on, so it is not served.
- **Kept sessions are read by range.** The bridge reads a kept session's newest 30 turns on subscribe (a phone that
  sends no tail still gets all of them, as before) and each older page's turns only when asked. It holds only what it
  served. When such a session wakes, the turns before the first one read are not sent as news.
- **The phone's numbers are not trusted.** Browse limits clamp to 50, Older and tail to 30, queries to 200 characters,
  echoed request ids to 64; `before` past the end means the end. The FTS5 query is quoted word by word, so FTS5
  syntax in it is read as words.
- **A query runs on the UI thread.** A Browse query is one FTS5 lookup for at most 200 hits, run in the bridge
  synchronously. It is bounded, but it is the one phone message that does work proportional to the index. Left
  for the MC29 review to weigh.
- **MC14, diffs answered once for every Mac.** `diff_files`/`diff_file` are reads: the endpoint answers them from
  `Model::transcript` (`baaz_remote::diffs`), so the sim and the real Mac share one builder and the sim's own copy
  is gone. A kept session reads all its turns from the transcript store before a diff (the reply stays bounded:
  ≤500 paths and one frame; ≤2000 lines, each cut at 1 KB, one frame). An approval's `changes` now count only for a
  path no edit in that turn ran on: summed with the edit, an approved change counted twice on the Changes card too.
- **MC16, `Browse.archived` lists only archived sessions.** The spec read "minus archived unless `archived`" (live
  and archived together). The project screen's Archived switch lists archived sessions, and with both mixed it paged
  through every live session to find them. Browse is not merged yet, so the flag now means archived only; the wire
  shape is unchanged.
