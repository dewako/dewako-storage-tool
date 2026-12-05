import { test } from "node:test";
import assert from "node:assert/strict";
import { partitionUnsuitable, unsuitable, type Disk, type Part } from "../src/cloneTarget.ts";

const disk = (number: number, size: number, extra: Partial<Disk> = {}): Disk =>
  ({ number, id: `D${number}`, model: "Disk", size, system: false, readonly: false, sector: 512, ...extra });
const part = (number: number, offset: number, size: number, extra: Partial<Part> = {}): Part =>
  ({ number, offset, size, type: "Basic", letter: "", label: "", fs: "NTFS", locked: false, ...extra });

test("only a writable, large enough disk with the same sector size can be a target", () => {
  const source = disk(1, 1000);
  assert.equal(unsuitable(source, disk(2, 1000)), "");
  assert.equal(unsuitable(source, disk(2, 5000)), "");
  assert.equal(unsuitable(source, disk(2, 5000, { slow: true })), "");
  assert.match(unsuitable(source, source), /source/);
  assert.match(unsuitable(source, disk(2, 999)), /Smaller/);
  assert.match(unsuitable(source, disk(0, 5000, { system: true })), /Windows/);
  assert.match(unsuitable(source, disk(2, 5000, { readonly: true })), /Read-only/);
  assert.match(unsuitable(source, disk(2, 5000, { sector: 4096 })), /4096-byte sectors/);
  assert.match(unsuitable(undefined, disk(2, 5000)), /not found/);
  assert.match(unsuitable(source, disk(2, 5000, { responding: false })), /Not responding/);
  assert.match(unsuitable(disk(1, 1000, { responding: false }), disk(2, 5000)), /source drive is not responding/);
});

test("a partition can go onto a large enough ordinary partition with sectors no larger", () => {
  const source = disk(1, 10000);
  const from = part(1, 100, 1000);
  assert.equal(partitionUnsuitable(source, from, disk(2, 9000), part(1, 100, 1000)), "");
  assert.equal(partitionUnsuitable(source, from, source, part(2, 2000, 3000)), "");
  assert.equal(partitionUnsuitable(disk(1, 10000, { sector: 4096 }), from, disk(2, 9000), part(1, 100, 1000)), "");
  assert.match(partitionUnsuitable(source, from, source, from), /source partition/);
  assert.match(partitionUnsuitable(source, from, disk(2, 9000), part(1, 100, 999)), /Smaller/);
  assert.match(partitionUnsuitable(source, from, disk(2, 9000), part(1, 100, 5000, { type: "Recovery" })), /protected/);
  assert.match(partitionUnsuitable(source, from, disk(2, 9000), part(1, 100, 5000, { locked: true })), /protected/);
  assert.match(partitionUnsuitable(source, from, disk(0, 9000, { system: true }), part(1, 100, 5000)), /Windows/);
  assert.match(partitionUnsuitable(source, from, disk(2, 9000, { sector: 4096 }), part(1, 100, 5000)), /4096-byte/);
  assert.match(partitionUnsuitable(source, undefined, disk(2, 9000), part(1, 100, 5000)), /source partition first/);
});
