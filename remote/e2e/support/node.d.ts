// The few Node APIs the end-to-end helpers use, declared by hand: the
// project's dependency list (spec §4.1) has no @types/node.
declare const process: { env: Record<string, string | undefined> };

declare module "node:child_process" {
  interface Readable {
    on(event: "data", listener: (chunk: unknown) => void): this;
  }
  export interface ChildProcess {
    readonly stdout: Readable | null;
    readonly exitCode: number | null;
    readonly signalCode: string | null;
    kill(signal?: string): boolean;
    once(event: "exit", listener: (...args: unknown[]) => void): this;
  }
  export function spawn(
    command: string,
    args: string[],
    options: { cwd?: string; env?: Record<string, string | undefined>; stdio?: ("ignore" | "pipe" | "inherit" | number)[]; detached?: boolean },
  ): ChildProcess;
  export function execFileSync(file: string, args: string[], options: { cwd?: string; env?: Record<string, string | undefined>; encoding: "utf8"; maxBuffer?: number; timeout?: number }): string;
  export function execFileSync(file: string, args: string[], options: { env?: Record<string, string | undefined>; stdio: "ignore"; timeout?: number }): unknown;
}

declare module "node:fs" {
  export function mkdtempSync(prefix: string): string;
  export function rmSync(path: string, options?: { recursive?: boolean; force?: boolean }): void;
  export function readFileSync(path: string, encoding: "utf8"): string;
  export function readFileSync(path: string): Uint8Array;
  export function readdirSync(path: string, options: { recursive: true }): string[];
  export function statSync(path: string): { isFile(): boolean };
  export function writeFileSync(path: string, data: string): void;
  export function cpSync(from: string, to: string, options?: { recursive: true }): void;
  export function appendFileSync(path: string, data: string): void;
  export function existsSync(path: string): boolean;
  export function mkdirSync(path: string, options?: { recursive?: boolean }): void;
  export function realpathSync(path: string): string;
  export function symlinkSync(target: string, path: string): void;
  export function openSync(path: string, flags: "w"): number;
}

declare module "node:os" {
  export function tmpdir(): string;
  export function homedir(): string;
}

declare module "node:path" {
  export function join(...parts: string[]): string;
  export function resolve(...parts: string[]): string;
}

declare module "node:url" {
  export function fileURLToPath(url: URL | string): string;
}

declare module "node:readline" {
  import type { ChildProcess } from "node:child_process";
  export function createInterface(options: { input: NonNullable<ChildProcess["stdout"]> }): {
    on(event: "line", listener: (line: string) => void): unknown;
  };
}
