/** `mute` lists kinds of alert that are never raised: the part of an alert's key before a colon. */
import { temp } from "./units.ts";

export type Limits = { temperature: number; health: number; space: number; mute?: string[] };
export const DEFAULT_LIMITS: Limits = { temperature: 55, health: 90, space: 90 };

export type DriveState = {
  health?: number;
  temperature?: number | null;
  passed?: boolean;
  badSectors?: number;
  /** The newest self-test's result as the drive words it, when the drive keeps a log. */
  lastTest?: { result: string; hours: number | null };
  volumes: { letter: string; size: number; free: number }[];
};

export type Alert = { key: string; level: "warn" | "crit"; text: string };

/** Whether a self-test result, as smartctl words it, is a failure ("Completed without error" is not). */
export const failedTest = (result: string) =>
  !/without error|in progress|never|aborted|interrupted/i.test(result) && /fail|error|fatal|unknown|electrical|servo|read/i.test(result);

/** What is wrong with a drive right now. Keys stay stable while the problem lasts. */
export function findAlerts(d: DriveState, limits: Limits): Alert[] {
  const alerts: Alert[] = [];
  const add = (key: string, level: Alert["level"], text: string) => alerts.push({ key, level, text });

  if (d.passed === false) add("failing", "crit", "The drive reports that it is failing. Back up now.");
  if (d.lastTest && failedTest(d.lastTest.result)) {
    // The power-on hour is part of the key, so a later failed test raises a fresh alert.
    add(`selftest:${d.lastTest.hours ?? ""}`, "crit", `The drive's last self-test failed: ${d.lastTest.result}.`);
  }
  if (d.badSectors) {
    // The count is part of the key, so growth raises a fresh alert.
    add(`sectors:${d.badSectors}`, "crit", `${d.badSectors} reallocated, pending or uncorrectable sectors.`);
  }
  if (d.health !== undefined && d.health < limits.health) {
    add("health", d.health < 60 ? "crit" : "warn", `Health is ${d.health}%.`);
  }
  if (d.temperature != null && d.temperature >= limits.temperature) {
    add("temperature", "warn", `Temperature is ${temp(d.temperature)} (limit ${temp(limits.temperature)}).`);
  }
  for (const v of d.volumes) {
    const used = v.size ? Math.round(((v.size - v.free) / v.size) * 100) : 0;
    if (used >= limits.space) add(`space:${v.letter}`, "warn", `Volume ${v.letter} is ${used}% full.`);
  }
  return alerts.filter((a) => !limits.mute?.includes(a.key.split(":")[0]));
}

/** Alerts that were not already active, so each problem notifies only once. */
export function newAlerts(current: Alert[], activeKeys: string[]): Alert[] {
  return current.filter((a) => !activeKeys.includes(a.key));
}
