# Using SLOP with Claude Code, Antigravity, and MCP

You can install SLOP as a plugin in Claude Code or Antigravity (skills only, no MCP server;
all five skills in `plugins/slop/`), or connect `slop mcp`
to any MCP-compatible coding agent.

## 1. Install prerequisites

You must install the `slop` CLI and Quint first. The skills call the `slop` CLI
from your `PATH`. The plugin bundles no binaries.

1. **Install the `slop` CLI** (Rust 1.94+):

   ```sh
   cargo install --git https://github.com/slopfirst/SLOP slop
   ```

   Or from a local clone of this repo:

   ```sh
   cargo install --path cli
   ```

2. **Install Quint 0.35.0** (Node 24+):

   ```sh
   npm install -g @informalsystems/quint@0.35.0
   ```

   `slop` finds Quint via the `QUINT` environment variable, then
   `node_modules/.bin/quint` (walking up from the project root), then `PATH`.
   On its first run, Quint downloads its Rust evaluator to `~/.quint`.

## 2. Install the plugin

### Claude Code

One-step install (Claude Code 2.1.275 or later):

```
/plugin install slopfirst --marketplace slopfirst/SLOP
```

Or from the CLI:

```sh
claude plugin marketplace add slopfirst/SLOP
claude plugin install slopfirst@slop
```

### Antigravity

Install the plugin directly from this repository:

```sh
agy plugin install https://github.com/slopfirst/SLOP/tree/main/plugins/slop
```

Or from a local clone:

```sh
agy plugin install ./plugins/slop
```

### What the plugin wires

- **No MCP server in the plugin bundle.** The directory accepts a local MCP
  server only from a Verified organization. The bundle in `plugins/slop` has
  skills only. They run the `slop` CLI.
- **MCP server in the marketplace entry.** The entry in
  `.claude-plugin/marketplace.json` declares `slop mcp`. Install from the
  marketplace (`claude plugin install slopfirst@slop`) to get the skills and
  the MCP tools together. The directory listing does not carry it.
- **Skills** (`plugins/slop/skills/`): `slop-pipeline`, `slop-audit`,
  `quint-spec`, `safety-questions`, and `hardware-intake`. Validated by
  `node scripts/validate-skills.mjs` and `node --test scripts/validate-skills.test.mjs`.

### Alternative: standalone MCP (any MCP client)

To give any other MCP client the SLOP tools, run:

```sh
claude mcp add slop -- slop mcp
```

Or add the contents of [`.mcp.json`](../.mcp.json) to your client's MCP
configuration.

## 3. Quickstart in an external repository

In any repository that has a `slop.toml` manifest (or while auditing an external
firmware repo using the `slop-audit` skill):

1. Open your coding agent in that repository (`cd /path/to/your-repo`).
2. The `slop` CLI needs a `slop.toml` in the working directory or an ancestor
   directory (or `--config <path>`). For an audit repo without one yet, create
   a minimal `slop.toml` first using the `slop-audit` skill.
3. Ask the agent to check a spec, produce a counterexample trace, generate
   C/Rust logic, or replay a trace on the host. The skills run `slop check`,
   `slop trace`, `slop gen` and `slop replay host`. With the standalone MCP
   server, the agent calls the matching tools instead.

## 4. Honest limits

Evidence, not certification. The check runs against the Quint model, not
against the firmware binary. Replay covers only the traces you choose. The C
and Rust generators are not verified. The skills never flash a board. `slop mcp`
opens no serial port.
