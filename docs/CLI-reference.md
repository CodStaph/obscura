## `obscura`

`--verbose`, `--proxy`, `--stealth`, `--platform`, `--obey-robots`,
`--user-agent`, and `--allow-private-network` work before or after a
subcommand. `--obey-robots`
applies to `fetch` and `scrape`. Pass `--port` after `serve`, `webdriver`, or `mcp`; the
top-level port selects CDP when no subcommand is given.

`--storage-dir` works before `serve`, `webdriver`, or `fetch`, or after `serve` or `fetch`.
When both positions are set, the subcommand value wins. `mcp` reads the
top-level value through `OBSCURA_STORAGE_DIR`. Multiworker `serve` does not
yet forward the directory to its workers. Pass `--v8-flags` before the
subcommand.

```
-v, --verbose                Enable debug logging
-p, --port <PORT>            CDP port (default 9222)
    --proxy <URL>            HTTP or SOCKS5 proxy
    --stealth                Consistent browser fingerprint + tracker blocking
    --platform <PLATFORM>    Stealth identity OS: windows, macos, linux, or host
                             (default: windows)
    --obey-robots            Respect robots.txt
    --user-agent <UA>        Override the User-Agent
    --storage-dir <DIR>      Persistent cookies and localStorage
    --identity <NAME>        Use a saved identity (global)
    --allow-private-network  Permit loopback / RFC1918 / link-local
    --v8-flags <FLAGS>       Raw V8 flags, applied at startup
-h, --help                   Help
-V, --version                Version
```

## `fetch` and `serve`: which one

Both run the same engine: V8, DOM, HTTP client pool, cookie jar, and rendering
pipeline are the same code, so what a page sees is identical. They differ in
lifecycle, protocol surface, and defaults.

| | `fetch` | `serve` (CDP) |
| --- | --- | --- |
| Shape | One-shot process: navigate, extract, exit | Long-lived WebSocket server |
| Pages | One, discarded after the run | Many, alive as long as the client keeps them |
| Output | `--dump`, `--selector`, `--eval`, `--screenshot` | The client drives it: DOM reads, `Runtime.evaluate`, screencast streams, screenshots |
| Concurrency | Single page, serial | `--workers N` process pool with connection recycling |
| Settle policy | Adaptive quiescence (5 s cap) or fixed `--wait`; applied automatically | None applied: the client controls timing via `waitUntil` and lifecycle events |
| `file://` access | Allowed by default (local-user workflow) | Refused unless `--allow-file-access` (network-facing daemon default) |
| Hard deadline | Process-level backstop kills a wedged run | Per-command watchdog; a hung page does not take down other sessions |

Use `fetch` (or `scrape` for batches) when the job is "load this URL, give me
this content". Use `serve` when the job is interactive: login flows, multi-step
driving, simulated input, watching behavior over time, or capturing output on
the client's schedule.

`--platform` picks the OS family the `--stealth` identity claims: User-Agent,
client hints, HTTP/2 fingerprint, and `navigator` all agree on it. It applies
to `fetch`, `serve`, `scrape`, `mcp`, and the bare CDP command. The default is
Windows, the identity `--stealth` has always used; `host` picks the OS family
the binary runs on (the identity is always x86_64). A `--user-agent` override controls
the UA and the OS exposed in client hints and `navigator`, not the transport profile.
In non-stealth builds the flag is accepted but inert.

## `obscura fetch <URL>`

Load a URL and print its content or an evaluated expression.

```
    --dump <FORMAT>          html | text | links | markdown | original | assets | cookies | semantic
                             (default html)
    --file <PATH>           Batch raw fetches from a URL list; - reads stdin
    --concurrency <N>       Parallel batch fetches (default 1; used with --file)
    --storage-dir <DIR>     Persistent cookies and localStorage
    --storage-state <PATH>  Import a Playwright storageState JSON (cookies +
                           localStorage origins) captured from a real browser
    --selector <CSS>         Wait for a CSS selector; output still covers the page
    --wait <SECONDS>         Fixed post-load delay; omitted uses adaptive settle (5s cap)
    --timeout <SECONDS>      Navigation timeout (default 30)
    --wait-until <LEVEL>     domcontentloaded | load | networkidle2 | networkidle0 | contentstable
                             (default load)
    --user-agent <UA>        Override the User-Agent
    --proxy <URL>            HTTP or SOCKS5 proxy
    --stealth                Consistent browser fingerprint + tracker blocking (global)
-e, --eval <JS>              Evaluate JS, print the result as JSON
-o, --output <FILE>          Write to a file instead of stdout
-s, --screenshot <FILE>      Capture the settled page as PNG (single URL)
-q, --quiet                  Suppress logs unless overridden by --verbose or RUST_LOG
-v, --verbose                Enable debug logging
```

