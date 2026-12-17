import { test } from "node:test";
import assert from "node:assert/strict";
import { undeleteMessage } from "../src/undeleteMessage.ts";

test("an incomplete search that finds nothing speaks only for what it searched", () => {
  assert.equal(undeleteMessage(0, "E:", true), "No deleted files were found in the parts of E: that could be searched.");
  assert.equal(undeleteMessage(0, "E:\\Photos", true), "No deleted files were found in the parts of E:\\Photos that could be searched.");
});

test("a complete search that finds nothing says none are recorded", () => {
  assert.equal(undeleteMessage(0, "E:", false), "No deleted files are still recorded in E:.");
});

test("found files are counted the same way, complete or not", () => {
  for (const incomplete of [false, true]) {
    assert.equal(undeleteMessage(1, "E:", incomplete), "1 deleted file is recorded with its name.");
    assert.equal(undeleteMessage(3, "E:", incomplete), "3 deleted files are recorded with their names.");
  }
});
