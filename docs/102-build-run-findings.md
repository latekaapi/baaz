# What a real three-part build found in Baaz (25–26 Dec 2026)

A web project's milestone was planned and built through Baaz as a person would use it: one lead (Claude Code), writers on
Codex and Claude Code, and reviewers from the other provider. The build was a check copy of harness `2052a147`, with state of
its own. It was driven through its window and looked at throughout.

"Confirmed" means the cause was found in the code or reproduced. "Seen" means it was seen on screen or in the records, with
the cause not looked for.

## Fix first

| # | Fault | What it cost or risks | Evidence | Fix |
|---|---|---|---|---|
| 1 | **Landing refuses work that merged the main branch.** | An accepted change could not land; a new worker and a third review were needed | Confirmed and reproduced (below) | Take the change from `merge-base(HEAD, tip)` when that is newer than the recorded base; same in `merged()` |
| 2 | **A worker's token limit cannot stop a long turn.** Tokens are charged when a turn is recorded, so a worker reads "0 of 5M" for its whole first turn. Codex went from 0 to 263k at the end | A runaway turn is never stopped by its limit | Confirmed: `db/tasks.rs` `charge_turn` | Charge from the provider's live usage events, and settle at the end of the turn |
| 3 | **A Codex worker in Auto cannot open local ports**, and nothing says so when it is chosen | Every web task stops a minute in; the lead had to run servers, browser tests and speed runs for it | Seen: "Operation not permitted" | Say it at `delegate`, or let a project allow a worker its own port block |
| 4 | **A new worktree can get a port block in use.** `reserve` looks only at its own table; a plain Run also checks the ports | A preview can fail, or show another folder's code | Confirmed: `db/worktrees.rs` `reserve` never calls `worktrees::port_free` | Skip blocks that are not free, as `run_port_block` does |
| 5 | **"Not met" is judged on the old review.** After the fixes are reported, every goal still reads "Not met by the reviewer" beside a status of "Passed" | The person cannot tell fixed work from failed work | Seen, twice | "Waiting for a new review" once the branch has moved past the reviewed commit |
| 6 | **A failed check is silent on the lead's screen.** The work goes back to the worker, while the lead's page still says all tests pass | The person cannot see that the check failed, or which attempt this is | Seen | One line on the worker's row: "Check failed, sent back (2nd try)" |

### 1, reproduced

1. A worker starts from commit B. Another task lands on the main branch and adds `size.txt`.
2. The worker merges the main branch, to test both together, and changes one line of `size.txt`.
3. `git diff --binary B worker | git apply --3way --index` on the main branch: `AA size.txt`, exit 1.
4. The same from `git merge-base HEAD worker`: exit 0, and the tree is exactly the worker's.

`change_of` in `crates/baaz-core/src/land.rs` uses the recorded base whenever there is one. The refusal itself was safe: nothing
was half landed.

## Approvals and questions

7. **Approvals come in pieces.** Three cards before two workers could start, and the project's own check was first asked about
   at the first landing, 90 minutes in. Ask once, at the start, for every command the run names.
8. **An approval goes by the command's text.** The same script asked again because the lead put a wrapper before it. And a
   script whose contents change keeps its yes. The card shows neither the contents nor the worker it is for.
9. **The choices differ from card to card**: "Allow" and "This session" on one, only "Always here" and "Deny" on the
   project's check (`ProjectCheck` in `own_ask.rs`). Offer "Once" everywhere.
10. **A lead's question stops everything.** While it waits about one worker, reports from the others are not handled. A
    serious review finding waited behind a question about something else.
11. Two cards at once: the second is hidden behind the message box, with no "1 of 2".
12. The answer box in a question card pushes "Continue" down as it grows, and cuts the text at four lines without a sign.

One question also waited 20 minutes. macOS had notifications turned off for the check copy, so its alert could reach nobody. That is
not a fault in the asking, but the session page could say "Notifications are off" when an answer is waiting.

## Seeing what is going on

13. **Before and after pictures are reachable only when every worker has settled** (`questions.rs`, `on_screens` sits on the
    summary). Put them on the worker's row and in its task card.
