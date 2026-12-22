import { test } from "node:test";
import assert from "node:assert/strict";
import { DEFAULT_LIMITS, failedTest, findAlerts } from "../src/alerts.ts";
import { defaults } from "../src/backupPlan.ts";
import { readDriveOptions, withOption } from "../src/driveOptions.ts";
import { DEFAULT_SETTINGS, latestSlot, backupPrefs, exportBundle, historySpacing, importBundle, keepLog, needsGate, reminderDue, inQuietHours, pruneHistory, readSettings } from "../src/settings.ts";

test("nothing stored gives the defaults, and bad values are repaired", () => {
  assert.deepEqual(readSettings(undefined), DEFAULT_SETTINGS);
  assert.deepEqual(readSettings({ temperature: 60, popups: false }), { ...DEFAULT_SETTINGS, temperature: 60, popups: false });
  const odd = readSettings({ temperature: 900, health: "x", pollSeconds: -5, quietFrom: 30, mute: ["health", "bogus", 4] });
  assert.equal(odd.temperature, 100);
  assert.equal(odd.health, DEFAULT_SETTINGS.health);
  assert.equal(odd.pollSeconds, 0);
  assert.equal(odd.quietFrom, 23);
  assert.deepEqual(odd.mute, ["health"]);
});

test("quiet hours work across midnight and can be off", () => {
  const night = { quietOn: true, quietFrom: 22, quietTo: 7 };
  assert.ok(inQuietHours(night, 23) && inQuietHours(night, 3) && !inQuietHours(night, 7) && !inQuietHours(night, 12));
  const day = { quietOn: true, quietFrom: 9, quietTo: 17 };
  assert.ok(inQuietHours(day, 9) && !inQuietHours(day, 17));
  assert.ok(!inQuietHours({ ...night, quietOn: false }, 23));
  assert.ok(!inQuietHours({ quietOn: true, quietFrom: 5, quietTo: 5 }, 5));
});

test("muted kinds of alert are not raised, the others are", () => {
  const drive = { health: 50, temperature: 70, passed: true, badSectors: 3, volumes: [{ letter: "C:", size: 100, free: 1 }] };
  const keys = (mute: string[]) => findAlerts(drive, { ...DEFAULT_LIMITS, mute }).map((a) => a.key.split(":")[0]);
  assert.deepEqual(keys([]), ["sectors", "health", "temperature", "space"]);
  assert.deepEqual(keys(["sectors", "space"]), ["health", "temperature"]);
});

test("temperature history is cut to the days kept", () => {
  const now = 10 * 86_400_000;
  const points = [{ t: now - 3 * 86_400_000 }, { t: now - 3_600_000 }, { t: now }];
  assert.equal(pruneHistory(points, 1, now).length, 2);
  assert.equal(pruneHistory(points, 7, now).length, 3);
  assert.equal(historySpacing(1) >= 55_000, true);
  assert.equal(historySpacing(30) > historySpacing(1), true);
});

test("the safety and backup defaults are repaired and reach a new backup", () => {
  const s = readSettings({ backupCompression: "bogus", backupVerify: "readback", backupSplitMb: 10, typeToConfirm: true, backupFolder: "E:\\Backups" });
  assert.equal(s.backupCompression, DEFAULT_SETTINGS.backupCompression);
  assert.equal(s.backupVerify, "readback");
  assert.equal(s.backupSplitMb, 64);
  assert.ok(s.typeToConfirm && needsGate(s) && !needsGate(DEFAULT_SETTINGS));
  const c = defaults(new Date(2026, 11, 1), backupPrefs(s));
  assert.deepEqual([c.compression, c.verify, c.splitMb, c.encrypt, c.folder], ["zstd", "readback", 64, true, "E:\\Backups"]);
  assert.equal(defaults(new Date(2026, 11, 1)).verify, "chunks");
});

test("drive options keep only known fields and drop empty entries", () => {
  const o = readDriveOptions({ A: { nickname: "  Travel  ", hidden: true, extra: 1 }, B: { nickname: " " }, C: "x", D: { mute: true } });
  assert.deepEqual(o, { A: { nickname: "Travel", hidden: true }, D: { mute: true } });
  assert.deepEqual(withOption(o, "A", { hidden: false, nickname: "" }), { D: { mute: true } });
  assert.deepEqual(withOption({}, "Z", { mute: true }), { Z: { mute: true } });
});

test("reminders, alert history and backup performance follow the settings", () => {
  const h = 3_600_000;
  assert.ok(reminderDue(0, 2, 2 * h) && !reminderDue(0, 2, h) && !reminderDue(0, 0, 99 * h) && !reminderDue(undefined, 2, 9 * h));
  const log = [{ t: 100 * 86_400_000 }, { t: 40 * 86_400_000 }, { t: 1 }];
  assert.equal(keepLog(log, 30, 100 * 86_400_000).length, 1);
  assert.equal(keepLog(log, 0, 100 * 86_400_000).length, 3);
  assert.equal(backupPrefs(DEFAULT_SETTINGS).perfMode, undefined);
  const p = backupPrefs({ ...DEFAULT_SETTINGS, backupWorkers: 8, backupBackground: true });
  assert.deepEqual([p.perfMode, p.custom?.workers, p.custom?.background], ["custom", 8, true]);
});

test("settings export and import round-trip, and a stranger's file is refused", () => {
  const s = { ...DEFAULT_SETTINGS, temperature: 61, typeToConfirm: true };
  const back = importBundle(exportBundle(s, { A: { nickname: "X" } }, "dark"));
  assert.deepEqual(back, { settings: s, drives: { A: { nickname: "X" } }, theme: "dark" });
  assert.equal(importBundle("{\"kind\":\"other\"}"), null);
  assert.equal(importBundle("not json"), null);
});

test("scheduled checks are due at the most recent slot", () => {
  const at = (d: number, h: number) => new Date(2026, 11, d, h, 30).getTime();
  const slot = (d: number, h: number) => new Date(2026, 11, d, h, 0).getTime();
  assert.equal(latestSlot(new Date(at(16, 5)), "daily", 3), slot(16, 3));
  assert.equal(latestSlot(new Date(at(16, 2)), "daily", 3), slot(15, 3));
  // 2026-12-20 is a Sunday.
  assert.equal(latestSlot(new Date(at(23, 12)), "weekly", 3), slot(20, 3));
  assert.equal(latestSlot(new Date(at(20, 2)), "weekly", 3), slot(13, 3));
});

test("a failed self-test is an alert; a good or stopped one is not", () => {
  assert.ok(failedTest("Completed: read failure") && failedTest("Completed: electrical failure"));
  assert.ok(!failedTest("Completed without error") && !failedTest("Aborted by host") && !failedTest("Self-test routine in progress"));
  const drive = { health: 100, temperature: 30, passed: true, badSectors: 0, volumes: [] };
  const keys = (result: string) => findAlerts({ ...drive, lastTest: { result, hours: 7611 } }, DEFAULT_LIMITS).map((a) => a.key);
  assert.deepEqual(keys("Completed: read failure"), ["selftest:7611"]);
  assert.deepEqual(keys("Completed without error"), []);
  assert.deepEqual(findAlerts({ ...drive, lastTest: { result: "Completed: read failure", hours: 1 } }, { ...DEFAULT_LIMITS, mute: ["selftest"] }), []);
});
