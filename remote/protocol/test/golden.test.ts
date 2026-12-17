// Every golden message the Mac and phone exchange (written by baaz-remote's
// tests/golden.rs) reads into the phone's types without losing a field, and
// the decoder stays lenient the way serde is on the Mac.
import { describe, expect, it } from "vitest";
import { decodeMac, negotiate, type PhoneMsg } from "../../pwa/src/proto/wire";

const golden = import.meta.glob<unknown>("../golden/*.json", { eager: true, import: "default" });
const named = (prefix: string) => Object.entries(golden).filter(([path]) => path.includes(`/${prefix}`));

// The Mac leaves `truncated` out when false; the decoder always fills it.
function withoutDefaults(v: unknown): unknown {
  if (Array.isArray(v)) return v.map(withoutDefaults);
  if (typeof v !== "object" || v === null) return v;
  return Object.fromEntries(
    Object.entries(v)
      .filter(([k, x]) => !(k === "truncated" && x === false))
      .map(([k, x]) => [k, withoutDefaults(x)]),
  );
}

describe("golden messages", () => {
  it("covers both directions", () => {
    expect(named("m2p-").length).toBe(11);
    expect(named("p2m-").length).toBe(23);
  });

  it("decodes every Mac message to exactly what was sent", () => {
    for (const [path, msg] of named("m2p-")) {
      const decoded = decodeMac(msg);
      expect(decoded.t, path).not.toBe("unknown");
      expect(withoutDefaults(decoded), path).toEqual(msg);
    }
  });

  it("types every phone message the Mac reads", () => {
    for (const [path, msg] of named("p2m-")) {
      // A compile-time and run-time check that the file is a PhoneMsg.
      const typed = msg as PhoneMsg;
      expect(["hello", "subscribe", "unsubscribe", "cmd", "push_sub", "bye", "browse", "older"], path).toContain(typed.t);
      expect(JSON.parse(JSON.stringify(typed)), path).toEqual(msg);
    }
  });

  it("reads unknown tags, kinds, ops, values and missing fields leniently", () => {
    expect(decodeMac({ t: "from_the_future", x: 1 })).toEqual({ t: "unknown" });
    expect(decodeMac(null)).toEqual({ t: "unknown" });
    const delta = decodeMac({
      t: "sess_delta",
      sid: "s-1",
      extra: true,
      ops: [
        { op: "turn_upsert", turn: { id: "t-1", role: "robot", blocks: [{ kind: "hologram", title: "New thing" }, { kind: "tool", status: "exploded" }] } },
        { op: "teleport" },
      ],
    });
    expect(delta).toMatchObject({
      t: "sess_delta",
      stream_epoch: 0,
      ops: [
        {
          op: "turn_upsert",
          turn: { role: "assistant", at: null, blocks: [{ kind: "generic", title: "New thing" }, { kind: "tool", status: "running", verb: "" }] },
        },
        { op: "unsupported" },
      ],
    });
    expect(decodeMac({ t: "error", code: "solar_flare" })).toMatchObject({ code: "bad_request", cmd_id: null });
    expect(decodeMac({ t: "list_delta", ops: [{ op: "row_upsert", row: { state: "sleeping", need: "coffee" } }] })).toMatchObject({
      ops: [{ op: "row_upsert", row: { state: "idle", need: "other", project_id: null } }],
    });
  });

  it("negotiates the version", () => {
    expect(negotiate(1, 1)).toBe(1);
    expect(negotiate(1, 3)).toBe(1);
    expect(negotiate(2, 3)).toBeNull();
  });
});

describe("stream epochs", () => {
  it("the largest epoch the Mac uses survives exactly; a larger one reads as 0", () => {
    const at = (epoch: string) =>
      decodeMac(JSON.parse(`{"t":"list_delta","stream_epoch":${epoch},"seq":3,"ops":[]}`));
    expect(at("9007199254740991")).toMatchObject({ stream_epoch: 9007199254740991, seq: 3 });
    expect(at("11474232411434757221")).toMatchObject({ stream_epoch: 0 });
    expect(at("9007199254740993")).toMatchObject({ stream_epoch: 0 });
  });
});