14. Every "before" picture reads "commit unknown" when the lead's folder has any untracked file, even its own notes, so a
    reviewer cannot settle "looks the same". The pictures have no labels, and phone captures stop at the first screen.
    They also show only what changed, so a fault on both sides passes unseen: an old layout fault was found late, though the
    capture notes had counted "36 words broken across lines". Say when such a count is unusual, not only when it changes.
15. **The task card is upside down**: the whole brief as raw markdown first, the goals and their results last.
16. Three different token figures for the same workers on one screen (18.7M, 0 of 5M, 6,681 of 5M), and the cost words changed
    from "included" to "≈ $2.50 at API prices" mid-run.
17. A worker that waits for its lead spins as if busy, and one waiting for instructions says "Working".
18. When the lead's turn ends while its own script waits in the background, nothing says so: the run looks stopped.
19. "1 finished, not checked" is shown when the check passed and only the review is missing.
20. Rows in the worker list and the sidebar swap places as states change, so a click opens the wrong worker. The two lists
    are in opposite order, and one worker has two names.
21. Opening a finished worker takes about 5 seconds and shows the previous one meanwhile.
22. After the setup is agreed, the lead's page shows nothing for the 25 seconds it runs, and still says it is waiting.
23. An exit code of 1 from a search with no match opens as a large red card.
24. Text is cut: the header's cost line, model names, worker titles, wide tables without a hint that they scroll.
25. Going to a worker and back loses the reading place in the right pane.
26. **Old reviews still count.** Late in the run the list opens with three red "Hold" rows and "3 hold" in its summary, though each
    was fixed and a later review accepted the work. The one review still running is fourth. Fold a review once a newer one
    of the same work is in.
27. A worker whose work landed through another task stays "Passed" for good; nothing says "landed by …".
28. With 11 workers the sidebar shows 11 cut titles, most with the same blue dot. Finished reviewers could fold into the
    writer they belong to.

## Working safely

29. **Landing leaves the main folder's old build in place**, with no warning. Screens were first checked against old CSS.
    Offer a rebuild, or say that the build is older than the code.
30. **There is no quiet slot for measurements.** The lead wrote its own lock, and other sessions still spoiled 15 of 53 rounds; a
    person had to arrange pauses by hand. A task should be able to ask for the machine to itself, across sessions.
31. While a worker is still working, its Changes pane offers "Commit 5 files" with a ready message.
32. The Changes pane first lists a worker's files as "Other changes", unticked, and corrects itself about 4 seconds later.
33. A reviewer gets the diff but not the commit list, so it cannot prove "measured before any code changed".
34. In a project that is itself a linked worktree, a worker does not find a git-ignored `.baaz/project.toml` (`project_root_of`
    goes to the main checkout).

## Smaller things

35. The goal offer cut a sentence in the middle and proposed it as the goal ("Keep going until get reviewed again…").
36. "Own worktree", when off, looks like a label. A click while it is being made is ignored without a word.
37. A running row says "Running Bash" instead of the command. A steered worker's summary loses its time.
38. The first launch logged "session index unavailable: database is locked" for Muse while the installed Baaz was open.

## Outside Baaz, worth knowing

- Every phase passed its own check, both reviews and Baaz's check, yet the project's full test suite then had one failure: a new
  font's name matched an older test's search text. The checks named only each phase's own tests. For the last landing, Baaz
  could suggest running the project's full suite once.
- The lead's own quiet check looked for the words of a test command, so a command that was only sleeping held up a
  measurement for minutes. Look for running programs, not for text.
- 15 of the 53 speed measurements were spoiled by other work on the Mac and had to be repeated, and the waits between them
  were longer still. Arranging the pauses took someone's attention all evening. That is what finding 30 costs.

## What worked well

- **Reviews by the other provider earned their cost.** They found a cache fault and a scrollbar fault that every test had passed,
  and text that overflowed when enlarged.
- **Baaz's own check** caught a flaky test the lead had just seen pass, and sent it back with the failure, unprompted.
- **A landing stops** when the main branch has a commit the lead did not know of.
- **The lead's question cards**: plain words, real choices, and what each gives up.
- "Passed" stays honest: goals nobody has proved say "Not proven".
- Before and after pictures in both languages, taken without being asked for.
- The last part went from brief to accepted review in about an hour, first time, with no one stepping in but to keep the Mac quiet.
