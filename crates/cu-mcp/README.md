# cu-mcp

A [Model Context Protocol](https://modelcontextprotocol.io) server that lets any MCP client
(Claude Code, Claude Desktop, Codex, Cursor, VS Code, ...) see and control a Mac through this
toolkit. The protocol (JSON-RPC 2.0, MCP, Streamable HTTP) is implemented in this crate, with no
SDK or async runtime, so the server starts instantly and depends only on `serde_json`, `png` and
`jpeg-encoder`.

- **Transports:** stdio (newline-delimited JSON) and Streamable HTTP (localhost-only by default,
  `Origin`/`Host` checks, optional bearer token, SSE for progress).
- **Protocol:** dual-era. It speaks the stateless **2026-07-28** revision (`server/discover`,
  per-request `_meta`, `resultType`, cache hints, header validation) and the `initialize`-based
  **2025-11-25, 2025-06-18, 2025-03-26, 2024-11-05** revisions. Each response is shaped for the
  version its request uses.
- **Tools built for models:** a small set of tools with strict JSON Schemas and
  `readOnlyHint`/`destructiveHint` annotations. Actions can be sent as a first-class `batch`, and
  an optional Anthropic-style `computer` tool is available.

## Running it

This crate is a library. The binary that connects it to the real macOS backends lives in another
crate. Whatever that binary is called, it does this:

```rust
use cu_mcp::{Config, HttpConfig, Server};

let server = Server::new(backend /* cu_core::Backend */, Config::from_env());
server.serve_stdio()?;                                   // stdio: the client launches us
// or
let http = server.serve_http(HttpConfig::default())?;    // http://127.0.0.1:8765/mcp
http.join();
```

The examples below use `/usr/local/bin/cu-mcp` for the binary. Change the path to wherever yours
is installed.

> **Permissions.** macOS gives Screen Recording and Accessibility permissions to the app that
> *launches* the server: your terminal, Claude Desktop, Cursor, and so on. Grant both to that app
> in System Settings → Privacy & Security. Without them, tools return a clear "permission
> denied" error and the server keeps running.

## Client configuration

### Claude Code

```sh
claude mcp add computer -- /usr/local/bin/cu-mcp
# with options
claude mcp add computer -e CU_MCP_MAX_DIMENSION=1024 -e CU_MCP_DENY=open_url -- /usr/local/bin/cu-mcp
# over HTTP (server started separately)
claude mcp add --transport http computer http://127.0.0.1:8765/mcp --header "Authorization: Bearer $CU_MCP_TOKEN"
```

### Claude Desktop

`~/Library/Application Support/Claude/claude_desktop_config.json`:

```json
{
  "mcpServers": {
    "computer": {
      "command": "/usr/local/bin/cu-mcp",
      "env": { "CU_MCP_IMAGE_FORMAT": "jpeg", "CU_MCP_MAX_DIMENSION": "1280" }
    }
  }
}
```

### Codex

`~/.codex/config.toml`:

```toml
[mcp_servers.computer]
command = "/usr/local/bin/cu-mcp"
env = { CU_MCP_PROFILE = "granular" }

# or over HTTP
# [mcp_servers.computer]
# url = "http://127.0.0.1:8765/mcp"
# bearer_token_env_var = "CU_MCP_TOKEN"
```

### Cursor

`~/.cursor/mcp.json` (or `.cursor/mcp.json` in a project):

```json
{
  "mcpServers": {
    "computer": { "command": "/usr/local/bin/cu-mcp" }
  }
}
```

Over HTTP: `{ "mcpServers": { "computer": { "url": "http://127.0.0.1:8765/mcp" } } }`.

### VS Code

`.vscode/mcp.json`:

```json
{
  "servers": {
    "computer": { "type": "stdio", "command": "/usr/local/bin/cu-mcp" }
  }
}
```

## Tools

| Tool | What it does | Hints |
|---|---|---|
| `screenshot` | Main display, a window, a display, or a region. Returns the image plus `screenshot_id`, size and bounds | read-only |
| `click` | x/y or `element`; `button`, `count` (2 = double, 3 = triple), held `modifiers` | destructive |
| `move_mouse` | Hover at x/y or over an element | |
| `drag` | `from` → `to`, optional `duration_ms` | destructive |
| `scroll` | `direction` + `amount` in wheel notches, at x/y / element / pointer | |
| `type_text` | Unicode text, optional `submit` (Return) | destructive |
| `press_key` | Chord such as `cmd+shift+t`, optional `repeat` | destructive |
| `get_ui_tree` | Compact accessibility tree with `[index]` per element | read-only |
| `find_elements` | Search the tree by `text` and/or `role` | read-only |
| `press_element` / `set_value` / `focus_element` | Act on an element through accessibility (no mouse) | |
| `list_apps` / `list_windows` | Running apps; windows front to back with ids and bounds | read-only |
| `launch_app` / `activate_app` / `focus_window` / `open_url` | App and window control | |
| `find_text` | OCR the screen (or a window/region); returns boxes and click-ready centres | read-only |
| `wait` | Sleep `ms`, or poll until text/element appears (or disappears with `gone`) | read-only |
| `batch` | Run up to 50 steps in one call and get one observation back (screenshot, UI tree or none) | destructive |
| `computer` | Anthropic-style single tool with an `action` enum (opt-in, see below) | destructive |

The compact tree format costs about one line per element:

```text
MockApp (pid 4242): 4 elements; coordinates are screenshot #1 pixels
[1] application "MockApp"
  [2] window "Mock Window" @160,160 480x320
    [3] textfield "Name" value="" @240,272 160x19
    [4] button "OK" @240,320 64x24
```

Any tool that takes an `element` accepts its index (`4`, `"4"`, `"[4]"`) or a backend element id.
Indices refer to the most recent `get_ui_tree` / `find_elements` call. Both number elements the
same way, so indices from one work with the other as long as the UI has not changed.

### Batching

Each round trip to the model costs seconds, while each action costs microseconds. When the model
already knows the next few steps, it should send them in one `batch` call:

```json
{ "actions": [
    { "tool": "click", "x": 412, "y": 88 },
    { "tool": "type_text", "text": "quarterly report", "submit": true },
    { "tool": "wait", "text": "Results", "timeout_ms": 5000 }
  ],
  "observe": "screenshot" }
```

A step takes the same arguments as the tool it names. The result is a numbered line per step
plus one final observation. By default the batch stops at the first failing step
(`stop_on_error`) and reports `isError: true`. `pause_ms` adds a delay between steps. Batch steps
must pass the server's allow/deny and read-only filters. `screenshot` and nested `batch` cannot
be steps; ask for a screenshot with `observe` instead.

### The `computer` tool

Set `profile` to `computer`, or to `both` (`CU_MCP_PROFILE=computer`), to expose a single
`computer` tool shaped like Anthropic's computer-use tool. It supports these actions:
`screenshot`, `zoom`, `cursor_position`, `mouse_move`, `left_click`, `right_click`,
`middle_click`, `double_click`, `triple_click`, `left_click_drag`, `left_mouse_down`,
`left_mouse_up`, `scroll`, `key`, `hold_key`, `type` and `wait`. Other parameters:

- `coordinate` and `start_coordinate` are `[x, y]` in screenshot pixels.
- `text` holds the keys or text. For clicks and scrolls, it names the modifiers to hold.
- `scroll_direction` and `scroll_amount` control scrolling.
- `duration` is in seconds.
- `region` is `[x0, y0, x1, y1]`.

`zoom` returns a detailed crop of a region but does not change the coordinate space.

## Coordinates

Models see a screenshot that has usually been downscaled. Every screenshot records how its
pixels map to the screen, and pixel coordinates are converted to global logical points with that
mapping:

```text
point.x = bounds.x + px * bounds.width  / image_width
point.y = bounds.y + py * bounds.height / image_height
```

- Coordinates refer to the **most recent screenshot** taken by `screenshot`, the `computer`
  action, `batch` observations, or the `computer://screen` resource. The 16 most recent mappings
  are kept, and any coordinate tool can name an earlier one with `screenshot_id`.
- Before the first screenshot, the mapping is the one a default full-display screenshot would
  have. This keeps a model that was told the screen size consistent from its first call.
- Outputs use the same space: element frames in `get_ui_tree`, window bounds and `find_text`
  centres are all in the current screenshot's pixels. Whatever the model reads can be clicked
  directly.
- Coordinates outside the image are rejected with an error that tells the model which image
  size applies. This catches models that guess at the wrong scale.
- In a `batch`, every step uses the screenshot the model was looking at when it sent the batch.
  Screenshots cannot be steps, so this mapping never changes mid-batch.
- Set `coordinates: points` (`CU_MCP_COORDINATES=points`) to use global points directly.

## Configuration

`Config` deserializes from JSON with every field optional. `Config::from_env()` reads these
environment variables:

| Variable | Default | Meaning |
|---|---|---|
| `CU_MCP_PROFILE` | `granular` | `granular`, `computer`, or `both` |
| `CU_MCP_READ_ONLY` | off | Expose only read-only tools (observe, never act) |
| `CU_MCP_ALLOW` | all | Comma-separated tool allowlist |
| `CU_MCP_DENY` | none | Comma-separated tool denylist |
| `CU_MCP_MAX_DIMENSION` | `1280` | Default longest screenshot edge (px) |
| `CU_MCP_IMAGE_FORMAT` | `jpeg` | `jpeg` or `png` |
| `CU_MCP_JPEG_QUALITY` | `80` | 1-100 |
| `CU_MCP_COORDINATES` | `screenshot` | `screenshot` or `points` |
| `CU_MCP_LOG` | `info` | stderr log level (`debug` … `emergency`, or `off`) |

Logs are JSON lines on **stderr only**, because stdout carries the protocol. `HttpConfig` sets
the bind address (loopback only unless `allow_remote`), path, `bearer_token`, extra
`allowed_origins`, body limit and idle timeout.

## Resources and prompts

- Resources: `computer://screen` (image), `computer://ui-tree` (text), and `computer://windows`,
  `computer://apps` and `computer://displays` (JSON). A resource is listed only when the tool
  behind it is enabled, so resources cannot bypass the allow/deny lists or read-only mode.
- Prompts: `operate_computer` (takes a `task`; teaches the efficient tool strategy) and
  `describe_screen`.

## Protocol notes

- **2026-07-28 requests** must carry `io.modelcontextprotocol/protocolVersion` and
  `clientCapabilities` in `_meta`. They get `resultType`, `serverInfo` in `_meta`, and
  `ttlMs`/`cacheScope` on list results. The server rejects unknown versions with
  `UnsupportedProtocolVersion` (-32022), which lists the versions it supports.
- **Legacy clients** call `initialize`. The stdio process remembers the negotiated version. Over
  HTTP, the version comes from the `MCP-Protocol-Version` header (2025-03-26 if the header is
  missing). The server never creates sessions.
- **HTTP:** `POST` only (`GET`/`DELETE` → 405). Modern requests must send `Mcp-Method` and
  `Mcp-Name` headers that match the body; base64 `=?base64?…?=` values are decoded. A mismatch
  gets 400 with `HeaderMismatch` (-32020). An unknown method gets 404 with -32601.
- **Progress and logs:** the server sends `notifications/progress` (for `batch` and `wait`) when a
  request includes a `progressToken`. It sends `notifications/message` when the request sets
  `io.modelcontextprotocol/logLevel`, or after a legacy `logging/setLevel`. Over HTTP, these
  notifications arrive on an SSE response stream.
- **Cancellation:** on stdio, `notifications/cancelled` stops the work (waits and batches check
  between steps) and suppresses the response. Over HTTP, closing the connection does the same.
- **Concurrency:** tool calls run on a small elastic thread pool, so a long `wait` never blocks a
  `click`. Actions that inject input are serialized, so concurrent calls cannot interleave their
  events.
- **Not supported:** `subscriptions/listen` is acknowledged with an empty filter and then closed,
  because nothing here changes at runtime. Completions, sampling, elicitation and the
  `io.modelcontextprotocol/tasks` extension are also not supported.

## Encoders

Screenshots are encoded through the `ImageEncoder` trait. The default encoder does an
area-average downscale (with a 2:1 fast path for Retina captures) into a reusable per-thread
buffer, then uses `png` (fdeflate Fast mode) or `jpeg-encoder`. To inject a faster encoder:

```rust
let server = cu_mcp::Server::with_encoder(backend, config, std::sync::Arc::new(MyEncoder));
```

An encoder chooses its own output size within `EncodeOptions`. The coordinate mapping comes from
the size the encoder reports, so clicks stay accurate.

## Testing and benchmarks

```sh
export CARGO_TARGET_DIR=target/cu-mcp
cargo test -p cu-mcp                 # protocol, tools (vs MockComputer), HTTP on an ephemeral port
cargo bench -p cu-mcp --bench latency
```

The tests drive the server in-process with scripted JSON-RPC over in-memory pipes and over real
localhost sockets. Every tool is checked against the exact `InputEvent`s recorded by
`cu_core::mock::MockComputer`. Nothing touches the real machine.

The bench measures request-to-response latency through the full stack against the mock:

- a `click` takes about 3.5 µs in process and about 0.1–0.3 ms through the stdio pipe and worker
  handoff;
- a 1280-px JPEG screenshot of the mock's 2560×1600 frame takes about 6.5 ms, almost all of it
  downscaling and encoding.

These numbers come from a heavily loaded shared machine, so treat them as upper bounds.
