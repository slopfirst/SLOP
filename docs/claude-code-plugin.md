# Using SLOP with Claude Code, Antigravity, and MCP

You can install SLOP as a plugin in Claude Code or Antigravity (exposing the
`slop mcp` server and all five skills in `plugins/slop/`), or connect `slop mcp`
to any MCP-compatible coding agent.

## 1. Install prerequisites

You must install the `slop` CLI and Quint first. The plugin invokes `slop mcp`
from your `PATH` and does not bundle binaries.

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

## 2. Install the plugin

### Claude Code

One-step install (Claude Code 2.1.275 or later):

```
/plugin install slop --marketplace slopfirst/SLOP
```

Or from the CLI:

```sh
claude plugin marketplace add slopfirst/SLOP
claude plugin install slop@slop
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

- **MCP server** (`plugins/slop/mcp_config.json`): runs `slop mcp` over stdio in
  your active repository's working directory, exposing `check`, `trace`,
  `generate`, `generate_check`, `build`, `replay_host`, `report_sign`,
  `report_verify` and `ask_user`. `devices` and `larp` exist as stubs that
  answer "not available yet", because `slop mcp` opens no serial port. There is
  no MCP tool for `prove`, `hw check`, `emu`, `ota` or `usage`: run them with
  the `slop` CLI.
- **Skills** (`plugins/slop/skills/`): `slop-pipeline`, `slop-audit`,
  `quint-spec`, `safety-questions`, and `hardware-intake`. Validated by
  `node scripts/validate-skills.mjs` and `node --test scripts/validate-skills.test.mjs`.

### Alternative: standalone MCP (any MCP client)

If you only want the MCP server without the plugin wrapper:

```sh
claude mcp add slop -- slop mcp
```

Or add the contents of [`.mcp.json`](../.mcp.json) to your client's MCP
configuration.

## 3. Quickstart in an external repository

In any repository that has a `slop.toml` manifest (or while auditing an external
firmware repo using the `slop-audit` skill):

1. Open your coding agent in that repository (`cd /path/to/your-repo`).
2. `slop mcp` requires a `slop.toml` in the working directory or an ancestor
   directory at startup (or pass `--config <path>` when invoking `slop mcp`
   directly). For an audit repo without one yet, create a minimal `slop.toml`
   first using the `slop-audit` skill before starting MCP tools.
3. Ask the agent to check a spec (`check`), produce a counterexample trace
   (`trace`), generate C/Rust logic (`generate` / `generate_check`), or replay a
   trace on the host (`replay_host`).

## 4. Honest limits

Evidence, not certification. The check runs against the Quint model, not
against the firmware binary. Replay covers only the traces you choose. The C
and Rust generators are not verified. `slop mcp` opens no serial port and never
flashes a board.
