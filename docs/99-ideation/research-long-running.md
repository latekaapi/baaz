# Research: prompting Opus and briefing long-running autonomous coding agents

Compiled 2026-12-15 from official Anthropic docs and engineering posts. Every claim carries a
source. `[unverified]` marks anything not read directly on an Anthropic page in this pass.

Key sources (abbreviations used below):
- **BP** — Prompting best practices (all current models): https://platform.claude.com/docs/en/build-with-claude/prompt-engineering/claude-prompting-best-practices
- **O55** — Prompting Claude Opus 5.5: https://platform.claude.com/docs/en/build-with-claude/prompt-engineering/prompting-claude-opus-5-5
- **O5** — Prompting Claude Opus 5: https://platform.claude.com/docs/en/build-with-claude/prompt-engineering/prompting-claude-opus-5
- **EH** — Effective harnesses for long-running agents (26 Nov 2025): https://www.anthropic.com/engineering/effective-harnesses-for-long-running-agents
- **CE** — Effective context engineering for AI agents (29 Sep 2025): https://www.anthropic.com/engineering/effective-context-engineering-for-ai-agents

## 1. Prompting rules that matter for Opus

**Explicit and direct:** "a brilliant but new employee who lacks context on your norms"; would a
low-context colleague follow it? Numbered steps where order matters; ask for more than the
literal task if you want it. **Give the reason:** "NEVER use ellipses" < explaining the TTS
engine can't say them; Claude generalises from reasons. (BP)

**Soften the tone; no shouting.** Opus 4.5+ is more responsive to the system prompt; prompts
written to fix under-triggering now over-trigger. Replace "CRITICAL: You MUST use this tool
when…" with "Use this tool when…". Remove "If in doubt, use [tool]"; replace blanket defaults
with targeted ones. Use `effort` as the fallback, not louder words. (BP, Tool use; Overthinking)

**Say what to do, not what not to do.** "Write flowing prose paragraphs" beats "Do not use
markdown"; prompt style leaks into output style. (BP, Control the format) Positive examples
of the wanted communication style beat lists of don'ts. (O5, progress updates)

**Examples** 3–5, relevant, diverse, in `<example>` tags (BP); a few canonical ones, not every
edge case (CE). **Structure** with XML tags or headers; "right altitude" — neither brittle
if-else rules nor vague; start minimal, add lines only for observed failures. (BP; CE)
**Action vs suggestion:** "Change this function", not "can you suggest changes". (BP)

**Opus 5 / 5.5 specifics (the current Opus):**
- **Remove "double-check" / "add a final verification step" / "use a subagent to verify".**
  Opus 5 self-verifies; these over-verify with no quality gain (O5). This is about prose
  exhortations, not real verification *tools* or an independent gate (§4).
- **Constrain scope:** "Deliver what was asked, at the scope intended … say so in a sentence and
  continue with the task as asked rather than quietly narrowing, widening, or transforming it."
- **Full spec up front:** Opus 5 "performs best when given the complete task specification up
  front and left to run". (O5)
- **Cap subagents:** only large independent work, never to verify own work; hard caps
  `CLAUDE_CODE_MAX_SUBAGENT_SPAWN_DEPTH`, `CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS`. (O5)
- **Review prompts:** "only report high-severity issues" is followed literally; ask for
  everything, filter in a separate pass. Written files run long; ask for no filler. (O5)
- **Effort is the lever** (5.5 default `medium` ≈ Opus 5 `high`); `xhigh`/`max` only for
  measured gains; drop "think carefully" lines. Don't ask it to write out its reasoning
  (`reasoning_extraction` refusal). (O55; O5)
- **Overengineering:** ask for minimal changes, no unrequested abstractions (BP,
  Overeagerness). **Grounding:** "Never speculate about code you have not opened." (BP)
- **Reversibility:** local reversible actions free; destructive/shared/visible ones (push,
  force-push, rm -rf, PR comments) confirmed; no `--no-verify` shortcuts. (BP)

