#!/usr/bin/env node
// Checks plugins/slop/skills/ and the plugin bundle. Run: node scripts/validate-skills.mjs
import { execFileSync } from "node:child_process";
import { existsSync, lstatSync, readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, isAbsolute, join, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";

const args = process.argv.slice(2);
const opt = (name, fallback) => {
  const i = args.indexOf(name);
  return i >= 0 && args[i + 1] ? resolve(args[i + 1]) : fallback;
};
const scriptDir = dirname(fileURLToPath(import.meta.url));
const root = opt("--root", dirname(scriptDir));
const here = opt("--skills", join(root, "plugins/slop/skills"));
const pluginDir = opt("--plugin", join(root, "plugins/slop"));

const errors = [];
const skips = [];
const fail = (msg) => errors.push(msg);
const isStr = (x) => typeof x === "string";
const list = (x) => (Array.isArray(x) ? x : []);

// A file that is missing or does not parse becomes an error line, not a crash.
function read(p, base = here) {
  try {
    return readFileSync(join(base, p), "utf8");
  } catch (e) {
    fail(`${p}: cannot read (${e.code ?? e.message})`);
    return null;
  }
}
function json(p) {
  const text = read(p);
  if (text === null) return {};
  try {
    return JSON.parse(text);
  } catch (e) {
    fail(`${p}: invalid JSON (${e.message})`);
    return {};
  }
}

// ---------- skills ----------

const skills = readdirSync(here).filter((d) => statSync(join(here, d)).isDirectory());
for (const dir of skills) {
  const file = join(dir, "SKILL.md");
  if (!existsSync(join(here, file))) {
    fail(`${dir}: a skill folder needs SKILL.md`);
    continue;
  }
  const m = read(file)?.match(/^---\n([\s\S]*?)\n---\n/);
  if (!m) {
    fail(`${file}: front matter missing`);
    continue;
  }
  const fields = Object.fromEntries(
    m[1].split("\n").map((l) => l.match(/^(\w+):\s*(.*)$/)).filter(Boolean).map((x) => [x[1], x[2].trim()]),
  );
  if (fields.name !== dir) fail(`${file}: name must be "${dir}", found "${fields.name}"`);
  if (!fields.description) fail(`${file}: description missing`);
  for (const key of Object.keys(fields)) {
    if (!["name", "description"].includes(key)) fail(`${file}: unknown front matter key "${key}"`);
  }
}
for (const need of ["slop-pipeline", "hardware-intake", "safety-questions", "quint-spec", "slop-audit"]) {
  if (!skills.includes(need)) fail(`skill ${need} missing`);
}

// ---------- question files (format: slop-pipeline/SKILL.md, "Question files") ----------

const STANDARDS = new Set(["IEC 61508", "IEC 61511", "IEC 60730", "IEC 60529"]);
const KINDS = new Set(["text", "number", "choice"]);

function checkQuestions(path, skill) {
  const data = json(path);
  if (data.version !== 1) fail(`${path}: version must be 1`);
  if (data.skill !== skill) fail(`${path}: skill must be "${skill}"`);
  if (!Array.isArray(data.questions) || data.questions.length === 0) {
    fail(`${path}: questions must be a non-empty list`);
    data.questions = [];
    return data;
  }
  const ids = new Set();
  for (const [n, q] of data.questions.entries()) {
    const at = `${path} question ${n} (${q?.id})`;
    if (typeof q !== "object" || q === null) {
      fail(`${at}: must be an object`);
      continue;
    }
    if (!isStr(q.id) || !/^[a-z][a-z0-9_]*$/.test(q.id)) fail(`${at}: id must be snake_case`);
    if (ids.has(q.id)) fail(`${at}: duplicate id`);
    ids.add(q.id);
    for (const key of ["prompt", "help"]) {
      if (!isStr(q[key]) || q[key].length < 10) fail(`${at}: ${key} missing or too short`);
    }
    if (typeof q.required !== "boolean") fail(`${at}: required must be true or false`);
    if (!Array.isArray(q.standards)) fail(`${at}: standards must be a list`);
    for (const s of list(q.standards)) if (!STANDARDS.has(s)) fail(`${at}: unknown standard "${s}"`);
    const a = q.answer ?? {};
    if (!KINDS.has(a.kind)) fail(`${at}: answer.kind must be one of ${[...KINDS].join(", ")}`);
    if (a.unit !== undefined && (a.kind !== "number" || !isStr(a.unit))) fail(`${at}: only a number answer has a unit`);
    if (a.kind === "choice") {
      if (!Array.isArray(a.choices) || a.choices.length < 2 || !a.choices.every(isStr)) fail(`${at}: a choice needs at least 2 text choices`);
      else if (new Set(a.choices).size !== a.choices.length) fail(`${at}: duplicate choices`);
    } else if (a.choices !== undefined) fail(`${at}: only a choice has choices`);
  }
  return data;
}

const hw = checkQuestions("hardware-intake/questions.json", "hardware-intake");
const safety = checkQuestions("safety-questions/questions.json", "safety-questions");

for (const q of hw.questions) {
  if (!["system", "node"].includes(q?.scope)) fail(`hardware question ${q?.id}: scope must be system or node`);
  if (q?.scope === "node" && !(isStr(q.prompt) && q.prompt.includes("{node}"))) fail(`hardware question ${q.id}: a node question names {node}`);
  if (!Array.isArray(q?.feeds) || q.feeds.length === 0) fail(`hardware question ${q?.id}: feeds missing`);
}
const hwIds = new Set(hw.questions.map((q) => q?.id));
for (const id of ["nodes", "node_job", "node_io", "stock_board_fit", "env_location", "env_sun", "env_temp_low", "env_temp_high", "env_water_dust", "env_mounting", "case_wanted"]) {
  if (!hwIds.has(id)) fail(`hardware-intake: question ${id} missing`);
}
for (const key of ["new_boards", "case", "case_material", "ip_target", "next"]) {
  if (!isStr(hw.decision?.[key])) fail(`hardware-intake: decision.${key} missing`);
}
const choicesOf = (data, id) => data.questions.find((q) => q?.id === id)?.answer?.choices ?? [];
const ipRows = list(hw.ip_targets).map((r) => r.water_dust);
if (JSON.stringify(ipRows) !== JSON.stringify(choicesOf(hw, "env_water_dust"))) fail("hardware-intake: ip_targets must have one row per env_water_dust choice, in order");
for (const r of list(hw.ip_targets)) if (!/^IP[0-6X][0-9X]$/.test(r.ip)) fail(`hardware-intake: bad IP code ${r.ip}`);
const materials = list(hw.case_materials);
if (!materials.some((m) => m.material === "PLA" && m.softens_near_c === 60)) fail("hardware-intake: PLA must soften near 60 °C");
for (const [i, m] of materials.entries()) {
  if (i > 0 && m.softens_near_c <= materials[i - 1].softens_near_c) fail("hardware-intake: case_materials must go from the lowest to the highest softening point");
}

const THEMES = ["hazard", "safe state", "loss of a sensor", "loss of communication", "stale data", "restart state", "manual override", "timing limits", "target safety level"];
const themes = safety.questions.map((q) => q?.theme);
if (JSON.stringify(themes) !== JSON.stringify(THEMES)) fail(`safety-questions: themes must be, in order: ${THEMES.join(", ")}`);
// The allowed `produces` targets are the rows of the table in safety-questions/SKILL.md.
const targetsDoc = read("safety-questions/SKILL.md") ?? "";
const targetSection = targetsDoc.split(/^## /m).find((s) => s.startsWith("Produces targets")) ?? "";
const TARGETS = new Set([...targetSection.matchAll(/^\| `([a-z_]+)` \|/gm)].map((m) => m[1]));
if (TARGETS.size === 0) fail("safety-questions/SKILL.md: the \"Produces targets\" table is missing");
for (const q of safety.questions) {
  if (list(q?.standards).length === 0) fail(`safety question ${q?.id}: name at least one standard`);
  if (!Array.isArray(q?.produces) || q.produces.length === 0) fail(`safety question ${q?.id}: produces missing`);
  for (const p of list(q?.produces)) {
    if (!isStr(p.target) || !isStr(p.template)) fail(`safety question ${q.id}: each produces entry needs target and template`);
    else if (TARGETS.size > 0 && !TARGETS.has(p.target)) fail(`safety question ${q.id}: unknown produces target "${p.target}"`);
  }
}
for (const s of ["IEC 61508", "IEC 61511", "IEC 60730"]) {
  if (!safety.questions.some((q) => list(q?.standards).includes(s))) fail(`safety-questions: no question follows ${s}`);
}
if (!safety.questions.some((q) => list(q?.produces).some((p) => p.target === "invariant"))) {
  fail("safety-questions: no question produces an invariant");
}

// ---------- tools ----------

const MCP = "cli/src/mcp/mod.rs";
// Live MCP tools intentionally omitted from the plugin bundle (signing-key
// report tools that the skills do not need). Every other live MCP tool must
// appear in tools.json so drift is still caught.
const OMITTED_FROM_PLUGIN = new Set(["report_sign", "report_verify"]);
const toolsFile = json("slop-pipeline/tools.json");
const tools = list(toolsFile.tools);
const stubs = list(toolsFile.not_available);
const sorted = (xs) => xs.map((t) => t?.name).sort().join(", ");
for (const t of [...tools, ...stubs]) {
  if (!isStr(t?.name) || !/^[a-z][a-z0-9_]*$/.test(t.name)) fail(`slop-pipeline/tools.json: bad tool name ${JSON.stringify(t?.name)}`);
}
if (new Set([...tools, ...stubs].map((t) => t?.name)).size !== tools.length + stubs.length) fail("slop-pipeline/tools.json: a tool name is listed twice");
const pipeline = read("slop-pipeline/SKILL.md") ?? "";
for (const t of tools) {
  if (!Array.isArray(t?.params) || !isStr(t?.does)) fail(`slop-pipeline/tools.json: tool ${t?.name} needs params and does`);
  if (!pipeline.includes(`\`${t?.name}\``)) fail(`slop-pipeline/SKILL.md: tool ${t?.name} is never named`);
}
// The real tool list: each #[tool(...)] attribute of the MCP server, followed by its `fn <name>`.
// A description that says "Not available yet" marks a stub.
if (!existsSync(join(root, MCP))) skips.push(`${MCP} is missing, so the tool names are not compared with slop mcp`);
else {
  const server = read(MCP, root) ?? "";
  const served = [...server.matchAll(/#\[tool\(([\s\S]*?)\)\]\s*(?:pub\s+)?async fn ([a-z_0-9]+)/g)].map((m) => ({ name: m[2], stub: /Not available yet/.test(m[1]) }));
  const live = served.filter((t) => !t.stub);
  const dead = served.filter((t) => t.stub);
  const marks = server.match(/#\[tool\(/g)?.length ?? 0;
  if (served.length === 0) fail(`${MCP}: no #[tool] found`);
  else if (marks !== served.length) fail(`${MCP}: ${marks} #[tool] attributes, but ${served.length} of them sit right above an \`async fn\``);
  else {
    const liveNames = new Set(live.map((t) => t.name));
    const expected = live.filter((t) => !OMITTED_FROM_PLUGIN.has(t.name));
    const unknown = tools.filter((t) => !liveNames.has(t.name));
    if (unknown.length > 0 || sorted(tools) !== sorted(expected)) {
      fail(`slop-pipeline/tools.json: tools must be the expected subset of slop mcp: ${sorted(expected)}`);
    }
    if (sorted(stubs) !== sorted(dead)) fail(`slop-pipeline/tools.json: not_available must be the stub tools of slop mcp: ${sorted(dead) || "none"}`);
  }
}

// ---------- every file ----------

const files = [];
(function walk(dir) {
  for (const e of readdirSync(dir)) {
    const p = join(dir, e);
    if (statSync(p).isDirectory()) walk(p);
    else files.push(p);
  }
})(here);

const VENDORS = /\b(claude|anthropic|openai|chatgpt|gpt-\d|gemini|codex|copilot|mistral|llama|deepseek|cursor)\b/i;
const SHELL = /^(```|~~~)\s*(sh|bash|shell|zsh|fish|console|powershell|pwsh|ps1|cmd|bat)\b/m;
const MIN_EXCERPT = 20;
const lines = (s) => s.replace(/\n$/, "").split("\n").map((l) => l.trimEnd());

// An excerpt must be a run of whole lines of its source, up to trailing spaces.
// Returns null on a match, else a message that names the first differing line.
function excerptMismatch(excerpt, source) {
  const ex = lines(excerpt);
  const src = lines(source);
  let best = { len: -1, at: -1 };
  for (let i = 0; i < src.length; i++) {
    let k = 0;
    while (k < ex.length && i + k < src.length && src[i + k] === ex[k]) k++;
    if (k === ex.length) return null;
    if (k > best.len) best = { len: k, at: i };
  }
  if (best.len <= 0) return `excerpt line 1 \`${ex[0]}\` is not a line of the source`;
  return `excerpt line ${best.len + 1} \`${ex[best.len]}\` differs from source line ${best.at + best.len + 1} \`${src[best.at + best.len] ?? "<end of file>"}\``;
}

for (const p of files) {
  const rel = relative(here, p).split(sep).join("/");
  const text = readFileSync(p, "utf8");
  const vendor = text.match(VENDORS);
  if (vendor) fail(`${rel}: names an agent vendor or product ("${vendor[0]}")`);
  if (!rel.endsWith(".md")) continue;
  if (SHELL.test(text)) fail(`${rel}: the chat agent runs no shell. Remove the shell block`);
  // Every Quint block is an excerpt of a real file, or the agent copies a stale spec.
  for (const m of text.matchAll(/(<!-- source: (\S+) -->\n)?(```|~~~)quint\n([\s\S]*?)\3/g)) {
    const [, tag, srcPath, , body] = m;
    if (!tag) {
      fail(`${rel}: a quint block needs a <!-- source: <file> --> line above it`);
      continue;
    }
    const src = resolve(root, srcPath);
    if (isAbsolute(srcPath) || !src.startsWith(root + sep)) {
      fail(`${rel}: source ${srcPath} must be a path inside the repo`);
      continue;
    }
    if (body.replace(/\s/g, "").length < MIN_EXCERPT) {
      fail(`${rel}: an excerpt of ${srcPath} is shorter than ${MIN_EXCERPT} characters`);
      continue;
    }
    if (!existsSync(src)) {
      fail(`${rel}: source ${srcPath} does not exist`);
      continue;
    }
    const why = excerptMismatch(body, readFileSync(src, "utf8"));
    if (why) fail(`${rel}: an excerpt no longer matches ${srcPath}: ${why}`);
  }
}

// ---------- Quint template ----------

const quint = process.env.QUINT ?? join(root, "node_modules/.bin/quint");
const template = join(here, "quint-spec/node_template.qnt.txt");
if (!existsSync(template)) fail("quint-spec/node_template.qnt.txt: missing");
else if (args.includes("--no-typecheck")) skips.push("--no-typecheck is set, so quint-spec/node_template.qnt.txt is not typechecked");
else if (!existsSync(quint)) fail(`quint not found at ${quint}: run pnpm install`);
else {
  try {
    execFileSync(quint, ["typecheck", template], { stdio: "pipe" });
  } catch (e) {
    fail(`quint-spec/node_template.qnt.txt: quint typecheck failed\n${e.stdout ?? ""}${e.stderr ?? e.message}`);
  }
}

// ---------- plugin bundle limits and LICENSE parity ----------

const MAX_PLUGIN_FILES = 512;
const MAX_PLUGIN_FILE_BYTES = 256 * 1024;
const MIN_README_WORDS = 40;
const ALLOWED_PLUGIN_EXTS = new Set([".json", ".md", ".png", ".jpg", ".jpeg", ".txt"]);

function countProseWords(markdown) {
  const withoutCode = markdown.replace(/^(```|~~~)[^\n]*\n[\s\S]*?^\1[ \t]*$/gm, " ");
  return withoutCode.trim().split(/\s+/).filter(Boolean).length;
}

const explicitPlugin = args.includes("--plugin");
if (!existsSync(pluginDir)) {
  if (explicitPlugin) fail(`${pluginDir}: plugin directory missing`);
  else skips.push("plugins/slop is missing, so plugin directory checks are skipped");
} else {
  const pluginReadme = join(pluginDir, "README.md");
  if (!existsSync(pluginReadme)) {
    fail("plugins/slop/README.md: missing");
  } else if (lstatSync(pluginReadme).isSymbolicLink()) {
    fail("plugins/slop/README.md: must not be a symlink");
  } else {
    const words = countProseWords(readFileSync(pluginReadme, "utf8"));
    if (words < MIN_README_WORDS) {
      fail(`plugins/slop/README.md: ${words} words outside code blocks, need at least ${MIN_README_WORDS}`);
    }
  }

  const iconA = join(pluginDir, "assets/icon.png");
  const iconB = join(pluginDir, ".claude-plugin/icon.png");
  if (existsSync(iconA) && existsSync(iconB) && !readFileSync(iconA).equals(readFileSync(iconB))) {
    fail("plugins/slop: assets/icon.png differs from .claude-plugin/icon.png");
  }
  const rootLicense = join(root, "LICENSE");
  const pluginLicense = join(pluginDir, "LICENSE");
  if (!existsSync(pluginLicense)) {
    fail("plugins/slop/LICENSE: missing");
  } else if (lstatSync(pluginLicense).isSymbolicLink()) {
    fail("plugins/slop/LICENSE: must not be a symlink");
  } else if (existsSync(rootLicense) && !readFileSync(rootLicense).equals(readFileSync(pluginLicense))) {
    fail("plugins/slop/LICENSE: differs from LICENSE");
  }

  const pluginFiles = [];
  (function walkPlugin(dir) {
    for (const name of readdirSync(dir).sort()) {
      const full = join(dir, name);
      const st = lstatSync(full);
      const rel = relative(pluginDir, full).split(sep).join("/");
      if (st.isSymbolicLink()) {
        pluginFiles.push({ rel, symlink: true, size: st.size });
      } else if (st.isDirectory()) {
        walkPlugin(full);
      } else {
        pluginFiles.push({ rel, symlink: false, size: st.size });
      }
    }
  })(pluginDir);

  if (pluginFiles.length > MAX_PLUGIN_FILES) {
    fail(`plugins/slop: ${pluginFiles.length} files exceeds limit of ${MAX_PLUGIN_FILES}`);
  }
  for (const f of pluginFiles) {
    if (f.symlink) fail(`plugins/slop/${f.rel}: symlinks are not allowed`);
    if (f.size >= MAX_PLUGIN_FILE_BYTES) fail(`plugins/slop/${f.rel}: ${f.size} bytes exceeds limit of ${MAX_PLUGIN_FILE_BYTES}`);
    const base = f.rel.split("/").pop();
    const dot = base.lastIndexOf(".");
    const ext = dot > 0 ? base.slice(dot).toLowerCase() : "";
    if (base !== "LICENSE" && !ALLOWED_PLUGIN_EXTS.has(ext)) {
      fail(`plugins/slop/${f.rel}: file type "${ext || base}" is not text or image`);
    }
  }
}

for (const s of skips) console.log(`skip: ${s}`);
if (errors.length > 0) {
  console.error(errors.map((e) => `error: ${e}`).join("\n"));
  process.exit(1);
}
console.log(`plugins/slop/skills: ${skills.length} skills, ${hw.questions.length + safety.questions.length} questions, ${tools.length} tools, all checks pass`);
