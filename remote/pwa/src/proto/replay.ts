// The replay window (spec §2.4), as the Mac keeps it (crates/baaz-remote
// replay.rs): up to 64 sender epochs with the highest counter seen in each.
// A frame is taken only when its counter is above that; a new epoch only
// when its timestamp is within 24 h of now and it is newer than the oldest
// remembered. Epochs are decimal strings (they pass 2^53).

export const MAX_EPOCHS = 64;
export const MAX_AGE_MS = 24 * 60 * 60 * 1000;

/** `[epoch, highest counter]`, oldest first: what is stored. */
export type WindowState = [string, number][];

const ms = (epoch: bigint) => Number(epoch >> 16n);

export class ReplayWindow {
  private epochs: [bigint, number][];

  constructor(state: WindowState = []) {
    this.epochs = state.flatMap(([e, c]) => (/^\d+$/.test(e) && Number.isSafeInteger(c) ? [[BigInt(e), c] as [bigint, number]] : []));
    this.epochs.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
  }

  /** Whether frame `ctr` of `epoch` would be taken at `now` (ms). */
  check(epoch: string, ctr: number, now: number): boolean {
    if (!/^\d+$/.test(epoch)) return false;
    const e = BigInt(epoch);
    const known = this.epochs.find(([k]) => k === e);
    if (known) return ctr > known[1];
    if (Math.abs(ms(e) - now) > MAX_AGE_MS) return false;
    const oldest = this.epochs[0];
    return !(oldest && e < oldest[0]);
  }

  /** Takes the frame if `check` allows it; false when it is refused. */
  accept(epoch: string, ctr: number, now: number): boolean {
    if (!this.check(epoch, ctr, now)) return false;
    const e = BigInt(epoch);
    const known = this.epochs.find(([k]) => k === e);
    if (known) known[1] = ctr;
    else {
      this.epochs.push([e, ctr]);
      this.epochs.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
      while (this.epochs.length > MAX_EPOCHS) this.epochs.shift();
    }
    return true;
  }

  state(): WindowState {
    return this.epochs.map(([e, c]) => [e.toString(), c]);
  }
}

/** A sender epoch for `nowMs`: unix ms ‖ 16 random bits, as a decimal string. */
export function senderEpoch(nowMs: number): string {
  const r = crypto.getRandomValues(new Uint16Array(1))[0]!;
  return ((BigInt(Math.max(0, Math.round(nowMs))) << 16n) | BigInt(r)).toString();
}
