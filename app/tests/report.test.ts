import { test } from "node:test";
import assert from "node:assert/strict";
import { reportHtml } from "../src/report.ts";

test("report is headed by the application name and escapes the summary", () => {
  const html = reportHtml("Disk", "today", [], {
    health: 140, verdict: "<b>x</b>", tiles: [["Temperature", "34 °C"]],
    volumes: [{ name: "D:", used: -5, text: "empty" }],
  });
  assert.ok(html.indexOf("Dewako Storage Suite") < html.indexOf("<main>"));
  assert.ok(html.includes("&lt;b&gt;x&lt;/b&gt;"));
  assert.ok(html.includes('stroke-dasharray="100 100"'));
  assert.ok(html.includes("width:0%"));
});

test("report shows its rows and treats drive text as text", () => {
  const html = reportHtml("Disk <x>", "today", [
    { title: "Drive", head: ["Name"], rows: [["<script>alert(1)</script>"], [42]] },
  ]);
  assert.ok(html.includes("Disk &lt;x&gt;"));
  assert.ok(html.includes("<td>42</td>"));
  assert.ok(!html.includes("<script>"));
});
