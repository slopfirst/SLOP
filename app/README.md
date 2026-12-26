# App

The SLOP web app: a browser page and the backend that serves it.
The backend binds `127.0.0.1` and serves `app/public/`, two browser libraries under `/vendor/`, `/api/` and the WebSocket at `/ws`.

## Run

```sh
pnpm install
cargo build -p slop          # the agent tools need the built binary
pnpm --filter app dev
pnpm --filter app test
```

`dev` prints the address and a one-time link:

```
SLOP app on http://127.0.0.1:5173/
Open this link once: http://127.0.0.1:5173/?launch=<code>
```

## Session

- The link works one time. It stores the session token in an `HttpOnly`, `SameSite=Lax` cookie and sends the browser on to `/`.
- The token is never printed and never rides in a URL. A new run makes a new token.
- Press Enter in the terminal for a new link, for example for a second browser. The link before it stops working.
- Every route needs the token: pages, `/vendor/`, `/api/` and `/ws`. A program sends it as `authorization: Bearer <token>`.
- Every request needs a `Host` of this server. The WebSocket also needs an `Origin` of this server.
- The cookie belongs to the host in the address, `127.0.0.1`. A SLOP button on the website can open that address. `localhost` has no session.
- A browser sends a cookie to every port of its host. So another program that serves `127.0.0.1` on this computer receives the cookie when you open it in the same browser. Run only programs you trust there.

## Environment

| Variable | Default | Use |
| --- | --- | --- |
| `HOST` | `127.0.0.1` | Address to bind. With another address, a request must name that same address in `Host`. |
| `PORT` | `5173` | Port to bind. `0` picks a free port. |
| `SLOP_BIN` | `target/debug/slop`, `target/release/slop`, then `PATH` | The built `slop` binary. A relative path starts at the repo root. The backend never runs `cargo run`. |
| `SLOP_PROJECTS` | `.` | The projects: folders with a `slop.toml`, relative to the repo, separated by commas. The first one is the default. |
| `SLOP_AGENT` | `claude` | Name of the agent adapter in `server/agents/registry.mjs`. |
| `SLOP_AGENT_BIN`, `SLOP_AGENT_MODEL` | none | Program and model of the agent CLI. |
| `SLOP_TURN_TIMEOUT_MS` | 30 minutes | Longest agent turn. Then the backend kills it. |
| `SLOP_BENCH_PORT` | none | Serial port of the bench, best a `/dev/serial/by-id/...` path. The backend opens it once at start (that resets the bench) and opens no other port. When the port closes or does not open, it tries again every 3 s. Without it the bench panel shows the bench as off. |
| `SLOP_BENCH_ACK_MS` | 2000 | How long a bench command waits for its `ack`. |
| `SLOP_TOKEN` | random | Optional session and Bearer token (at least 16 characters). Set it on a remote server so external MCP clients can connect with `Authorization: Bearer <SLOP_TOKEN>`. Never printed to stdout. |
| `SLOP_PUBLIC_HOSTS` | none | Comma-separated public `Host` names (e.g. `app.slopfirst.com`) allowed in addition to the bound address when serving behind a reverse proxy. Enables `https://` Origin checks and `Secure` session cookies behind `x-forwarded-proto: https`. |
| `SLOP_MCP_MAX_SESSIONS` | 8 | Maximum concurrent remote MCP sessions on `/mcp`. |
| `SLOP_MCP_IDLE_TIMEOUT_MS` | 30 minutes | Idle remote MCP sessions (with no in-flight tool call) are closed after this duration. |
| `SLOP_MCP_REQUEST_TIMEOUT_MS` | 15 minutes | Maximum wait for one remote MCP JSON-RPC request before cancelling it. |

## Remote MCP (Streamable HTTP)

External MCP clients (Claude Code, Claude Desktop, Antigravity, or any MCP Streamable HTTP 2025-03-26 client) can connect directly to `/mcp` using their own subscription/tokens — no local SLOP or Quint install is needed on the client machine:

```sh
claude mcp add --transport http slop "https://app.slopfirst.com/mcp" \
  --header "Authorization: Bearer $SLOP_TOKEN"
```

