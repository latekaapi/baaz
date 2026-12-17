// A sim Mac on the local relay, driven from a test: it prints what it does
// (`online`, `pair <link>`, `sas <emoji>`, `paired`, `pair_failed`) and the
// test waits for those lines.
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";

export const RELAY = "ws://127.0.0.1:8788";
export const APP = "http://127.0.0.1:4173";

export interface SimOptions {
  name?: string;
  /** Offer a pairing; `mismatch` is the owner tapping "They don't match" on the Mac. */
  pair?: "match" | "mismatch";
  /** Reuse a state dir (the same Mac again). */
  state?: string;
  /** Serve the demo sessions from this fixtures folder. */
  fixtures?: string;
  /** Write every frame the sim sends or receives to this file, one per line. */
  tap?: string;
  /** The demo Mac: canned replies, a new pairing offered after each one. */
  demo?: boolean;
}

export class Sim {
  readonly state: string;
  private lines: string[] = [];
  private waiters: { prefix: string; resolve: (line: string) => void }[] = [];
  private child: ChildProcess;
  private owned: boolean;

  constructor(opts: SimOptions = {}) {
    this.owned = !opts.state;
    this.state = opts.state ?? mkdtempSync(join(tmpdir(), "baaz-e2e-mac-"));
    const args = opts.demo
      ? ["--demo", "--state", this.state, "--relay", RELAY, "--pair", APP]
      : ["--state", this.state, "--name", opts.name ?? "Sim Mac", "--relay", RELAY];
    if (opts.pair && !opts.demo) args.push("--pair", APP, "--pair-answer", opts.pair);
    if (opts.fixtures) args.push("--fixtures", opts.fixtures);
    this.child = spawn(process.env.BAAZ_SIM_BIN!, args, {
      env: { ...process.env, BAAZ_RELAY_ENROLL: process.env.BAAZ_RELAY_ENROLL, ...(opts.tap ? { BAAZ_SIM_TAP: opts.tap } : {}) },
      stdio: ["ignore", "pipe", "inherit"],
    });
    createInterface({ input: this.child.stdout! }).on("line", (line) => {
      const at = this.waiters.findIndex((w) => line.startsWith(w.prefix));
      if (at >= 0) this.waiters.splice(at, 1)[0]!.resolve(line);
      else this.lines.push(line);
    });
  }

  /** The rest of the next line starting with `prefix`. */
  line(prefix: string, ms = 20_000): Promise<string> {
    const strip = (l: string) => l.slice(prefix.length).trim();
    const at = this.lines.findIndex((l) => l.startsWith(prefix));
    if (at >= 0) return Promise.resolve(strip(this.lines.splice(at, 1)[0]!));
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error(`the sim never said "${prefix}"`)), ms);
      this.waiters.push({ prefix, resolve: (l) => (clearTimeout(timer), resolve(strip(l))) });
    });
  }

  async stop(): Promise<void> {
    // A child killed by a signal has no exit code but a signal code.
    if (this.child.exitCode === null && this.child.signalCode === null) {
      const done = new Promise((r) => this.child.once("exit", r));
      this.child.kill();
      await done;
    }
  }

  async dispose(): Promise<void> {
    await this.stop();
    if (this.owned) rmSync(this.state, { recursive: true, force: true });
  }
}

/** What the phone keeps in IndexedDB, as the page sees it. */
export const READ_PAIRINGS = () =>
  new Promise<{ pair_id: string; mac_name: string; extractable: boolean; algorithm: string; exported: boolean }[]>((resolve, reject) => {
    const req = indexedDB.open("baaz", 1);
    req.onupgradeneeded = () => {
      req.result.createObjectStore("pairs", { keyPath: "pair_id" });
      req.result.createObjectStore("cache");
    };
    req.onerror = () => reject(req.error);
    req.onsuccess = () => {
      const get = req.result.transaction("pairs").objectStore("pairs").getAll();
      get.onsuccess = async () => {
        const out = [];
        for (const p of get.result as { pair_id: string; mac_name: string; base: CryptoKey }[]) {
          const exported = await crypto.subtle.exportKey("raw", p.base).then(() => true, () => false);
          out.push({ pair_id: p.pair_id, mac_name: p.mac_name, extractable: p.base.extractable, algorithm: p.base.algorithm.name, exported });
        }
        req.result.close();
        resolve(out);
      };
    };
  });
