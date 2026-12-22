import { DEFAULT_LIMITS, type Limits } from "./alerts.ts";
import type { CompressionChoice, VerifyLevel } from "./backupPlan.ts";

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
  /** No change of any kind to the disk Windows runs from, from the partition tools. */
  lockWindowsDisk: boolean;
  /** Changes to a disk's partitions also need its number typed. */
  typeToConfirm: boolean;
  /** Changes to a disk's partitions also need a tick to say it is backed up. */
  backupReminder: boolean;
  /** What a new backup starts with; each can still be changed in the wizard. */
  backupCompression: CompressionChoice;
  backupVerify: VerifyLevel;
  backupSplitMb: number;
  backupEncrypt: boolean;
  backupFolder: string;
  /** Whether restore and clone start with "verify afterwards" ticked. */
  verifyRestore: boolean;
  verifyClone: boolean;
};

const COMPRESSIONS: CompressionChoice[] = ["none", "lz4", "zstd", "zstd-high"];
const VERIFIES: VerifyLevel[] = ["none", "structure", "chunks", "readback"];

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
  lockWindowsDisk: false, typeToConfirm: false, backupReminder: false,
  backupCompression: "zstd", backupVerify: "chunks", backupSplitMb: 0, backupEncrypt: true, backupFolder: "",
  verifyRestore: true, verifyClone: true,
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
    lockWindowsDisk: flag(r.lockWindowsDisk, d.lockWindowsDisk),
    typeToConfirm: flag(r.typeToConfirm, d.typeToConfirm),
    backupReminder: flag(r.backupReminder, d.backupReminder),
    backupCompression: COMPRESSIONS.find((c) => c === r.backupCompression) ?? d.backupCompression,
    backupVerify: VERIFIES.find((v) => v === r.backupVerify) ?? d.backupVerify,
    backupSplitMb: r.backupSplitMb === 0 ? 0 : whole(r.backupSplitMb, 64, 1_000_000, d.backupSplitMb),
    backupEncrypt: flag(r.backupEncrypt, d.backupEncrypt),
    backupFolder: typeof r.backupFolder === "string" ? r.backupFolder.slice(0, 400) : d.backupFolder,
    verifyRestore: flag(r.verifyRestore, d.verifyRestore),
    verifyClone: flag(r.verifyClone, d.verifyClone),
  };
}

/** The settings as they are kept now, for screens that are not passed them. */
export function currentSettings(): Settings {
  try {
    return readSettings(JSON.parse(globalThis.localStorage?.getItem("settings") ?? "null"));
  } catch {
    return readSettings(null);
  }
}

/** What a new backup starts with, from the settings. */
export function backupPrefs(s: Settings = currentSettings()) {
  return { compression: s.backupCompression, verify: s.backupVerify, splitMb: s.backupSplitMb, encrypt: s.backupEncrypt, folder: s.backupFolder };
}

/** Whether a partition change needs more than a click: the typed number or the backup tick. */
export const needsGate = (s: Pick<Settings, "typeToConfirm" | "backupReminder">) => s.typeToConfirm || s.backupReminder;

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
