import { DEFAULT_LIMITS, type Limits } from "./alerts.ts";
import type { BackupPrefs, CompressionChoice, VerifyLevel } from "./backupPlan.ts";
import { readDriveOptions, type DriveOptions } from "./driveOptions.ts";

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
  /** Hours before an alert that is still active is announced again; 0 never repeats it. */
  remindHours: number;
  /** Days the alert history is kept; 0 keeps the latest 100 whatever their age. */
  alertLogDays: number;
  /** Open on the tab and drive that were last used. */
  reopenLast: boolean;
  /** Ask before the app is closed while a backup, restore or clone is running. */
  confirmQuit: boolean;
  /** Keep Windows from sleeping while such a job runs. */
  keepAwake: boolean;
  /** Where the speed test starts. */
  speedSeconds: number;
  speedWrites: boolean;
  speedAcross: boolean;
  /** Worker threads for a new backup; 0 lets the app choose. */
  backupWorkers: number;
  /** Lower the app's CPU and disk priority during a backup. */
  backupBackground: boolean;
  /** Units: Fahrenheit, how sizes are counted, and how dates are written. */
  fahrenheit: boolean;
  sizeUnits: "mixed" | "decimal" | "binary";
  isoDates: boolean;
  /** Text size in percent, and tighter spacing. */
  textSize: number;
  compact: boolean;
  /** Sidebar tabs left out of the menu (never Settings). */
  hiddenTabs: number[];
  /** Printed on the drive reports. The logo is a small picture kept as a data address. */
  reportCompany: string;
  reportFooter: string;
  reportLogo: string;
  /** Keep running in the notification area when the window is closed. */
  trayMode: boolean;
  /** Short self-tests of every drive on a schedule, while the app is running. */
  scheduleChecks: "off" | "daily" | "weekly";
  scheduleHour: number;
};

export const TEXT_SIZES = [90, 100, 110, 125];
export const MAX_LOGO = 150_000;

const COMPRESSIONS: CompressionChoice[] = ["none", "lz4", "zstd", "zstd-high"];
const VERIFIES: VerifyLevel[] = ["none", "structure", "chunks", "readback"];

export const ALERT_KINDS: [string, string][] = [
  ["failing", "The drive reports that it is failing"],
  ["sectors", "Reallocated, pending or uncorrectable sectors"],
  ["health", "Health below the limit"],
  ["temperature", "Temperature at or above the limit"],
  ["space", "A volume is nearly full"],
  ["selftest", "A drive's last self-test failed"],
];