`--screenshot` requires a render-enabled build. It uses a 1280×720 viewport by
default and may be combined with `--eval`; the expression runs before capture,
which is useful for scrolling or preparing page state. It is not available in
`--file` batch mode.

For high-volume captures that only need structurally correct images, set
`OBSCURA_PAINT_QUALITY=coarse` (see [Environment variables](Environment-variables.md)):
coarse skips gradient and mask rasterization while text, images, borders,
shadows, and solid fills keep painting.

Batch mode (`--file urls.txt`) skips empty lines and lines beginning with `#`,
fetches raw responses, and emits one JSON status line per URL. Use `scrape`
for JavaScript evaluation across URLs.

When `--wait` is omitted, Obscura drives timers and async work until the page
becomes quiescent, with a five-second ceiling. Supplying `--wait N` instead
requests a fixed `N`-second delay. `--timeout` separately bounds navigation.

`--dump` values:

| Value      | Output                                                    |
| ---------- | --------------------------------------------------------- |
| `html`     | Rendered HTML (default)                                   |
| `text`     | Plain text                                                |
| `markdown` | Markdown conversion                                       |
| `links`    | Links as URL and optional tab-separated text, one per line                        |
| `assets`   | Every external resource, one JSON object per line (DOM assets plus `fetch()`/XHR requests) |
| `original` | Raw HTTP response body (binary-safe, bypasses the engine) |
| `cookies`  | All cookies in the jar as a JSON array, including HttpOnly cookies invisible to `document.cookie` |
| `semantic` | Compact semantic tree: one role-grouped line per meaningful node (deduped), sized for a model context instead of raw HTML |

## `obscura components <URL>`

Batch read/write of component values on Vue 2 pages (Element UI and
friends). Every operation runs in ONE JavaScript pass, so a page with a
large DOM pays the layout pipeline once instead of once per read.

```
    --read <PATH>           Read SELECTOR.PROP (repeatable)
    --write <PATH=JSON>     Write SELECTOR.PROP=JSON_VALUE (repeatable)
    --emit <EVENTS>         Events to emit after each write
                            (default input,change — what v-model listens to)
    --wait <SECONDS>        Fixed post-load delay; omitted uses adaptive settle (5s cap)
    --timeout <SECONDS>     Navigation timeout (default 30)
    --user-agent <UA>       Override the User-Agent
    --proxy <URL>           HTTP or SOCKS5 proxy
    --storage-dir <DIR>     Persistent cookies and localStorage
-q, --quiet                Suppress logs
```

A path is a dot path into the component's Vue instance
(`element.__vue__`): `.el-date-editor.value` reads the date picker's
value; `.el-table.data.length` reads the table's row count; nested
properties work the same way (`.el-form.model.name`). The selector/prop
boundary is resolved in-page: a path like `.el-table.data.length` tries
`.el-table` + prop `data.length` first, then shorter selectors, and uses
the first that resolves to a Vue instance.

Writes assign the property, then `$emit` the configured events so
`v-model` bindings pick the value up. The response includes the value
read back after the write (`"after"`), so one invocation verifies a
write without a second fetch:

```bash
obscura components https://app.example/admin \
  --read  ".el-date-editor.value" \
  --read  ".el-table.data.length" \
  --write ".el-select.value=42" \
  --write ".el-cascader.value=[\"region\",\"region-north\"]"
```

```json
{
  "reads": { ".el-date-editor.value": "\"2026-12-10\"", ".el-table.data.length": "120" },
  "writes": [
    { "selector": ".el-select.value", "ok": true, "after": "42" },
    { "selector": ".el-cascader.value", "ok": true, "after": "[\"region\",\"region-north\"]" }
  ],
  "errors": []
}
```