- Pass `?project=<id>` to bind the session to a specific project from `SLOP_PROJECTS`.
- `POST /mcp` handles `initialize` (returning `Mcp-Session-Id`), JSON-RPC requests, batches, and notifications (`202 Accepted`).
- `GET /mcp` with `Accept: text/event-stream` and `Mcp-Session-Id` streams server-initiated JSON-RPC notifications over SSE.
- `DELETE /mcp` with `Mcp-Session-Id` terminates the session and kills its `slop mcp` process group.
- Every remote `tools/call` and its result are published live to the web UI over `/ws`, updating the stage rail, Remote MCP activity feed, diagrams, spec, and generated logic in real time.
- `GET /healthz` returns `200 {"ok":true}` without authentication for container and PaaS liveness checks.

### Remote deploy (Docker / Fly.io)

Build and run locally with Docker from the repo root:

```sh
docker build -f app/Dockerfile -t slop-app .
docker run --rm -p 5173:5173 \
  -e SLOP_TOKEN="$(openssl rand -hex 32)" \
  -e SLOP_PUBLIC_HOSTS="app.slopfirst.com" \
  slop-app
```

Or deploy on Fly.io using [app/fly.toml](fly.toml) (never commit `SLOP_TOKEN`):

```sh
fly secrets set SLOP_TOKEN="$(openssl rand -hex 32)" -c app/fly.toml
fly deploy -c app/fly.toml
```

## Agent

The backend runs an agent CLI as a child process, one turn per chat message. It calls no vendor SDK.

- The agent gets no built-in tool and no shell. It gets only the `slop mcp` tools that `plugins/slop/skills/slop-pipeline/tools.json` lists, and the skills in `plugins/slop/skills/` as its system prompt.
- Each project has its own session: its own conversation, its own empty working folder and its own MCP config for its `slop.toml`. A session starts with the first message of its project.
- The agent process gets only an allowlist of environment variables. Other secrets of the backend stay out.
- One adapter exists, `claude`. To add an agent CLI, write a factory that returns `command()` and `parseLine()` and register it in `server/agents/registry.mjs`.

The browser sends these messages over `/ws`. `project` is a project id from `/api/status`. Without it the message goes to the default project.

| Message | Effect |
| --- | --- |
| `{ "type": "chat", "text": "...", "project": "." }` | Starts a turn. The reply comes at once. The turn arrives as `{ "type": "agent", "project", "event" }` messages, up to `turn_end`. |
| `{ "type": "cancel", "project": "." }` | Ends the running turn. |
| `{ "type": "reset", "project": "." }` | Ends the running turn and forgets the conversation of this project. Other projects keep theirs. |
| `{ "type": "apply", "files": [{ "path", "text", "base" }], "project": "." }` | Writes the files, then runs `slop check`. See "Apply" below. |
| `{ "type": "bench_cmd", "cmd": { "cmd": "fault", "kind": "drop", "on": true } }` | Checks the command with `public/lib/benchcmd.mjs`, gives it an id, writes `@C` to the bench and replies with the `ack` once the bench acks ok. A bad command, `ok: false` or no ack in time is an `error`. |
| `{ "type": "bench_log" }` | Replies with the newest bench lines. Every new line arrives as `{ "type": "bench", "line" }`. |

`GET /api/bench/stream` streams the same bench lines as server-sent events, for curl.
`node app/scripts/bench-cmd.mjs "<launch link>" '{"cmd":"clear"}'` sends one bench command to a running backend.

### Questions from the agent

The agent asks its safety questions with the `ask_user` tool, one question per call.
An agent CLI in print mode has no answer form, so the question goes through the chat:

1. `slop mcp` answers the call with the verdict `asked_in_chat`. The backend sets `SLOP_ASK=chat` for it. With that value the question always goes to the chat, also when the agent CLI offers a form, and `slop mcp` runs no other tool in that turn. No step uses a guessed answer.
2. The backend sends a `{ "type": "question", "question", "choices" }` event. The page shows the question, and the chat stage says "asks you".
3. The user's next message is the answer. The backend sends it to the agent with the question in front.

