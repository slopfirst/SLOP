// Tests for scripts/check-readme-markers.mjs. Run: node --test scripts/check-readme-markers.test.mjs
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { REQUIRED_MARKERS, checkReadmeMarkers } from "./check-readme-markers.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const repo = dirname(here);
const readmePath = join(repo, "README.md");

function validDoc(names = REQUIRED_MARKERS) {
  return names.map((n) => `<!-- slop:${n}:start -->\nbody\n<!-- slop:${n}:end -->`).join("\n\n");
}

test("README.md has all required slop marker pairs", () => {
  const text = readFileSync(readmePath, "utf8");
  assert.deepEqual(checkReadmeMarkers(text), []);
  const res = spawnSync(process.execPath, [join(here, "check-readme-markers.mjs"), readmePath], { encoding: "utf8" });
  assert.equal(res.status, 0, res.stderr);
});

test("fails when a required marker pair is missing", () => {
  for (const missing of REQUIRED_MARKERS) {
    const doc = validDoc(REQUIRED_MARKERS.filter((n) => n !== missing));
    const errors = checkReadmeMarkers(doc);
    assert.equal(errors.length, 1);
    assert.match(errors[0], new RegExp(`missing required marker pair '${missing}'`));
  }
});

test("fails when a start marker is unclosed", () => {
  const doc = validDoc().replace("<!-- slop:audit-record:end -->", "");
  const errors = checkReadmeMarkers(doc);
  assert.ok(errors.some((e) => /nested start marker/.test(e) || /unclosed start marker 'audit-record'/.test(e)));
});

test("fails when markers are nested", () => {
  const doc = [
    "<!-- slop:audit-record:start -->",
    "<!-- slop:merged-upstream:start -->",
    "<!-- slop:merged-upstream:end -->",
    "<!-- slop:audit-record:end -->",
  ].join("\n");
  const errors = checkReadmeMarkers(doc, ["audit-record", "merged-upstream"]);
  assert.ok(errors.some((e) => /nested start marker 'merged-upstream' inside 'audit-record'/.test(e)));
});

test("fails when an end marker mismatches the open start marker", () => {
  const doc = [
    "<!-- slop:audit-record:start -->",
    "<!-- slop:merged-upstream:end -->",
  ].join("\n");
  const errors = checkReadmeMarkers(doc, ["audit-record"]);
  assert.ok(errors.some((e) => /end marker 'merged-upstream' does not match open 'audit-record'/.test(e)));
});

test("fails on a stray end marker without a start marker", () => {
  const doc = "<!-- slop:audit-record:end -->\n" + validDoc();
  const errors = checkReadmeMarkers(doc);
  assert.ok(errors.some((e) => /end marker 'audit-record' without a matching start marker/.test(e)));
});

test("fails on duplicate marker pairs", () => {
  const doc = validDoc() + "\n<!-- slop:audit-record:start -->\nx\n<!-- slop:audit-record:end -->";
  const errors = checkReadmeMarkers(doc);
  assert.ok(errors.some((e) => /duplicate marker pair 'audit-record'/.test(e)));
});
