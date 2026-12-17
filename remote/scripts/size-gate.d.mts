export const BUDGET: number;
export interface Chunk {
  file: string;
  imports?: string[];
}
export function initialFiles(manifest: Record<string, Chunk>, entry?: string): string[];
export function gzipSize(bytes: Uint8Array): Promise<number>;
export function measure(
  manifest: Record<string, Chunk>,
  read: (file: string) => Uint8Array | Promise<Uint8Array>,
  budget?: number,
): Promise<{ files: { file: string; gzip: number }[]; total: number; over: boolean }>;
