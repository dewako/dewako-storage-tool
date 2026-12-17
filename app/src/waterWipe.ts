// The shape of water poured on a flat floor: it starts where it is poured, runs out in uneven
// fingers that lead and lag, and ends covering everything.

const POINTS = 180, STEPS = 30;
/** The fingers: how many go round the edge, how strong each set is, and where it starts. */
const FINGERS = [[3, 0.55, 1.9], [5, 0.3, 4.4], [8, 0.13, 0.7]];

/** Clip paths for a pour at (x, y) that spreads over a window of the given size. */
export function waterFrames(x: number, y: number, width: number, height: number): string[] {
  const reach = Math.hypot(Math.max(x, width - x), Math.max(y, height - y)) * 1.02;
  return Array.from({ length: STEPS + 1 }, (_, step) => {
    const t = step / STEPS;
    // Fast as it lands, then slower as it thins out.
    const spread = reach * (1 - (1 - t) ** 1.7);
    // The fingers are strongest early on, and the water levels out by the end.
    const unevenness = 0.55 * (1 - t) ** 0.8;
    const points = Array.from({ length: POINTS }, (_, i) => {
      const angle = (i / POINTS) * Math.PI * 2;
      // Each set of fingers creeps round a little as the pool grows.
      const finger = FINGERS.reduce((sum, [count, size, start]) => sum + size * Math.sin(count * angle + start + t * 2), 0);
      const r = spread * (1 + unevenness * finger);
      return `${(x + r * Math.cos(angle)).toFixed(1)}px ${(y + r * Math.sin(angle)).toFixed(1)}px`;
    });
    return `polygon(${points.join(",")})`;
  });
}
