// Backend configuration: the environment, the projects, the slop binary, the MCP config that runs
// `slop mcp`, and what the agent gets from plugins/slop/skills/: its tools and its system prompt.
import { accessSync, constants, existsSync, readFileSync, readdirSync, statSync } from 'node:fs';
import { delimiter, isAbsolute, join, relative, resolve, sep } from 'node:path';

export const DEFAULT_HOST = '127.0.0.1';
export const DEFAULT_PORT = 5173;
// One agent turn may run a long firmware build.
export const TURN_TIMEOUT_MS = 30 * 60 * 1000;
export const MCP_IDLE_TIMEOUT_MS = 30 * 60 * 1000;
export const MCP_REQUEST_TIMEOUT_MS = 15 * 60 * 1000;

function readPublicHosts(raw) {
  if (!raw) return [];
  const hosts = [];
  for (const part of raw.split(',').map((s) => s.trim()).filter(Boolean)) {
    if (part.includes('/') || part.includes(' ') || part.includes('@')) {
      throw new Error(`SLOP_PUBLIC_HOSTS: "${part}" must be a hostname (optionally with :port)`);
    }
    hosts.push(part.toLowerCase());
  }
  return hosts;
}

function wholeNumber(env, name, fallback, min, max) {
  const raw = env[name];
  if (raw === undefined) return fallback;
  const n = /^\d+$/.test(raw) ? Number(raw) : NaN;
  if (!(n >= min && n <= max)) throw new Error(`${name} must be a whole number from ${min} to ${max}, got "${raw}"`);
  return n;
}

// A project is a folder with a slop.toml. SLOP_PROJECTS lists the folders, relative to the repo and
// separated by commas. The first one is the default. A browser names a project by its id only.
function readProjects(root, list) {
  const projects = [];
  if (!list) list = undefined; // empty means not set
  for (const part of (list ?? '.').split(',').map((s) => s.trim()).filter(Boolean)) {
    const dir = resolve(root, part);
    const id = relative(root, dir).split(sep).join('/') || '.';
    if (isAbsolute(id) || id === '..' || id.startsWith('../')) throw new Error(`SLOP_PROJECTS: "${part}" is outside the repo`);
    if (list !== undefined && !existsSync(join(dir, 'slop.toml'))) throw new Error(`SLOP_PROJECTS: "${part}" has no slop.toml`);
    if (projects.some((p) => p.id === id)) throw new Error(`SLOP_PROJECTS: "${part}" is listed twice`);
    projects.push({ id, dir });
  }
  if (projects.length === 0) throw new Error('SLOP_PROJECTS names no folder');
  return projects;
}

export function readConfig({ env = process.env, root }) {
  return {
    root,
    projects: readProjects(root, env.SLOP_PROJECTS),
    host: env.HOST || DEFAULT_HOST,
    port: wholeNumber(env, 'PORT', DEFAULT_PORT, 0, 65535),
    agent: env.SLOP_AGENT || 'claude',
    agentBin: env.SLOP_AGENT_BIN || null,
    agentModel: env.SLOP_AGENT_MODEL || null,
    slopBin: env.SLOP_BIN || null,
    publicDir: join(root, 'app/public'),
    benchPort: env.SLOP_BENCH_PORT || null,
    benchAckTimeoutMs: wholeNumber(env, 'SLOP_BENCH_ACK_MS', 2000, 100, 60 * 1000),
    turnTimeoutMs: wholeNumber(env, 'SLOP_TURN_TIMEOUT_MS', TURN_TIMEOUT_MS, 1000, 24 * 60 * 60 * 1000),
    publicHosts: readPublicHosts(env.SLOP_PUBLIC_HOSTS),
    token: env.SLOP_TOKEN || undefined,
    mcpMaxSessions: wholeNumber(env, 'SLOP_MCP_MAX_SESSIONS', 8, 1, 64),
    mcpIdleTimeoutMs: wholeNumber(env, 'SLOP_MCP_IDLE_TIMEOUT_MS', MCP_IDLE_TIMEOUT_MS, 5 * 1000, 24 * 60 * 60 * 1000),
    mcpRequestTimeoutMs: wholeNumber(env, 'SLOP_MCP_REQUEST_TIMEOUT_MS', MCP_REQUEST_TIMEOUT_MS, 1000, 60 * 60 * 1000),
  };
}

