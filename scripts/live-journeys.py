#!/usr/bin/env python3
"""Live journeys: the real check app, scripted, with window captures (docs/95-testing.md §2–§3).

Probe-only, like `uiprobe.py`: it drives a *frozen copy* of the check build
(`scripts/baaz-check.sh build`, which keeps the probe) through `--steps`, and
captures the composited window by id, so native views (the CEF page, the
traffic lights) are in the picture. It never touches the owner's Baaz: every
app it starts is stopped by its own pid.

    live-journeys.py freeze <stage>                  copy target/check/Baaz.app to $TMPDIR/bz-app-<stage>
    live-journeys.py run <stage> J1 V1 ... [--all] [--diff <prev stage>] [--no-idle-wait]
    live-journeys.py list
    live-journeys.py diff <stage> <prev stage>
    live-journeys.py --self-test

Journeys live in `fixtures/live-journeys.json`. A journey's steps are baaz's
own `--steps` verbs plus one of the runner's: `shot:<name>`, which becomes
`centre;wait:<ms>`. The app logs `centre hero=…` when it reaches the point; the
runner sees that line, waits a beat for the frame and captures the window (and
any panel above it). Shots are matched to names in order.

Every run writes `~/Projects/c91-wt/live95/<stage>/<journey>/` (shots, the app's
log, `result.json`) and `<stage>/summary.md`. Exit 0 only when every journey's
steps all ran (no `steps: … failed` line) and every shot was taken; that is a
precondition for done, not proof: look at the shots (CLAUDE.md).

Guards: a locked screen skips the run with a message; unless `--no-idle-wait`,
the runner waits for 300 s of no input (`HIDIdleTime`) before each journey, so
it never moves the pointer under the owner's hand; state folders are short
(`$TMPDIR/bz.<n>`: unix sockets fail past 104 chars) and deleted after.
"""
import argparse, json, os, re, shutil, signal, subprocess, sys, tempfile, time

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
FIXTURE = os.path.join(REPO, "fixtures", "live-journeys.json")
HELPER_SRC = os.path.join(REPO, "scripts", "live", "winhelp.swift")
TMP = os.environ.get("TMPDIR", "/tmp").rstrip("/")
HELPER = os.path.join(TMP, "bz-winhelp")
OUT_ROOT = os.path.expanduser("~/Projects/c91-wt/live95")
AUDIT = os.path.expanduser("~/Projects/c91-wt/audit")
SHOT_WAIT_MS = 2500
SHOT_SETTLE_S = 0.9
FAILED = re.compile(r"steps: `(?P<step>[^`]*)` (?:failed: (?P<why>.*?)|lost its window)(?:; ending script)?$")
CENTRE = re.compile(r"centre hero=\d+ loading=\d+")


# ---------------------------------------------------------------- steps
def expand_steps(steps, variant=None):
    """The journey's steps as one `--steps` string, and its marks in order.

    The runner's own steps: `shot:<name>` and `do:<action>` both become
    `centre;wait:<ms>` (the app logs `centre …` there; the runner captures, or
    acts, when it sees the line); `type:<text>` becomes one `key:` per
    character. A variant (`compact`, `large`) adds its setting first and
    suffixes every shot name. Marks are `("shot", name)` or `("do", action)`."""
    out, marks = [], []
    pre = VARIANT_STEPS.get(variant or "dark", [])
    nshots = 0
    for step in pre + list(steps):
        if step.startswith("shot:"):
            nshots += 1
            name = step[5:] or f"shot{nshots}"
            marks.append(("shot", name if not variant or variant == "dark" else f"{name}-{variant}"))
            out += ["centre", f"wait:{SHOT_WAIT_MS}"]
        elif step.startswith("do:"):
            marks.append(("do", step[3:]))
            out += ["centre", f"wait:{SHOT_WAIT_MS}"]
        elif step.startswith("type:"):
            out += [f"key:{KEY_NAMES.get(ch, ch)}" for ch in step[5:]]
        else:
            if ";" in step:
                raise ValueError(f"step {step!r} holds ';' (the step separator)")
            out.append(step)
    return ";".join(out), marks


