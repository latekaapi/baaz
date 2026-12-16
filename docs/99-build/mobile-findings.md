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

- **Rule 9 (contract §8) asked, not yet answered.** My reading while I waited: wiring the app to the phone may use
  Harness fields that already exist, and adds none (`fields.Harness` is unchanged; check-architecture holds).
  Whether any field should now be retired is the owner's call.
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
