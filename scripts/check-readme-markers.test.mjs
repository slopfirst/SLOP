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
  return names.map((n) => `<!-- audit-record:${n}:start -->\nbody\n<!-- audit-record:${n}:end -->`).join("\n\n");
}

test("README.md has all required audit-record marker pairs", () => {
  const text = readFileSync(readmePath, "utf8");
  assert.deepEqual(checkReadmeMarkers(text), []);
  const res = spawnSync(process.execPath, [join(here, "check-readme-markers.mjs"), readmePath], { encoding: "utf8" });
  assert.equal(res.status, 0, res.stderr);
});

test("fails when a required marker pair is missing", () => {
  const doc = validDoc(REQUIRED_MARKERS.filter((n) => n !== "card"));
  const errors = checkReadmeMarkers(doc);
  assert.equal(errors.length, 1);
  assert.match(errors[0], /missing required marker pair 'card'/);
});

test("fails when a start marker is unclosed", () => {
  const doc = validDoc().replace("<!-- audit-record:summary:end -->", "");
  const errors = checkReadmeMarkers(doc);
  assert.ok(errors.some((e) => /nested start marker/.test(e) || /unclosed start marker 'summary'/.test(e)));
});

test("fails when markers are nested", () => {
  const doc = [
    "<!-- audit-record:badges:start -->",
    "<!-- audit-record:summary:start -->",
    "<!-- audit-record:summary:end -->",
    "<!-- audit-record:badges:end -->",
  ].join("\n");
  const errors = checkReadmeMarkers(doc, ["badges", "summary"]);
  assert.ok(errors.some((e) => /nested start marker 'summary' inside 'badges'/.test(e)));
});

test("fails when an end marker mismatches the open start marker", () => {
  const doc = [
    "<!-- audit-record:badges:start -->",
    "<!-- audit-record:summary:end -->",
  ].join("\n");
  const errors = checkReadmeMarkers(doc, ["badges"]);
  assert.ok(errors.some((e) => /end marker 'summary' does not match open 'badges'/.test(e)));
});

test("fails on a stray end marker without a start marker", () => {
  const doc = "<!-- audit-record:card:end -->\n" + validDoc();
  const errors = checkReadmeMarkers(doc);
  assert.ok(errors.some((e) => /end marker 'card' without a matching start marker/.test(e)));
});

test("fails on duplicate marker pairs", () => {
  const doc = validDoc() + "\n<!-- audit-record:card:start -->\nx\n<!-- audit-record:card:end -->";
  const errors = checkReadmeMarkers(doc);
  assert.ok(errors.some((e) => /duplicate marker pair 'card'/.test(e)));
});