**Fable 5.2-era lessons that also bear on Opus briefs** (measured on Fable 5.2; test before
relying on them for Opus — https://platform.claude.com/docs/en/build-with-claude/prompt-engineering/prompting-claude-fable-5-2):
- **"never" is read as absolute.** Write "ask for approval before deleting files", not "never
  delete files", where you want the agent to keep the action under control.
- **Caution piles up** in memory/notes ("never retry", "stop at the first error"): delete
  stale cautions, add scope and reason, name routine steps that need no approval.
- **Ownership sentence** ("You are the owner and long-term maintainer…") → consolidates
  duplicates (~75% vs <10%) at +70–80% tokens and unasked changes.
- **Approvals:** say exactly what you approve ("Yes, run the migration on staging"), not "go".
  **Reports:** for "an intelligent but low-context reader", key points first, no invented terms.

## 2. Long-running harness patterns

**The two-prompt pattern.** One *initializer* session with a different prompt, then many
*coding* sessions; same system prompt, tools and harness — only the first user prompt differs.
(EH; BP "Use a different prompt for the very first context window")

**What the initializer creates** (EH; BP multi-window items 1–3):
- `init.sh` (start dev server, run tests/linters) so later sessions don't rediscover how.
- A **feature list in JSON** — every feature from the spec, each with category, description,
  test steps, `passes: false`. Over 200 features for a claude.ai clone. JSON because the
  model is "less likely to inappropriately change or overwrite JSON" than Markdown. Coding
  sessions may only flip `passes`; prompt: "It is unacceptable to remove or edit tests
  because this could lead to missing or buggy functionality." (EH; BP)
- A **progress file** (`claude-progress.txt` / `progress.txt`) of per-session summaries, and
  an initial **git commit**. (EH)
- Rule of thumb: structured state → JSON (`tests.json`); narrative → free text
  (`progress.txt`); history/checkpoints → git. (BP, State management best practices)

**Coding-session start ritual** (EH; BP item 4): `pwd` ("you can only read and write files in
this directory") → git log + progress file → feature list, pick highest-priority unfinished →
`init.sh` → a basic end-to-end test *before* new work, to catch a broken state.

**One feature at a time** — against one-shotting and running out of context mid-feature (EH).
**Leave a clean state** — mergeable, committed, progress file updated (EH); "don't run out of
context with significant uncommitted work" (BP).

**Planner / generator / evaluator** (Harness design for long-running application
development, 24 Mar 2026, https://www.anthropic.com/engineering/harness-design-long-running-apps):
- Planner turns a 1–4 sentence ask into a spec (high-level on tech, so errors don't cascade);
  generator builds; evaluator drives the live app (Playwright) against **hard thresholds**.
- **Sprint contracts:** before each chunk the generator proposes what "done" means and how it
  will be verified, and the evaluator agrees first. Handoffs go through files.
- **Every harness component encodes an assumption about what the model can't do alone** —
  re-test on each new model, remove pieces one at a time to find what is load-bearing. With
  Opus 4.6 the author dropped sprints and ran the evaluator once at the end; the evaluator is
  worth it only where the task is beyond what the model does reliably solo.
- Cost: game maker solo 20 min/$9 (broken) vs harness 6 h/$200 (working).

**Keeping an unattended Opus 5.5 run going** (O55, Unattended agentic runs):
- Some progress updates end the turn (`end_turn`): **treat a text-only end of turn as a report,
  not proof the task is done.** Keep parts in a checklist; on open items with no stated blocker,
  re-prompt naming them, or have a smaller model check a stated completion condition each
  turn. Cap at 2–3 automatic continuations; running background work means not done.
- O55 gives a standing system-prompt paragraph naming four unwanted stops (summary that
  announces the next step without doing it; offer to continue; non-blocking decision list;
  "good place to report") and the wanted ones (nothing can move without the user; deliberately
  protected blocker). Add it from the first request, not mid-session; not for
  human-in-the-loop apps; keep confirmation for risky actions.

**In Claude Code, the built-in versions of the same loop:**
- **`/goal <condition>`** — after every turn a small fast model checks the condition against
  the transcript; "not yet met" → another turn with the reason as guidance; clears on met /
  impossible / unrecoverable error. The evaluator **does not run commands or read files**, so
  write the condition as something Claude's own output demonstrates: one measurable end state,
  a stated check ("`npm test` exits 0"), constraints ("no other test file is modified"), and
  optionally a bound ("or stop after 20 turns"). Works with `-p --permission-mode auto`;
  survives `--resume`; usage limits pause, not clear, it. (https://code.claude.com/docs/en/goal)
- **Stop hook** — deterministic: script exits 2 → Claude is sent back with stderr as the
  reason. Override after eight blocked stops in a row with no tool call
  (`CLAUDE_CODE_STOP_HOOK_BLOCK_CAP`). (https://code.claude.com/docs/en/best-practices)
- "Interview me until you could write the spec, then write it to SPEC.md", then **start a
  fresh session to build from it**. (https://code.claude.com/docs/en/best-practices)

`[unverified — search snippet; page 404'd]` "Long-Running Claude for Scientific Research"
(Feb/Mar 2026): progress file (CHANGELOG.md) + a **test oracle** + a clear agent prompt.

## 3. Context management

**Context is finite** — "the smallest set of high-signal tokens" (CE); quality "degrades as a
conversation grows" (https://platform.claude.com/docs/en/build-with-claude/compaction).

**Fresh window vs compaction.** BP: when a window is cleared, consider a brand-new window over
compaction — latest models are "extremely effective at discovering state from the local
filesystem" — and be prescriptive about how it starts (pwd, read progress/tests/git log, run an
integration test first). The harness-design post found resets essential on Sonnet 4.5 ("context
anxiety") but dropped them for SDK auto-compaction on Opus 4.5. (BP item 4;
https://www.anthropic.com/engineering/harness-design-long-running-apps)

**Tell the agent compaction exists**, or it may wind down near the limit: "do not stop tasks
early due to token budget concerns … save your current progress and state to memory before the
context window refreshes." (BP) Opus 5: 1M window, consistent throughout (O5). But **don't show the model a
large token budget in the prompt** — on Fable 5.2 removing it lowered cost at equal quality.
(Fable 5.2 guide, Review prompts…)

A boundary stated in chat ("don't push until I've reviewed") can be lost in compaction; put
what matters in a deny rule (best-practices). **Notes outside the window** (to-do, NOTES.md)
carry multi-hour work; a lead agent saves its plan to external memory and hands off to fresh
subagents near the limit. (CE; multi-agent research post, below)

**What goes where (Claude Code):**
- **CLAUDE.md** — only what Claude can't find by reading the repo or would re-dig every
  session: exact test/typecheck/lint commands, misleading code, off-repo decisions, anything
  corrected twice. Target **under 200 lines**; imports don't reduce cost; contradictions get
  resolved arbitrarily; it is delivered as a user message, not enforced. "If Claude keeps
  ignoring a line … adding IMPORTANT probably won't fix it" — the file is too long or the rule
  belongs in a hook. `/doctor prompt-audit` finds stale/contradictory instructions.
  (https://code.claude.com/docs/en/memory; best-practices)
- **`.claude/rules/` with `paths:`** for area-specific rules (load only when matching files
  are touched). **Skills** for procedures (name+description always visible, body loaded on
  demand — "progressive disclosure"). (memory; best-practices;
  https://www.anthropic.com/engineering/equipping-agents-for-the-real-world-with-agent-skills)
- **Hooks / deny rules** for anything that must hold every time. (best-practices)
- **The prompt**: the specific task, the "what done looks like", preferences between
  reasonable approaches, scope ("be ambitious: …" when you want the full version). (best-practices)
- **Files the agent maintains**: feature list (JSON), progress notes (text), git history. (EH; BP)

**Subagents for isolation.** Use one when side work would flood the main context (searches,
logs, full test runs); the parent gets only the final report. A non-fork subagent starts fresh
with its own prompt + task message + CLAUDE.md hierarchy (not for Explore/Plan) — restate any
must-reach rule in the delegation prompt. Read-only reviewers via `tools: Read, Grep, Glob`
are enforced, not requested. `isolation: worktree` for edits; depth 3 / ≥20 concurrent by
default. (https://code.claude.com/docs/en/sub-agents; best-practices) Briefs need "an
objective, an output format, guidance on the tools and sources to use, and clear task
boundaries"; vague delegation duplicated work; scale agent count to complexity (one agent
for fact-finding … 10+ only for complex research); multi-agent ≈15× chat tokens.
(https://www.anthropic.com/engineering/multi-agent-research-system) Subagents give
parallelism or fresh eyes, "but not a smarter answer". (best-practices)

## 4. Verification and anti-false-green

- **Give the agent a pass/fail check it can run.** "Claude stops when the work looks done."
  Without a check, "you [are] the test suite". A test, exit code, linter, fixture diff,
  or screenshot next to the mockup. (best-practices, Give Claude a check to run)
- **Ask for evidence, not claims:** the command and its output, or the screenshot. "'All tests
  pass' on its own tells you very little." For unattended sessions it is the only evidence.
  (best-practices) Opus 5.5 guide: "Treat a text-only end of turn as a report rather than as
  proof the task is done." (O55)
- **End-to-end, as a user would.** Unit tests and curl weren't enough; the agent marked
  features done without real verification until it drove the app through browser automation.
  Known blind spot: things the tool can't see (browser-native alert modals). (EH) BP item 5:
  provide UI verification tools (computer use, browser use) as runs lengthen.
- **Separate the judge from the builder.** Agents overrate their own work; untuned, Claude as
  QA found real issues then talked itself into approving. Fix: a skeptical standalone
  evaluator, hard thresholds, few-shot calibrated scores, tune from its logs. (harness-design)
  In Claude Code: `/code-review` in a fresh subagent; a reviewer against SPEC.md with "skip
  style" (a reviewer asked to find problems always finds *something*). (best-practices)
- **Prefer end-state evaluation** for stateful tasks over checking each step. (multi-agent
  research post) `/goal`'s evaluator reads only the transcript, so the condition must name a
  check whose output appears there. (goal doc)
- **Enforce, don't request:** prompt/CLAUDE.md/`/goal` are model-judged; tests, Stop hook, CI,
  deny rules, branch protection are enforced. (best-practices table)
- **Don't let tests define the solution / don't edit tests.** "Tests are there to verify
  correctness, not to define the solution … If … any of the tests are incorrect, please inform
  me rather than working around them." Coding agents may only flip `passes`. (BP; EH)
- **Don't bolt on re-verification prose for Opus 5+.** "Double-check" / "use a subagent to
  verify" instructions over-verify with no gain; Opus 5 already self-checks. Put the
  verification in the *tools and gates*, not in exhortation. (O5)
- "Say a check was done only if a tool result in this session showed it before you acted."
  (BP, records block)
- Ground truth from the environment each step, plus stopping conditions; poka-yoke tools
  (https://www.anthropic.com/engineering/building-effective-agents); errors that say what to
  do next (https://www.anthropic.com/engineering/writing-tools-for-agents).

## 5. Checklist: build plan + starting prompt for an autonomous Opus run

Synthesis of the sources above (each item names its source); not an Anthropic list.

**The plan, as files, before the run**
1. Frozen SPEC.md (interview first if needed); build in a *fresh* session from it. (best-practices)
2. Task list as **JSON** — id, description, verification steps, `passes: false`; the agent may
   only flip `passes`, and the prompt says why. (EH; BP)
3. Each item's "done" = a runnable check with pasteable output (command + expected result, or a
   screenshot to look at) — a sprint contract per item. (best-practices; harness-design)
4. `init.sh` to start the app and run tests/lint; progress file; git with a commit per item. (EH)
5. CLAUDE.md under 200 lines (commands, traps, off-repo decisions); must-hold rules as hooks /
   deny rules (Stop hook on build+tests); prune stale cautions and bare "never"s. (memory;
   best-practices; Fable 5.2 guide)
6. An independent end gate: a reviewer that didn't write the code, hard thresholds, driving the
   real app for UI. (harness-design; EH)

**The starting prompt** (plain tone, reasons given, no capitals for emphasis — BP)
7. Goal + why, and the full spec reference up front; then let it run. (O5; BP)
8. Session ritual: pwd → progress file + git log → JSON list → start app → basic end-to-end
   check → highest-priority failing item. (EH; BP)
9. One item at a time: implement, verify end to end, flip `passes`, commit, append progress. (EH)
10. Scope: deliver what was asked; flag a better idea in one sentence and carry on. (O5)
11. Context: compaction is automatic; don't wind down early; save state to the files before the
    window refreshes; never leave significant uncommitted work. (BP)
12. Finishing: name the unwanted stops (summary announcing the next step, offer to continue,
    non-blocking decision list, "good place to report") and the wanted ones (blocked on the user;
    deliberate blocker). Ordinary errors/timeouts → diagnose and work through. (O55; Fable 5.2)
13. Approvals: list routine steps that need none, and the few that do (push, force-push,
    deletion, visible-to-others) as "ask before X", not "never X". (BP; Fable 5.2)
14. Subagents: only large independent work; each brief = objective, output format, tools,
    boundaries, plus restated must-hold rules; cap depth/concurrency. (O5; sub-agents doc;
    multi-agent post)
15. Leave out: "double-check", "think carefully", "be thorough", visible token budgets,
    "CRITICAL/MUST", requests to write out reasoning. Use effort (`high`/`xhigh`, measured). (O5;
    O55; BP; best-practices)
16. Final report: outcome first; evidence (command + output) per claim; what's still open;
    readable by a low-context reader. (O5; Fable 5.2; best-practices)

**Running it**
17. Auto mode (per-tool) + `/goal` or a Stop hook (per-turn). Goal = end state + stated check +
    constraints + bound, all visible in the transcript, e.g. "every entry in features.json has
    passes:true, `./init.sh test` exits 0 with output shown, no test entry edited, or stop after
    N turns". (goal doc)
18. Own harness: a text-only `end_turn` is a report; re-prompt naming open items; ≤2–3
    automatic continuations per item; wait for background work. (O55)
19. Afterwards, re-test the harness on the model; remove components one at a time. (harness-design)
