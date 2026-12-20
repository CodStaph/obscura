`obscura mcp` exposes obscura as a Model Context Protocol server so MCP-capable clients (Claude Desktop, Claude Code, etc.) can drive it.

Render-enabled builds can load additional fonts for screenshots and PDF output:

```bash
obscura mcp --font-dir /path/to/fonts
```

Repeat `--font-dir` to load multiple directories. It recursively loads TTF, TTC,
OTF, and OTC files once before rendering, using the same opt-in font database as
`obscura serve`. System fonts are not scanned automatically. Invalid directories
fail at startup, and no-render builds reject a nonempty font directory option.
The option works with both stdio and HTTP transports.

## Run

Stdio (default, for direct client integration):

```bash
obscura mcp
```

For an agent that needs a smaller tool list, use `obscura mcp --slim`. It
advertises navigate, snapshot, click, fill, batch, evaluate, wait, markdown, and
close, plus screenshot in render builds. Other tools can still be called by
name, so this flag reduces tool-schema context rather than restricting access.
It works with both stdio and HTTP; the default tool list is unchanged.

HTTP (for remote or shared use):

```bash
obscura mcp --http --port 3000
```

The HTTP transport binds `127.0.0.1` by default. Bind all interfaces with `--host` for a container or sidecar deployment:

```bash
OBSCURA_MCP_TOKEN="$(openssl rand -hex 32)" \
  obscura mcp --http --host 0.0.0.0 --port 3000
```

With stealth and proxy:

```bash
obscura mcp --stealth --proxy http://proxy.example.com:8080
```

## Security

The HTTP transport exposes a privileged browser session. Its guards are:

- **Bearer authentication.** Set `OBSCURA_MCP_TOKEN` and send it in the `Authorization: Bearer ...` header. A non-loopback bind is refused without a token of at least 32 bytes.
- **Origin allowlist.** Browser requests are refused by default. Set `OBSCURA_MCP_ALLOWED_ORIGINS` to permit specific browser origins. Native clients send no `Origin` and are unaffected.
- **Resource bounds.** Request bodies, headers, JSON-RPC batches, pending work, and live connections are bounded.

```bash
OBSCURA_MCP_TOKEN="$(openssl rand -hex 32)" \
OBSCURA_MCP_ALLOWED_ORIGINS="https://app.example.com" \
  obscura mcp --http --host 0.0.0.0
```

## Tools exposed

The server keeps a live browser session, so tools operate on the current page rather than taking a URL each call. Navigate first, then read or act.

The active page continues running timers and network callbacks between tool
calls over both stdio and HTTP. Task driving is wake-driven and parks when
the page is idle; a future timer does not block incoming MCP requests.

Navigation and lifecycle:

- `browser_navigate`, `browser_back`, `browser_forward`, `browser_reload`, `browser_close`

Read the page:

- `browser_snapshot`: current URL, title, actionable element references, control
  states, and visible body text. References can be passed directly to interaction
  tools without a separate listing call. Names use the same native accessibility
  logic as CDP, including associated labels and ARIA name precedence.
  `max_chars` defaults to 4000 and is shared by whole control descriptions first,
  then body text. Omission markers are added outside that budget. URL and title
  are separately capped at 256 characters each; `max_chars: 0` returns only that
  metadata. Descriptions preview at most 80 characters per name or value and
  do not include password control values.
  For token-cheaper reads pass `semantic: true`: one role-grouped line per
  meaningful node (deduped, roughly 16x smaller than raw HTML), with element
  refs still attached to interactables. `compact: true` writes role codes
  (`h`, `btn`, `txt`, ...) instead of role words. `target` scopes the snapshot
  to one subtree — a ref (`e3`), a CSS selector, or `role=<role> name=<name>`
  (which errors on ambiguity instead of picking silently) — and reports how
  many nodes sit outside the scope.
- `browser_markdown`, `browser_links`, `browser_extract`: page as markdown, link list, or structured content.
- `browser_interactive_elements`, `browser_detect_forms`: actionable elements and form fields.

Snapshots and interactive-element listings exclude HTML/ARIA-hidden content;
render builds also apply computed CSS visibility. Hidden text explicitly
referenced by a visible control can still supply its accessible name. These are
compact browsing context, not a claim of complete accessibility conformance.
- `browser_get_attribute`, `browser_count`, `browser_search`: read an attribute, count matches, find text.