Reads serialize with `JSON.stringify` (`undefined` reads report as the
string `"undefined"`); a missing element or a missing `__vue__` lands in
`errors` instead of failing the run. A value that is not valid JSON
writes `null`. For Vue 3 pages `__vueParentComponent` is used when present
(dev builds only). This command is for interactive automation: it loads
the page, settles it, reads/writes, and exits — it does not keep a
session open.

## `obscura serve`

Run the CDP server. Puppeteer and Playwright connect over WebSocket.

```
-p, --port <PORT>            CDP port (default 9222)
    --host <HOST>            Bind host (default 127.0.0.1)
    --proxy <URL>            HTTP or SOCKS5 proxy
    --user-agent <UA>        Override the User-Agent
    --stealth                Consistent browser fingerprint + tracker blocking (global)
    --workers <N>            Worker processes (default 1)
    --max-connections <N>    Live CDP connections per worker (default 128; 0 refuses connections)
    --ready-file <PATH>      Publish the bound address after startup (--workers 1)
    --worker-max-connections <N>  Recycle a worker after N CDP connections (--workers > 1)
    --worker-max-rss <MB>    Recycle a worker above this resident size (Linux)
    --worker-max-age <SECS>  Recycle a worker after this long
    --worker-drain-timeout <SECS>  Let a replaced worker finish live connections (default 120)
    --font-dir <DIR>         Recursively load fonts once per worker (repeatable; render build)
    --allow-file-access      Permit CDP clients to navigate to file:// URLs
    --storage-dir <DIR>      Persistent cookies and localStorage
    --allow-private-network  Permit loopback / RFC1918 / link-local
    --quiet                  Suppress logs unless overridden by --verbose or RUST_LOG
-v, --verbose                Enable debug logging
```

