# 99 — How to start the two lanes (for the owner)

Two Claude Code sessions, one per track, each in its own worktree, each kept going by `/goal`. Astra keeps
running in the Codex app. Nothing is pushed; at the end your main Claude session audits and merges.

## A. Before starting (done by Claude unless marked "you")
1. Worktrees `~/Projects/c91-wt/p99cu/harness` (`plan/99-cu`) and `~/Projects/c91-wt/p99m/harness`
   (`plan/99-mobile`), each with the kit committed as its first commit, frozen task locks, a state copy, and
   `.claude/settings.local.json` deny rules.
2. Free disk ≥ 40 GB for Phase A (`df -h /System/Volumes/Data`).
3. **You, once Apple approves the enrolment (CU-O1; it also unblocks Astra's signed release):**
   - Xcode › Settings › Accounts › **+** › Apple ID › sign in › select your team › **Manage Certificates…** ›
     **+** › *Apple Development*, then **+** › *Developer ID Application* (only the Account Holder can make this one).
   - Check in Terminal: `security find-identity -v -p codesigning` lists both, with the same Team ID in brackets.
   - For notarisation (Astra's decision D2): make an app-specific password at account.apple.com › Sign-In and
     Security › App-Specific Passwords, then run
     `xcrun notarytool store-credentials baaz-notary --apple-id <your Apple ID> --team-id <Team ID>` and paste
     the password when asked. Never paste it into a chat.
   - Tell the CU lane "CU-O1 done", and tell Astra "D2 is ready".
4. Read the defaults in `00-contract.md` §8. Change any in the first message if you disagree.

## B. Start each lane (Claude desktop app › Code)
1. New session; folder = the lane's worktree. Model **Opus 5.5**, effort **high**, permission mode **Auto**.
2. Send message 1 in **plan mode**. Read the answer; correct anything wrong in one reply.
3. Leave plan mode and send message 2 (the goal). It runs until Phase A is done or blocked, then stops and says why.

### Message 1 (plan mode) — replace `<lane>` with `cu` (computer use) or `mobile` (phone companion)
```text
You are the <lane> lane. Read, in this order: docs/99-build/00-contract.md (the contract), docs/99-build/<lane>-spec.md, docs/99-build/<lane>-tasks.json, docs/99-build/<lane>-STATUS.md, CLAUDE.md, CONTRIBUTING.md. Do not change anything yet. Reply with:
1. the done condition for Phase A and for the whole lane, in your own words;
2. the Phase A rows in the order you will do them, and any row you think is mis-phased or needs an owner decision;
3. for the first five rows, the test you will write first and why it fails today;
4. the forbidden or ask-first actions (contract §4) most likely to catch you out on this Mac, and how you will avoid them;
5. what blocks you now. If nothing, say "no blockers".
```

### Message 2 — Phase A goal
```text
/goal Phase A of the <lane> lane is finished. Your final message shows, together: the output of `python3 docs/99-build/progress.py docs/99-build/<lane>-tasks.json --phase pre` ending in "PHASE DONE" or "PHASE BLOCKED"; the output of `docs/99-build/gate.sh <lane> pre` ending in "GATE PASS", run after your last code change; `git status --short` (empty); `git diff --stat main...HEAD` showing only the Phase A set of contract §3; and `git diff <kit commit named in <lane>-STATUS.md> -- docs/99-build/<lane>-tasks.lock docs/99-build/progress.py docs/99-build/gate.sh` (empty). If it is PHASE BLOCKED, the message starts with "BLOCKED ON OWNER:" and gives one line per row with the action that unblocks it. Work per contract §5. Stop and report after 400 turns in any case.
```

## C. While it runs
- **Check on it:** `/goal` shows the condition and status; the real record is `docs/99-build/<lane>-STATUS.md`
  and `<lane>-tasks.json` in the worktree.
- **Steer:** a normal message ("CU1.4: also list the tool in tool_search"). For a scope change, ask your main
  Claude session to edit the task list and relock it — the lanes cannot.
- **What each lane will ask you for in Phase A:**
  - CU: CU-O1 (above), then CU-O2a — after it builds the signed spike app: System Settings › Privacy & Security ›
    Accessibility and › Screen Recording & System Audio › add `target/cu0/BaazDesktopSpike.app` with **+**, turn
    both on, allow the one-time screen alert. That unlocks the GO/NO-GO spike (CU0.3–0.7).
  - M: nothing, except possibly a dependency question.
- **Usage limit hit:** the goal pauses; later send `/goal resume` (or "continue"). It resumes from STATUS.md.

## D. Phase B — after Astra's `plan/98` is merged into `main` (one lane at a time)
1. You (or Claude): confirm Astra's merge is on `main`, then free its build folder:
   `rm -rf ~/Projects/c91-wt/p98/harness/target ~/Projects/c91-wt/p98/agentic-ui/target` and check ≥ 90 GB free.
2. **M lane first.** Send message 3 there. When it finishes, ask your main Claude session to "audit and merge the
   M lane", which merges it into `main`.
3. **CU lane next, only if its `docs/99-build/cu-10-spike.md` says GO.** Send message 3 there (it rebases on the
   `main` that now has M).

### Message 3 — Phase B
```text
Astra's plan/98 is merged into local main (main is now <sha>). Do contract §3 Phase B: rebase on main, re-run `gate.sh <lane> pre`, then continue. First ask me the rule 9 question in contract §8 if your Phase B rows touch Harness.
/goal The <lane> lane is finished. Your final message shows, together: the output of `python3 docs/99-build/progress.py docs/99-build/<lane>-tasks.json --phase all` ending in "PHASE DONE" or "PHASE BLOCKED"; the output of `docs/99-build/gate.sh <lane> post` ending in "GATE PASS", run after your last code change on the branch rebased on main; the list of Tier V images you opened; `git status --short` (empty); and the path of docs/99-build/<lane>-90-report.md. If it is PHASE BLOCKED, the message starts with "BLOCKED ON OWNER:" and gives one line per row with the action that unblocks it. Work per contract §5. Stop and report after 400 turns in any case.
```
Owner steps in Phase B: CU-O2b, CU-O3, CU-O5, CU-O6 (grant the check build, allow the screen alert, watch a Stop,
name your app); MB-D1–D3 (Cloudflare account and domain, deploy, install on your Android phone and approve from
the lock screen). Each lane gives the exact steps when it reaches them.

## E. At the end
Tell your main Claude session: "Audit and merge the 99 lanes." It checks each report against the commits, merges,
runs the gates on `main`, makes the new baselines on `main` in their own commit, and asks before any push.