Interact:

- `browser_click`, `browser_fill`, `browser_fill_form`, `browser_type`, `browser_press_key`, `browser_select_option`, `browser_scroll`, `browser_batch`

Wait and run JS:

- `browser_wait_for`, `browser_wait_for_text`, `browser_wait_for_function`, `browser_evaluate`

`browser_wait_for_function` polls the JavaScript expression in `function` until
it becomes truthy. `timeout` defaults to 30000 ms and `pollIntervalMs` to 100 ms.

`browser_evaluate` accepts JavaScript scripts, executes them once, and waits for
returned promises. `timeoutMs` defaults to 5000 ms and bounds synchronous
execution as well as promise settlement. Exceptions, rejected promises, and
timeouts return MCP tool errors (`isError: true`); a successful JavaScript
`null` or `undefined` result is still returned as `null` text.

Run a whole chain in one call — `browser_run_script`:

- `browser_run_script`: run a declarative automation script and get a
  structured trace back in one round trip

Pass a `script` object with a `steps` array; every step is one of:

- `navigate` (`url`, optional `waitUntil`, default `contentstable`)
- `wait_for_function` / `wait_for_text` (`expr` or `text`, `timeout_ms`)
- `extract` (`expr`): evaluate and return the JSON result
- `click` / `fill` / `type` / `select_option` / `press_key` / `scroll`
  (same trusted-event dispatch as the single-step tools)
- `screenshot` (`path` to write a PNG, or omit `path` for base64; goes
  through the screenshot stability gate)
- `assert` (`expr`, `abort_on_fail`): record pass/fail; aborting asserts stop
  the script
- `repeat` (`times`, `max`, optional `until` expression, inner `steps`): a
  bounded loop

An optional `budget_ms` bounds the whole script. The engine enforces a step cap
(200), a repeat cap (50) and an extract size cap (256 KB). The result is a JSON
trace: `{ok, duration_ms, steps: [{i, op, ok, duration_ms, result?, error?}],
error?}`. A failed navigation or an aborting assert stops the script and the
trace carries every step that ran — diagnose and rewrite the script in one
agent turn instead of re-running it step by step. Use it instead of a
step-by-step tool loop whenever the chain is deterministic.

Interaction tools also report execution failures as tool errors.
Internal interaction and extraction scripts have a five-second execution and
serialization deadline.
`browser_fill_form` does not submit if any field fails, and completes a queued
submit navigation before replying. A failed interaction can have partial side
effects; take a fresh snapshot before deciding whether to retry.

`browser_batch` runs several interactions (`click`, `fill`, `type`, `select`,
`check`, `uncheck`, `press_key`, `scroll`) in ONE tool call: the actions run
locally as a single composed script, so a multi-step flow costs one model
round-trip instead of one per step. Up to 25 actions; each reports `ok:` or
its own `error:` line, and one bad ref does not fail the rest. Prefer it over
N separate calls for deterministic flows.

Record and replay (PandaScript-style):

- `browser_record`: turn action recording on/off (also enabled at startup with
  `OBSCURA_RECORD_ACTIONS=1`). While on, every mutating tool call appends the
  vanilla JavaScript it ran to an internal script.
- `browser_get_recorded_script`: read that script (one statement per action);
  pass `reset: true` to drain it. Save it and replay later with
  `browser_run_script` or CLI `--eval` — deterministic, zero model involvement.

Diagnostics:

- `browser_network_requests`, `browser_console_messages`

Observation push and polling:

- `browser_event_marker`: cheap marker read for every tab
  (`{tabId, url, marker, pending, changed}`); `since` compares against each
  tab's marker
- `browser_read_events`: read buffered console messages recorded after a
  marker value (`[seq] tabId message` lines); advances the tab's read cursor

Console messages are recorded per tab as they are observed. On the stdio
transport the server also pushes a `notifications/obscura/events` JSON-RPC
notification (`{tabId, url, added, marker}`) after every tool call and every
page-task pump turn, so an agent can react without polling. The HTTP
transport has no per-connection push channel; poll `browser_event_marker`
there. The recommended pattern: react to the pushed notification, or poll the
marker on a cadence, and call `browser_read_events` only for tabs whose
`changed` flag is true. Inactive tabs keep their console queues until a tool
call activates them, so their markers lag until then.

