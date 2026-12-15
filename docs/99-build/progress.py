#!/usr/bin/env python3
"""Progress check for a 99 build track. Prints what is left and exits 0 only when the phase is done.

    python3 docs/99-build/progress.py docs/99-build/cu-tasks.json --phase pre
    python3 docs/99-build/progress.py docs/99-build/mobile-tasks.json --phase all

Exit 0 + "PHASE DONE": every MUST row in the phase is VERIFIED (or BLOCKED-OWNER where allowed), every SHOULD row
is VERIFIED, DEFERRED or allowed BLOCKED-OWNER; VERIFIED rows name a commit and evidence; blocked and deferred rows
say why. BLOCKED-OWNER is allowed only on owner rows (stage owner/D) and on rows whose frozen `owner_gate` names an
owner row. Exit 3 + "PHASE BLOCKED": nothing is left that the lane can do itself (every row left is BLOCKED or
BLOCKED-OWNER). Exit 1: work left or problems. Exit 2: lock missing.

The scope columns are frozen by <tasks>.lock, written by the owner's session. Only the owner relocks
(BAAZ_OWNER_RELOCK=1 ... --relock).
"""
import argparse, hashlib, json, os, pathlib, sys

SCOPE = ("id", "tier", "stage", "merge", "behaviour", "test_first", "check", "owner_gate")
STATUSES = {"TODO", "IN-PROGRESS", "VERIFIED", "BLOCKED-OWNER", "BLOCKED", "DEFERRED"}
OWNER_STAGES = ("owner", "D")


def digest(row):
    return hashlib.sha256(json.dumps([row.get(k, "") for k in SCOPE], ensure_ascii=False).encode()).hexdigest()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("tasks")
    ap.add_argument("--phase", choices=["pre", "all"], default="all")
    ap.add_argument("--relock", action="store_true", help="owner only (needs BAAZ_OWNER_RELOCK=1)")
    a = ap.parse_args()
    path = pathlib.Path(a.tasks)
    rows = json.loads(path.read_text())["rows"]
    lock = path.with_suffix(".lock")
    now = {r["id"]: digest(r) for r in rows}
    if a.relock:
        if os.environ.get("BAAZ_OWNER_RELOCK") != "1":
            print("refused: only the owner relocks scope (BAAZ_OWNER_RELOCK=1)")
            sys.exit(2)
        lock.write_text(json.dumps(now, indent=1) + "\n")
        print(f"relocked {lock.name} ({len(now)} rows)")
        sys.exit(0)
    if not lock.exists():
        print(f"{lock} is missing: scope is unfrozen. Ask the owner; do not create it.")
        sys.exit(2)

    problems = []
    was = json.loads(lock.read_text())
    for rid, d in was.items():
        if rid not in now:
            problems.append(f"{rid}: row removed (scope is frozen)")
        elif now[rid] != d:
            problems.append(f"{rid}: a scope column was edited (scope is frozen)")
    for rid in now.keys() - was.keys():
        problems.append(f"{rid}: row added (scope is frozen; new problems go to <lane>-findings.md)")

    ids = {r["id"] for r in rows}
    left, blocked_left, parked, counts = [], [], [], {}
    for r in rows:
        s, rid = r["status"], r["id"]
        counts[s] = counts.get(s, 0) + 1
        owner_row = r["stage"] in OWNER_STAGES
        if s not in STATUSES:
            problems.append(f"{rid}: unknown status {s!r}")
        if s == "VERIFIED" and not owner_row and not r.get("commit"):
            problems.append(f"{rid}: VERIFIED without a commit")
        if s == "VERIFIED" and not r.get("evidence"):
            problems.append(f"{rid}: VERIFIED without evidence")
        if s in ("BLOCKED-OWNER", "DEFERRED", "BLOCKED") and not (r.get("notes") or (owner_row and r.get("check"))):
            problems.append(f"{rid}: {s} without a note saying why and what unblocks it")
        gate = r.get("owner_gate", "")
        if s == "BLOCKED-OWNER" and not owner_row:
            if not gate:
                problems.append(f"{rid}: BLOCKED-OWNER but its owner_gate is empty (only gated rows may wait on the owner)")
            elif gate not in ids:
                problems.append(f"{rid}: owner_gate {gate} is not a row")
        if s in ("BLOCKED-OWNER", "DEFERRED"):
            parked.append(f"{rid}={s}")
        if a.phase == "pre" and r["merge"] != "pre":
            continue
        ok = {"MUST": {"VERIFIED", "BLOCKED-OWNER"}, "SHOULD": {"VERIFIED", "DEFERRED", "BLOCKED-OWNER"}}[r["tier"]]
        if s not in ok:
            line = f"{rid:8} {r['tier']:6} {r['stage']:5} {s:12} {r['behaviour'][:80]}"
            (blocked_left if s == "BLOCKED" else left).append(line)

    print(f"{path.name} phase={a.phase} counts={dict(sorted(counts.items()))}")
    for p in problems:
        print("PROBLEM", p)
    for l in left:
        print("LEFT   ", l)
    for l in blocked_left:
        print("BLOCKED", l)
    print("PARKED (owner-blocked or deferred):", ", ".join(parked) or "none")
    if problems or left:
        print(f"NOT DONE: {len(left)} rows left, {len(blocked_left)} blocked, {len(problems)} problems")
        sys.exit(1)
    if blocked_left:
        print(f"PHASE BLOCKED: {len(blocked_left)} rows blocked; nothing else the lane can do")
        sys.exit(3)
    print("PHASE DONE")
    sys.exit(0)


if __name__ == "__main__":
    main()
