import { DEFAULT_LIMITS, type Limits } from "./alerts.ts";

/** Everything the Settings tab changes. It is kept on this computer by the app. */
export type Settings = Limits & {
  /** Windows notifications for new alerts. */
  popups: boolean;
  /** No notifications between these hours (alerts are still recorded). */
  quietOn: boolean;
  quietFrom: number;
  quietTo: number;
  /** Seconds between background readings of the drives; 0 is only when asked. */
  pollSeconds: number;
  /** Read a USB drive's health when it is plugged in, without being asked. */
  usbAuto: boolean;
  /** When the quick queries get no answer, try the wider search once. */
  usbWide: boolean;
  /** How many days of temperature readings are kept for each drive. */
  historyDays: number;
  reduceMotion: boolean;
};

export const ALERT_KINDS: [string, string][] = [
  ["failing", "The drive reports that it is failing"],
  ["sectors", "Reallocated, pending or uncorrectable sectors"],
  ["health", "Health below the limit"],
  ["temperature", "Temperature at or above the limit"],
  ["space", "A volume is nearly full"],
];

export const DEFAULT_SETTINGS: Settings = {
  ...DEFAULT_LIMITS, mute: [], popups: true, quietOn: false, quietFrom: 22, quietTo: 7,
  pollSeconds: 60, usbAuto: true, usbWide: true, historyDays: 1, reduceMotion: false,
};

const whole = (v: unknown, lo: number, hi: number, fallback: number) =>
  typeof v === "number" && Number.isFinite(v) ? Math.min(hi, Math.max(lo, Math.round(v))) : fallback;
const flag = (v: unknown, fallback: boolean) => (typeof v === "boolean" ? v : fallback);

/** Settings from what was stored: anything missing or out of range falls back to the default. */
export function readSettings(raw: unknown): Settings {
  const r = (raw && typeof raw === "object" ? raw : {}) as Record<string, unknown>;
  const d = DEFAULT_SETTINGS;
  const kinds = ALERT_KINDS.map(([k]) => k);
  return {
    temperature: whole(r.temperature, 1, 100, d.temperature),
    health: whole(r.health, 1, 100, d.health),
    space: whole(r.space, 1, 100, d.space),
    mute: Array.isArray(r.mute) ? r.mute.filter((k): k is string => typeof k === "string" && kinds.includes(k)) : [],
    popups: flag(r.popups, d.popups),
    quietOn: flag(r.quietOn, d.quietOn),
    quietFrom: whole(r.quietFrom, 0, 23, d.quietFrom),
    quietTo: whole(r.quietTo, 0, 23, d.quietTo),
    pollSeconds: whole(r.pollSeconds, 0, 3600, d.pollSeconds),
    usbAuto: flag(r.usbAuto, d.usbAuto),
    usbWide: flag(r.usbWide, d.usbWide),
    historyDays: whole(r.historyDays, 1, 30, d.historyDays),
    reduceMotion: flag(r.reduceMotion, d.reduceMotion),
  };
}

/** Whether notifications are held back at this hour (0 to 23). The span may cross midnight. */
export function inQuietHours(s: Pick<Settings, "quietOn" | "quietFrom" | "quietTo">, hour: number): boolean {
  if (!s.quietOn || s.quietFrom === s.quietTo) return false;
  return s.quietFrom < s.quietTo ? hour >= s.quietFrom && hour < s.quietTo : hour >= s.quietFrom || hour < s.quietTo;
}

const MAX_POINTS = 1500;
const DAY = 86_400_000;

/** How far apart readings are kept, so that the chosen days fit in a bounded number of points. */
export const historySpacing = (days: number) => Math.max(55_000, (days * DAY) / MAX_POINTS);

/** The readings from the last `days` days, newest points kept if there are too many. */
export function pruneHistory<T extends { t: number }>(points: T[], days: number, now = Date.now()): T[] {
  return points.filter((p) => p.t >= now - days * DAY).slice(-MAX_POINTS);
}
