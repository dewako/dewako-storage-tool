import { test } from "node:test";
import assert from "node:assert/strict";
import { dateTime, degrees, sized, setUnits, temp } from "../src/units.ts";

const base = { fahrenheit: false, sizes: "mixed" as const, isoDates: false };

test("temperatures follow the unit", () => {
  setUnits(base);
  assert.equal(temp(40), "40 °C");
  setUnits({ ...base, fahrenheit: true });
  assert.equal(temp(40), "104 °F");
  assert.equal(degrees(0), 32);
  setUnits(base);
});

test("sizes keep each screen's own way in mixed mode and agree otherwise", () => {
  const b = 256_060_514_304;
  setUnits(base);
  assert.equal(sized(b, () => "legacy"), "legacy");
  setUnits({ ...base, sizes: "decimal" });
  assert.equal(sized(b, () => "legacy"), "256.1 GB");
  assert.equal(sized(b, () => "legacy", 0), "256 GB");
  assert.equal(sized(2e12, () => ""), "2.0 TB");
  assert.equal(sized(5_000_000, () => ""), "5 MB");
  setUnits({ ...base, sizes: "binary" });
  assert.equal(sized(b, () => ""), "238.5 GiB");
  assert.equal(sized(300 * 1048576, () => ""), "300 MiB");
  setUnits(base);
});

test("dates can be written the same way everywhere", () => {
  setUnits({ ...base, isoDates: true });
  assert.match(dateTime(new Date(2026, 11, 5, 9, 7).getTime()), /^2026-12-05 09:07$/);
  setUnits(base);
});