Default endpoint is `ws://127.0.0.1:9222`. `--host` takes an IP address.
With `--port 0`, the OS chooses a port; `--ready-file` records the bound
address after V8 initialization. A non-loopback bind requires
`OBSCURA_CDP_TOKEN` of at least 32 bytes. See
[CDP authentication](Connect-Puppeteer-or-Playwright.md#authentication).

## `obscura webdriver` (experimental)

Build with `cargo build --release -p obscura-cli --bin obscura --features webdriver`,
then run `obscura webdriver --port 4444`. The feature is off by default and
includes rendering. The HTTP endpoint binds only to `127.0.0.1`; a Selenium
`webdriver.Remote` client must request `browserName: obscura`.

This first slice supports one active session, navigation, title, CSS,
tag-name, link-text, and partial-link-text lookup (single, plural, and
nested), active element, shadow-root lookup, element text, DOM attributes,
primitive element properties, element rectangles and computed CSS values,
basic displayed, enabled, and selected state, tag-name retrieval, clearing
text inputs, textareas, and editable content, typing, click, synchronous scripts
with JSON and element arguments, timeouts, and viewport screenshots. Script
results are limited to primitives; object and array results return
`unsupported operation`. Sessions expire after 10
minutes of inactivity and can create up to 4,096 element or shadow-root IDs.
The script and page-load defaults are 30 seconds; the largest accepted
timeout is 60 seconds, and `null` timeouts are unsupported. Grid,
WebDriver BiDi, and other locator strategies are not supported. This endpoint
does not claim full Selenium compatibility. The displayed-state route uses
native CSS visibility and hidden-state checks, not the full Selenium atom.
File inputs, range inputs, and color inputs cannot yet be cleared through
WebDriver.

## `obscura scrape [URLS]...`

Run a JS expression across many URLs in parallel.

```
-e, --eval <JS>              JS to run on each page
    --concurrency <N>        Parallel pages (default 10)
    --format <FORMAT>        json or tab-separated text (default json)
    --timeout <SECONDS>      Per-URL timeout (default 60)
    --proxy <URL>            HTTP or SOCKS5 proxy
    --stealth                Consistent browser fingerprint + tracker blocking (global)
    --allow-private-network  Permit loopback / RFC1918 / link-local
-q, --quiet                  Suppress logs unless overridden by --verbose or RUST_LOG
-v, --verbose                Enable debug logging
```

`--stealth`, `--platform`, `--proxy`, and `--allow-private-network` are global flags: they work before or after any subcommand, so each worker in a `scrape` run inherits stealth and its platform too.

`scrape` takes URLs as arguments and does not read them from stdin. To scrape
a URL list file, pass it through `xargs`:

```bash
xargs obscura scrape --eval "document.title" --concurrency 20 < urls.txt
```

Keep `obscura-worker` in the same directory as the `obscura` executable.

## `obscura mcp`

Run obscura as an MCP server.

```
    --http                   HTTP transport instead of stdio
    --slim                   Advertise a compact tool list to MCP clients
    --font-dir <DIR>         Load additional fonts before rendering (repeatable; render build)
    --host <HOST>            HTTP bind host (default 127.0.0.1)
    --port <PORT>            HTTP port (default 3000)
    --proxy <URL>            HTTP or SOCKS5 proxy
    --user-agent <UA>        Override the User-Agent
    --stealth                Consistent browser fingerprint + tracker blocking (global)
    --allow-private-network  Permit loopback / RFC1918 / link-local
-v, --verbose                Enable debug logging
```

`--host` only applies with `--http`. The default `127.0.0.1` keeps the server loopback-only. A non-loopback bind requires `OBSCURA_MCP_TOKEN` (at least 32 bytes); use `OBSCURA_MCP_ALLOWED_ORIGINS` as well when a browser-based client needs access.

Default transport is stdio. See [Use the MCP server](Use-the-MCP-server.md).

`--slim` changes tool discovery only. The default list and direct calls to
other tools remain available; it is not an access-control setting.

Render-enabled builds add `browser_screenshot` and `browser_pdf` to the MCP
tool list. Streaming screencasts are available through CDP rather than MCP.

## `obscura identity`

Manage named identities. See [Manage identities](Manage-identities.md).

```
add <NAME>                   Create an identity (--force replaces its settings)
    --profile <N>            Browser profile index
    --timezone <TZ>          IANA timezone
    --geolocation <LAT,LON>  navigator.geolocation coordinates
    --storage-dir <DIR>      Storage location (default <identity>/storage)
    --fingerprint-seed <N>   Persist randomized JavaScript fingerprint values
                             Also takes the global --proxy, --user-agent, --stealth
list                         List identities
show <NAME>                  Print settings and paths, literal password masked
remove <NAME>                Delete an identity and its default storage
profiles                     List built-in browser profiles
```

## Worker navigation responses

`obscura-worker` accepts newline-delimited JSON commands on stdin and emits one
JSON response per command on stdout. For example:

```json
{"cmd":"navigate","url":"https://example.com/"}
```

A completed navigation includes the final document's HTTP status alongside the
existing title and URL:

```json
{"ok":true,"result":{"title":"Example Domain","url":"https://example.com/","status":200}}
```

`status` is the main document's final HTTP response code after redirects, not a
script, image, or child frame's response. HTTP errors such as 404 and 503 still
return `ok: true`: the server responded and the error document can be inspected
with `dump_html`, `dump_text`, or `evaluate`. Navigation without an HTTP response,
such as `about:blank`, a `data:` URL, or a tracker blocked before the request,
returns `status: null`. A transport or
navigation failure retains the existing `{"ok":false,"error":"..."}` envelope
without a `result` object.

The status field is additive. Navigation timing and the other worker commands
are unchanged.

## Worker navigation readiness

`obscura-worker` accepts newline-delimited JSON commands on stdin and writes
one response per command to stdout. Select a readiness mode per navigation:

```json
{"cmd":"navigate","url":"https://example.com","waitUntil":"domcontentloaded"}
```

`waitUntil` accepts `load`, `domcontentloaded`, `networkidle0`, `networkidle2`,
or `contentstable` (load plus a quiet window with no `[aria-busy="true"]` /
`[role="progressbar"]` left; for SPA pages whose skeleton outlives the load event).
Omitting it preserves the existing `load` default. The option applies only to
that request. Invalid values return an `ok: false` response without navigating;
the worker remains available for subsequent commands.

Every navigation settles the event loop afterwards (adaptive quiescence, 5s cap,
`OBSCURA_WORKER_SETTLE_MS` to tune or disable), so `dump_html` / `evaluate`
observe the committed content rather than the load-time skeleton.

These modes use the existing `Page::navigate_with_wait` behavior. Parser scripts
run in every mode. Network-idle modes additionally drive the event loop until
active requests remain at or below zero or two, respectively, for 500 ms, with
the engine's existing five-second idle deadline. `domcontentloaded` uses the
engine's DOM readiness boundary; it does not change script execution or resource
warmup semantics. Successful responses retain their existing `title`, `url`, and `status`
fields.
