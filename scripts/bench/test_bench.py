#!/usr/bin/env python3
"""Offline tests for scripts/bench/bench.py (docs/88 C.1). No CLI, no model:
fixtures only. Run: python3 scripts/bench/test_bench.py

Fixtures (scripts/bench/fixtures/):
  * rollout-bare-01, rollout-baaz-fix-01: Stage 17's task-01 Codex rollouts
    (bare 0.144.6; Baaz with the model-at-start fix, 0.153.2), trimmed to
    their session_meta and token_count events;
  * results-s17-codex.jsonl: the 10 bare (Stage 17 full run) and 10 Baaz
    (model-at-start fix run) Codex rows, re-derived from every rollout with
    `with_rollout`. docs/88 §1 quotes their sums: 744,667 and 802,517.
"""
import json, os, sys, tempfile, unittest
from pathlib import Path
from unittest.mock import patch

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import bench  # noqa: E402

FIX = os.path.join(HERE, "fixtures")
RESULTS = os.path.join(FIX, "results-s17-codex.jsonl")


def rows():
    return [json.loads(l) for l in open(RESULTS)]


class Totals(unittest.TestCase):
    def test_fixture_reproduces_the_plan_totals(self):
        rs = rows()
        self.assertEqual(sum(r["tokens_in"] for r in rs if r["mode"] == "bare"), 744_667)
        self.assertEqual(sum(r["tokens_in"] for r in rs if r["mode"] == "baaz"), 802_517)
        self.assertEqual(sum(len(r["requests"]) for r in rs if r["mode"] == "bare"), 59)
        self.assertEqual(sum(len(r["requests"]) for r in rs if r["mode"] == "baaz"), 60)
        self.assertEqual(sum(r["uncached"] for r in rs if r["mode"] == "bare"), 73_691)
        self.assertEqual(sum(r["uncached"] for r in rs if r["mode"] == "baaz"), 57_173)

    def test_report_prints_per_finished_and_paired_numbers(self):
        text = bench.report(RESULTS)
        self.assertIn("| codex | bare | s17 | 10 | 10 | 74,466 | 7,369 |", text)
        self.assertIn("| codex | baaz | s17 | 10 | 10 | 80,251 | 5,717 |", text)
        self.assertIn("## Paired", text)
        # Mean paired difference = (802,517 - 744,667) / 10.
        self.assertIn("+5,785 ±", text)

    def test_rollout_parse_matches_the_results_row(self):
        for name, mode, version in (("bare-01", "bare", "0.144.6"), ("baaz-fix-01", "baaz", "0.153.2")):
            m = bench.rollout_metrics(os.path.join(FIX, f"rollout-{name}"))
            row = [r for r in rows() if r["task"] == "01-fix-add" and r["mode"] == mode][0]
            self.assertEqual(m["cli_versions"], [version])
            self.assertEqual(m["requests"], row["requests"])
            self.assertEqual(m["model_switch"], 0)
        bare = bench.with_rollout({"tokens_in": 0, "tokens_out": 0, "cached": 0}, os.path.join(FIX, "rollout-bare-01"))
        self.assertEqual(bare["first_in"], bare["requests"][0][0])
        self.assertEqual(bare["uncached"], bare["tokens_in"] - bare["cached"])


class Versions(unittest.TestCase):
    def test_a_version_mismatch_is_refused(self):
        # The Stage 17 rows crossed versions (0.144.6 bare, 0.153.2 Baaz).
        self.assertEqual(len(bench.version_mismatches(rows())), 10)
        checks = dict((name, ok) for name, ok, _ in bench.gate(rows(), "codex", "s17"))
        self.assertFalse(checks["0 version mismatches"])
        self.assertIn("arm `s17`: FAIL", bench.report(RESULTS))

    def test_one_version_passes_the_version_check(self):
        rs = [dict(r, cli_versions=["0.153.2"]) for r in rows()]
        self.assertEqual(bench.version_mismatches(rs), [])
        # A run whose rollout names no version is a mismatch too.
        rs[0]["cli_versions"] = []
        self.assertEqual(len(bench.version_mismatches(rs)), 1)


