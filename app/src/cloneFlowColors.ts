/** Ring colours for the clone animation. */
/** Colours move from blue through violet to green as the copy fills. */
export function ringColors(percent: number): [string, string] {
  const p = Math.min(100, Math.max(0, percent));
  const hue = p < 50 ? 205 + p * 1.5 : 280 - (p - 50) * 2.8; // 205 → 280 → 140
  return [`hsl(${hue} 85% 55%)`, `hsl(${(hue + 70) % 360} 90% 60%)`];
}