export const DEFAULT_SETTINGS: Settings = {
  ...DEFAULT_LIMITS, mute: [], popups: true, quietOn: false, quietFrom: 22, quietTo: 7,
  pollSeconds: 60, usbAuto: true, usbWide: true, historyDays: 1, reduceMotion: false,
  lockWindowsDisk: false, typeToConfirm: false, backupReminder: false,
  backupCompression: "zstd", backupVerify: "chunks", backupSplitMb: 0, backupEncrypt: true, backupFolder: "",
  verifyRestore: true, verifyClone: true,
  remindHours: 0, alertLogDays: 0, reopenLast: false, confirmQuit: true, keepAwake: true,
  speedSeconds: 5, speedWrites: true, speedAcross: false, backupWorkers: 0, backupBackground: false,
  fahrenheit: false, sizeUnits: "mixed", isoDates: false, textSize: 100, compact: false, hiddenTabs: [],
  reportCompany: "", reportFooter: "", reportLogo: "", trayMode: false, scheduleChecks: "off", scheduleHour: 3,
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
    remindHours: whole(r.remindHours, 0, 168, d.remindHours),
    alertLogDays: whole(r.alertLogDays, 0, 365, d.alertLogDays),
    reopenLast: flag(r.reopenLast, d.reopenLast),
    confirmQuit: flag(r.confirmQuit, d.confirmQuit),
    keepAwake: flag(r.keepAwake, d.keepAwake),
    speedSeconds: whole(r.speedSeconds, 1, 60, d.speedSeconds),
    speedWrites: flag(r.speedWrites, d.speedWrites),
    speedAcross: flag(r.speedAcross, d.speedAcross),
    backupWorkers: whole(r.backupWorkers, 0, 64, d.backupWorkers),
    backupBackground: flag(r.backupBackground, d.backupBackground),
    fahrenheit: flag(r.fahrenheit, d.fahrenheit),
    sizeUnits: r.sizeUnits === "decimal" || r.sizeUnits === "binary" ? r.sizeUnits : "mixed",
    isoDates: flag(r.isoDates, d.isoDates),
    textSize: TEXT_SIZES.includes(r.textSize as number) ? (r.textSize as number) : 100,
    compact: flag(r.compact, d.compact),
    hiddenTabs: Array.isArray(r.hiddenTabs) ? [...new Set(r.hiddenTabs.filter((n): n is number => Number.isInteger(n) && n >= 1 && n <= 12))] : [],
    reportCompany: typeof r.reportCompany === "string" ? r.reportCompany.slice(0, 80) : "",
    reportFooter: typeof r.reportFooter === "string" ? r.reportFooter.slice(0, 200) : "",
    trayMode: flag(r.trayMode, d.trayMode),
    scheduleChecks: r.scheduleChecks === "daily" || r.scheduleChecks === "weekly" ? r.scheduleChecks : "off",
    scheduleHour: whole(r.scheduleHour, 0, 23, d.scheduleHour),
    reportLogo: typeof r.reportLogo === "string" && /^data:image\/(png|jpeg|gif|webp|svg\+xml);base64,[A-Za-z0-9+/=]+$/.test(r.reportLogo) && r.reportLogo.length <= MAX_LOGO * 1.4 ? r.reportLogo : "",
  };
}

/** The most recent moment a scheduled check was due: this hour today (or the last Sunday) at the hour chosen. */
export function latestSlot(now: Date, mode: "daily" | "weekly", hour: number): number {
  const slot = new Date(now.getFullYear(), now.getMonth(), now.getDate(), hour, 0, 0, 0);
  if (mode === "weekly") slot.setDate(slot.getDate() - slot.getDay());
  while (slot.getTime() > now.getTime()) slot.setDate(slot.getDate() - (mode === "weekly" ? 7 : 1));
  return slot.getTime();
}

/** Alert history entries newest first, cut to the days kept (0: only the count limit applies). */
export function keepLog<T extends { t: number }>(entries: T[], days: number, now = Date.now()): T[] {
  return entries.filter((e) => !days || e.t >= now - days * 86_400_000).slice(0, 100);
}

/** Whether an alert that was announced at `last` is due to be announced again. */
export const reminderDue = (last: number | undefined, hours: number, now = Date.now()) =>
  hours > 0 && last !== undefined && now - last >= hours * 3_600_000;

/** Everything the Settings tab keeps, as the text of an export file. */
export function exportBundle(settings: Settings, drives: DriveOptions, theme: string): string {
  return JSON.stringify({ app: "Dewako Storage Suite", kind: "settings", version: 1, settings, drives, theme }, null, 2);
}

/** The settings out of an export file, repaired; null when it is not one of ours. */
export function importBundle(text: string): { settings: Settings; drives: DriveOptions; theme: string } | null {
  try {
    const b = JSON.parse(text);
    if (!b || b.kind !== "settings" || typeof b.settings !== "object") return null;
    return { settings: readSettings(b.settings), drives: readDriveOptions(b.drives),
      theme: ["system", "light", "dark"].includes(b.theme) ? b.theme : "system" };
  } catch {
    return null;
  }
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
export function backupPrefs(s: Settings = currentSettings()): BackupPrefs {
  const prefs: BackupPrefs = { compression: s.backupCompression, verify: s.backupVerify, splitMb: s.backupSplitMb, encrypt: s.backupEncrypt, folder: s.backupFolder };
  if (s.backupWorkers > 0 || s.backupBackground) {
    // Either choice is made through the custom performance settings.
    prefs.perfMode = "custom";
    prefs.custom = { chunkMb: 4, workers: s.backupWorkers || 4, readers: 2, window: 16, background: s.backupBackground };
  }
  return prefs;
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
