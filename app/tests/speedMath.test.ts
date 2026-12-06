import { test } from "node:test";
import assert from "node:assert/strict";
import { angleFor, arc, digits, iops, latency, scaleFor, speed, ticks } from "../src/speedMath.ts";

test("the dial grows to the next scale that holds the speed", () => {
  assert.equal(scaleFor(0), 50);
  assert.equal(scaleFor(52), 100);
  assert.equal(scaleFor(660), 1000);
  assert.equal(scaleFor(3356), 5000);
  assert.equal(scaleFor(99999), 20000);
});

test("the needle stays on the dial", () => {
  assert.equal(angleFor(0, 1000), 150);
  assert.equal(angleFor(500, 1000), 270);
  assert.equal(angleFor(1000, 1000), 390);
  assert.equal(angleFor(-5, 1000), 150);
  assert.equal(angleFor(5000, 1000), 390);
});

test("arcs over 180 degrees use the large-arc flag", () => {
  assert.match(arc(100, 100, 80, 150, 390), / 0 1 1 /);
  assert.match(arc(100, 100, 80, 150, 200), / 0 0 1 /);
});

test("ticks are short and even", () => {
  assert.deepEqual(ticks(5000).map((t) => t.label), ["0", "1.3k", "2.5k", "3.8k", "5k"]);
  assert.deepEqual(ticks(100).map((t) => t.label), ["0", "25", "50", "75", "100"]);
});

test("numbers are written for people", () => {
  assert.equal(speed(3356.4), "3356");
  assert.equal(speed(52.31), "52.3");
  assert.equal(speed(0.812), "0.81");
  assert.equal(speed(NaN), "0");
  assert.equal(iops(161085), "161.1k");
  assert.equal(iops(2363.2), "2.4k");
  assert.equal(iops(1_250_000), "1.25M");
  assert.equal(latency(78), "78 µs");
  assert.equal(latency(2489), "2.49 ms");
  assert.equal(latency(1_200_000), "1.20 s");
  assert.equal(digits("52.3", 6), "  52.3");
});