KEY_NAMES = {" ": "space", "\n": "enter", ".": "period", ",": "comma", "?": "shift-/", "-": "-", "/": "/"}


VARIANT_STEPS = {
    "dark": [],
    "light": [],  # by flag (--theme light)
    "compact": ["settings-set:density=compact", "wait:400"],
    "large": ["settings-set:text-size=large", "wait:400"],
}
VARIANT_ARGS = {"dark": ["--theme", "dark"], "light": ["--theme", "light"],
                 "compact": ["--theme", "dark"], "large": ["--theme", "dark"]}


def parse_failure(line):
    m = FAILED.search(line)
    if not m:
        return None
    return {"step": m.group("step"), "why": m.group("why") or "lost its window"}


# ---------------------------------------------------------------- screen
def helper(*args):
    if not os.path.exists(HELPER) or os.path.getmtime(HELPER) < os.path.getmtime(HELPER_SRC):
        subprocess.run(["swiftc", "-O", HELPER_SRC, "-o", HELPER], check=True, capture_output=True)
    return subprocess.run([HELPER, *args], capture_output=True, text=True).stdout.strip()


def pick_window(rows):
    """Largest layer-0 window: rows are (id, layer, w, h). 0 when none."""
    best, area = 0, 0.0
    for wid, layer, w, h in rows:
        if layer == 0 and w * h > area:
            best, area = wid, w * h
    return best


def idle_seconds():
    out = subprocess.run(["ioreg", "-c", "IOHIDSystem"], capture_output=True, text=True).stdout
    for line in out.splitlines():
        if "HIDIdleTime" in line:
            return int(line.split()[-1]) // 1_000_000_000
    return 0


def screen_ok(need_idle, wait):
    """(ok, why). Locked screen: skip. Owner active: wait (bounded) or skip."""
    if helper("locked") == "1":
        return False, "screen locked"
    if need_idle <= 0:
        return True, ""
    deadline = time.time() + (3 * 3600 if wait else 0)
    while True:
        idle = idle_seconds()
        if idle >= need_idle:
            return True, ""
        if time.time() >= deadline:
            return False, f"owner active (idle {idle}s < {need_idle}s)"
        time.sleep(20)


