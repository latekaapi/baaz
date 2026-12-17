// The 4 SAS bytes → 4 emoji, from the table the Mac reads too
// (remote/protocol/sas-emoji.txt: line n is byte n, "<emoji> <name>").
import table from "../../../protocol/sas-emoji.txt?raw";

export interface SasEmoji {
  emoji: string;
  name: string;
}

export const SAS_TABLE: readonly SasEmoji[] = table
  .split("\n")
  .filter((line) => line.length > 0)
  .map((line) => {
    const at = line.indexOf(" ");
    return { emoji: line.slice(0, at), name: line.slice(at + 1) };
  });

export function sasEmoji(sas: ArrayLike<number>): SasEmoji[] {
  return Array.from(sas, (byte) => SAS_TABLE[byte] ?? { emoji: "?", name: "unknown" });
}
