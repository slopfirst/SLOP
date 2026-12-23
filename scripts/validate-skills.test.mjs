// Tests for scripts/validate-skills.mjs. Run: node --test scripts/validate-skills.test.mjs
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { appendFileSync, cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const repo = dirname(here);
const skillsSrc = join(repo, "plugins/slop/skills");
const pluginSrc = join(repo, "plugins/slop");
const validator = join(here, "validate-skills.mjs");

// Synthetic repo root with matching MCP tools and Quint excerpt files.
function fullRoot(dir) {
  const root = join(dir, "root");
  const spec = JSON.parse(readFileSync(join(skillsSrc, "slop-pipeline/tools.json"), "utf8"));
  const omitted = [{ name: "report_sign" }, { name: "report_verify" }];
  const tool = (t, text) => `    #[tool(\n        description = "${text}"\n    )]\n    async fn ${t.name}(&self) {}\n`;
  mkdirSync(join(root, "cli/src/mcp"), { recursive: true });
  writeFileSync(
    join(root, "cli/src/mcp/mod.rs"),
    [...spec.tools, ...omitted].map((t) => tool(t, "Works.")).join("") + spec.not_available.map((t) => tool(t, "Not available yet.")).join(""),
  );
  for (const d of readdirSync(skillsSrc).filter((x) => existsSync(join(skillsSrc, x, "SKILL.md")))) {
    const skill = readFileSync(join(skillsSrc, d, "SKILL.md"), "utf8");
    for (const [, path, body] of skill.matchAll(/<!-- source: (\S+) -->\n```quint\n([\s\S]*?)```/g)) {
      mkdirSync(dirname(join(root, path)), { recursive: true });
      appendFileSync(join(root, path), body);
    }
  }
  cpSync(join(repo, "LICENSE"), join(root, "LICENSE"));
  cpSync(pluginSrc, join(root, "plugins/slop"), { recursive: true });
  return root;
}

function run({ breakIt, breakPlugin, full = true, typecheck = false } = {}) {
  const dir = mkdtempSync(join(tmpdir(), "slop-skills-"));
  try {
    const root = full ? fullRoot(dir) : repo;
    const skills = full ? join(root, "plugins/slop/skills") : join(dir, "skills");
    if (!full) cpSync(skillsSrc, skills, { recursive: true });
    breakIt?.(skills);
    if (breakPlugin) {
      assert.equal(full, true, "breakPlugin needs a temp root");
      breakPlugin(join(root, "plugins/slop"));
    }
    const env = { ...process.env, QUINT: process.env.QUINT ?? join(repo, "node_modules/.bin/quint") };
    const flags = ["--skills", skills, "--root", root, ...(typecheck ? [] : ["--no-typecheck"])];
    const r = spawnSync(process.execPath, [validator, ...flags], { encoding: "utf8", env });
    return { status: r.status, out: r.stdout + r.stderr };
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

function expectError(r, pattern) {
  assert.equal(r.status, 1, r.out);
  assert.match(r.out, new RegExp(`^error: .*${pattern}`, "m"));
}

function replaceIn(file, from, to) {
  return (skills) => {
    const p = join(skills, file);
    const text = readFileSync(p, "utf8");
    assert.ok(text.includes(from), `${file} holds ${from}`);
    writeFileSync(p, text.replace(from, to));
  };
}

test("the skills pass against this repo, and against a synthetic root with every part", () => {
  const real = run({ full: false, typecheck: true });
  assert.equal(real.status, 0, real.out);
  const full = run();
  assert.equal(full.status, 0, full.out);
  assert.doesNotMatch(full.out, /^skip: .* is missing/m, "with every part there, no comparison is skipped");
});

test("a tool name that differs from the MCP server is an error", () => {
  expectError(run({ breakIt: replaceIn("slop-pipeline/tools.json", '"name": "trace"', '"name": "traces"') }), "tools must be the expected subset of slop mcp");
  expectError(run({ breakIt: replaceIn("slop-pipeline/tools.json", '"name": "larp"', '"name": "larps"') }), "not_available must be the stub tools of slop mcp");
  expectError(run({ breakIt: (skills) => appendFileSync(join(skills, "../../../cli/src/mcp/mod.rs"), '    #[tool(description = "x")]\n    fn flash(&self) {}\n') }), "12 #\\[tool\\] attributes, but 11");
  expectError(run({ breakIt: (skills) => appendFileSync(join(skills, "../../../cli/src/mcp/mod.rs"), '    #[tool(description = "Works.")]\n    async fn flash(&self) {}\n') }), "tools must be the expected subset of slop mcp");
  expectError(
    run({
      breakIt: (skills) => {
        const p = join(skills, "slop-pipeline/tools.json");
        const spec = JSON.parse(readFileSync(p, "utf8"));
        spec.tools.push({ ...spec.not_available.pop(), params: [], does: "Replay on the boards." });
        writeFileSync(p, JSON.stringify(spec));
        appendFileSync(join(skills, "slop-pipeline/SKILL.md"), `\nCall \`${spec.tools.at(-1).name}\`.\n`);
      },
    }),
    "tools must be the expected subset of slop mcp",
  );
});

test("a stale Quint excerpt names the differing line", () => {
  expectError(run({ breakIt: replaceIn("quint-spec/SKILL.md", "pure val CMD_TIMEOUT_MS = 1000", "pure val CMD_TIMEOUT_MS = 2000") }), "no longer matches quint/tank_pump/plant.qnt: excerpt line 1");
});

test("a shell block is an error: the chat agent runs no shell", () => {
  expectError(run({ breakIt: (skills) => appendFileSync(join(skills, "quint-spec/SKILL.md"), "\n~~~fish\nslop check\n~~~\n") }), "runs no shell");
});

test("the name of an agent vendor is an error: the skills work for any agent", () => {
  expectError(run({ breakIt: (skills) => appendFileSync(join(skills, "hardware-intake/SKILL.md"), "\nAsk Codex for the board.\n") }), "names an agent vendor or product");
});

test("plugin directory checks catch LICENSE drift, short README, symlinks, oversize files, and non-text files", () => {
  expectError(run({ breakPlugin: (p) => writeFileSync(join(p, "LICENSE"), "other\n") }), "differs from LICENSE");
  expectError(run({ breakPlugin: (p) => rmSync(join(p, "README.md")) }), "README\\.md: missing");
  expectError(run({ breakPlugin: (p) => writeFileSync(join(p, "README.md"), "# Short\n\nToo short.\n\n```sh\n" + "word ".repeat(60) + "\n```\n") }), "words outside code blocks");
  expectError(run({ breakPlugin: (p) => symlinkSync(join(p, "README.md"), join(p, "link.md")) }), "symlinks are not allowed");
  expectError(run({ breakPlugin: (p) => writeFileSync(join(p, "big.txt"), "a".repeat(256 * 1024)) }), "exceeds limit");
  expectError(run({ breakPlugin: (p) => writeFileSync(join(p, "tool.bin"), "bin") }), "is not text or image");
});

test("plugin manifests and marketplace point at plugins/slop with valid metadata", () => {
  const claudePlugin = JSON.parse(readFileSync(join(pluginSrc, ".claude-plugin/plugin.json"), "utf8"));
  const agyPlugin = JSON.parse(readFileSync(join(pluginSrc, "plugin.json"), "utf8"));
  const marketplace = JSON.parse(readFileSync(join(repo, ".claude-plugin/marketplace.json"), "utf8"));
  const rootMcp = JSON.parse(readFileSync(join(repo, ".mcp.json"), "utf8"));

  assert.equal(claudePlugin.name, "slopfirst");
  assert.equal(claudePlugin.skills, "./skills");
  assert.equal(claudePlugin.mcpServers, undefined);
  assert.equal(existsSync(join(pluginSrc, "mcp_config.json")), false);
  assert.equal(existsSync(join(pluginSrc, claudePlugin.skills)), true);
  assert.equal(existsSync(join(pluginSrc, claudePlugin.icon)), true);

  assert.equal(agyPlugin.name, "slopfirst");
  assert.equal(agyPlugin.displayName, "SLOP");
  assert.doesNotMatch(agyPlugin.name, /^(antigravity|gemini|claude|cursor)/i);
  assert.doesNotMatch(agyPlugin.displayName, /^(antigravity|gemini|claude|cursor)/i);
  assert.equal(existsSync(join(pluginSrc, agyPlugin.logo)), true);
  assert.equal(agyPlugin.license, "Apache-2.0");
  assert.ok(Array.isArray(agyPlugin.keywords) && agyPlugin.keywords.length > 0);
  assert.ok(agyPlugin.homepage && agyPlugin.author);

  assert.equal(marketplace.plugins[0].name, "slopfirst");
  assert.equal(marketplace.plugins[0].source, "./plugins/slop");
  assert.deepEqual(rootMcp.mcpServers.slop, { command: "slop", args: ["mcp"] });
});
