# 99 mobile lane — findings

New problems and decisions found while building (contract §5.7). One or two sentences each.

- **MB03, row filter copy (owner-approved 15 Dec).** The rule "hidden, archived and side rows are never sent" is
  `attention::counted` in `crates/baaz/src/attention.rs`, private and out of reach in Phase A. `baaz-remote` carries
  its own `rows::shown` with the same three conditions; MB32 makes them one function in baaz-core.
- **MB03, `need: plan`.** `SessionEntry` has no pending-plan flag (`NeedKind` is approval or question), so a row's
  `need` is never `plan` from the row alone; the bridge sets it from the session's asks.
- **MB02, file changes.** aui v0.7.42 has no file-changes block; `file_changes` is derived from a turn's Edit tool
  diffs and approval `changes`.