function isExecutable(file) {
  try {
    accessSync(file, constants.X_OK);
    return statSync(file).isFile();
  } catch {
    return false;
  }
}

// The built slop binary: SLOP_BIN, then the cargo target folders, then PATH.
// It never falls back to `cargo run`: a build inside an agent turn hides errors and takes minutes.
export function findSlopBin({ root, env = process.env }) {
  if (env.SLOP_BIN) {
    const given = isAbsolute(env.SLOP_BIN) ? env.SLOP_BIN : resolve(root, env.SLOP_BIN);
    if (isExecutable(given)) return given;
    throw new Error(`SLOP_BIN is "${env.SLOP_BIN}", but no program is there`);
  }
  const exe = process.platform === 'win32' ? 'slop.exe' : 'slop';
  const places = [join(root, 'target/debug', exe), join(root, 'target/release', exe)];
  // An empty or relative PATH entry means the current folder. Skip it.
  for (const dir of (env.PATH ?? '').split(delimiter)) if (isAbsolute(dir)) places.push(join(dir, exe));
  const found = places.find(isExecutable);
  if (found) return found;
  throw new Error('slop binary not found: run `cargo build -p slop`, or set SLOP_BIN to a built slop');
}

/** The plain names of the MCP tools the agent may call. */
export function allowedTools(root) {
  const spec = JSON.parse(readFileSync(join(root, 'plugins/slop/skills/slop-pipeline/tools.json'), 'utf8'));
  return spec.tools.map((t) => t.name);
}

const SKILL_FILES = /^(SKILL\.md|.+\.json|.+\.qnt(\.txt)?)$/;
const first = (name) => (a, b) => (a === name ? -1 : b === name ? 1 : a.localeCompare(b));

/** Every pipeline skill with its data files, in one text. The pipeline skill comes first: it drives the chat. */
export function systemPrompt(root) {
  const base = join(root, 'plugins/slop/skills');
  const parts = [
    'You are the SLOP chat agent in the SLOP web app. Follow the skills below. You call only the slop MCP tools. ' +
      'When you propose spec text or a slop.toml change, show the whole file in a fenced block whose first line names the path, ' +
      'like ```quint file=quint/<system>/<file>.qnt. The user sees the difference and applies it in the app. You write no file.',
  ];
  const skills = readdirSync(base).filter((d) => statSync(join(base, d)).isDirectory()).sort(first('slop-pipeline'));
  for (const skill of skills) {
    for (const file of readdirSync(join(base, skill)).filter((f) => SKILL_FILES.test(f)).sort(first('SKILL.md'))) {
      const rel = `plugins/slop/skills/${skill}/${file}`;
      parts.push(`===== ${rel} =====\n${readFileSync(join(root, rel), 'utf8')}`);
    }
  }
  return parts.join('\n\n');
}

/** The MCP config of one project. `root` is the folder of its slop.toml. */
export function mcpConfig({ root, slopBin }) {
  if (!slopBin) throw new Error('mcpConfig needs the path of a built slop binary');
  // SLOP_ASK=chat: the page shows an ask_user question and the user's next message is the answer. A turn
  // starts its own slop mcp, which runs no other tool after a question. See cli/src/mcp/mod.rs.
  return { mcpServers: { slop: { type: 'stdio', command: slopBin, args: ['--config', join(root, 'slop.toml'), 'mcp'], env: { SLOP_ASK: 'chat' } } } };
}
