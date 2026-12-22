import { sized } from "./units.ts";

/** Layout arithmetic for the operation planner. Sizes are bytes. */
export const MIB = 1048576;

export type Span = { offset: number; length: number };

/** Free gaps in `usable` between `taken` spans, on 1 MB boundaries, at least `min` long. */
export function gaps(usable: [number, number], taken: Span[], min = MIB): Span[] {
  const used = [...taken].sort((a, b) => a.offset - b.offset);
  used.push({ offset: usable[1], length: 0 });
  const out: Span[] = [];
  let cursor = usable[0];
  for (const t of used) {
    const at = Math.ceil(cursor / MIB) * MIB;
    const end = Math.floor(Math.min(t.offset, usable[1]) / MIB) * MIB;
    if (end > at && end - at >= min) out.push({ offset: at, length: end - at });
    cursor = Math.max(cursor, t.offset + t.length);
  }
  return out;
}

/** The first gap that holds `length` bytes, or null. */
export function firstFit(free: Span[], length: number): Span | null {
  const g = free.find((f) => f.length >= length);
  return g ? { offset: g.offset, length } : null;
}

/** Whole megabytes from text, or null. */
export function mb(text: string): number | null {
  const n = Number(text.trim());
  return Number.isFinite(n) && n > 0 && Number.isInteger(n) ? n * MIB : null;
}

export const size = (b: number) => sized(b, () => (b >= 1073741824 ? `${(b / 1073741824).toFixed(1)} GB` : `${Math.round(b / MIB)} MB`));

/** Percent of `total` as a CSS width. */
export const share = (n: number, total: number) => `${Math.max(0, (n / total) * 100).toFixed(3)}%`;

/** Moves item `i` one place up (-1) or down (+1). */
export function swap<T>(list: T[], i: number, by: -1 | 1): T[] {
  const j = i + by;
  if (j < 0 || j >= list.length) return list;
  const out = [...list];
  [out[i], out[j]] = [out[j], out[i]];
  return out;
}