Visual output (render-enabled builds):

- `browser_screenshot`: current viewport as an MCP `image/png` content block.
- `browser_pdf`: current page as an embedded `application/pdf` resource.

`browser_screenshot` accepts optional positive `width` and `height` values in
CSS pixels and enforces a bounded capture size. `browser_pdf` accepts
`landscape`, `print_background`, `scale`, paper width/height, and top, bottom,
left, and right margins. Paper dimensions and margins are measured in inches.

For high-volume agent runs where screenshots only need to be structurally
correct, set `OBSCURA_PAINT_QUALITY=coarse` (see
[Environment variables](Environment-variables.md)); it skips gradient and
mask rasterization while keeping text, images, borders, shadows, and solid
fills.

Cookies and storage:

- `browser_get_cookies`, `browser_set_cookie`, `browser_clear_cookies`, `browser_storage_state`, `browser_set_storage_state`

Storage-state export includes localStorage for all stored origins and
sessionStorage for all stored origins in the active tab. Restoration merges
the supplied keys into their declared origins and can run before navigation.
Restored sessionStorage belongs only to the active tab, creating a default
tab if needed; localStorage and cookies belong to the browser context.
Origins must be canonical HTTP(S) origins, and storage entries are `[key, value]`
string pairs. Invalid input is rejected before mutation. A quota failure returns
a tool error and reports that preceding writes may already have been applied.
Cookie entries pass through the browser's existing cookie validation.

Tabs:

- `browser_tab_new`, `browser_tab_list`, `browser_tab_switch`, `browser_tab_close`

Switching tabs retains JavaScript globals, event listeners, frame state and
pending promises. Each open tab keeps its runtime in memory until closed.
Autonomous task progress currently belongs to the active tab; retaining a tab
does not promise that background work runs while another tab is active.

Element references stay valid across clicks, form fills, and scrolling that
stay on the page, so several actions can use one listing. A document navigation
attempt or tab switch retires all of them, and a framework rerender that
replaces an element makes its reference stale. Take a fresh snapshot or
interactive-element listing after either.

Treat references as opaque tokens. Each new snapshot or interactive-element
listing invalidates the previous tokens. A reference targets the original
native element, not a replacement or clone that copies its attributes; stale
references return a tool error instead of acting on a different element.

MCP exposes still-image and PDF output. It does not stream video frames; use
CDP `Page.startScreencast` for activity-driven screencasting.

## Web search (optional)

The browser tools act on pages the agent already has a URL for. To let it find
pages first, set `OBSCURA_WEB_SEARCH=keenable` in the server's environment.
This adds a `web_search` tool (`query`, optional `limit`, default 5, max 50)
that returns one JSON object per line with `title`, `url`, and `snippet`.
Responses larger than 1 MiB after decompression return a tool error.

The tool is not listed unless the variable is set. Each call sends the query
to the Keenable search API (`api.keenable.ai`) through the configured proxy.
No account is needed. The public endpoint is rate limited per IP; set
`KEENABLE_API_KEY` to raise the limit.

```json
{
  "mcpServers": {
    "obscura": {
      "command": "/path/to/obscura",
      "args": ["mcp"],
      "env": { "OBSCURA_WEB_SEARCH": "keenable" }
    }
  }
}
```

## Claude Desktop

Edit `~/Library/Application Support/Claude/claude_desktop_config.json` (macOS) or `%APPDATA%\Claude\claude_desktop_config.json` (Windows):

```json
{
  "mcpServers": {
    "obscura": {
      "command": "/path/to/obscura",
      "args": ["mcp"]
    }
  }
}
```

Restart Claude Desktop. The obscura tools appear in the tool list.

## Claude Code

```bash
claude mcp add obscura /path/to/obscura mcp
```

## With stealth in config

```json
{
  "mcpServers": {
    "obscura": {
      "command": "/path/to/obscura",
      "args": ["mcp", "--stealth"]
    }
  }
}
```

Local and private network addresses are blocked by default. CLI and stdio MCP
navigation errors explain the existing `--allow-private-network` /
`OBSCURA_ALLOW_PRIVATE_NETWORK=1` opt-in for your own local services. The hint
does not grant access, is omitted for known metadata endpoints and special
address ranges, and is not shown by the HTTP MCP transport.
