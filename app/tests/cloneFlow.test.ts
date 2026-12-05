import { test } from "node:test";
import assert from "node:assert/strict";
import { ringColors } from "../src/cloneFlowColors.ts";

test("ring colours start blue, pass violet and end green", () => {
  const hue = (p: number) => Number(/hsl\((\d+(?:\.\d+)?)/.exec(ringColors(p)[0])![1]);
  assert.equal(hue(0), 205);
  assert.equal(hue(50), 280);
  assert.equal(hue(100), 140);
  assert.equal(hue(-5), 205);
  assert.equal(hue(150), 140);
});