# ---------------------------------------------------------------- state
def seed_state(journey):
    """A fresh short state folder. `seed: audit` copies the audit state's login
    links so real providers are signed in; `seed: none` leaves it empty (a first run)."""
    os.makedirs(TMP, exist_ok=True)
    state = tempfile.mkdtemp(prefix="bz.", dir=TMP)
    seed = journey.get("seed", "plain")
    if seed == "copy":
        src = os.path.expanduser(journey["copy_from"])
        shutil.rmtree(state)
        shutil.copytree(src, state, symlinks=True,
                        ignore=shutil.ignore_patterns("lock", "run", "logs", "crashes"))
        return state
    if seed not in ("none", "audit-first-run"):
        open(os.path.join(state, "onboarding_completed"), "w").close()
    if seed in ("audit", "audit-first-run"):
        src = os.path.join(AUDIT, "state")
        for name in ("provider-status.json", "tier.json", "billing-last-send.json"):
            if os.path.exists(os.path.join(src, name)):
                shutil.copy2(os.path.join(src, name), state)
        os.makedirs(os.path.join(state, "codex-home"))
        for name in ("auth.json", "config.toml", "installation_id"):
            p = os.path.join(src, "codex-home", name)
            if os.path.islink(p):
                os.symlink(os.readlink(p), os.path.join(state, "codex-home", name))
            elif os.path.exists(p):
                shutil.copy2(p, os.path.join(state, "codex-home", name))
        os.makedirs(os.path.join(state, "claude-home"))
        for name in (".claude.json", "settings.json"):
            p = os.path.join(src, "claude-home", name)
            if os.path.exists(p):
                shutil.copy2(p, os.path.join(state, "claude-home", name))
    for rel, text in journey.get("files", {}).items():
        path = os.path.join(state, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as f:
            f.write(text)
    return state


def count_turns(state):
    """Real provider turns this state's homes recorded: Codex user messages in its
    rollouts, Claude Code user prompts in its project logs."""
    turns = {"codex": 0, "claude-code": 0}
    for root, _, files in os.walk(os.path.join(state, "codex-home", "sessions")):
        for f in files:
            if f.endswith(".jsonl"):
                with open(os.path.join(root, f), errors="replace") as fh:
                    # One turn = one `task_started` (current rollouts) or one
                    # `user_message` (older ones that wrote no task events).
                    lines = fh.readlines()
                    started = sum(1 for l in lines if '"type":"task_started"' in l)
                    turns["codex"] += started or sum(1 for l in lines if '"type":"user_message"' in l)
    for root, _, files in os.walk(os.path.join(state, "claude-home", "projects")):
        for f in files:
            if f.endswith(".jsonl"):
                with open(os.path.join(root, f), errors="replace") as fh:
                    for l in fh:
                        if '"type":"user"' in l and '"tool_result"' not in l and '"isMeta":true' not in l:
                            turns["claude-code"] += 1
    return turns


# ---------------------------------------------------------------- run
def frozen_app(stage):
    return os.path.join(TMP, f"bz-app-{stage}", "Baaz.app")


def freeze(stage):
    src = os.path.join(REPO, "target", "check", "Baaz.app")
    if not os.path.isdir(src):
        sys.exit("live-journeys: no check build: scripts/baaz-check.sh build")
    dst = os.path.dirname(frozen_app(stage))
    shutil.rmtree(dst, ignore_errors=True)
    os.makedirs(dst)
    subprocess.run(["cp", "-Rp", src, dst], check=True)
    sha = subprocess.run(["git", "-C", REPO, "rev-parse", "--short", "HEAD"], capture_output=True, text=True).stdout.strip()
    with open(os.path.join(dst, "FROZEN"), "w") as f:
        f.write(f"{sha} {time.strftime('%Y-%m-%d %H:%M')}\n")
    print(f"frozen {sha} -> {frozen_app(stage)}")


def tail(path, pos):
    try:
        with open(path, errors="replace") as f:
            f.seek(pos)
            data = f.read()
            return data, f.tell()
    except FileNotFoundError:
        return "", pos


def capture(pid, out_png, panels_too=True):
    wid = helper("winid", str(pid))
    if not wid or wid == "0":
        return False
    ok = subprocess.run(["screencapture", "-x", "-o", "-l", wid, out_png]).returncode == 0
    if panels_too:
        for i, pw in enumerate(helper("panels", str(pid)).split()):
            subprocess.run(["screencapture", "-x", "-o", "-l", pw, out_png.replace(".png", f".panel{i}.png")])
    return ok and os.path.exists(out_png)


def phases_of(journey):
    """A journey is one launch (`steps`) or several on the same state (`phases`:
    each a list of steps or `{steps, path, env, remove}`), e.g. quit and relaunch."""
    if "phases" in journey:
        return [p if isinstance(p, dict) else {"steps": p} for p in journey["phases"]]
    return [{"steps": journey["steps"]}]


def clone_repo(branch=None):
    """A fresh clone of the audit's test repo (`at/repo`, committed files only).
    `branch` (a journey's `"branch"`) checks out that feature branch with an
    upstream at the same commit, written locally — nothing is pushed, so the
    audit's repo is never touched — as a PR's branch looks after a push."""
    root = tempfile.mkdtemp(prefix="bzr.", dir=TMP)
    dst = os.path.join(root, "repo")
    subprocess.run(["git", "clone", "-q", os.path.join(AUDIT, "at", "repo"), dst], check=True)
    if branch:
        git = ["git", "-C", dst]
        subprocess.run(git + ["checkout", "-q", "-b", branch], check=True)
        subprocess.run(git + ["update-ref", f"refs/remotes/origin/{branch}", "HEAD"], check=True)
        subprocess.run(git + ["branch", "-q", f"--set-upstream-to=origin/{branch}"], check=True)
    return dst


def fixture_repo(rel):
    """A git repo of its own holding a checked-in fixture folder (a journey's
    `"site"`), one commit on `main`."""
    dst = os.path.join(tempfile.mkdtemp(prefix="bzr.", dir=TMP), "repo")
    shutil.copytree(os.path.join(REPO, rel), dst)
    git = ["git", "-C", dst, "-c", "user.name=Baaz check", "-c", "user.email=check@example.invalid"]
    for args in (["init", "-q", "-b", "main"], ["add", "-A"], ["commit", "-q", "-m", "The site"]):
        subprocess.run(git + args, check=True)
    return dst


def act(action, pid):
    """A runner-side action at a `do:` mark. Returns a note for result.json."""
    kind, _, arg = action.partition(":")
    if kind == "kill-child":
        out = subprocess.run(["pgrep", "-P", str(pid)], capture_output=True, text=True).stdout.split()
        killed = []
        for child in out:
            cmd = subprocess.run(["ps", "-o", "command=", "-p", child], capture_output=True, text=True).stdout
            if arg in cmd:
                os.kill(int(child), signal.SIGKILL)
                killed.append(child)
        return f"killed {killed or 'nothing'} matching {arg!r}"
    if kind == "sleep":
        time.sleep(float(arg))
        return f"slept {arg}s"
    if kind == "rss":
        mb, n = tree_rss_mb(pid)
        return f"{arg or 'rss'}: {mb:.0f} MB resident over {n} processes"
    return f"unknown action {action!r}"


def tree_rss_mb(pid):
    """Resident memory of `pid` and every process under it (CEF's GPU,
    network and renderer helpers are the app's children), in MB, and how
    many processes that is. Shared pages count once per process, so this
    over-counts what the tree costs the machine; it is the number `ps`
    and Activity Monitor's "Real Memory" column agree on."""
    rows = subprocess.run(["ps", "-A", "-o", "pid=,ppid=,rss="], capture_output=True, text=True).stdout.split("\n")
    kids, rss = {}, {}
    for row in rows:
        parts = row.split()
        if len(parts) == 3:
            p, pp, r = map(int, parts)
            kids.setdefault(pp, []).append(p)
            rss[p] = r
    tree, todo = [], [pid]
    while todo:
        p = todo.pop()
        tree.append(p)
        todo.extend(kids.get(p, []))
    return sum(rss.get(p, 0) for p in tree) / 1024.0, len(tree)


def run_one(stage, jid, journey, variant, args):
    name = jid if not variant or variant == "dark" else f"{jid}-{variant}"
    out = os.path.join(OUT_ROOT, stage, name)
    shutil.rmtree(out, ignore_errors=True)
    os.makedirs(out)
    state = seed_state(journey)
    repo = fixture_repo(journey["site"]) if journey.get("site") else clone_repo(journey.get("branch")) if journey.get("repo") else ""
    app = os.path.abspath(args.app) if args.app else frozen_app(stage)
    binary = os.path.join(app, "Contents", "MacOS", "Baaz")
    frozen = os.path.join(os.path.dirname(app), "FROZEN")
    result = {"journey": jid, "variant": variant or "dark", "title": journey.get("title", ""),
              "shots": [], "actions": [], "failure": None, "app": app, "phases": [],
              "frozen": open(frozen).read().strip() if os.path.exists(frozen) else "unfrozen"}
    started = time.time()
    shot_no = 0
    for pi, phase in enumerate(phases_of(journey)):
        if result["failure"]:
            break
        for rel in phase.get("remove", []):
            target = os.path.join(state, rel)
            if os.path.islink(target) or os.path.isfile(target):
                os.remove(target)
        steps, marks = expand_steps(phase["steps"], variant)
        def sub(a):
            return a.replace("{repo}", repo).replace("{state}", state).replace("{harness}", REPO).replace("{audit}", AUDIT)
        steps = sub(steps)
        argv = [binary, *map(sub, journey.get("args", []))]
        if journey.get("variants"):
            argv += VARIANT_ARGS[variant or "dark"]
        argv += ["--steps", steps]
        path = "/usr/bin:/bin:/usr/sbin:/sbin"
        if phase.get("path", journey.get("path")) != "bare":
            path += ":" + os.path.expanduser("~/.local/bin") + ":/opt/homebrew/bin"
        env = {"HOME": os.environ["HOME"], "USER": os.environ.get("USER", ""), "LOGNAME": os.environ.get("USER", ""),
               "SHELL": "/bin/zsh", "TMPDIR": TMP + "/", "PATH": path, "BAAZ_STATE_DIR": state,
               "BAAZ_OVERLAY_STICKY": "1",
               **{k: sub(v) for k, v in {**journey.get("env", {}), **phase.get("env", {})}.items()}}
        helper("park")
        log_path = os.path.join(out, f"out{pi + 1}.log")
        log_out = open(log_path, "w")
        proc = subprocess.Popen(argv, cwd="/", env=env, stdout=log_out, stderr=subprocess.STDOUT, start_new_session=True)
        result["phases"].append({"pid": proc.pid, "steps": steps})
        pos, seen, phase_start = 0, 0, time.time()
        cap = phase.get("timeout_s", journey.get("timeout_s", 240))
        try:
            while time.time() - phase_start < cap and proc.poll() is None:
                time.sleep(0.25)
                chunk, pos = tail(log_path, pos)
                for line in chunk.splitlines():
                    fail = parse_failure(line)
                    if fail and not result["failure"]:
                        result["failure"] = {**fail, "phase": pi + 1}
                    if CENTRE.search(line) and seen < len(marks):
                        kind, what = marks[seen]
                        seen += 1
                        if kind == "do":
                            result["actions"].append({"action": what, "note": act(what, proc.pid)})
                            continue
                        time.sleep(SHOT_SETTLE_S)
                        shot_no += 1
                        png = os.path.join(out, f"{shot_no:02d}-{what}.png")
                        ok = capture(proc.pid, png)
                        result["shots"].append({"name": what, "file": os.path.basename(png), "ok": ok, "phase": pi + 1})
                if result["failure"] or (marks and seen >= len(marks)):
                    break
            if seen < len(marks) and not result["failure"]:
                result["failure"] = {"step": "(runner)", "phase": pi + 1,
                                     "why": f"reached {seen} of {len(marks)} marks in {int(time.time() - phase_start)}s"
                                            + (" (app exited)" if proc.poll() is not None else "")}
        finally:
            if phase.get("quit") == "cmd-q" and proc.poll() is None:
                for _ in range(40):
                    if proc.poll() is not None:
                        break
                    time.sleep(0.25)
            stop(proc)
            log_out.close()
            sweep(binary)
    result["wall_s"] = round(time.time() - started, 1)
    result["turns"] = count_turns(state)
    # A failed journey keeps what the agents wrote (their rollouts and
    # project logs): the app quits on the failed step, so no shot shows
    # the moment (J8/J15, 13 Dec: two turns "still running" and nothing to
    # say why).
    if result["failure"]:
        for home, sub_dir in (("codex-home", "sessions"), ("claude-home", "projects")):
            src = os.path.join(state, home, sub_dir)
            if os.path.isdir(src):
                shutil.copytree(src, os.path.join(out, "provider-logs", home), dirs_exist_ok=True)
    if os.path.exists(os.path.join(state, "logs", "baaz.log")):
        shutil.copy2(os.path.join(state, "logs", "baaz.log"), os.path.join(out, "baaz.log"))
    expected = sum(1 for p in phases_of(journey) for k, _ in expand_steps(p["steps"], variant)[1] if k == "shot")
    result["ok"] = (not result["failure"] and all(s["ok"] for s in result["shots"])
                    and len(result["shots"]) == expected)
    if journey.get("keep_state"):
        result["state"] = state  # in result.json too, so the kept state can be found
    with open(os.path.join(out, "result.json"), "w") as f:
        json.dump(result, f, indent=2)
    if not journey.get("keep_state"):
        shutil.rmtree(state, ignore_errors=True)
        if repo:
            shutil.rmtree(os.path.dirname(repo), ignore_errors=True)
    return result


def stop(proc):
    """Stop the app we started, by its own pid only: gently, then hard."""
    if proc.poll() is not None:
        return
    proc.send_signal(signal.SIGTERM)
    for _ in range(40):
        if proc.poll() is not None:
            return
        time.sleep(0.25)
    proc.kill()
    proc.wait()


def sweep(binary):
    time.sleep(2)
    subprocess.run([binary, "--sweep-clones"], capture_output=True)


# ---------------------------------------------------------------- diff
def changed_share(a, b):
    """Share of differing pixels between two PNGs (sips → raw is not available;
    use ImageMagick-free comparison through `compare`-less PIL if present)."""
    try:
        from PIL import Image, ImageChops
    except ImportError:
        return None
    ia, ib = Image.open(a).convert("RGB"), Image.open(b).convert("RGB")
    if ia.size != ib.size:
        return 1.0
    diff = ImageChops.difference(ia, ib).convert("L").point(lambda v: 255 if v > 16 else 0)
    hist = diff.histogram()
    return hist[255] / float(ia.size[0] * ia.size[1])


def diff_stages(stage, prev, threshold=0.002):
    rows = []
    base = os.path.join(OUT_ROOT, stage)
    for jdir in sorted(os.listdir(base)):
        cur = os.path.join(base, jdir)
        old = os.path.join(OUT_ROOT, prev, jdir)
        if not os.path.isdir(cur) or not os.path.isdir(old):
            continue
        for png in sorted(f for f in os.listdir(cur) if f.endswith(".png") and ".panel" not in f and not f.startswith("sbs-")):
            if not os.path.exists(os.path.join(old, png)):
                rows.append((jdir, png, None))
                continue
            share = changed_share(os.path.join(old, png), os.path.join(cur, png))
            rows.append((jdir, png, share))
            if share is not None and share > threshold:
                side_by_side(os.path.join(old, png), os.path.join(cur, png), os.path.join(cur, "sbs-" + png))
    with open(os.path.join(base, f"diff-vs-{prev}.md"), "w") as f:
        f.write(f"# {stage} vs {prev}\n\nchanged share routes attention; it does not pass or fail.\n\n")
        for j, p, s in rows:
            f.write(f"- {j}/{p}: {'new' if s is None else f'{s:.4f}'}\n")
    return rows


def side_by_side(a, b, out):
    try:
        from PIL import Image
    except ImportError:
        return
    ia, ib = Image.open(a), Image.open(b)
    w, h = ia.size[0] + ib.size[0] + 8, max(ia.size[1], ib.size[1])
    img = Image.new("RGB", (w, h), (255, 0, 255))
    img.paste(ia, (0, 0))
    img.paste(ib, (ia.size[0] + 8, 0))
    img.save(out)


# ---------------------------------------------------------------- main
def load():
    with open(FIXTURE) as f:
        return json.load(f)["journeys"]


def summary(stage, results):
    path = os.path.join(OUT_ROOT, stage, "summary.md")
    with open(path, "a") as f:
        f.write(f"\n## {time.strftime('%Y-%m-%d %H:%M')}\n\n| journey | ok | shots | wall s | turns | failure |\n|---|---|---|---|---|---|\n")
        for r in results:
            fail = "" if not r.get("failure") else f"`{r['failure']['step']}`: {r['failure']['why']}"
            name = r["journey"] + ("" if r.get("variant") in (None, "dark") else "-" + r["variant"])
            f.write(f"| {name} | {'yes' if r.get('ok') else 'NO'} | {len(r.get('shots', []))} | {r.get('wall_s', '')} | "
                    f"{r.get('turns', '')} | {fail or r.get('skipped', '')} |\n")
    return path


def main():
    if "--self-test" in sys.argv:
        return self_test()
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("list")
    f = sub.add_parser("freeze"); f.add_argument("stage")
    d = sub.add_parser("diff"); d.add_argument("stage"); d.add_argument("prev")
    r = sub.add_parser("run")
    r.add_argument("stage"); r.add_argument("journeys", nargs="*")
    r.add_argument("--all", action="store_true"); r.add_argument("--diff")
    r.add_argument("--app"); r.add_argument("--no-idle-wait", action="store_true")
    r.add_argument("--idle", type=int, default=300)
    r.add_argument("--variants", help="comma list overriding the journey's variants")
    a = ap.parse_args()
    journeys = load()
    if a.cmd == "list":
        for k, j in journeys.items():
            print(f"{k:5} {j.get('kind','?'):8} turns={j.get('turns',0):<3} {j.get('title','')}")
        return 0
    if a.cmd == "freeze":
        freeze(a.stage)
        return 0
    if a.cmd == "diff":
        for j, p, s in diff_stages(a.stage, a.prev):
            print(j, p, "new" if s is None else f"{s:.4f}")
        return 0
    ids = list(journeys) if a.all else a.journeys
    results = []
    for jid in ids:
        if jid not in journeys:
            print(f"live-journeys: unknown journey {jid}", file=sys.stderr)
            return 2
        j = journeys[jid]
        variants = (a.variants.split(",") if a.variants else j.get("variants")) or [None]
        for v in variants:
            ok, why = screen_ok(0 if a.no_idle_wait else a.idle, wait=not a.no_idle_wait)
            if not ok:
                res = {"journey": jid, "variant": v, "ok": False, "skipped": why}
                print(f"{jid} {v or ''}: SKIPPED ({why})")
            else:
                res = run_one(a.stage, jid, j, v, a)
                print(f"{jid} {v or ''}: {'ok' if res['ok'] else 'FAIL'} shots={len(res['shots'])} "
                      f"{res['wall_s']}s turns={res['turns']} {res['failure'] or ''}")
            results.append(res)
    print("summary:", summary(a.stage, results))
    if a.diff:
        diff_stages(a.stage, a.diff)
    return 0 if all(r.get("ok") for r in results) else 1


def self_test():
    failures = []
    def check(cond, what):
        if not cond:
            failures.append(what)
    s, marks = expand_steps(["wait:100", "shot:a", "do:kill-child:codex", "key:cmd-q", "shot:"])
    check(s == "wait:100;centre;wait:2500;centre;wait:2500;key:cmd-q;centre;wait:2500", f"expand: {s}")
    check(marks == [("shot", "a"), ("do", "kill-child:codex"), ("shot", "shot2")], f"marks: {marks}")
    s, marks = expand_steps(["shot:x"], "compact")
    check(s.startswith("settings-set:density=compact;wait:400;centre"), f"variant prefix: {s}")
    check(marks == [("shot", "x-compact")], f"variant names: {marks}")
    s, _ = expand_steps(["type:ls -a"])
    check(s == "key:l;key:s;key:space;key:-;key:a", f"type: {s}")
    try:
        expand_steps(["send:a;b"])
        check(False, "a step holding ';' must be refused")
    except ValueError:
        pass
    check(parse_failure("baaz: steps: `choose:1` failed: no approval; ending script") == {"step": "choose:1", "why": "no approval"},
          "failure line")
    check(parse_failure("baaz: steps: `send:hi` lost its window; ending script")["why"] == "lost its window", "lost window")
    check(parse_failure("baaz: centre hero=1 loading=0") is None, "centre is no failure")
    check(CENTRE.search("[12:00] baaz: centre hero=0 loading=2") is not None, "centre line")
    check(pick_window([(5, 0, 10, 10), (7, 0, 100, 100), (9, 101, 1000, 1000)]) == 7, "window pick ignores panels")
    check(pick_window([(9, 101, 1000, 1000)]) == 0, "no layer-0 window")
    try:
        journeys = load()
        for k, j in journeys.items():
            phases = phases_of(j)
            for p in phases:
                expand_steps(p["steps"])
            check(any(st.startswith("shot:") for p in phases for st in p["steps"]), f"{k} takes no shot")
            check(set(j.get("variants") or []) <= set(VARIANT_STEPS), f"{k} unknown variant")
    except (OSError, ValueError, KeyError) as e:
        failures.append(f"fixture: {e}")
    # guards: the locked/idle readers answer without raising
    check(helper("locked") in ("0", "1"), "locked reader")
    check(isinstance(idle_seconds(), int), "idle reader")
    for f_ in failures:
        print("FAIL", f_)
    print("self-test:", "ok" if not failures else f"{len(failures)} failures")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
