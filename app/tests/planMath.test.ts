import { test } from "node:test";
import assert from "node:assert/strict";
import { MIB, firstFit, gaps, mb, swap } from "../src/planMath.ts";

test("gaps are 1 MB aligned and skip small ones", () => {
  const g = gaps([17408, 100 * MIB], [{ offset: MIB, length: 10 * MIB }, { offset: 20 * MIB + 512, length: 5 * MIB }]);
  assert.deepEqual(g, [{ offset: 11 * MIB, length: 9 * MIB }, { offset: 26 * MIB, length: 74 * MIB }]);
  assert.deepEqual(gaps([0, 10 * MIB], [{ offset: 0, length: 10 * MIB }]), []);
  assert.deepEqual(gaps([17408, 100 * MIB], [], 200 * MIB), []);
});

test("first fit", () => {
  const free = [{ offset: MIB, length: 5 * MIB }, { offset: 50 * MIB, length: 50 * MIB }];
  assert.deepEqual(firstFit(free, 10 * MIB), { offset: 50 * MIB, length: 10 * MIB });
  assert.equal(firstFit(free, 60 * MIB), null);
});

test("megabytes from text", () => {
  assert.equal(mb("300"), 300 * MIB);
  assert.equal(mb(" 7 "), 7 * MIB);
  assert.equal(mb("1.5"), null);
  assert.equal(mb("-3"), null);
  assert.equal(mb("x"), null);
});

test("swap moves one step and stays in bounds", () => {
  assert.deepEqual(swap([1, 2, 3], 0, 1), [2, 1, 3]);
  assert.deepEqual(swap([1, 2, 3], 0, -1), [1, 2, 3]);
  assert.deepEqual(swap([1, 2, 3], 2, 1), [1, 2, 3]);
});
