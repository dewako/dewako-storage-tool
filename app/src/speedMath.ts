/** Scale steps for the speedometer, in MB/s: the dial grows to the next one that fits. */
export const SCALES = [50, 100, 200, 500, 1000, 2000, 5000, 10000, 20000];

/** The smallest scale that holds `value` (the largest one if none does). */
export function scaleFor(value: number): number {
  return SCALES.find((s) => value <= s) ?? SCALES[SCALES.length - 1];
}

/** The dial sweeps 240°, from 150° (lower left) clockwise to 30° (lower right). */
export const SWEEP = 240;
export const START = 150;

/** Needle angle in degrees (SVG, clockwise from the x axis) for `value` on `max`. */
export function angleFor(value: number, max: number): number {
  const share = Math.min(1, Math.max(0, value / max));
  return START + share * SWEEP;
}

/** A point on a circle of radius `r` around (cx, cy) at `deg`. */
export function polar(cx: number, cy: number, r: number, deg: number): [number, number] {
  const a = (deg * Math.PI) / 180;
  return [cx + r * Math.cos(a), cy + r * Math.sin(a)];
}

/** An SVG arc path from `from` to `to` degrees, clockwise. */
export function arc(cx: number, cy: number, r: number, from: number, to: number): string {
  const [x1, y1] = polar(cx, cy, r, from);
  const [x2, y2] = polar(cx, cy, r, to);
  const large = to - from > 180 ? 1 : 0;
  return `M ${x1.toFixed(2)} ${y1.toFixed(2)} A ${r} ${r} 0 ${large} 1 ${x2.toFixed(2)} ${y2.toFixed(2)}`;
}

/** Tick labels: five even steps, written short (1.5k for 1500). */
export function ticks(max: number): { value: number; label: string }[] {
  return [0, 0.25, 0.5, 0.75, 1].map((f) => {
    const value = max * f;
    const label = value >= 1000 ? `${+(value / 1000).toFixed(1)}k` : `${+value.toFixed(1)}`;
    return { value, label };
  });
}

/** MB/s with sensible digits: 3356, 660, 52.3, 0.81. */
export function speed(mbs: number): string {
  if (!Number.isFinite(mbs) || mbs <= 0) return "0";
  return mbs >= 100 ? Math.round(mbs).toString() : mbs >= 10 ? mbs.toFixed(1) : mbs.toFixed(2);
}

/** IOPS short: 161085 → 161.1k. */
export function iops(n: number): string {
  if (!Number.isFinite(n) || n <= 0) return "0";
  return n >= 1e6 ? `${(n / 1e6).toFixed(2)}M` : n >= 1e3 ? `${(n / 1e3).toFixed(1)}k` : Math.round(n).toString();
}

/** Latency from microseconds: 78 µs, 2.49 ms, 1.20 s. */
export function latency(us: number): string {
  if (us >= 1e6) return `${(us / 1e6).toFixed(2)} s`;
  if (us >= 1000) return `${(us / 1000).toFixed(2)} ms`;
  return `${Math.round(us)} µs`;
}

/** Digits for a seven-segment style readout: always `width` characters, padded. */
export function digits(value: string, width: number): string {
  return value.length >= width ? value : " ".repeat(width - value.length) + value;
}
