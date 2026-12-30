// Entry point: `pnpm --filter app dev`. The environment variables are in app/README.md.
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createInterface } from 'node:readline';
import { createAgentPool, handleAgentMessages } from './agents/pool.mjs';
import { createApplyService, runSlopCheck } from './apply.mjs';
import { defaultRegistry } from './agents/registry.mjs';
import { allowedTools, findSlopBin, readConfig, systemPrompt } from './config.mjs';
import { createHub } from './hub.mjs';
import { startAppServer } from './http.mjs';
import { createBenchService } from './bench/service.mjs';
import { openBenchSerial } from './bench/serial.mjs';
import { createProjectApi } from './project.mjs';
import { createFlashApi } from './flash.mjs';
import { createReportApi } from './report.mjs';
import { createRemoteMcpService } from './mcp.mjs';
import { createTraceApi } from './traces.mjs';
import { createRunnerService } from './runner.mjs';
import { createReviewService } from './review.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '../..');
const cfg = readConfig({ env: process.env, root, argv: process.argv.slice(2), cwd: process.cwd() });

const hub = createHub();
const work = mkdtempSync(join(tmpdir(), 'slop-app-'));
process.on('exit', () => rmSync(work, { recursive: true, force: true }));

// The agent needs the built slop binary for its tools. Without it the chat answers with the reason.
let slopBin = null;
let pool = null;
let off = null;
try {
  slopBin = findSlopBin({ root, env: process.env });
  const systemPromptPath = join(work, 'system-prompt.md');
  writeFileSync(systemPromptPath, systemPrompt(root));
  pool = createAgentPool({
    projects: cfg.projects,
    adapter: defaultRegistry().create(cfg.agent, { bin: cfg.agentBin ?? undefined, model: cfg.agentModel }),
    slopBin,
    work,
    systemPromptPath,
    allowedTools: allowedTools(root),
    turnTimeoutMs: cfg.turnTimeoutMs,
    onEvent: (project, event) => hub.publish({ type: 'agent', project, event }),
  });
} catch (err) {
  off = err.message;
  console.error(`${off}. The agent stays off until then.`);
}
hub.status('slop', () => slopBin !== null);
handleAgentMessages(hub, { pool, projects: cfg.projects, off });
// Apply: the user accepts files that the agent proposed. `slop check` runs after each one.
const apply = createApplyService({
  hub,
  projects: cfg.projects,
  busy: (id) => pool?.busy(id) ?? false,
  check: slopBin ? ({ dir }) => runSlopCheck({ slopBin, dir }) : null,
});
// Remote MCP Streamable HTTP endpoint at `/mcp` so external Claude/MCP clients can connect using
// their own subscription while the web UI visualizes every step in real time.
const mcp = createRemoteMcpService({
  hub,
  projects: cfg.projects,
  slopBin,
  maxSessions: cfg.mcpMaxSessions,
  idleTimeoutMs: cfg.mcpIdleTimeoutMs,
  requestTimeoutMs: cfg.mcpRequestTimeoutMs,
});
// Interactive pipeline runner so visitors can click Run check / gen / replay directly in the UI.
const runner = createRunnerService({
  hub,
  projects: cfg.projects,
  slopBin,
  busy: (id) => pool?.busy(id) ?? false,
});
// Plannotator-style interactive review service for specs, invariants, and counterexample traces.
const review = createReviewService({ hub, projects: cfg.projects });
// The bench: the one serial port the backend opens (SLOP_BENCH_PORT). Opening it resets the bench.
const bench = createBenchService({ hub, path: cfg.benchPort, open: openBenchSerial, ackTimeoutMs: cfg.benchAckTimeoutMs });
await bench.start();

let app;
try {
  app = await startAppServer({ hub, publicDir: cfg.publicDir, api: { ...createProjectApi({ projects: cfg.projects }), ...createFlashApi({ projects: cfg.projects }), ...createReportApi({ projects: cfg.projects }), ...createTraceApi({ projects: cfg.projects }), ...apply.api, ...review.api }, postApi: { ...review.postApi }, streams: { '/api/bench/stream': bench.stream }, mcp: mcp.handler, publicHosts: cfg.publicHosts, host: cfg.host, port: cfg.port, token: cfg.token });
} catch (err) {
  const why = err.code === 'EADDRINUSE' ? `port ${cfg.port} is in use: stop the other program, or set PORT` : err.message;
  console.error(`could not start the SLOP app: ${why}`);
  process.exit(1);
}
console.log(`SLOP app on ${app.url}`);
if (cfg.projectDir) console.log(`Project directory: ${cfg.projectDir}`);
console.log(`Remote MCP (Streamable HTTP) on ${app.url}mcp`);
console.log(`Open this link once: ${app.launchUrl()}`);

let prompt = null;
if (process.stdin.isTTY) {
  console.log('The link works one time and leaves a session cookie in that browser. Press Enter for a new link.');
  prompt = createInterface({ input: process.stdin });
  prompt.on('line', () => console.log(`Open this link once: ${app.launchUrl()}`));
}

let closing = false;
async function shutdown(code) {
  if (closing) {
    pool?.killNow(); // a second Ctrl-C does not wait, and leaves no turn behind
    mcp.killNow();
    runner.killNow();
    apply.killNow();
    process.exit(1);
  }
  closing = true;
  prompt?.close();
  // SIGTERM for the process group of each turn, then SIGKILL for what is left.
  await pool?.close();
  await mcp.close();
  await runner.close();
  review.close();
  await apply.close();
  await bench.close();
  await app.close();
  process.exit(code);
}
// SIGHUP: the terminal closed. A turn runs in its own process group, so it would live on.
for (const sig of ['SIGINT', 'SIGTERM', 'SIGHUP']) process.on(sig, () => shutdown(0));
// A crash must not leave an agent or slop mcp running.
function crash(err) {
  console.error(err);
  pool?.killNow();
  mcp?.killNow();
  runner?.killNow();
  apply?.killNow();
  process.exit(1);
}
process.on('uncaughtException', crash);
process.on('unhandledRejection', crash);
