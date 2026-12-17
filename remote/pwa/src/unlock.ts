// "Require unlock to approve" (MB44 setting, off by default; spec §8): an
// approval (or a plan's Accept) is sent only after this phone's screen lock confirms the
// person (WebAuthn, platform authenticator, user verification required),
// and notifications offer no Approve or Deny. Deny never needs it.
//
// It guards this phone, not the Mac: the Mac does not check an assertion.
import type { MacLink, Outcome } from "./conn";
import type { Op } from "./proto/wire";
import { dropUnlock, readUnlock, writeUnlock } from "./store";

const b64url = (bytes: Uint8Array) => btoa(String.fromCharCode(...bytes)).replaceAll("+", "-").replaceAll("/", "_").replace(/=+$/, "");
const unb64url = (text: string) => Uint8Array.from(atob(text.replaceAll("-", "+").replaceAll("_", "/")), (c) => c.charCodeAt(0));
const random = (n: number) => crypto.getRandomValues(new Uint8Array(n));

/** Whether approvals need the screen lock. */
export const unlockRequired = async () => (await readUnlock()) !== undefined;

/** Turns the setting on (makes this phone's credential) or off. False when the phone refused. */
export async function setUnlockRequired(on: boolean): Promise<boolean> {
  if (!on) {
    await dropUnlock();
    return true;
  }
  try {
    const made = (await navigator.credentials.create({
      publicKey: {
        rp: { name: "Baaz" },
        user: { id: random(16), name: "baaz", displayName: "Baaz" },
        challenge: random(32),
        pubKeyCredParams: [
          { type: "public-key", alg: -7 },
          { type: "public-key", alg: -257 },
        ],
        authenticatorSelection: { authenticatorAttachment: "platform", userVerification: "required", residentKey: "discouraged" },
        timeout: 60_000,
      },
    })) as PublicKeyCredential | null;
    if (!made) return false;
    await writeUnlock(b64url(new Uint8Array(made.rawId)));
    return true;
  } catch {
    return false;
  }
}

/** Asks the screen lock; true only when it verified the person. */
export async function confirmUnlock(): Promise<boolean> {
  const id = await readUnlock();
  if (id === undefined) return true;
  try {
    const got = (await navigator.credentials.get({
      publicKey: { challenge: random(32), allowCredentials: [{ type: "public-key", id: unb64url(id) }], userVerification: "required", timeout: 60_000 },
    })) as PublicKeyCredential | null;
    const data = got ? new Uint8Array((got.response as AuthenticatorAssertionResponse).authenticatorData) : null;
    // Flags byte: bit 2 is "user verified".
    return !!data && data.length > 32 && (data[32]! & 0x04) !== 0;
  } catch {
    return false;
  }
}

export const NOT_UNLOCKED: Outcome = { ok: false, code: "unlock", message: "Unlock wasn't confirmed; nothing was sent." };

/** Sends a decide; an answer other than Deny waits for the screen lock when the setting is on. */
export async function decide(link: MacLink, op: Extract<Op, { op: "decide" }>, answer: string): Promise<Outcome> {
  if (answer !== "deny" && !(await confirmUnlock())) return NOT_UNLOCKED;
  return link.command(op);
}

/** Sends a plan answer; accepting lets the agent act, so it waits for the screen lock like an approval. */
export async function answerPlan(link: MacLink, op: Extract<Op, { op: "plan" }>): Promise<Outcome> {
  if (op.action === "accept" && !(await confirmUnlock())) return NOT_UNLOCKED;
  return link.command(op);
}
