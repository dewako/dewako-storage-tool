import { test } from "node:test";
import assert from "node:assert/strict";
import { restoredMessage, undeleteMessage } from "../src/undeleteMessage.ts";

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

test("a saved file from reused space is never reported as recovered", () => {
  const done = { folder: "F:\\x", saved: 3, overwritten: ["a.doc", "b.zip"], unchecked: 0, corrupt: [] };
  assert.match(restoredMessage(done, 3), /2 of them came from reused space and probably do not hold the original content: a\.doc, b\.zip\./);
  assert.match(restoredMessage({ ...done, saved: 2 }, 2), /None of them was recovered intact/);
  assert.match(restoredMessage({ ...done, overwritten: [], unchecked: 1, corrupt: ["c.bin"] }, 4), /1 could not be checked.*Removed because they did not read back as written: c\.bin\./);
  assert.equal(restoredMessage({ ...done, overwritten: [] }, 3), "Saved 3 of 3 files to F:\\x.");
});
