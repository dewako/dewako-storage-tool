import { test } from "node:test";
import assert from "node:assert/strict";
import { waterFrames } from "../src/waterWipe.ts";

const points = (frame: string) =>
  frame.slice("polygon(".length, -1).split(",").map((p) => p.split(" ").map(parseFloat));

test("the water starts at the pour and ends covering the window", () => {
  const frames = waterFrames(150, 690, 1200, 720);
  assert.ok(points(frames[0]).every(([x, y]) => x === 150 && y === 690));
  // Every frame has the same number of points, so the browser can flow between them.
  assert.ok(frames.every((f) => points(f).length === points(frames[0]).length));
  const far = Math.hypot(1200 - 150, 690);
  assert.ok(points(frames[frames.length - 1]).every(([x, y]) => Math.hypot(x - 150, y - 690) >= far));
});
