// The real Baaz for the phone's journeys: the probe build on a scratch
// state folder, its agents played by the conformance stand-in from
// recorded fixtures (no real CLI, no model, no turn spent), driven through
// `--steps` with a followed file so the Mac acts when the phone has.
//
// It never touches the person's Baaz: its own state folder (never
// `~/Library/Application Support/baaz`), its own pid, `BAAZ_NO_ACTIVATE=1`
// so it never takes focus, and its secrets kept in the scratch folder.
import { spawn, execFileSync, type ChildProcess } from "node:child_process";
import { appendFileSync, cpSync, existsSync, mkdirSync, mkdtempSync, openSync, readFileSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

export const RELAY = "ws://127.0.0.1:8788";
export const APP = "http://127.0.0.1:4173";
/** The only PATH Baaz gets: no agent CLI is on it. */
export const BARE_PATH = "/usr/bin:/bin:/usr/sbin:/sbin";

const REPO = fileURLToPath(new URL("../../..", import.meta.url));
const CONFORMANCE = join(REPO, "crates/baaz/tests/fixtures/conformance");
const CODEX_FIXTURES = join(REPO, "fixtures/codex");
const OWN_STATE = join(homedir(), "Library/Application Support/baaz");

/** What the seeder wrote: the two project ids and the stored sessions. */
export interface Seeded {
  projects: [string, string];
  long: string;
  archived: string;
  beta: string;
  long_turns: number;
}

/** One row of the Mac's own session list (`sessions-dump`). */
export interface MacRow {
  id: string;
  title: string;
  project_id: string | null;
  archived: boolean;
  provider: string;
}

/** A short scratch folder: unix sockets fail past 104 characters. */
function scratch(): string {
  const dir = mkdtempSync("/tmp/bz.e2e.");
  const real = realpathSync(dir);
  if (resolve(real) === resolve(OWN_STATE) || real.startsWith(realpathSync(homedir()) + "/Library")) {
    throw new Error(`refusing state folder ${real}: never the person's own`);
  }
  return real;
}

/** Makes `link` run `body`: a link to the checked-in stand-in launcher, which sources `<link>.plan.sh`. */
function standIn(link: string, body: string): void {
  writeFileSync(`${link}.plan.sh`, body);
  symlinkSync(join(CONFORMANCE, "stand_in.sh"), link);
}

/**
 * A copy of a recorded Codex fixture whose `model/list` answer can be read
 * more than once. The stand-in plays each recorded answer once and answers
 * any further ask with a one-model stand-in catalog; a real Codex answers
 * the same list every time Baaz asks (it asks again once a session opens),
 * so the copy repeats the recorded pair a few times right after itself.
 */
function steadyCatalog(fixture: string, dir: string): string {
  const lines = readFileSync(fixture, "utf8").split("\n").filter((l) => l.trim());
  const frames = lines.map((l) => JSON.parse(l) as { _dir: string; frame: { id?: number; method?: string; result?: unknown } });
  const ask = frames.findIndex((f) => f._dir === "client->server" && f.frame.method === "model/list");
  const answer = frames.findIndex((f, i) => i > ask && f._dir === "server->client" && f.frame.id === frames[ask]?.frame.id && "result" in f.frame);
  const out = join(dir, fixture.split("/").pop()!);
  if (ask < 0 || answer < 0) {
    writeFileSync(out, lines.join("\n") + "\n");
    return out;
  }
  const copies = [1, 2, 3, 4].flatMap((n) => [
    JSON.stringify({ ...frames[ask], frame: { ...frames[ask]!.frame, id: 9000 + n } }),
    JSON.stringify({ ...frames[answer], frame: { ...frames[answer]!.frame, id: 9000 + n } }),
  ]);
  writeFileSync(out, [...lines.slice(0, answer + 1), ...copies, ...lines.slice(answer + 1)].join("\n") + "\n");
  return out;
}

export class RealMac {
  readonly root: string;
  readonly state: string;
  readonly work: string;
  readonly agents: string;
  seeded!: Seeded;
  private child: ChildProcess | null = null;
  private follow = "";
  private log = "";
  private launches = 0;

  /**
   * A scratch Baaz, seeded, whose Codex sessions play `plans` (fixture file
   * names under fixtures/codex, one per session started; the last repeats).
   */
  constructor(plans: string[]) {
    this.root = scratch();
    this.state = join(this.root, "state");
    this.work = join(this.root, "work");
    this.agents = join(this.root, "agents");
    for (const dir of [this.state, this.work, this.agents, join(this.root, "home")]) mkdirSync(dir, { recursive: true });
    const plan = plans.map((p) => ` --plan '${steadyCatalog(join(CODEX_FIXTURES, p), this.agents)}'`).join("");
    const fake = join(CONFORMANCE, "fake_agent.py");
    standIn(join(this.agents, "codex"), `#!/bin/sh\nexec /usr/bin/env python3 '${fake}' --dialect codex --state '${join(this.agents, "codex-state")}'${plan} "$@"\n`);
    standIn(join(this.agents, "claude"), `#!/bin/sh\nexec /usr/bin/env python3 '${fake}' --dialect claude --state '${join(this.agents, "claude-state")}' --plan '${join(REPO, "fixtures/claude-code/basic.jsonl")}' "$@"\n`);
    // Muse and any other agent: a stand-in that cannot start.
    standIn(join(this.agents, "muse"), "#!/bin/sh\necho 'stand-in: no muse in this suite' >&2\nexit 1\n");
    mkdirSync(join(this.agents, "codex-state"));
    mkdirSync(join(this.agents, "claude-state"));
    const out = execFileSync(process.env.BAAZ_SEED_BIN!, [this.work], { env: { ...this.env(), BAAZ_STATE_DIR: this.state }, encoding: "utf8" });
    this.seeded = JSON.parse(out.trim().split("\n").pop()!) as Seeded;
  }

  private env(): Record<string, string | undefined> {
    return {
      // Its own home: no person's agent homes or sessions are read.
      HOME: join(this.root, "home"),
      USER: process.env.USER ?? "",
      LOGNAME: process.env.USER ?? "",
      SHELL: "/bin/zsh",
      TMPDIR: `${this.root}/`,
      PATH: BARE_PATH,
      // Baaz reads its search path from a login shell; the suite pins it bare.
      BAAZ_LOGIN_PATH: BARE_PATH,
      BAAZ_STATE_DIR: this.state,
      BAAZ_NO_ACTIVATE: "1",
      BAAZ_SECRETS_IN_STATE: "1",
      BAAZ_CODEX: join(this.agents, "codex"),
      BAAZ_CLAUDE: join(this.agents, "claude"),
      BAAZ_MUSE: join(this.agents, "muse"),
      MUSE_BIN: join(this.agents, "muse"),
      BAAZ_RELAY_ENROLL: process.env.BAAZ_RELAY_ENROLL ?? "",
    };
  }

  /** Launches Baaz; the first launch points it at the local relay. */
  async start(): Promise<void> {
    if (this.child) throw new Error("Baaz is already running");
    this.launches += 1;
    this.follow = join(this.root, `follow-${this.launches}.txt`);
    this.log = join(this.root, `baaz-${this.launches}.log`);
    writeFileSync(this.follow, "");
    const first = this.launches === 1 ? [`devices:relay-at:${RELAY} ${APP}`, "wait:4000"] : ["wait:4000"];
    const steps = [...first, `follow:${this.follow}`].join(";");
    const out = openSync(this.log, "w");
    this.child = spawn(process.env.BAAZ_MAC_BIN!, ["--steps", steps], { cwd: "/", env: this.env(), stdio: ["ignore", out, out], detached: true });
    await this.until(() => this.text().includes("steps: running"), 60_000, "Baaz to start its script");
  }

  /** Baaz's log so far. */
  text(): string {
    return existsSync(this.log) ? readFileSync(this.log, "utf8") : "";
  }

  private async until(ok: () => boolean, ms: number, what: string): Promise<void> {
    const end = Date.now() + ms;
    while (Date.now() < end) {
      if (ok()) return;
      const failed = /steps: `([^`]*)` (?:failed: (.*?)|lost its window)(?:; ending script)?$/m.exec(this.text());
      if (failed) throw new Error(`Baaz step \`${failed[1]}\` failed: ${failed[2] ?? "lost its window"}`);
      if (this.child && this.child.exitCode !== null) throw new Error(`Baaz exited (${this.child.exitCode}) waiting for ${what}`);
      await new Promise((r) => setTimeout(r, 200));
    }
    throw new Error(`timed out waiting for ${what}`);
  }

  /** Runs one `--steps` line on the Mac and waits for `done`, if given. */
  async step(line: string, done?: () => boolean, ms = 20_000): Promise<void> {
    appendFileSync(this.follow, `${line}\n`);
    await this.until(done ?? (() => true), ms, `\`${line}\``);
  }

  /** A pairing link the Mac opened, as the phone would scan it. */
  async pairingLink(): Promise<string> {
    const file = join(this.root, `link-${Date.now()}.txt`);
    await this.step(`devices:pair:${file}`, () => existsSync(file) && readFileSync(file, "utf8").length > 0);
    return readFileSync(file, "utf8").trim();
  }

  /** The Mac's own session list, as its sidebar holds it. */
  async sessions(): Promise<MacRow[]> {
    const file = join(this.root, `dump-${Date.now()}.json`);
    await this.step(`sessions-dump:${file}`, () => existsSync(file));
    return JSON.parse(readFileSync(file, "utf8")) as MacRow[];
  }

  /** The frontmost app's name, as macOS reports it. */
  static frontmost(): string {
    const asn = execFileSync("/usr/bin/lsappinfo", ["front"], { encoding: "utf8" }).trim();
    return execFileSync("/usr/bin/lsappinfo", ["info", "-only", "name", asn], { encoding: "utf8" }).trim();
  }

  /** What the stand-ins were sent, one `<spawn> <json>` a line. */
  agentFrames(): string {
    const file = join(this.agents, "codex-state", "frames.log");
    return existsSync(file) ? readFileSync(file, "utf8") : "";
  }

  /** Each `thread/start` Baaz sent a Codex stand-in, in order: what a session was really opened with. */
  threadStarts(): { approvalPolicy?: string; sandbox?: string; model?: string; cwd?: string }[] {
    return this.agentFrames()
      .split("\n")
      .map((line) => line.slice(line.indexOf(" ") + 1))
      .filter((json) => json.includes('"thread/start"'))
      .map((json) => (JSON.parse(json) as { params: { approvalPolicy?: string; sandbox?: string; model?: string; cwd?: string } }).params);
  }

  /** Quits Baaz (the Mac goes to sleep, as far as the phone can tell). */
  async stop(): Promise<void> {
    const child = this.child;
    if (!child) return;
    this.child = null;
    if (child.exitCode === null && child.signalCode === null) {
      const done = new Promise((r) => child.once("exit", r));
      child.kill("SIGTERM");
      const hard = setTimeout(() => child.kill("SIGKILL"), 10_000);
      await done;
      clearTimeout(hard);
    }
  }

  /** Stops Baaz and removes everything it wrote, keeping its logs and the stand-ins' frames in `keep`. */
  async dispose(keep?: string): Promise<void> {
    await this.stop();
    if (keep) {
      mkdirSync(keep, { recursive: true });
      for (const [from, to] of [
        [join(this.agents, "codex-state", "frames.log"), "codex-frames.log"],
        [join(this.agents, "claude-state", "frames.log"), "claude-frames.log"],
        [join(this.state, "logs", "baaz.log"), "baaz.log"],
        ...Array.from({ length: this.launches }, (_, i) => [join(this.root, `baaz-${i + 1}.log`), `baaz-out-${i + 1}.log`]),
      ] as const) {
        if (existsSync(from)) cpSync(from, join(keep, to));
      }
    }
    try {
      execFileSync(process.env.BAAZ_MAC_BIN!, ["--sweep-clones"], { env: this.env(), stdio: "ignore", timeout: 30_000 });
    } catch {
      // Nothing to sweep.
    }
    rmSync(this.root, { recursive: true, force: true });
  }
}
