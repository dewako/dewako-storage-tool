import { test } from "node:test";
import assert from "node:assert/strict";
import { unsuitable, type Disk } from "../src/cloneTarget.ts";

const disk = (number: number, size: number, extra: Partial<Disk> = {}): Disk =>
  ({ number, id: `D${number}`, model: "Disk", size, system: false, readonly: false, sector: 512, ...extra });

test("only a writable, large enough disk with the same sector size can be a target", () => {
  const source = disk(1, 1000);
  assert.equal(unsuitable(source, disk(2, 1000)), "");
  assert.equal(unsuitable(source, disk(2, 5000)), "");
  assert.match(unsuitable(source, source), /source/);
  assert.match(unsuitable(source, disk(2, 999)), /Smaller/);
  assert.match(unsuitable(source, disk(0, 5000, { system: true })), /Windows/);
  assert.match(unsuitable(source, disk(2, 5000, { readonly: true })), /Read-only/);
  assert.match(unsuitable(source, disk(2, 5000, { sector: 4096 })), /sector size/);
  assert.match(unsuitable(undefined, disk(2, 5000)), /not found/);
  assert.match(unsuitable(source, disk(2, 5000, { responding: false })), /Not responding/);
  assert.match(unsuitable(disk(1, 1000, { responding: false }), disk(2, 5000)), /source drive is not responding/);
});