`/api/status` lists the open questions of each project in `projects[].questions`, so a page that opens or reconnects still shows them. If the agent CLI does not start for the answer, the question stays open and the next message answers it.

An adapter must start `slop mcp` anew for each turn: after a question, that server refuses its other tools until it ends.

`pnpm --filter app test` runs this path with the built `slop` binary and a scripted agent without a model (`test/ask.test.mjs`). It is skipped when no `slop` binary is built.

`node app/scripts/smoke-chat.mjs "<launch link>" "hello"` sends one message to a running backend and prints the events. A turn of a real agent spends tokens of your account.

### Apply

The agent writes no file. It proposes the whole text of a file in the chat, in a fenced block whose first line names the path:

````text
```quint file=quint/tank_pump/system_v2.qnt
module system_v2 { ... }
```
````

1. The page shows each proposal as a card with the difference to the file on disk (`GET /api/file?path=...`).
2. The user presses Apply. Only then does the page send the `apply` message, and only then does the backend write.
3. The backend sends `{ "type": "files", "project", "files" }` to every browser and runs `slop check` on the project. The result arrives as `{ "type": "check", "project", "state": "done", "ok", "code", "text" }`. `ok` is `null` when the check gave no verdict.

Rules of the backend (`server/files.mjs`, `server/apply.mjs`):

- It writes only `slop.toml` and `quint/<system>/<file>.qnt` of the project, never a generated file, never through a symlink, at most 20 files of 256 KiB.
- `base` is the SHA-256 of the file that the diff showed, or `null` for a new file. If the file on disk is another one by now, nothing is written.
- It refuses while the agent of that project runs a turn.
- All files of one message are checked first and then written together. If a write still fails halfway, the reply names the files that changed, and the check runs on what is on disk.
- A proposed `slop.toml` must parse, and its paths (`spec`, and `project` and `hardware` of a node or the bench) must stay inside the project.
- A block inside another code block is an example, not a proposal. A block that is cut off is text.
- The check result is for the user. The agent calls its own `check` tool after the user says the files are in place.

## Stages

The page lists every stage of the pipeline in one rail: chat, diagram, spec, logic, hardware, build, flash, LARP, proof and report.
Every stage always shows a status. A stage with no backend yet says "not yet" and names its issue. Every stage has a backend now.

- A status comes from two places: what the backend finds on disk (`/api/stages`) and the results of the agent's `slop` tool calls in this chat. A new result turns the later results stale.
- "on disk" means only that the files exist. The page does not compare generated logic, a build or a proof with the spec on disk.
- A check that names another spec than the one in `slop.toml` is a note on the stage. It does not set the status.
- The page only reads the project. It reads files that `slop.toml` names and files under `out/`, never a path outside the project folder and never through a symlink.
- The diagram stage shows reference diagrams of the demo, marked as such, until `slop gen` writes `out/gen/*.dot`.
- The hardware stage shows the SVG files of `out/hardware/<node>/` and the `hardware_sha256` of `out/<node>/manifest.json`.
- The proof stage shows `spec`, `scope`, `result` and `beta` of `out/proof.json` as the file gives them. Its status is "proved" or "not proved", from `result`.
- The flash stage flashes a node from Chrome or Edge over Web Serial with esptool-js. It reads `merged.file`, `merged.offset`, `merged.size` and `merged.md5` of `out/<node>/manifest.json`, checks the chip against the node's `target`, writes the image and compares `flashMd5sum` with `merged.md5`. It never offers the bench: the backend holds the bench port, so the bench is flashed with `idf.py`. A node with the same chip as the bench asks the person to confirm the board by its MAC. The backend never opens a serial port; a person picks the port in the browser.
- The report stage checks the signed report of a node, `out/<node>/report.json`, against its board. The backend serves the report and the public key (`signing.pub`, from `SLOP_KEY_DIR`, then `XDG_CONFIG_HOME/slop`, then `~/.config/slop`) and checks nothing. The page does the checks, with Web Crypto and esptool-js:
  - **Signature:** Ed25519 over the canonical JSON, and `key_id` must name the public key. A browser without Ed25519 gives "not checked", never a pass.
  - **Board:** the chip ID (base MAC), the app slot that boots, and the MD5 of `firmware_size` bytes of that slot. The slot comes from the partition table at `0x8000` and the two `otadata` entries, by the rules of the ESP-IDF bootloader: the entry with the higher valid sequence wins and the slot is `(seq - 1) % number of OTA slots`. Without a valid entry the factory app runs, or else `ota_0`. An entry that is `PENDING_VERIFY` is reported: the next boot rolls back.
  - **Colour:** green needs every check to pass. Any failed check is red, also a signed `fail` verdict, a verdict that the traces of the report contradict (the page recomputes it, like `slop report verify`), and a report of another node than the selected one. Anything that was not checked is "unverified". "Check the signature" runs without a board.
  - **A pending app is never green.** If an `otadata` entry is `PENDING_VERIFY`, the running app has not marked itself valid, and the next boot rolls back to the other slot. The page predicts that slot, and says "unverified". Let the new app run until it is valid, then check again.
  - **The page writes nothing to the flash, but connecting resets the board,** and a reset of an app that never validated itself makes the bootloader roll it back. A read that fails gives the board back to its app with a hard reset.
  - **What the signature proves.** The public key comes from the machine that runs this server, and the report comes from the same place. So a green report shows that the report and the firmware were not changed since `slop report sign` ran *with this key*. It says nothing about who signed: anyone who can run `slop report sign` here can sign any traces. A report signed on another machine shows red here, because its `key_id` names another key. Pinning a key on another machine is not built.