class Gate(unittest.TestCase):
    def test_the_s17_fix_rows_fail_the_token_checks(self):
        checks = {name: ok for name, ok, _ in bench.gate(rows(), "codex", "s17")}
        self.assertFalse(checks["input tokens per finished task: Baaz <= bare"])
        self.assertTrue(checks["uncached tokens: Baaz <= bare"])
        self.assertTrue(checks["finished: Baaz >= bare"])
        self.assertFalse(checks["first request: Baaz < bare on every run"])
        self.assertTrue(checks["0 <model_switch> blocks"])

    def test_a_cheaper_baaz_passes(self):
        rs = []
        for r in rows():
            r = dict(r, cli_versions=["0.153.2"])
            if r["mode"] == "baaz":
                bare = [b for b in rows() if b["task"] == r["task"] and b["mode"] == "bare"][0]
                r.update(tokens_in=bare["tokens_in"] - 100, cached=bare["cached"], first_in=bare["first_in"] - 1)
                r["uncached"] = r["tokens_in"] - r["cached"]
            rs.append(r)
        self.assertTrue(all(ok for _, ok, _ in bench.gate(rs, "codex", "s17")))

    def test_a_model_switch_block_fails(self):
        with tempfile.TemporaryDirectory() as d:
            os.makedirs(os.path.join(d, "sessions"))
            with open(os.path.join(d, "sessions", "r.jsonl"), "w") as f:
                f.write(json.dumps({"type": "response_item", "payload": {"type": "message", "role": "developer",
                                    "content": [{"type": "input_text", "text": "<model_switch>\nnew model</model_switch>"}]}}) + "\n")
            self.assertEqual(bench.rollout_metrics(d)["model_switch"], 1)


class Homes(unittest.TestCase):
    def owner(self, d):
        owner = os.path.join(d, "owner")
        os.makedirs(os.path.join(owner, "skills", "mine"))
        os.makedirs(os.path.join(owner, "plugins", "cache", "p"))
        open(os.path.join(owner, "auth.json"), "w").write("{}")
        open(os.path.join(owner, "AGENTS.md"), "w").write("be terse\n")
        open(os.path.join(owner, "config.toml"), "w").write(
            'model = "x"\nnotify = [\n  "say",\n  "hi",\n]\n[plugins."p"]\nenabled = true\nnotify = "kept: inside a table"\n')
        return owner

    def test_clean_bare_home_holds_only_the_auth_link(self):
        with tempfile.TemporaryDirectory() as d:
            owner, home = self.owner(d), os.path.join(d, "bare")
            bench.seed_codex_home(home, "clean", baaz=False, owner=owner)
            self.assertEqual(os.listdir(home), ["auth.json"])
            self.assertTrue(os.path.islink(os.path.join(home, "auth.json")))

    def test_clean_baaz_home_uses_supported_empty_entries(self):
        with tempfile.TemporaryDirectory() as d:
            owner, home = self.owner(d), Path(d) / "state" / "codex-home"
            bench.seed_codex_home(home, "clean", baaz=True, owner=owner)
            entries = ("auth.json", "AGENTS.md", "config.toml", "plugins", "skills")
            self.assertEqual(sorted(os.listdir(home)), sorted(entries))
            self.assertTrue((home / "auth.json").is_symlink())
            for name in ("skills", "plugins"):
                self.assertFalse((home / name).is_symlink())
                self.assertEqual(os.listdir(home / name), [])
            for name in ("config.toml", "AGENTS.md"):
                self.assertFalse((home / name).is_symlink())
                self.assertEqual((home / name).read_bytes(), b"")

    def test_clean_baaz_home_blocks_every_owner_entry(self):
        # Plant the former fixture exactly. Its dangling blockers must
        # still look absent to the CLI, but now fail the startup check.
        with tempfile.TemporaryDirectory() as d:
            owner, home = self.owner(d), os.path.join(d, "state", "codex-home")
            os.makedirs(home)
            os.symlink(os.path.join(owner, "auth.json"), os.path.join(home, "auth.json"))
            for name in ("AGENTS.md", "config.toml", "plugins", "skills"):
                os.symlink(os.path.join(d, "absent"), os.path.join(home, name))
            entries = ("auth.json", "AGENTS.md", "config.toml", "plugins", "skills")
            self.assertEqual(sorted(os.listdir(home)), sorted(entries))
            for name in entries:
                path = os.path.join(home, name)
                self.assertTrue(os.path.islink(path))
                self.assertEqual(os.path.exists(path), name == "auth.json")
            result = bench.subprocess.CompletedProcess([], 0, "steps: ran=1 failed=0", "")
            with self.assertRaisesRegex(SystemExit, "unsupported clean entry"):
                bench.preflight(os.path.dirname(home), result, ["new"], True)

    def test_installed_bare_home_copies_the_owner_set_minus_notify(self):
        with tempfile.TemporaryDirectory() as d:
            owner, home = self.owner(d), os.path.join(d, "bare")
            bench.seed_codex_home(home, "installed", baaz=False, owner=owner)
            self.assertTrue(os.path.isdir(os.path.join(home, "skills", "mine")))
            self.assertTrue(os.path.isdir(os.path.join(home, "plugins", "cache", "p")))
            self.assertFalse(os.path.islink(os.path.join(home, "skills")))
            config = open(os.path.join(home, "config.toml")).read()
            self.assertNotIn('"say"', config)
            self.assertIn('model = "x"', config)
            self.assertIn("kept: inside a table", config)

    def test_installed_baaz_home_is_left_to_production(self):
        with tempfile.TemporaryDirectory() as d:
            owner, home = self.owner(d), os.path.join(d, "state", "codex-home")
            bench.seed_codex_home(home, "installed", baaz=True, owner=owner)
            self.assertEqual(os.listdir(home), ["auth.json"])


