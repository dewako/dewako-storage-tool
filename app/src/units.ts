/** How numbers are written: set from Settings before the screens draw. */
export type SizeMode = "mixed" | "decimal" | "binary";
export type Units = { fahrenheit: boolean; sizes: SizeMode; isoDates: boolean };

let units: Units = { fahrenheit: false, sizes: "mixed", isoDates: false };

export function setUnits(next: Units) {
  units = next;
}

export const useFahrenheit = () => units.fahrenheit;

/** Degrees as the unit chosen, from Celsius. */
export const degrees = (c: number) => (units.fahrenheit ? Math.round((c * 9) / 5 + 32) : Math.round(c));
export const unitLabel = () => (units.fahrenheit ? "°F" : "°C");
export const temp = (c: number) => `${degrees(c)} ${unitLabel()}`;

/**
 * A size in bytes. In "mixed" mode each screen keeps the way it always wrote sizes (`legacy`);
 * otherwise every screen counts the same way: 1000-based GB, or 1024-based GiB.
 */
export function sized(bytes: number, legacy: () => string, gbDigits = 1): string {
  if (units.sizes === "mixed") return legacy();
  const [k, T, G, M] = units.sizes === "binary" ? [1024, "TiB", "GiB", "MiB"] : [1000, "TB", "GB", "MB"];
  if (bytes >= k ** 4) return `${(bytes / k ** 4).toFixed(1)} ${T}`;
  if (bytes >= k ** 3) return `${(bytes / k ** 3).toFixed(gbDigits)} ${G}`;
  return `${Math.round(bytes / k ** 2)} ${M}`;
}

const two = (n: number) => String(n).padStart(2, "0");

/** A date and time: as Windows writes them, or as 2026-12-31 23:59. */
export function dateTime(ms: number): string {
  const d = new Date(ms);
  return units.isoDates
    ? `${d.getFullYear()}-${two(d.getMonth() + 1)}-${two(d.getDate())} ${two(d.getHours())}:${two(d.getMinutes())}`
    : d.toLocaleString();
}
