import { test } from "node:test";
import assert from "node:assert/strict";
import { DEFAULT_LIMITS, findAlerts } from "../src/alerts.ts";
import { defaults } from "../src/backupPlan.ts";
import { DEFAULT_SETTINGS, backupPrefs, historySpacing, needsGate, inQuietHours, pruneHistory, readSettings } from "../src/settings.ts";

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