class Preflight(unittest.TestCase):
    def test_bare_clean_can_run_a_cli_with_a_sibling_interpreter(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(bench, "seed_codex_home"):
            cli = Path(tmp) / "tools" / "codex"
            result = bench.subprocess.CompletedProcess([], 0, "", "")
            with patch.object(bench.subprocess, "run", return_value=result) as run:
                bench.bare_codex(tmp, tmp, "hello", "fixture", "medium", 10, codex=str(cli))
            env = run.call_args.kwargs["env"]
            self.assertIn(str(cli.parent), env["PATH"].split(os.pathsep))
            self.assertEqual(env["HOME"], str(Path(tmp) / "home"))

    def test_rejected_connected_step_overrides_a_success_summary(self):
        with tempfile.TemporaryDirectory() as tmp:
            result = bench.subprocess.CompletedProcess([], 0, "steps: ran=1 failed=0", "steps: failed step send")
            with self.assertRaisesRegex(SystemExit, "failed step"):
                bench.preflight(tmp, result, ["send:hello"], False)

    def run_fake(self, issue):
        with tempfile.TemporaryDirectory() as tmp:
            state = Path(tmp) / "state"
            repo = Path(tmp) / "repo"
            repo.mkdir()
            calls = []

            def fake(argv, **kwargs):
                if "--steps" not in argv:
                    return bench.subprocess.CompletedProcess(argv, 0, "", "")
                steps = argv[argv.index("--steps") + 1].split(";")
                calls.append(steps)
                if len(calls) == 1 and issue == "retired":
                    (state / "pre-91-fixture").mkdir()
                if len(calls) == 2:
                    self.assertFalse(issue, "invalid setup reached a paid send")
                    self.assertEqual(steps[:2], [f"new-in:{repo.resolve()}", f"wait-session:codex:{repo.resolve()}"])
                    self.assertLess(steps.index("setmodel:fixture"), steps.index("send:hello"))
                    self.assertEqual(steps.count("send:hello"), 1)
                    self.assertNotEqual(kwargs["env"]["HOME"], os.environ["HOME"])
                summary = f"steps: ran={len(steps)} failed=0"
                if issue == "failed step":
                    summary = "baaz: steps: `setmodel:fixture` failed: no open session; ending script"
                if issue == "not run":
                    summary = "steps: ran=0 failed=0"
                return bench.subprocess.CompletedProcess(argv, int(issue == "exit"), summary, "")

            seed = bench.seed_codex_home
            with patch.object(bench, "wait_for_quiet"), patch.object(bench.subprocess, "run", fake), \
                    patch.object(bench, "seed_codex_home", lambda *a, **kw: seed(*a, owner=tmp, **kw)):
                bench.baaz_run(str(repo), tmp, "hello", "codex", "fixture", "medium", 10, print)
            self.assertEqual(len(calls), 2)

    def test_bad_boot_stops_before_the_send(self):
        for issue in ("retired", "failed step", "not run", "exit"):
            with self.subTest(issue=issue), self.assertRaisesRegex(SystemExit, "preflight"):
                self.run_fake(issue)

    def test_connected_pass_waits_for_its_own_session(self):
        self.run_fake("")


class OpenPath(unittest.TestCase):
    """docs/88 C.7: the Baaz side opens on remembered picks, not the
    restart path."""

    def test_the_fix_runs_log_shows_its_restart(self):
        text = open(os.path.join(FIX, "baaz-restart.log")).read()
        self.assertEqual(bench.restarts(text), 1)
        self.assertEqual(bench.restarts("\n".join(l for l in text.splitlines() if "restart on model" not in l)), 0)

    def test_picks_are_remembered_for_the_connected_pass(self):
        with tempfile.TemporaryDirectory() as d:
            with open(os.path.join(d, "projects.json"), "w") as f:
                json.dump({"version": 1, "projects": [{"id": "p"}], "lastPicks": {"efforts": {"claude-code": "high"}}}, f)
            bench.remember_picks(d, "codex", "gpt-5.6-luna", "medium")
            data = json.load(open(os.path.join(d, "projects.json")))
            picks = data["lastPicks"]
            self.assertEqual(picks["models"]["codex"], "gpt-5.6-luna")
            self.assertEqual(picks["efforts"], {"claude-code": "high", "codex": "medium"})
            self.assertEqual(picks["modes"]["codex"], "allowAll")
            self.assertEqual(data["projects"], [{"id": "p"}], "the project the offline pass made stays")


class Keys(unittest.TestCase):
    def test_old_rows_and_repeats_have_distinct_keys(self):
        old = {"task": "01", "provider": "codex", "mode": "bare"}
        self.assertEqual(bench.run_key(old), ("01", "codex", "bare", "base", "-", 1))
        self.assertNotEqual(bench.run_key(dict(old, arm="clean", repeat=2)), bench.run_key(dict(old, arm="clean", repeat=1)))


if __name__ == "__main__":
    unittest.main()
