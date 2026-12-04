import { test } from "node:test";
import assert from "node:assert/strict";
import { DEFAULT_LIMITS, findAlerts, newAlerts } from "../src/alerts.ts";

const healthy = { health: 100, temperature: 31, passed: true, badSectors: 0, volumes: [] };

test("a healthy drive raises nothing", () => {
  assert.deepEqual(findAlerts(healthy, DEFAULT_LIMITS), []);
});

test("limits are respected", () => {
  const found = findAlerts(
    { ...healthy, health: 89, temperature: 55, volumes: [{ letter: "C:", size: 100, free: 5 }] },
    DEFAULT_LIMITS,
  );
  assert.deepEqual(found.map((a) => a.key), ["health", "temperature", "space:C:"]);
});

test("an active problem is not repeated, but growing bad sectors are", () => {
  const first = findAlerts({ ...healthy, badSectors: 2 }, DEFAULT_LIMITS);
  assert.equal(newAlerts(first, first.map((a) => a.key)).length, 0);
  const worse = findAlerts({ ...healthy, badSectors: 5 }, DEFAULT_LIMITS);
  assert.equal(newAlerts(worse, first.map((a) => a.key)).length, 1);
});

test("an unread drive is not reported as failing", () => {
  assert.deepEqual(findAlerts({ volumes: [] }, DEFAULT_LIMITS), []);
});
