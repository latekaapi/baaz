# 89 — Hand-over after the acceptance run (December 2026)

104 everyday tasks (`docs/89-acceptance-tests.md`) were done on screen in Baaz on Claude Code, Codex and Muse Code,
first on 30 November, then again on the fixed app. On 30 November 26 of them worked cleanly; now 98 do. Four were not run and two work with a flaw. About 400 findings were written down, and the defects among
them fixed, each with a test where a test can see it. The changes a person notices are in `CHANGELOG.md`.

## Know before real work
- **A push asks, where Baaz can see it.** In Auto, a push from Claude, from Codex or from Baaz's terminal asks. Muse's own
  shell does not go through Baaz and can push without asking. So can any script an agent writes.
- **Muse in Ask still edits files in the project** without asking. Read-only stops it.
- **Session agents have their own browser sign-ins.** Sign in once in a session's page; Browse is separate.
- **Workers leave a copy of the project** until their change is landed or dropped.
- **Pictures in a message not yet sent** are lost at a quit; its text is kept.

## Not checked
Real sign-in and sign-out, the network going off, a click on a notification banner, a drag from Finder, a session kept
open for days, a goal meeting a usage limit, and a side-by-side with the Claude and Codex desktop apps.

## For whoever works on it next
- `agentic-ui` is pinned by tag. A local `[patch]` goes in the git-ignored `.cargo/config.toml`.
- `uiprobe.py --check-docs` needs a `CLAUDE.md`, which is not published, so it runs only on the owner's Mac.
- Commit messages of this run name findings (`F-…`) and plan tasks (`[90 x.y]`) whose notes are not published.
- Never `cargo fmt`; tests never start a real CLI; capture baselines are made on `main`.
