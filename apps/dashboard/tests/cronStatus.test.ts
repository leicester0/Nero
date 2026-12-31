import { strict as assert } from "node:assert";
import { test } from "node:test";
import { projectScheduleStatus, formatScheduleTime } from "../src/lib/cronStatus.ts";

test("uncertain and inactive schedule states cannot imply next execution or success", () => {
  for (const state of ["running", "interrupted", "paused", "completed", "failed"]) {
    const projection = projectScheduleStatus(state);
    assert.equal(projection.key, state);
    assert.equal(projection.showNext, false);
    assert.ok(["secondary", "warning", "destructive"].includes(projection.variant));
  }
  assert.equal(projectScheduleStatus("interrupted").variant, "destructive");
  assert.equal(projectScheduleStatus("running").variant, "warning");
  assert.deepEqual(projectScheduleStatus("active"), {
    key: "active", variant: "secondary", showNext: true,
  });
  assert.deepEqual(projectScheduleStatus("__proto__"), {
    key: "unknown", variant: "warning", showNext: false,
  });
});

test("missing or malformed timestamps are not rendered as a run date", () => {
  assert.equal(formatScheduleTime(null), "—");
  assert.equal(formatScheduleTime("invalid timestamp"), "—");
});
