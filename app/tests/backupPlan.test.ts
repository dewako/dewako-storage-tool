import { test } from "node:test";
import assert from "node:assert/strict";
import { defaultName, defaults, loadConfig, requestOf, savable, stepProblems, STEPS } from "../src/backupPlan.ts";

const day = new Date(2026, 11, 7);
const ok = { password: "", confirm: "", strength: 0, keySaved: false, destErrors: [], estimateOk: true };

test("ten wizard steps, review last", () => {
  assert.equal(STEPS.length, 10);
  assert.equal(STEPS[9], "Review");
});

test("default archive name carries the date", () => {
  assert.equal(defaultName(day), "Dewako_Backup_2026-12-07.dsb");
  assert.equal(defaults(day).name, "Dewako_Backup_2026-12-07.dsb");
});

test("defaults are safe: encrypted, verified, no forced dismount", () => {
  const c = defaults(day);
  assert.equal(c.encrypt, true);
  assert.equal(c.verify, "chunks");
  assert.equal(c.forceDismount, false);
  assert.equal(c.onError, "stop");
});

test("request: whole disk sends exclusions, not picks", () => {
  const c = { ...defaults(day), disk: 4, diskId: "abc", parts: [1], excluded: [2], folder: "E:\\b" };
  const r = requestOf(c, { password: "pw-1234567", recoveryKey: "KEY" });
  assert.deepEqual(r.source?.parts, []);
  assert.deepEqual(r.source?.excluded, [2]);
  assert.equal(r.destination, "E:\\b\\Dewako_Backup_2026-12-07.dsb");
  assert.equal(r.password, "pw-1234567");
  assert.equal(r.recovery_key, "KEY");
});

test("request: unencrypted sends no secrets", () => {
  const c = { ...defaults(day), disk: 4, encrypt: false };
  const r = requestOf(c, { password: "x", recoveryKey: "y" });
  assert.equal(r.password, null);
  assert.equal(r.recovery_key, null);
});

test("request: compression choices", () => {
  assert.deepEqual(requestOf({ ...defaults(day), compression: "zstd-high" }).compression, { algorithm: "zstd", level: 19, skip_random: true });
  assert.equal(requestOf({ ...defaults(day), compression: "lz4" }).compression.algorithm, "lz4");
  assert.equal(requestOf({ ...defaults(day), compression: "none" }).compression.algorithm, "none");
});

test("request: tags are split and trimmed", () => {
  assert.deepEqual(requestOf({ ...defaults(day), tags: " a, b ,,c " }).tags, ["a", "b", "c"]);
});

test("source step needs a disk, a partition or files", () => {
  assert.ok(stepProblems(0, defaults(day), ok).length > 0);
  assert.ok(stepProblems(0, { ...defaults(day), disk: 1, wholeDisk: false }, ok).length > 0);
  assert.deepEqual(stepProblems(0, { ...defaults(day), disk: 1 }, ok), []);
  assert.ok(stepProblems(0, { ...defaults(day), kind: "files" }, ok).length > 0);
});

test("encryption step: length, match, strength, recovery key saved", () => {
  const c = defaults(day);
  assert.ok(stepProblems(5, c, { ...ok, password: "short", confirm: "short" }).length > 0);
  assert.ok(stepProblems(5, c, { ...ok, password: "longenough1", confirm: "different1", strength: 70, keySaved: true }).length > 0);
  assert.ok(stepProblems(5, c, { ...ok, password: "aaaaaaaa", confirm: "aaaaaaaa", strength: 10, keySaved: true }).length > 0);
  assert.ok(stepProblems(5, c, { ...ok, password: "G00d-Pass-phrase", confirm: "G00d-Pass-phrase", strength: 80, keySaved: false }).length > 0);
  assert.deepEqual(stepProblems(5, c, { ...ok, password: "G00d-Pass-phrase", confirm: "G00d-Pass-phrase", strength: 80, keySaved: true }), []);
  assert.deepEqual(stepProblems(5, { ...c, encrypt: false }, ok), []);
});

test("destination step: folder, .dsb, characters, split size, engine errors", () => {
  const c = { ...defaults(day), folder: "E:\\" };
  assert.deepEqual(stepProblems(6, c, ok), []);
  assert.ok(stepProblems(6, { ...c, folder: "" }, ok).length > 0);
  assert.ok(stepProblems(6, { ...c, name: "x.zip" }, ok).length > 0);
  assert.ok(stepProblems(6, { ...c, name: "a?b.dsb" }, ok).length > 0);
  assert.ok(stepProblems(6, { ...c, splitMb: 10 }, ok).length > 0);
  assert.ok(stepProblems(6, { ...c, splitMb: -1 }, ok).length > 0, "custom chosen, box left empty");
  assert.deepEqual(stepProblems(6, { ...c, splitMb: 4000 }, ok), []);
  assert.deepEqual(stepProblems(6, c, { ...ok, destErrors: ["exists"] }), ["exists"]);
});

test("custom performance limits match the engine", () => {
  const c = { ...defaults(day), perfMode: "custom" as const };
  assert.deepEqual(stepProblems(7, c, ok), []);
  assert.ok(stepProblems(7, { ...c, custom: { ...c.custom, window: 4 } }, ok).length > 0);
  assert.ok(stepProblems(7, { ...c, custom: { ...c.custom, chunkMb: 3 } }, ok).length > 0);
});

test("saved configurations hold no secrets and no forced dismount", () => {
  const c = { ...defaults(day), forceDismount: true, disk: 3 };
  const saved = JSON.parse(JSON.stringify(savable(c)));
  assert.equal(saved.forceDismount, false);
  assert.ok(!("password" in saved) && !("recoveryKey" in saved));
  const back = loadConfig({ ...saved, name: "Dewako_Backup_2025-01-01.dsb", forceDismount: true, junk: 1 }, day)!;
  assert.equal(back.name, "Dewako_Backup_2026-12-07.dsb");
  assert.equal(back.forceDismount, false);
  assert.equal(back.disk, 3);
  assert.ok(!("junk" in back));
  assert.equal(loadConfig("nope", day), null);
  assert.equal(loadConfig({ name: "Mine.dsb", verify: 5 }, day)!.verify, "chunks");
});
