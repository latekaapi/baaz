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
