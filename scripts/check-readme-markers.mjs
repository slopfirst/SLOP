#!/usr/bin/env node
// Check that README.md holds well-formed audit-record marker pairs for the audit collector.
import { readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

export const REQUIRED_MARKERS = [
  "badges",
  "summary",
  "card",
  "goal-summary",
  "as-of",
  "merged-upstream",
  "more-fixes-upstream",
];

const MARKER_RE = /<!--\s*audit-record:([a-z0-9-]+):(start|end)\s*-->/g;

export function checkReadmeMarkers(text, required = REQUIRED_MARKERS) {
  const errors = [];
  const seen = new Set();
  let open = null;

  for (const match of text.matchAll(MARKER_RE)) {
    const [, name, kind] = match;
    const line = text.slice(0, match.index).split("\n").length;

    if (kind === "start") {
      if (open) {
        errors.push(`line ${line}: nested start marker '${name}' inside '${open.name}' (opened on line ${open.line})`);
      } else if (seen.has(name)) {
        errors.push(`line ${line}: duplicate marker pair '${name}'`);
      } else {
        open = { name, line };
      }
    } else {
      if (!open) {
        errors.push(`line ${line}: end marker '${name}' without a matching start marker`);
      } else if (open.name !== name) {
        errors.push(`line ${line}: end marker '${name}' does not match open '${open.name}' (opened on line ${open.line})`);
        open = null;
      } else {
        seen.add(name);
        open = null;
      }
    }
  }

  if (open) {
    errors.push(`line ${open.line}: unclosed start marker '${open.name}'`);
  }

  for (const name of required) {
    if (!seen.has(name)) {
      errors.push(`missing required marker pair '${name}'`);
    }
  }

  return errors;
}

if (process.argv[1] && fileURLToPath(import.meta.url) === resolve(process.argv[1])) {
  const here = dirname(fileURLToPath(import.meta.url));
  const readmePath = process.argv[2] ?? join(dirname(here), "README.md");
  const text = readFileSync(readmePath, "utf8");
  const errors = checkReadmeMarkers(text);
  if (errors.length > 0) {
    for (const err of errors) {
      console.error(`error: ${err}`);
    }
    process.exit(1);
  }
}