- A diagram is drawn in the browser from a DOT file. Links, event handlers and scripts are removed from the drawing.
- On a phone the page has one column: the rail picks the chat or one stage. On a wide screen the chat stays next to the stage.

To look at every stage without an agent, a build or a board:

```sh
node app/scripts/demo-ui.mjs                        # demo data, port 5199, prints a launch link
node app/scripts/screenshot.mjs "<launch link>" out/ui
```

`screenshot.mjs` needs Chrome, Chromium or Edge (`CHROME=<path>`). It saves one picture per stage at desktop and at phone width, prints the status of each stage, and fails when a stage has no status or the page is wider than the screen.

## Files

| Path | Content |
| --- | --- |
| `server/main.mjs` | Entry point. |
| `server/http.mjs` | HTTP and WebSocket server: Host, Origin and token checks, the launch link. |
| `server/hub.mjs` | Routes WebSocket messages to their handlers and sends events to every browser. |
| `server/config.mjs` | Environment, the projects, the `slop` binary, the MCP config, the agent's tools and prompt. |
| `server/agents/` | The adapter registry, the one adapter, the session of one chat and the pool with one session per project. |
| `server/lines.mjs` | Splits a stream into lines. |
| `server/bench/` | The bench port: open it once (`serial.mjs`), split lines and match acks (`link.mjs`), stream lines and answer `bench_cmd` (`service.mjs`). |
| `public/lib/benchcmd.mjs`, `public/lib/benchlog.mjs` | The one bench command check, used by the page and the backend, and the `@L` line parser. |
| `server/project.mjs` | Read-only project data for the stages, under `/api/`. |
| `server/flash.mjs` | The flash plan of every board and the merged image of a node, under `/api/flash`. |
| `server/files.mjs`, `server/apply.mjs` | Apply: the path rule and the write of proposed files, the `apply` message and `slop check` after it. |
| `public/lib/proposals.mjs`, `public/lib/diff.mjs` | Finds the proposed files in a text of the agent, the one path rule for Apply, and the line diff. |
| `server/reference/` | Reference diagrams of the demo, shown until `slop gen` writes diagrams. |
| `public/app.js`, `public/ui/` | The page: state and backend calls in `app.js`, views without state in `ui/`. |
| `public/lib/` | Decisions of the page with no DOM, with tests: stage status, reconnect, SVG cleaning. |
| `scripts/` | `demo-ui.mjs` and `screenshot.mjs` for the page, `smoke-chat.mjs` for one chat message. |
