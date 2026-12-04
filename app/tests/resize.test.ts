import { test } from "node:test";
import assert from "node:assert/strict";
import { resizeRange } from "../src/resize.ts";

const MB = 1048576;
const part = (offset: number, size: number, free: number | null) =>
  ({ offset: offset * MB, size: size * MB, free: free == null ? null : free * MB });

test("a partition can shrink to its used space and grow up to the next one", () => {
  const first = part(1, 100, 40);
  assert.deepEqual(resizeRange(first, [first, part(201, 50, 0)], 1000 * MB), { min: 60, current: 100, max: 200 });
});

test("the last partition stops before the end of the disk; unknown usage cannot shrink", () => {
  const only = part(1, 100, null);
  assert.deepEqual(resizeRange(only, [only], 500 * MB), { min: 100, current: 100, max: 498 });
});
