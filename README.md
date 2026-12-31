# conduit

**A local, multi-protocol backend debug console.** Native and gateway gRPC, HTTP,
SQL/NoSQL databases, Redis, Pulsar, Kafka, WebSocket/SSE, an inbound webhook
catcher, connectivity diagnostics, and an offline codec scratchpad — each pointed
at whatever endpoint you give it, all in one desktop window. Think of it as a
Postman for the things Postman is awkward at.

![The DB panel: a query on a local PostgreSQL, its tables on the left and the rows on the right](docs/images/db.webp)

| | |
|---|---|
| ![The AI panel: tasks by topic, one open with what the assistant did and what comes next](docs/images/ai.webp) | ![The Safety panel: weak spots found in a folder of code, one open with how to mend it](docs/images/safety.webp) |
| **AI**: the tasks and notes your assistant works from | **Safety**: weak spots in your own code and sites |
| ![The Load panel: a finished test with its percentiles and charts](docs/images/load.webp) | ![The HTTP panel: a request and its JSON answer](docs/images/http.webp) |
| **Load**: how much a service takes, and how slow it gets | **HTTP**: requests, sent past the browser's CORS |

The pictures show made-up data.

| Panel | What it does |
|-------|--------------|
| **gRPC** | Gateway (gRPC-Web) through Envoy/APISIX, or direct native gRPC or Connect to a host:port (TLS, skip-verify, authority). Driven from local `.proto` files or from server reflection (no proto needed). Unary and server streaming, request tabs, saved requests, JWT decode, headers/trailers, history & pins, copy as grpcurl, checks on the answer, one call sent many times **Send many**. |
| **HTTP** | REST client proxied server-side (no CORS): query params, Auth (Bearer/Basic/Raw/OAuth2), body (JSON/raw/form/multipart), cURL import/export, saved requests, JSON-tree responses, checks on the answer, one request sent many times **Send many** to find what can be claimed twice. |
| **DB** | PostgreSQL / MySQL / MongoDB / ClickHouse — SQL (for Mongo: JSON, or a mongosh script that asks before each write), schema browser with each table's columns, saved queries, query history, CSV/JSON export, Cancel that stops the query on the server, **Preview changes** (a change shown row by row, then taken back) and **Why slow?** (the plan in words). |
| **Redis** | Prefix drill-down browser, type-aware value editor, key export, batch command runner (with Cancel), PUBLISH/SUBSCRIBE live feed, INFO dashboard. |
| **WS/SSE** | Connect to a raw WebSocket (custom headers/subprotocols via proxy), speak Socket.IO to a Socket.IO server, or consume a Server-Sent-Events stream. Each tab is an independent live connection. |
| **Pulsar** | Produce/consume over the broker plus admin API (topics, stats, subscriptions, peek). |
| **Kafka** | Produce (key/headers/value) and consume (rdkafka, SASL/SSL), with topic listing. |
| **Webhook** | Turns conduit into a receiver: point any caller at your capture URL and watch inbound requests stream in live, with a canned response (status, headers, delay, body, and rules per method and path) kept across restarts. |
| **Flow** | Saved HTTP requests, gRPC calls and DB queries run one after another: what one answers is used by the next, each has its checks, and the run stops at the first that fails. |
| **Diag** | Connectivity diagnostics: TCP port check, TLS certificate expiry, DNS lookup, and a health board that polls a list of URLs. |
| **Utils** | Codec scratchpad (JWT decode · base64 · hex · URL · JSON format/minify · Unix timestamp ↔ date · cron explainer with next runs · UUID · random secrets as `openssl rand -hex/-base64` makes them, and passwords) and **Recipes**: chained encode / hash / HMAC / AES / RSA / JWT sign·decode·verify / gzip steps, run on the local backend and usable as request variables. |
| **Logs** | Follow a log file on this machine, a registered command's output (`kubectl logs -f`, `docker logs -f`, `ssh … tail -f`), a Deployment's pods, or a saved Alibaba Cloud SLS query; filter by text, pattern and level; JSON lines split into their fields; several sources on one timeline (**Merged**), ordered by the time each line says. |
| **Metrics** | Scrape a service's Prometheus `/metrics`, query a Prometheus server with PromQL, or chart the numbers a registered command prints (`kubectl top pods`): a browser of every metric, live charts of the last hour, counters as rates per second, histograms as p50/p95/p99, and a line on each chart that turns it red when crossed. |
| **Deploy** | Follow a Kubernetes rollout live (its pods, revisions and events, with the pods that keep failing called out) and restart, scale or roll it back; start and follow a GitHub Actions, GitLab CI or Jenkins pipeline, its jobs and live logs. Every change asks you first, in red for production; a pipeline that succeeds can hand over to the rollout it deploys. |
| **Config** | Read settings from files (`.env`, `.properties`, YAML, JSON, TOML) or a registered command (`kubectl get configmap -o yaml`, `vault kv get -format=json`) and compare them key by key (missing keys, differing values) or line by line. Read only; values that look like secrets are masked until you show them. |
| **Commands** | Shell commands you save with `{{parameters}}` and run here, once (exit code and output) or streamed line by line (`tail -f`, `kubectl logs -f`) until you stop it. Runs in your login shell; a value is always one quoted argument; a command that changes things asks before it runs. |
| **Load** | How many requests a service of yours takes and how slow it gets: so many at a time or so many a second, live charts, p50/p95/p99, compared with the last test like it. Only addresses shown to be yours, with ceilings and limits it stops at by itself. |
| **Safety** | Weak spots in your own sites and code, each with how to mend it: certificates, headers and cookies of a site; secrets in code and in git's history, risky code in ten languages, NestJS handlers without a guard, what Docker, Kubernetes, Terraform and GitHub Actions files leave open, known weaknesses of npm, Python, Go, PHP, Ruby and Rust packages, and the report of an OWASP ZAP scan. A checklist says what passed and what is not covered. It looks, and never attacks. |
| **AI** | Work with an AI assistant (Claude Code, Codex, Cursor or any MCP client) over Conduit's MCP endpoint, and steer it from one place: tasks by topic with priority and due dates, notes (what the assistant learned and its mistakes, kept as knowledge and lessons, and its open questions), an inbox for its questions and the changes it may not make alone, specialist agents and skills, rules (pause, tools on and off, tokens), every session and call it made, and summaries of where work stands. The assistant prepares what changes anything (requests, queries, Redis commands, messages, the webhook's response, checks, recipes, deploys) in its panel for you to run, reads the results, and runs read-only queries and waits through what you mark **AI can read**. |

## Download

A ready-made app for macOS 13 or later (Apple Silicon and Intel) is on the
[Releases page](https://github.com/JieWei-114/Conduit/releases/latest): see
[Desktop app → Install](#desktop-app) for the first launch. To build it yourself, read on.

## Quick start

Conduit is a Tauri app: a Rust backend (all protocol clients built in) behind a
React UI, in one native window. Rust 1.95 or later and Node ≥ 20.11 with pnpm are required;
`pnpm bundle` builds for both Mac architectures, so it also needs their Rust targets.

```bash
brew install protobuf   # once: protoc, which builds the Pulsar client
rustup target add aarch64-apple-darwin x86_64-apple-darwin   # once, for pnpm bundle
pnpm install     # JS deps for the UI
pnpm dev         # hot-reload dev — Tauri window + Vite UI, Rust API on :7788
```

The server always binds loopback only (`127.0.0.1` and `::1`). Everything you
set lives in the app: **Settings** in the top bar holds the ports and the data
folder; the gRPC panel holds its proto folder.

| Setting | Default | What |
|---|---|---|
| Port | `7788` | The window and its API |
| Webhook receiver port | port + 1 | Where webhook callers (or a tunnel) send |
| Data folder | see [Your data](#your-data) | Where Conduit's files are kept; changing it moves them on restart, and a folder that already has them is refused |
| Open Conduit when you log in | off | The installed app only: opens at login, so an assistant can reach your tasks and notes whenever you work |

Each field is checked as you type (a port from 1024 to 65535, the receiver's not the main one; a
full path or `~/…`), and Save waits until all are right; **Back** (or Esc) returns to the panel
you were in. Changes apply on restart (**Restart now** on the page). When the port is taken
at start, the installed app's dialog offers a free one. The settings themselves
are in `conduit-settings.json` in the app folder below. A data folder that
already has Conduit's files is never overwritten: the page offers to use those
files instead.

`pnpm dev` always runs on port 7788, because its Vite proxy is fixed to it: quit
the installed app first, or give the installed app another port in its Settings.
A development run restarts by stopping and starting it again. The backend alone
runs as `cargo run --features devserve --bin serve -- [--port N] [--data DIR]
[--print-session]`; `--print-session` prints the session key the API needs (set
it as the `conduit_session` cookie on `localhost`), `--help` lists the options, and
an unknown option, or a port outside 1024–65535 (the range Settings takes), stops it
before it writes anything.

### Tests

`pnpm test` runs the UI's unit tests, `cargo test --manifest-path src-tauri/Cargo.toml --features
devserve --lib` the backend's, and `pnpm e2e` the end-to-end and attack tests against a real
backend and browser; `pnpm hooks` (once per clone) runs all three before every push. What each
covers, fuzzing, load tests and real services: [`e2e/README.md`](e2e/README.md).

### Sandbox

`sandbox/docker-compose.yml` spins up throwaway services to exercise every
data-plane panel: PostgreSQL / MySQL / MongoDB / ClickHouse (DB), Redis,
Kafka, Pulsar, a reflection-enabled gRPC server (gRPC + reflect), and a one-node
Kubernetes (k3s, for Deploy and pod logs: its kubeconfig is written to
`sandbox/k3s/kubeconfig.yaml`, context `default`). The other panels (HTTP /
WS-SSE / Webhook / Diag / Utils / AI) need no sandbox service.

```bash
docker compose -f sandbox/docker-compose.yml up -d   # start
docker compose -f sandbox/docker-compose.yml down    # stop
```

## Security model

Conduit is a **personal, local** tool that does powerful things on purpose: it
sends requests to any host, runs any SQL or Redis command, produces messages and
accepts inbound HTTP. It trusts your own machine and nothing else:

- Every API call needs a key Conduit creates at each launch and hands only to
  its own window, so a browser tab, a script or a shell an AI assistant runs
  cannot use it. Open Conduit itself; `localhost:7788` in a browser shows a
  notice instead.
- It listens on loopback only, and refuses requests not addressed to
  `localhost`, requests from another site, and requests through a tunnel.
- Inbound webhooks have **their own port**, serving the capture URL and nothing
  else. Point tunnels at that port, never at the main one.
- The MCP endpoint (`/mcp`) needs a bearer token kept in an owner-only file.
- A program running as you can still read Conduit's files directly, including
  saved passwords in plain text; keep them private.

Details, the known gaps, and what to keep in mind when an AI assistant is
connected: [`docs/SECURITY.md`](docs/SECURITY.md). How an assistant works with
Conduit: [`docs/AI.md`](docs/AI.md).

### Your data

Everything stays on this Mac: `conduit-data.json` (settings, saved connections, requests and
recipes), `conduit-ai.db` (the AI panel, SQLite; a copy a day in `backups/`, the last 7 kept), and
one Keychain item, `secrets`, for every secret and the MCP token (the data file keeps a marker in
each secret's place). The desktop app keeps the files in `~/Library/Application Support/my.conduit/`
unless Settings names another folder; a development run keeps them in the directory it starts
from. A `conduit-todo.json` from an older Conduit is brought into the AI panel once and renamed
`.imported`. Which file holds what, and how the folder is protected:
[`docs/SECURITY.md` → Your data on disk](docs/SECURITY.md#your-data-on-disk).

**Reset data**, in
Settings under **Danger zone** (or <kbd>⌘K</kbd> **Reset data**), clears settings, connections and requests
and their Keychain secrets once you type `reset`; it keeps the AI panel's store and the token. What
runs in the window (commands, follows, streams) stops first: the window reloads and the wipe is done
on the way back up. No backup holds what it erases.

**Backups**, in Settings above it (or <kbd>⌘K</kbd> **Restore a backup**), lists the copies of the AI
panel's data in `backups/`: when and why each was made, how many tasks and notes it holds, its
size. **Restore…** says what is replaced and what is not, copies what is there now (so you can come
back to it), checks the backup and puts it in place at once, with no restart. It covers the AI panel
only: saved connections, requests and environments (`conduit-data.json`) have no backup. What
stays as it is: [`docs/AI-PANEL.md` → Storage](docs/AI-PANEL.md#storage).

## Panels

The panels stand at the side in groups (in a narrower window: a row along the top): **Requests** (HTTP, gRPC,
WS/SSE, Webhook, Flow), **Data** (DB, Redis, Kafka, Pulsar), **Observe** (Logs,
Metrics, Config, Diag), **Operate** (Deploy, Commands, Load, Safety), **Tools** (Utils), and the AI panel.
<kbd>⌘K</kbd> (or **Go to…**) finds by typing any panel, AI page, task or note (`T12`, `N3` go
straight to it), skill or agent, saved HTTP request, gRPC call or target, WS/SSE connection, DB query,
recipe or health board, Utils tool (JWT, Random…), Settings, **Reset data**, or item the assistant prepared;
<kbd>⌘1</kbd> to <kbd>⌘0</kbd> open the first ten panels, in that order (Ctrl instead of ⌘ where
there is none; none of them while a dialog is open). In that list, the
arrow keys move between panels, Home and End to its ends. A panel with nothing open lists what is saved
there (sources, connections), each a click away. On a phone the panels are one
**Panel** menu.

Every side can be folded away, and stays so the next time: the button beside **Conduit** leaves only the
icons of the panels (the one at the top of the list in AI, Diag and Utils does the same there), and the
two arrows on the line between a panel's form and its results hide one for the other to take the width;
the strip left at the edge brings it back, with a dot when something changed there. In the AI panel a
list has the whole width until you pick something; **✕** or <kbd>Esc</kbd> closes what is open, and the
button at its top left hides the list while you read.

The **gRPC, HTTP, DB, WS/SSE, Pulsar, and Kafka** panels use Chrome-style tabs
(`+` / `✕` above the panel; an HTTP tab with changes neither sent nor saved asks for a second click
before it closes). Each tab is an independent request or connection;
streaming tabs keep running in the background when you switch away. Request
panels (HTTP/DB/gRPC) share history and saved items across tabs; streaming panels
(WS/Pulsar/Kafka) keep a per-tab live feed.

### gRPC

Pick a transport under **Send via**:

- **Direct to host:port** dials the server (a local service or a
  `kubectl port-forward`) with tonic. **Plaintext** (on by default) means no TLS;
  untick it for TLS, and tick **Skip certificate check** for a self-signed dev
  server. **Authority** names the host to ask for (`:authority` and the
  certificate's name) when it differs from the one dialled. **Protocol**: gRPC, or
  Connect (a JSON POST to `/<service>/<method>`). Unary and server-streaming calls
  (every message read until the stream ends or the timeout, each shown as it arrives, the latest
  50 drawn while it runs; **Cancel** stops the call on the server at once, and what came before a
  failure or Cancel stays shown under it); client
  and bidirectional streaming are not supported, and Send says so under the form. **Check** asks
  `grpc.health.v1.Health/Check` whether the server, or one service, is `SERVING`.
- **Through a gateway** posts gRPC-Web through your gateway (Envoy, APISIX) like a
  browser frontend, from `.proto` files: **Gateway base URL** + **Route prefix**
  build the **Full URL** (edit it to override). **Encoding**: Proto
  (`application/grpc-web+proto`) or JSON (`application/grpc-web+json`).
  Server-streaming shows each message, and stops at 500 messages or 8 MB as a direct
  stream does (a stream that ends right there ends with its status, not as cut short; one that
  sends nothing more within 2 seconds, a quiet watch, ends there and says it was still open);
  gzip-compressed and `grpc-web-text` answers are read too.

Describe the call two ways (a gateway always uses `.proto` files):

1. **From `.proto` files** — set the **Proto folder** (a full path, or one starting
   with `~`), filter and pick a **Proto file**, then a **Service / method** (`(stream)`
   marks a server stream). The file is compiled with its imports, so nested
   messages, oneofs and enums get field hints; when it does not compile, the hints
   come from the text and the reason is shown. The body is proto3 JSON
   (`{"name": "value"}`) or protobuf text (`name: "value"`); **Fill a template**
   writes protobuf text, one member per oneof.
2. **From reflection** (Direct only) — **Reflect services** pulls the service and
   method list off the server (reflection must be enabled, e.g. `tonic-reflection`
   or gRPC-Java reflection), with the request's metadata and auth, and fills a JSON
   template, its fields named as the response names them (proto3 JSON: `fString` for
   `f_string`). A service whose descriptors fail is marked `(error)` with why.

Plus saved targets, gateways and route prefixes (targets also in ⌘K); **Saved requests** (the whole
call, its auth included, so a credential survives a reload only when you save it;
also in ⌘K; **Rename**; saving under another call's name asks once more); Metadata lines (the
Auth box's authorization wins over a typed one; a header chip is not added twice, and a line
that is not `name: value` is named as not sent), Variables and Auth; a per-tab Timeout; the
response as a JSON tree, pretty, raw (each message of a stream apart) or its Log, as in HTTP;
History that restores the whole call and its response (credential metadata a server echoes,
such as `x-api-key`, masked), with pins; **Copy as grpcurl** for direct calls and **Copy as cURL
script** (protoc + curl) for gateway calls. **Delete** asks for a second click.

### HTTP

Works against anything that speaks HTTP (REST, FastAPI/Flask/Express/Spring,
GraphQL-over-HTTP, webhooks), proxied through the local server so CORS never gets
in the way. Any method (pick one, or type PURGE, QUERY…); query-param table with
live URL preview; Auth block shared with gRPC (it replaces an Authorization line in
Headers); body as JSON/text/form/multipart file upload/none (a text body goes as `text/plain`
unless a Content-Type header says otherwise; file content is not kept in drafts, History or
saved requests: a reopened upload asks for the file again);
**Follow redirects** (on: the response says where it ended up) and **Skip certificate
check**; a URL without a scheme offers `http://` or `https://`; import cURL (Chrome's `$'…'`
quoting, `-XPOST`, `--json`, `-F`, `-G`, `--data-urlencode`, cookies; an `Authorization` header
wins over `-u`, as in curl; what curl would read from a file is named, not dropped) and copy as
cURL (plain `{{variables}}` filled in and secret ones masked; **Copy with secrets** fills every
variable as Send would); "Sends to" previews the URL with variables filled in, secret ones
masked; saved requests (**Rename**; saving under another request's name asks once more;
**Delete** asks for a second click); response as a collapsible JSON tree (click a row to copy its
path; 64-bit integers keep every digit), pretty, raw, or its Log; a gzip, deflate, br or zstd
answer is shown decoded, with its size on the wire and decoded (an empty one, as a HEAD gets,
is not called broken; a `Content-Encoding` sent twice is undone twice); the first 2 MB of a body
are read and shown, and the response comes then: what else is already there is counted for a
moment so the size is the real one, else it is the length the server declared, or "over" what was
counted; a connection that breaks after the part shown says so beside it. A JSON or text body is
sent as `application/json` or `text/plain` unless Headers name a `Content-Type` (a
`Content-Type:` line with no value sends none); a curl `-d` body that is not a form keeps the
`application/x-www-form-urlencoded` curl sends. On a phone, Send scrolls to the response. Each
tab remembers the saved request it opened or was saved as, after a reload too: Save offers that
name and saves over it; any other existing name, or that one when another tab has saved it since,
asks once more. Opening a saved
request or a History entry uses a new tab when the current one has unsent changes or is the
assistant's; a tab with nothing unsent closes without asking, after a reload too. History keeps a
request body whole up to 1 MB (4 MB for all entries together, counted as the data file stores
them: past that the oldest are cut) and the first 20 000 characters of a response body; the tabs'
drafts keep their bodies within another 4 MB (the active tab's first), so the data file stays
within what one save takes. A request body that was cut (in History, or a
draft over 1 MB) is not sent nor saved until the whole body is back: pasted or typed over all of
it, or cleared and written again (**Clear body**); an edit inside it keeps it cut. History
restores an entry with its status, size, headers and Log; it can be filtered, an entry deleted,
and **Clear history** asks for a second click. ⌘/Ctrl+Enter to send.

**Checks** (HTTP and gRPC) say what the answer is to be: its status, a JSON field, a header, text in
the body, the time it took. Each send ticks or crosses them, and they are saved with the request.

**Send many** (HTTP and gRPC, beside Response) sends the request 2 to 200 times at the same moment
and counts what succeeded against how many should: 1 for a reward claimed once. More than that, and
two callers can get it. Every different answer is listed with how often it came. It counts a 2xx, a
3xx or gRPC status 0 as a success, and the checks must pass too: say there what a success looks like
when your service answers 200 for a refusal. A copy that got no answer (a timeout, a lost connection,
a gateway that gave up) may have been carried out, so the result then says it cannot tell. All copies carry the same values. It has the
Load panel's rule: only addresses that are yours.

### DB

Pick a driver, paste a connection URL, write a query, **Run** (⌘/Ctrl+Enter). A
query that changes data (INSERT, UPDATE, DELETE, DDL, several statements of which one writes, a
locking or writing SELECT) asks for a second click that names the server; so does one it cannot
tell only reads (an unknown first word such as a typo, `pg_sleep()`, a quote left open), and it
says so instead of calling it a change. When the connection's name, host or database says
production, that question is a dialog in red instead. A tab's rows and tables go when its
connection changes, and closing a tab cancels the query it runs. Integers
beyond what a JavaScript number holds exactly (64-bit ids) and MySQL DECIMALs are
shown as exact text, so no digit is lost. The JSON export carries
the same: these values are strings there, not numbers. MongoDB reads and writes
[Extended JSON](https://www.mongodb.com/docs/manual/reference/mongodb-extended-json/): every
Int64 shows as `{"$numberLong":"…"}` and every whole double as `{"$numberDouble":"5.0"}`, so a
document read, edited and written back keeps each field's type; in a query a plain whole number
is an Int32 when it fits, else an Int64 (never a double, unlike mongosh, where every number is
one), and `$oid`, `$date`, `$numberLong`, `$numberInt`, `$numberDouble`, `$numberDecimal` give
their types (`{"_id":{"$oid":"…"}}` finds by ObjectId). Binary SQL columns (BYTEA,
BLOB, BINARY) show as `\x` and hex. SQL
runs as-is; ClickHouse goes over its HTTP interface (`:8123`, no driver dep);
MongoDB takes JSON — `{"collection":"users","filter":{},"projection":{},"sort":{},"skip":0,"limit":20}`,
`{"collection":"c","pipeline":[…]}` (one ending in `$out` or `$merge` runs as written), or
`{"command":{…}}`; a URL with no database uses `test`, and the result says so. **List tables**
browses the schema: click a table for its first rows (the name quoted as the driver needs, so
mixed case and odd characters work), or **Columns** for its columns, types, NULL, defaults and
keys (MongoDB: **Fields**, read from the first 100 documents). Results render as a table or
JSON (a wide result scrolls sideways, each value on one line), NULL shown apart from an empty
string, with query history and CSV/JSON export (the CSV starts with a UTF-8 byte order mark, so
Excel shows Chinese and accents right, and a text cell Excel would run as a formula gets a `'` in
front). Capped at 500 rows. A write that returns no rows shows what
it wrote: rows affected (ClickHouse's from its summary, which also counts rows its materialized
views wrote), and for a MongoDB `$out` or `$merge` the collection and about how many documents it holds (MongoDB's
estimate from the collection's metadata; if that count fails, the write is still reported, with
why it could not be counted). Each Run
opens its own connection, so `SET`, `BEGIN` and temporary tables last for that Run only; on
Postgres and MySQL several statements run together and the last one's result shows, with how many
ran (a MySQL `CALL` shows its procedure's last rows and counts as one). A cut result in the middle
of a script is read to its end, since the statements after it run only then; the last one's stops
at 500 rows, and so does a result set of a `CALL` that ends the script (its later sets are not
shown; the procedure is not stopped: the rest of its output is read and dropped in the background,
so it runs to its end, and the note says what it does after that point may land a moment later
and an error there is not shown). MySQL commits each statement as it runs, so when one fails those before it stay
written, unless the script opened a transaction: the failed Run closes its connection, which rolls
that back. When Conduit cannot be sure how a script is laid out (a routine's body, `EXECUTE`), it
says neither, and asks you to check the data before running it again. **Timeout** beside Run (1 to 1800 s, 60 by default) stops a Run that takes longer and
has the database stop it too (MongoDB's `maxTimeMS`; elsewhere as Cancel does). **Cancel** asks
the database to stop the statement (Postgres cancel, MySQL `KILL QUERY`, ClickHouse `KILL QUERY`); MongoDB stops a find or
aggregate on its own once the timeout passes. Rows are not kept after Conduit restarts: a tab
reopens with its query and says what its last Run gave.

**A mongosh script** runs as it is pasted: `const`, `if`, loops, functions, `db.users.find()…`,
`findOne`, `aggregate`, `countDocuments`, `distinct`, the insert, update, replace, delete and
`findOneAnd…` calls, `bulkWrite`, indexes, `db.runCommand`, `db.getSiblingDB`, `use`,
`ObjectId`, `ISODate`, `NumberLong` and the other types, `print`, `printjson`. What is not
supported says so by name. A read runs at once. Before each write Conduit stops and shows the
exact command, its database and server, and how many documents match it now: **Run it**, **Yes to every** one
of that kind on that collection, or **Stop the script**. `deleteMany`, an
`updateMany` with an empty filter, dropping anything and commands Conduit does not know are asked
about every time. Reads come from the primary, so a script
sees what it has just written, whatever the URL's `readPreference`. The result lists what it
printed, each step and what it did, and the last value as rows; when a script fails or is stopped,
the steps say what was already written, which stays. `undefined` in a filter or a document is
refused (mongosh would send null). Numbers are JavaScript's, as in mongosh: a whole one is stored as
an Int32, or a Double when it does not fit; a long read back stays a long. The Timeout counts the
script's work, not the time it waits for you (10 minutes at most). The script has the language
alone: no files, no network, no `require`. The assistant can prepare one, never run it.

A connection URL pasted with the quotes of a `.env` line loses them.

**Preview changes** (Postgres and MySQL, one INSERT, UPDATE, DELETE, MERGE or REPLACE) runs the change in a
transaction, shows each row before and after, and rolls it back: nothing is kept. Triggers and
constraints act as they would; numbers a sequence gave out are not given back, and the rows are
locked for that moment, so a production database asks first. What a rollback cannot undo is refused:
a second statement, a MySQL table without transactions, functions and triggers that act outside one
(another connection, a file, a sequence set). On MySQL the user needs the TRIGGER privilege on the
tables, as MySQL does not say a table has triggers without it.

**Why slow?** asks the database for its plan and says what stands out: a table read whole, an index
used or not, much read for little returned; the steps and the plan as the database wrote it are
under it. On Postgres and MongoDB a read is run to measure it; a change is only planned, and MySQL
and ClickHouse give their estimate. Not for mongosh scripts.

**Save query** keeps the query under a name, with its driver and the name of the saved connection
it was on, never the URL (a password in a URL inside the query goes to the Keychain, as in the
history). A saved query opens in a tab of its own and never runs by itself. The tab is on
the connection the query was saved on, and says so when that is not where you were; when that
connection is gone, or is another kind of database now, it asks you to choose one. Saving over another query asks
first, **Delete** asks for a second click, and a list of more than 8 has a field to find one by.

### Redis

Separate **Host / Port / Username / Password / DB** fields (a bare `host:port` or full
`redis://…` URL in Host works; the parts a URL sets turn their fields off, and the
ones it leaves out come from the fields); **Ping** to check, **Save** named
connections as an environment switcher; the one in use is picked again after a reload
while the fields still match it, as in DB. Each action opens its own connection. **Find
keys** by prefix (drill-down breadcrumb with per-segment counts, every key's type
asked at once, numbers in names sorted as numbers: `1, 2, 10, 100`) or by exact key + Enter (no SCAN). **Export keys** under the list
downloads the keys matching a pattern as JSON (type, TTL, value; up to 2000).
Right side: **Value** (type-aware view/edit for string/hash/zset/list/set/stream,
JSON auto-format, TTL/DEL, big keys paged 500/page; **Edit value** opens a string in
an editor and keeps its TTL; a stream takes new entries through an **XADD** form (id `*` or
your own, field/value pairs); a module's type such as RedisJSON points to the command
that reads it), **Lua** (a script with its KEYS and ARGV; what it returns, and each key before and
after; **Times** runs it up to 200 times in a row and counts the replies, for a script that must
give something out once; **Only read** has Redis 7 refuse any write; notes on a key written into
the script, a missing KEYS or ARGV; scripts saved by name; one left running can be stopped on the
server), **Commands** (batch runner with template chips for the open key's
type, redis-cli quoting, a 30 s wait per command and **Cancel**; replies over 1 MB
are cut; a line redis-cli would refuse, such as a quote never closed, is named and nothing
runs until it is fixed; a deleted key leaves **Target key**), **Pub/Sub** (PUBLISH plus live SUBSCRIBE; `*` → PSUBSCRIBE), and **Info**
(version, role, memory and its limit, eviction policy, clients, hit rate, ops/sec,
keyspace). **TLS** (`rediss://`) checks the server against the system's trusted
certificates; **Skip certificate check** is there for a test server with a
self-signed one (it also stops sending the server's name, SNI). A value or key
name that is not text is shown escaped (`\xNN`, as `redis-cli` does); such a value
is read-only, and such a key still opens, takes a TTL and deletes from the list. Commands that empty, delete,
take out (LPOP, SPOP…), run scripts, block or reconfigure (FLUSHALL, DEL, EVAL, BLPOP,
CONFIG…) ask for a second click that names the server (FLUSHALL: every database on it), or in a red
dialog when the connection's name or host says production, as **Delete key** does;
ordinary writes (SET, HSET, INCR…) run on one. A password the server refuses is said in
words, with the server's own reply in the details.

### WS/SSE

Toggle **WebSocket**, **Socket.IO** or **SSE**. All three share the saved
connections, the tabs, the feed and its filter, and the **Variables** and **Auth**
boxes of HTTP and gRPC: `{{name}}` works in the URL, headers, handshake query, auth
JSON, an SSE body and the message or event you send, and the Auth box's
Authorization wins over an Authorization header line. A tab's draft keeps no
credential after a reload (the Auth box, credential headers, handshake-query
tokens and auth-JSON secrets are blanked; `{{name}}` references stay); save the
connection to keep them. Each tab remembers the saved connection it opened or was saved as, after a
reload too, and saves over it as HTTP does; opening a saved connection replaces a tab only when it
is not connected and holds nothing of its own, also after a reload.

**WebSocket** connects through the server's proxy, so you can set headers and
subprotocols the browser would otherwise forbid. **Send as** sends a text frame,
or a binary frame of bytes written in Base64 or Hex. **Socket.IO** rides the same
proxy and adds the Engine.IO framing on top (**Engine.IO** v4 for Socket.IO 3+,
v3 for Socket.IO 2): it performs the handshake, keeps the heartbeat, joins a
namespace and emits named events with a JSON argument, optionally asking for an
ack. Auth can travel either in the handshake query or in the CONNECT
packet, since servers differ on where they read it; the raw frames stay visible
in the feed, which is what tells you how far a failing connection got. A server
DISCONNECT ends the session in the tab.
**SSE** consumes any `text/event-stream` endpoint (receive-only, default
`message` events), opened with GET or with POST and a **Body** (LLM endpoints).
**Reconnect** opens it again after it ends, sending `Last-Event-ID`.

**Connect** sits in the bar under the form, where HTTP and gRPC have Send. **Options:** the
handshake **Timeout**, a **Keepalive** ping for idle connections behind nginx or a load
balancer, and **Skip certificate check** for self-signed dev servers. The feed keeps the latest
300 messages per tab (it says how many older ones were dropped); **Pause** holds it still while
messages keep arriving, and says how many of those held on screen have since left the feed.
Saved connections can be renamed, saving under another one's name asks once more, and
**Delete** asks for a second click; they are in ⌘K too.

Socket.IO connects straight over WebSocket rather than starting with the
HTTP long-polling handshake, which works against a server that allows the
WebSocket transport — the usual default.

### Pulsar

Saved connections plus **Service URL** (`pulsar://` / `pulsar+ssl://`, with a CA file or, for a
test cluster, skipped verification) and auth (none / token, masked on screen / OAuth2). An
optional **Admin URL** lists topics (a partitioned topic once, by its own name), stats and
subscriptions (clear backlog / delete; a partitioned topic's parts added together) and supports
**peek** (read without consuming; a batch split into its messages, a partitioned topic read across
its partitions; each message with its key, times and properties, as Consume shows them). A topic
holding fewer messages than asked shows every one and says so, rather than failing at the end; a
partition that could not be read (or a storage failure partway) is a warning instead, and then the
peek does not claim it showed everything. Peek reads properties from the admin API's HTTP headers,
where the broker turns characters outside Latin-1 into spaces: when a value may have lost some, the
peek says so, and Consume shows them exactly. The
admin API signs in the way the connection does: the token for Token, a token from the issuer for
OAuth2, and a refusal shows its reason, not the broker's stack trace. Produce (payload as text or
base64 + properties + optional key + delayed delivery) and consume (subscription name/type/position)
into a per-tab live feed with one filter; LZ4, ZLIB, ZSTD and Snappy messages are decompressed, and
one that cannot be read is skipped with a warning rather than ending the stream. Payloads can be
decoded as a Protobuf message (a `.proto` file and a message type). A service URL that does not
start with `pulsar://` or `pulsar+ssl://` is said as it is typed, and refused before connecting.

### Kafka

Shared **brokers** (comma-separated `host:port`, each with its listener's scheme if you like:
`PLAINTEXT://a:9092,SSL://b:9093`) plus optional SASL (PLAIN, SCRAM-SHA-256/512) and SSL (a CA
file, a client certificate and key for mTLS, or skipped verification for a test broker). **List
topics** fills the picker (filterable; internal `_…` topics hidden unless asked). Per tab:
**Publish** (key, an optional partition, headers in order, a name twice if need be, and a value as
text, base64 bytes or null for a tombstone) and **Consume** into a live feed with a
connection-state indicator. With no group, partitions are assigned directly: nothing is joined or
committed, so nothing is left on the brokers, and **Start at** can be latest, earliest, a time or
a partition's offset. A named group is joined only after a confirmation and resumes from its
committed offsets. Values can be decoded as a Protobuf message (a `.proto` file and a message
type); Schema Registry framing is named with its schema id. gzip, Snappy, LZ4 and zstd records are
read. **Groups** lists the consumer groups and, for one, its committed offset, end offset and lag
per partition, without joining it; a group with no live members lists the topics it committed
offsets on (up to 20 such groups, looked up together within about 12 s; one past that says to press
**Lag**). Publishing asks twice when the connection is not saved as it is (and not on this
machine), its name or brokers say production, or it is not the connection the assistant prepared the
record for.

Both broker panels alike: each **Connect** starts a fresh feed, so records from an earlier session
(another offset or position) are not mixed in; a filter nothing matches says so. A long value shows
its first 1,000 characters and **Show all** opens the whole of it in a dialog with Copy, as a DB
result cell does (Redis values and fields too). A header or property line without `name: value`
(or a property named twice) is flagged under the field and blocks Publish, never silently dropped.
Another connection, or its address edited, clears what was listed and loaded from the old one.
In Pulsar, **Delete** and **Clear backlog** of a subscription ask for a second click that names the
admin API's server, or in a red dialog when the connection's name or URLs say production.
A broker port that refuses connections fails at once, with the same diagnosis as the probe, instead
of after the client's 10–15 s of retries.

### Flow

Runs what you saved in HTTP, gRPC and DB one after another: log in, take the token, claim, then look
in the database. A step can **pass on** values from its answer (a JSON field, a header) for the later
ones to use as `{{name}}` (one marked **Secret** is hidden in what is shown); they live for that run only and are not written to the environment. It
has its own checks beside those of the saved request, and the run stops at the first step that
fails. A GET or a query can be asked again every second until its checks pass, for what takes a
moment to appear. A DB step only reads: one that writes is refused by the database itself. Run asks once
more when a step may change something, in red for production.

### Webhook

Copy your **capture URL** (`http://localhost:7789/api/webhook/in/<anything>`,
on the webhook receiver's own port) and point any caller at it — every inbound
request (any method, any sub-path) is captured with method/path/query/headers/body
while Conduit runs, and streams into the list live (**Pause** and **Resume**;
**Reload** loads every kept call). Configure the canned **response** (status,
content type, response headers such as CORS, a delay to try the caller's timeout,
body) returned to the caller, plus **rules** that answer some calls differently by
method and path (`POST /retry` → 500, `/orders/*` → 404); the first rule that
matches answers. The saved response is kept across restarts, and the panel marks
changes not saved yet. Per call: **Details** (headers, the response sent), **Show
secrets** (credential headers and query values are masked until asked for),
**Copy ▾** (body, JSON, cURL masked or with secrets) and **Send to HTTP**, which
opens the call in a new HTTP tab to send it on to a local service: its values as they came,
credentials included (the data file never holds them: every name the panels mask is kept in the
Keychain), its path and query exactly as they arrived, to the receiver's own address
(`http://localhost:<receiver port>`, never the Host the caller named), which the tab marks for you
to change until you do, after a reload too; the cURL commands send to the receiver too. A gzip,
deflate, br or zstd body is shown decoded (the cURL commands send the bytes as they came; an
empty one is not called broken). The path and query are shown decoded where that is not
ambiguous: in the path an escaped `/`, `?`, `#`, `%` or `*` stays escaped, in the query an escaped
`&`, `=`, `#`, `+` or `%`, so `/a%2Fb` never reads as `/a/b`. Rules match the path as it arrived,
decoded as it is shown: a rule copied from the card matches (`/u/a@b.com` the call to
`/u/a%40b.com`), `/订单` matches a call to `/%E8%AE%A2%E5%8D%95`, `/a%2Fb` is not under `/a/*`, and
an escaped `*` is no wildcard. A long query value or header is cut on
the card (**Show long values**). The list
carries each body's first 4 KB (the filter searches the whole); **Show all**
loads the rest. For a caller on another machine, point a tunnel (ngrok,
cloudflared) at the **receiver port** and give the caller the tunnel's URL; the
receiver serves nothing but the capture URL. Bodies over 1 MB are kept in part,
reading stops at 64 MB (the caller gets 413) and after 30 s (408). Local callers
use the receiver port too: the main port captures nothing.

### Diag

Left-nav tools, each with its own time limit, so a timeout reads apart from a slow answer:

- **TCP**: open or failed with the reason, the time, and which address answered (a name with
  several A/AAAA records may reach any). One 5 s budget for the connection.
- **TLS**: subject, issuer, alternative names (DNS and IP), protocol, cipher suite, ALPN, and each
  certificate of the chain served. Trust is judged twice: against the bundled Mozilla root list
  (what public clients trust) and by macOS (this Mac's keychains, an internal or corporate CA
  included); trusted only by this Mac is a warning. Expiry: under 14 days left (or expired) fails,
  under 30 warns, as renewal usually runs at 30; under a day says hours. 8 s in all.
- **DNS**: A/AAAA/CNAME/MX from this machine's DNS servers (each lookup within 6 s), plus what this
  machine's resolver returns (hosts file and VPN included, within 5 s).
- **Health board**: one http(s) URL per line → status and time, a 3xx shown as a redirect, 8 s per
  URL; a note after the URL (`https://x/health  # prod`) is left out; `{{name}}` takes a value
  from the active environment (secret ones masked in what is shown); a line that is not an
  http(s) URL is listed as not checked, with why; **Poll every
  10 s** checks again while the panel is shown, until **Stop polling**; JSON export. Boards are
  saved by name (a set of URLs per environment), and found in ⌘K.

A host field takes a pasted URL or `host:port` too: the host is checked, and its port goes into
the port field. An internationalised name (`例子.测试`) is checked in its ASCII form
(`xn--fsqu00a.xn--0zwm56d`), as browsers send it. An expired or not yet valid certificate says
when, as a date in UTC and how long ago.

### Utils

Simple tools run in the browser: **JWT** (header, claims, `exp`/`iat`/`nbf` as local times,
and whether it is valid, expired or not valid yet; decoded in the window, never sent) · base64 ·
hex · URL encode/decode · JSON format/minify · Unix timestamp ↔ date (s, ms, µs or ns, guessed
from the size or picked; UTC, local time with its offset, and how long ago) · cron explainer
(5 fields, or 6 with seconds; `@daily` and the like; names such as `MON-FRI`; ranges checked;
the next five runs, in local time or UTC) · UUID v4 · **Random**:
n cryptographically random bytes (1 to 4096; a size out of range is said beside the field) as
hex, Base64 or Base64url (what `openssl rand -hex 32` / `-base64 32` give), or a password of n
letters and digits, with symbols if wanted. A tool that fails to draw says so in its place;
the panel and its other tools stay. **Recipes**
chain steps (encodings, hashes, HMAC, AES, RSA, JWT sign/decode/verify, gzip)
and run on the local backend; a recipe can fill a request variable in the HTTP
and gRPC panels. The working draft keeps no secret values: after a reload a secret the recipe
uses says it is empty (it may be meant to be), and Save refuses only to empty a secret the saved
recipe keeps.

### Commands

Save a shell command under a name, with `{{name}}` where a value goes (not in
single quotes, `$(( ))` or a heredoc, where it is refused), and run it from the panel. It runs with `/bin/sh` in your own
shell's environment (its PATH and variables, read once from your profile and rc
files), so it finds the tools your terminal finds. A parameter's value is passed
in an environment variable and is never read as shell code; a value starting
with `-` can still be read as an option by the tool, so put `--` before it where
the tool allows. **Run once** waits for the end and shows the exit code, the
output and stderr apart (up to 1 MB each; what arrived is kept if it times out),
then ends anything it left running; **Stream lines** shows each line as it is
printed until it ends or you press Stop. Stop, a timeout and quitting Conduit end
the command's process group (a process that leaves the group, such as a daemon,
is not reached). Tick **Changes things** on a command that deploys, deletes or
writes, and Run asks for a second click ("Click again to run", "… on production" when it names
production), showing the command as it will run (values in place, secret-looking
ones hidden) and the working folder, in red when either names production; a command that looks
like it changes things (`kubectl delete`, `git push`, `rm`, `DROP TABLE`, a `>` into a file) says so
until it is ticked. Each saved command keeps its own parameter values; one named like a credential
(`token`, `password`) is masked on screen and kept in the Keychain. The working folder is checked
when you leave the field (`~/…` works). A streamed command's output has a filter, **Wrap**,
**Times** (when each line arrived) and **Jump to end**; terminal colour codes are shown as their
text. Saving under a name already used asks once more, and **Delete** asks for a second click.

**AI can run** lets the assistant run a saved command that runs once, changes nothing and does not
look like it does (unless you tick **It only reads**). It gets the last 200 lines of each output
(up to 2000 with `lines`, or the lines with `contains`), with well-known tokens (AWS keys, GitHub,
GitLab and Slack tokens, private keys, a Kubernetes Secret's data) masked. A value it gives that
names a local file or folder (`/…`, `~/…`, `..`, `file:`, `@file`, or a file in the working
folder) is refused unless you tick that parameter under **AI may give a path in**. macOS and Linux
only.

### Config

A source is a settings file (a full path, `~` for your home folder) or a command registered in
the Commands panel (one not marked "changes things"), and its format (`auto` finds it from the
file's name or the text). **Add to comparison** reads it into a column; **Reload** reads it again.
Conduit only reads: nothing is written back.

- **Compare keys**: nested YAML, JSON and TOML are flattened (`db.pool.max`, `hosts[0]`); each
  row is a key, each column a source; a key one source lacks says *missing*, a row whose values
  differ is marked. **Only differences** hides the rest. Numbers keep every digit as written.
  A long comparison shows its rows 300 at a time, more as you scroll.
  A key set twice in one file (a `.env` with `A=1` … `A=2`) says *(defined 2×)*: the last counts.
  An unsaved file's column is named by the shortest end of its path no other column shares
  (`staging/.env`, `prod/.env`).
- **Text diff**: two sources line by line (the fewest lines removed and added), worked out on the
  values as read: a line whose secret or URL changed (`db.url` from host `db` to `db-prod`) counts
  as changed, masked or not, and says *masked value differs*; the counts do not change with
  **Show secrets**.
- **Text**: one source as read; **Copy text** copies what is shown (masked unless **Show secrets**).
- **Secrets**: a value under a credential's name anywhere in its key (`password.current`,
  `secrets.stripe`, but not `auth.type`), under `data.data.` (what `vault kv get` prints) or a
  Kubernetes Secret's `data.`, that Conduit keeps as a secret, or shaped like one (a URL's
  password, a token, a JWT) shows as `•••` until you click it, or tick **Show secrets** for the
  page; the text views mask it too, also when it spans several lines, and so does a file that
  could not be read (line by line: a credential's value, a private key, a URL's password). A long
  hex value (32 or more) under a name that does not call it an id or a digest (`sha`, `commit`,
  `trace`) counts as a key, as do `PW`, `PIN`, `SALT`, `PEPPER`, `HMAC` and `DSN` names. A
  ConfigMap's `data.` is not a Secret's: only a Secret's base64 values are masked by place.
  `.properties` keys end at `=`, `:` or a space.
- **Limits**: a file up to 5 MB, nested up to 200 levels, and a YAML file whose aliases would
  expand to more than a million values is refused; a command's output up to 1 MB.
- **AI can read** on a saved source lets the assistant read it (`config_read`, 300 keys at a time)
  and compare it with others it may read (`config_diff`); the values that look like secrets are
  always masked for it, and two secrets that differ are reported as differing without either
  value. Its errors name the source, not its path, and a parse error says where, not the line.
- Each source's column is as wide as the others: a long value wraps in its own column, and with
  many columns the table scrolls sideways.
- **Delete** asks for a second click.

### Metrics

A source is a service's metrics endpoint (`http://localhost:9100/metrics`), a Prometheus server
(`http://localhost:9090`), or a registered command that runs once and prints a table with a
header (`kubectl top pods`: `12m` and `64Mi` read as numbers) or Prometheus' text. In a table,
each number column is a metric and the text columns (`namespace`, `name`) label its rows;
columns such as `AGE` and `STATUS` are left out. An optional bearer token is sent with each
request (kept in the Keychain like any secret), and not to another host a redirect leads to.

- **Start** scrapes the endpoint or runs the command every few seconds (**Scrape every**, counted
  from when each scrape begins). A charted series keeps the last hour; the others share 128 MB and
  keep what fits of the hour (20 000 series scraped every second: 14 min), and the panel says how
  long when it is less. A series newly charted starts with what was kept of it. A series no
  scrape has had for an hour is dropped.
  The list shows every metric with its type and help; open one to see its series and their values
  now. **Chart** draws one: a counter (and a histogram's or summary's `_sum` and `_count`) as its
  rate per second (a reset counts from zero), anything else as it is. A histogram's **Chart p50 /
  p95 / p99** draws, at each scrape, the quantiles of what was observed over the minute before,
  as PromQL's `histogram_quantile` computes them. A scrape that missed a series leaves a gap in
  its line; a value on its own is a dot. Past six lines, colours repeat dashed, then dotted.
  Focus a chart and the arrow keys step through its values.
- **Stop** then **Start** of the same source (at another interval too) keeps its charts, their
  lines and what was scraped; another source starts afresh. Picking another kind of source stops
  what runs, and each kind keeps its own URL. The values scraped are kept in memory only: after a
  reload they are gone (the panel says so), and starting the same source brings its charts back.
  A series whose value is `NaN` shows `NaN`; one a scrape did not have shows nothing.
- **Above** / **Below** on a chart draw a dashed line; while the latest value is past it, the chart
  turns red and names every line past it and by how much. A value that is not a number is marked
  and said under the chart's head. The axis spans at least 1% of the values, so a value that
  barely moves draws a nearly flat line.
- **Prometheus**: **Connect** checks that the URL answers as a Prometheus server. Write PromQL,
  pick a range (15 min to 24 h; a new range runs it again), **Run**; **Live** runs it again
  every 5 s or more (**Live queries every**). A failed run keeps the last chart and says why
  above it. Up to 20 series are drawn, and the chart says how many more the query returned. The
  query and range are kept with the saved source. Over 12 h, or across midnight, the times on a
  chart name the day; the values under the pointer name the time zone.
- **AI can read** on a saved source lets the assistant read it (`metrics_read`: samples now, the
  metrics' names when it asks a large source for nothing in particular, or a PromQL summary:
  first, last, min and max with when, average) and wait for a value to cross a line (`watch`,
  source `metric`). While it waits, an empty answer or a failed look is tried again until its
  time is up. Its errors name the source, not its URL.
- **Delete** asks for a second click; the bearer token is kept only in the saved source, never in
  the form's draft.

### Deploy

**Kubernetes.** A Deployment is a kubeconfig (empty: `~/.kube/config`), a context, a namespace and
its name; the lists come from the cluster, and a field whose list your account may not read takes
what you type. An exec plugin in the kubeconfig (`aws`, `gke-gcloud-auth-plugin`, `kubelogin`)
runs with your login shell's PATH. Conduit adds no permissions: what you see and may do is what
your account may.

- **Follow** shows the rollout as the cluster changes it: its state as `kubectl rollout status`
  decides it, and why; updated, ready and available pods; the images. When the new revision's pods
  crash or cannot start, it says so in red: such a rollout will not finish by waiting, though the
  cluster still calls it progressing. A rollout the cluster calls complete whose pods keep
  restarting (no readiness probe hides it) is marked too. The Deployment picked in a form (here
  and in Logs) is read again every 10 s while its panel is on screen and it is not followed live
  (that one alone, with only its own pods, and never a second read while one is out), and says
  when its pods are failing (`1 pod failing (CrashLoopBackOff)`) though its counts look ready.
- **Pods**: each pod's state (`CrashLoopBackOff`, `ImagePullBackOff`, `Init:…`, `Pending` and why, crashed lately), ready
  containers, restarts, age and node; open one for its containers and how its last run ended
  (`OOMKilled`, an exit code). **Logs** opens its log in the Logs panel; **Logs before the last
  restart** the run that crashed (when the node no longer has that log, the tab says why and
  offers **Retry**); **Logs of all pods** every pod at once.
- **Revisions**: the ReplicaSets the cluster keeps, with their images; **Roll back to this**.
- **Events** about the Deployment, its ReplicaSets and pods, newest first, warnings in red.
- **Restart**, **Scale**, **Roll back**, **Pause** and **Resume** each open a confirmation saying
  exactly what happens and where (Cancel has the focus; Esc cancels). A Deployment whose context,
  namespace, name or kubeconfig file says production (`prod`, `production`, `prd`, `live`) is
  shown in red there and on the rollout. They do what `kubectl rollout restart`, `kubectl scale`,
  `kubectl rollout undo --to-revision`, `kubectl rollout pause` and `resume` do, and each is
  logged. A Deployment sized by an autoscaler shows its bounds, and Scale warns that the
  autoscaler will change the count back. **Scale** takes a whole number from 0 to 10 000 (a
  negative or a fraction is refused, not read as another number), and warns before a large jump
  (ten times as many, or 50 more; from 0 only 50 more, since bringing a Deployment back from none
  is ordinary).
- Editing the form while a Deployment is followed offers **Follow this instead**.

**Pipelines.** A source is a GitHub repository (with a token; GitHub Enterprise by its API URL), a
GitLab project (with an access token) or a Jenkins server (with your user and an API token); the
token is kept in the Keychain once saved, and sent only to that address (a redirect elsewhere,
such as GitHub's log storage, gets none).

- **Connect** lists its pipelines (GitHub workflows, the GitLab project's pipeline, Jenkins jobs
  in folders) and their latest runs, refreshed every 10 s (30 s on GitHub, whose API counts
  calls). A URL that is not one is said as you type it. **Started** and **Took** count from when
  a run left the queue, where the provider says.
- **Run…** reads what the pipeline takes (a workflow's `workflow_dispatch` inputs, a Jenkins
  job's parameters, any GitLab variables) and its branches, then asks once more, showing what it
  will send (a value naming production in red). The run it starts is found and followed.
- A run shows its jobs and steps and how long each took, and **Open in GitHub** (GitLab, Jenkins)
  opens its page in your browser; a job's log follows as it grows (GitHub gives a job's log only
  once the job has finished). **Cancel**, **Re-run failed jobs** and **Re-run all** (GitLab:
  only **Re-run failed jobs**, its retry runs the failed and cancelled jobs; Jenkins: **Run
  again**, with the same parameters) also ask first, showing the run (number, title, branch,
  status, who started it).
- **Then follow the rollout of** a saved Deployment: when a run started here, or opened here
  while it runs, succeeds, Deploy switches to that rollout (a Deployment since renamed or deleted
  is said, not skipped). A run that ends also shows a macOS notification.
- **Keep an eye on it** on a saved source: while Conduit is open it looks every 15 minutes at the
  last finished run of each pipeline on the default branch. When one turns red it reads why (which
  job, which step, and how the log ends when **AI can read** is ticked too, since tasks are read by
  the assistants; without it the task names the run by its number only), opens one task with that, and
  says so once. Pull requests, Dependabot's own runs, cancelled runs and GitHub workflows switched off
  do not count. Runs after it are
  added to that task; a green one closes it if nobody had begun. It only reads and runs nothing again.
  The project's open issues then show on the Overview (AI) too. Of a Jenkins it
  follows the first 20 jobs, and of a multibranch project only main, master or trunk.
- Saving under a name already used asks once more, and **Delete** asks for a second click, for
  Deployments and sources alike.

**AI can read** on a saved Deployment or source lets the assistant read it (`rollout_read`,
`ci_read`, a pod source's logs with `logs_read`), wait for a rollout or a run to end (`watch`), and
prepare a change (`deploy_prepare`): the same confirmation opens, marked as the assistant's with
its note, and only your press does it. A pipeline run it names is looked up first (a run of
another pipeline is refused there), and a trigger's inputs are checked against what the pipeline
takes (a required one left out stops it; a password input is hidden). Until that check answers,
every value is hidden and **Run it** waits; if it cannot be read, the values stay hidden until you
press **Show values**.

### Load

Write the requests in the box, a blank line between two: an address, `POST` and an address, or a
pasted curl command; `{{variables}}` of the active environment are filled in. They are sent in
turn. A credential written out in the box is not kept when Conduit closes; write it as a variable.

- **How much.** By users: each sends its next request when the last is answered. By rate (**A
  second** above 0): so many whatever the answers take, the time counted from when each was due, so
  a slow service cannot hide its delay; one that finds every user busy is counted as not sent.
- **Whose.** This Mac: at once. A private network (10/8, 172.16/12, 192.168/16, 100.64/10): once
  you confirm the address is yours. The internet: only while the site shows a word Conduit made up
  for it at `/.well-known/conduit-load-test.txt`, looked for at each start. A name with `prod`,
  `production`, `prd` or `live` in it is refused until you allow production. Link-local addresses
  (a cloud's metadata) never. Redirects are not followed, and the addresses looked up at the start
  are the ones used throughout.
- **Ceilings.** 500 users and 5,000 a second at home and on private networks, 100 and 500 on the
  internet; 10 minutes; 20 requests; one test at a time.
- **It stops by itself** when, over the last 5 seconds, more than the % you set fail, or one in
  twenty takes longer than the ms you set in each of them. **Stop** lets go of what is under way.
- A status of 400 and up, no answer in time and a broken connection count as failed. The last 30
  tests are kept (`conduit-load.json`), with each request's method and address without its query,
  never headers or bodies.

### Safety

- **A site or an API**: whether its certificate is trusted and how long it lasts, whether plain
  http leads to https, HSTS, script policy, framing, `nosniff`, cookies' Secure, HttpOnly and
  SameSite, versions it tells, whether it lets any origin read its answers, mixed content and
  third-party scripts without an integrity hash, and whether sensitive files (`.env`, `.git/config`,
  `/actuator/env`, a heap dump and the like) are served.
- **A folder of code**, read on this Mac: credentials written in it (known forms, or a value given
  to something named a password, secret, token or key), shown by file and line and never repeated;
  `.env` files kept in git; NestJS handlers with no guard on them, their class or the app. What git
  ignores is not read. A gateway may check what the code does not: it is a place to look at.
  Also there: common weak spots told by the line alone (injection, XSS, path traversal, SSRF, weak
  encryption, secrets in logs and more), in TypeScript, JavaScript, Python, Go, Java, Kotlin, PHP,
  Ruby, C# and Rust, the first two most closely; and what Docker, Kubernetes, GitHub Actions and
  Terraform files leave open.
- **Its history**: secrets that were taken out of the code but are still in git, on any branch. Do
  it before you make a repository public.
- **Active scan (OWASP ZAP)**: Conduit only looks; it never sends an attack. Run
  ZAP, an open-source scanner, against a service of your own and bring its JSON report here: its
  alerts then sit in the same checklist. The command the panel shows only visits pages and reads the
  answers; ZAP's full scan (`zap-full-scan.py`) also sends attacks.
- **What it depends on**: the packages that the lock files of npm, pnpm, yarn, Cargo, Poetry, uv,
  pip (`requirements.txt`), Go (`go.mod`), Composer and Bundler name,
  asked about at [osv.dev](https://osv.dev), which is told the names and versions of public ones
  alone. Left out: those from another registry, those in a scope an `.npmrc` sends to one, and
  those in the project's own scope. A private package whose lock file does not say where it came
  from, in no such scope, cannot be told from a public one.

Each finding says why it matters and how to mend it, and can be made a task. The next check says
what is new and what is gone; one you looked at and found all right can be set aside, and brought
back (kept in `conduit-safety.json`, by a mark of the line, never the line). Nothing found is a
good sign, not a proof.

The **checklist** shows every check with how it went: passed, to look at, partly read, nothing to
check, not run yet. A check passes only when there was something to read and all of it was read.
Below them stands what nothing here checks, each with what to do about it.

### Fields the AI asks you to fill

When the AI assistant cannot fill something (a value it does not know, a secret), it marks the
field instead of guessing, in any panel: the field is drawn red, its note sits inside it at the
right end (a small **AI** tag on a narrow field), and the panel lists every such field at its top
(click one to go to it). In HTTP and gRPC a mark belongs to the request tab it was made in; the
list says which tab, and clicking it switches there. Typing in a field takes its mark off; a mark
on one `Name: value` line of the headers comes off when you leave the box with that line changed.
**×** takes one off by hand. Marks are kept with your data, so they are still there after a
restart. A request the assistant prepared with fields left to fill asks once before it is sent:
the first **Send** says what is left, the second sends.

### Logs

A source is a file (a full path, `~` for your home folder), a Kubernetes Deployment's pods (each
line marked with its pod; a pod a rollout starts joins as it starts) or one pod (its run before the
last restart, too), a command registered in the Commands panel (one not marked "changes
things"), with values for its parameters, or an Alibaba Cloud **SLS** query (profile, region,
project, logstore, query, how far back or a custom From / To, up to 1000 lines to start with). An
SLS query runs with your own
`aliyun` CLI profile (an IDaaS sign-in renews itself; Conduit keeps no key); open, it is asked
again every 30 s for what is new, going back a minute for lines SLS indexed late, each line shown
once; the status line says when it last asked. More than 1000 new lines between two looks: the
oldest are skipped and the tab says so. A custom window that has ended is read once. When the
sign-in runs out the tab says to run
`alibaba-cloud-idaas login --profile …` in a terminal. **Open**
shows it in a tab: a file's last lines first (**Start with**; a pod's, or every line **Since** a
while ago), then each line as it is written; a file cut short (truncated) or replaced (rotated) is
followed again from its start, and a notice row says so where it happened (as for a pod that went
away, or a file that cannot be read for a while). **Restart** clears what a stopped tab showed
and starts it again (**Retry** on one that failed). Each tab keeps its last 50 000 lines. The tabs
open are reopened after a reload (the lines shown before were in memory only, and the panel says
so): a file's starts again from its last lines; a command's, an SLS query's (billed, and signed in
through IDaaS) and a pod's (perhaps on a production cluster) are reopened stopped, until you press
**Restart**. A command parameter whose name says credential (`token`, `password`, `apiKey`…) is not
kept over the reload; its tab says to open the command again from the form.

- **Filters**: show lines with, hide lines with, both as text or as regular expressions
  (**Regex**, any case); the level chips hide a level. **Pause** holds the view still while
  lines keep arriving; **Copy** and **Export** take the lines shown.
- **Lines**: the time a line says (ISO 8601, `2026-12-07 13:37:04`, epoch s/ms/ns, or a JSON
  line's `time` / `ts` / `@timestamp`; a time that names no zone is read in the source's **Times
  without a zone are in**, your Mac's zone unless you pick another, such as a pod's UTC or any
  offset places keep, `+05:30` and `+05:45` included), its level (`ERROR`, `[warn]`, `level=info`, glog's
  `W1207`, a JSON `level`, pino's numbers), and for a JSON line its `msg` / `message`; click a
  line for all its fields (shown in view; another source's tab closes it). A Deployment's line
  shows its pod beside it, read apart from the line, so the line's own JSON, level and time count.
- **Merged**: with two or more open, one timeline from the sources you tick, each line marked
  with its source. Lines are ordered by the time they say; a line that says none is placed by
  when it arrived and marked `≈`.
- **AI can read** on a saved source lets the assistant read its latest lines (`logs_read`) and
  wait for one (`watch`, source `log`): a file at any time, a Deployment's pods or one pod (from
  the cluster, or what the open tab kept), a command's output while it runs in the window, an SLS
  query run again for its window (so a search saved once is one call for the assistant next
  time). A command's and a pod's lines come with when each arrived. On an SLS source the assistant may also run its own read-only query over
  its own window (at most 7 days); each one shows in AI → Activity. Secrets are masked as
  everywhere else.

### AI

Where you work with an AI assistant and decide what it may do. Its pages:

| Page | What it is for |
|---|---|
| **Overview** | When the assistant can read nothing at all (no saved connection or source has **AI can read**), it says so, with a way to each panel that has some saved. **What to do first**: one list, the most pressing first, each with its reason: what is late or red, what stands still until you answer (here, or in another app on this Mac that says so, such as Henchmen), then what is under way. Where things stand: what the assistant prepared for you to run (each with Open and Not now), in progress, blocked, overdue (a task you are still on stays out of it until that day), what waits for you, which assistants are working now ("Claude Code ×2, conduit, 3 more", and how many sit idle), done this week, each card opening Tasks on what it counts; and the summaries of recent work (overall, per topic, per agent), each version kept and compared |
| **Inbox** | The assistant's questions (options, its recommendation; a blocking one notifies you) and its proposals: a change to a locked task, knowledge or a lesson, a delete (notes it asks to delete come several at once, each with its reason, knowledge and lessons with their whole text: untick one to keep it), its look back on a session. Approve, edit then approve, or reject with why (it reads why); find by words, kind and topic (grouped by topic, each card naming the session it came from); tick several (any kind) to approve, reject, answer as recommended or dismiss them together, the bar staying in view; the keyboard: j/k move, x picks, a approves or answers, r rejects, / finds. The assistant can take back its own (shown as withdrawn, with why). The AI tab counts what waits, red when the assistant cannot go on without it. A proposal shows the task or note as it is now, and says when it changed since |
| **Tasks** | Your tasks and the assistant's, by topic (A to Z, no topic last); in each, open ones by priority, then due date, then the order they were added, so a task you edit stays where it is; closed ones last, each with a short number (`T12`; a note has `N3`) to tell the assistant which one ("close T12"): status (open, in progress, blocked and by what, done, won't do), priority, due date, tags, steps, links, how it was solved, and its history (deletable). Untick **The AI assistant may change it** to lock one, or close it yourself: its changes then wait in the inbox. Pick a topic to rename it, merge it into another (give that one's name: its tasks, notes and instructions go along, its summaries only if you keep them), or delete it (its tasks stay); a topic with no tasks is listed apart, with what it holds. **Sub-tasks**: split a task into parts with their own number and status (three levels: topic, task, sub-task; steps stay the checklist inside any of them). They show under their task, folded or not, with its progress (2/3); closing a task with open ones asks first, closing the last offers to close the task too, and deleting a task asks whether its sub-tasks go too or stay as tasks of their own. **Where it stands** (the handoff): what is done, the next step, files, branch, which the assistant keeps current as it works, so any session can end at any time and the next picks it up (`/mcp__conduit__continue T12`); a task in progress shows its next step on its row. Under it, the **handoff log**: the lines each session adds (none overwrites another's) and the ones Conduit adds itself when a session is cut off, compacted or ends without wrapping up (when, why, what it was doing). With the hooks Connect sets up (Conduit's built-in hook helper, for Claude Code, Codex, Cursor and Antigravity; docs/AI.md), every new, compacted or cleared session is told to call the briefing again and starts knowing which task it is on and where it stopped. Closed tasks are deleted after 30 days (Rules → What is kept). A task overdue, urgent and untouched, or with where it stands gone stale **needs a look**: in Overview, on the task, asked about by the assistant once a session, and in one notification a day; "Still on it" puts it off for 3 days |
| **Notes** | What you and the assistant know and keep, in four tabs: **Knowledge** (how a system or the business works, where something is), **Lessons** (a mistake and the rule it became; learned again, it counts up), **Questions** (open ones above answered ones, in one list) and **Notes** (records, reports, decisions). Each is written in Markdown and shown formatted (headings, bold, lists, numbered steps, tables, code; **Edit** or a double click to change it); the same goes for a task's details, the inbox's questions and the summaries. A topic is a label on any of them: filter by it, sort (newest, oldest, last changed, A to Z), search; a topic is listed where it has something (Notes for one with notes, Tasks for one with tasks), and renamed, merged or deleted from either; adding puts it in the tab shown, with a topic picked right there. **Hide it from the AI assistant** keeps one yours alone. None is given to the assistant every session: it is told how many there are, and the few that bear on a task come with it as it starts the task. What it learns waits in the inbox for your yes (or, if you let it in Rules, is kept at once). **Move to instructions** makes a standing order an instruction; **Make it a skill** a procedure a skill. Notes that may say the same are pointed out in their tab, in groups where each is like every other (one like two others that are not alike is shown with each of them apart): tick the ones that go into the note kept (the newest, or pick another), and only those merge; or set the group aside as different. A merged note is kept, and **Merged recently** takes a merge back: the note returns with its number, and its text comes out of the one it went into (if that was changed since, its text is left there too, and you are told). Every question the assistant asks is kept here with its answer |
| **Sources** | Files you add (PDF, scans, Word, Excel, text) and web pages you kept, read on this Mac. **Ask** in Notes answers from them too, with the page. |
| **Web** | Search the web in several places at once and read whole pages; choose the search engines and how they are asked; keep a site (up to 50 pages) so an assistant can search it; see all that the assistants looked up. |
| **Code** | A map of a code folder you add: find a function by its name or by what it does, and see what uses it. |
| **Pictures** | Pictures and video from OpenAI or Google, with your own key. An assistant fills in the form; you see the price and press the button. |
| **Rules** | Pause every assistant at once (one session: Sessions → Pause); what it may change without asking; tools on and off, by panel, each with about how many tokens it takes in every session's context (one switched off is left out of what the assistant is given); what each panel lets it read (and revoking all of it); instructions given every session; usage per minute over the last hour (a minute with no call is 0; your line dashed and named; watched, never limited); tokens, each optionally for one agent (replace one with a new secret on the same row, or revoke it, each on a second click, and the sessions using it end; deleting the agent revokes its tokens); how long sessions and task history are kept |
| **Skills** | Procedures for a kind of work (the tools, the steps in order, the pitfalls), which every session follows when that work comes up; called in Claude Code as `/mcp__conduit__skill-<name>`, in Claude Desktop from its + menu, elsewhere by asking for it. The assistant can propose one (it waits in the inbox) |
| **Agents** | Specialist roles (start from Reviewer, Debugger, Deployer, Writer, or blank): what it does, how it works, its standards, your instructions, its skills, the tools it may use. "Use the reviewer agent" and it works by it. Copy one as a Claude Code agent file |
| **MCP & plugins** | Claude Code's own MCP servers and plugins in a project you add (the list offers the folders Claude Code has been used in): each server from every source (user and local in `~/.claude.json`, the project's `.mcp.json`, plugins' own, your organization's), each plugin, where it is defined, whether it is on and the file and key that decide it (precedence spelled out under **Which setting wins**: local over project over user for a name; managed › `.claude/settings.local.json` › `.claude/settings.json` › `~/.claude/settings.json` for settings; any `disabledMcpjsonServers` wins), **Check** (the MCP handshake with a time limit: reachable, how many tools, or why not; a server Claude Code would not start or reach itself, and the first check of one a project's `.mcp.json` defines, shows exactly what runs, the command line or URL as written and the variables it fills from your login shell, and runs only on your yes; in a folder Claude Code does not trust yet, a project's servers show as **Folder not trusted** and are never checked), and a one-line description, its own when it has one, yours to change. A switch writes one key: a `.mcp.json` server or a plugin in the settings file of the scope picked (**Local** unless you pick **Project (shared)** or **User**), a user, local or plugin server in `~/.claude.json` for that project only, as `/mcp` does; a copy of the file goes to the data folder first (`claude-code-backups/`, the newest 20 per file), the rest of the file is left byte for byte, a change another file would undo is refused with where that file is, and a file that is not valid JSON is named and never written. It takes effect when Claude Code restarts (or `/mcp` in a running session). claude.ai connectors belong to your account: the page says where to manage them. Env and header values are never shown, only their names. How it reads and writes: [docs/AI-PANEL.md → MCP & plugins](docs/AI-PANEL.md#mcp--plugins) |
| **Connect** | One click per client (Claude Code, Codex, Cursor, Claude Desktop, Antigravity): **Connect** writes its MCP entry and the hooks it supports into its own user-level files, merged with what is there (a security tool's hooks stay; a copy of each file kept first; a broken file or a link refused, nothing written); **Remove** takes out only Conduit's. Each shows Not connected, Connected, or Connected, changed since (another port, an older token, the helper moved, hooks missing) with why. Claude Desktop runs Conduit's own stdio bridge (no Node.js). **What it gets**: per client, what it has (tools, a notice at start, after a compact or a clear, the end recorded, each chat kept apart, start prompts) and what to do instead. **Rules file**: one marked "call Conduit's briefing first" block in a project's `CLAUDE.md`, `AGENTS.md`, `GEMINI.md` or `.cursor/rules/conduit.mdc`, shown first, added once, removable. Or set any client, or another MCP client, up by hand; who is connected now; **Test the connection**. A Conduit opened from its disk image, not yet in Applications, refuses Connect (the entries would name a helper that goes away). Which file and key each client gets: [docs/AI.md → Connecting](docs/AI.md#connecting) |
| **Sessions** / **Activity** | Each conversation of an assistant (one per connection, or each chat of an app that keeps one connection for all, told apart by its key; idle after 30 minutes with no call, ended after 8 hours, or 30 minutes for a client that keeps no stream open), named by what it worked on (its tasks and topic, else its project or client, numbered only when several share a name) with its project and client beside it, the task it is on (picked up, or last started or handed off; opens it in Tasks), how long it was at work (to its last call), and every call and prompt it made, opening to what it sent and got back (masked as it saw it); a connection that made no call is left out (shown with **Every session**) and not kept once it ends; filter by working now; end a session, export it as Markdown (local times, each call with how it went and what came back), delete it (the confirmation says how many calls go and what it asked that still waits) or one call. Activity filters by session, tool, agent, topic and outcome |
| **Recycle bin** | Notes and tasks deleted in the last 30 days, by you or by a proposal of the assistant you approved, each with why it went ("Duplicate of N3", "Stale", "Moved to your instructions") and who deleted it. **Restore** puts one back with its number, dates and (a lesson) its count; after 30 days it is purged |

**Start here** has the same steps: connect (**Connect** on the Connect page), open a new session,
start with the briefing (its hooks tell it to; in Claude Code, `/mcp__conduit__start`), end with
`/mcp__conduit__wrap-up` (tasks, the summary, a look back you keep as knowledge, lessons or rules),
or ask any assistant to wrap up in Conduit.

What the assistant prepares opens in its panel without taking you away from what you are doing:
the panel's tab shows a count, a notice in the corner offers **Open**, and the Overview lists all of
it. Every such item has **Not now** (the assistant is told, nothing runs), and where it replaced
your own work (Redis commands, the webhook response, a Diag check, a recipe), **Put back**.

What the assistant can do, and where you stay in control:

| It can | You |
|---|---|
| Open a request in the HTTP, gRPC or WS/SSE panel (a new tab marked **AI ·**), with its query, body, timeout and Variables | Check it, fill in secrets, press Send or Connect; it then reads the response, secrets masked |
| Run a read-only query or Redis command | Tick **AI can read** on the saved connection first |
| Open a query (DB) or Redis commands, a Kafka or Pulsar message, the webhook's response, a Diag check, a new recipe | Check it and press Run, Publish, Save response, Check or Save, or **Put back** what you had; it reads how it went (rows and replies only when it runs on the connection it named, marked **AI can read**) |
| Run Utils steps that need no key (encode, hash, decode, timestamps) | Nothing: they run in Conduit, change nothing |
| Run a saved recipe, with an input | Tick **AI can run** on the recipe; changing the recipe takes it off. It gets the output, never the keys |
| Read the latest webhook calls, or wait for one; wait for a Kafka record or a Pulsar message | Tick **AI can read** (Webhook panel, or the saved connection); it leaves no consumer group or subscription behind |
| Run a registered command, with values for its parameters | Tick **AI can run** on it in the Commands panel; only a command that runs once, is not marked as changing things and does not look like it does (or that you marked **It only reads**) can be ticked. A value naming a local file is refused unless you allow a path for that parameter |
| Prepare a restart, scale, rollback, pause, resume or pipeline run | Confirm it in the Deploy panel |
| Add and change tasks, write notes you ask for, answer questions | Lock a task, or let it keep knowledge and lessons without asking (Rules); anything else, and every delete, waits in the inbox (a delete you approve keeps it 30 days in the Recycle bin) |
| Write anything | You: it prepares, you run it. A command or recipe you mark **AI can run** runs with the values it picks, so mark only commands that read and recipes whose output you would share |

See [`docs/AI.md`](docs/AI.md).

## Desktop app

One Conduit runs at a time: opening it again brings the open window forward. If
its port is taken by another program, it says so and offers a free one.

Quitting saves first, however it is asked for: the menu, ⌘Q, closing the window, the Dock's
**Quit**, or logging out (which waits for the save rather than being cancelled). The first start
of 1.2 or later clears what earlier versions left in the window's own storage on disk.

```bash
pnpm bundle      # universal tauri build → src-tauri/target/universal-apple-darwin/release/bundle/{macos,dmg}; a flaky DMG step is retried once
```

Conduit keeps all its secrets, the MCP token too, in one Keychain item (`secrets`). macOS knows
an unsigned build by its exact contents, so it asks once for each new version whether Conduit
may use that item: enter your password and choose **Always Allow**. A version before 1.2
kept one item per secret: each is moved into `secrets` the first time it is read (macOS asks once
for each, a last time) and its old item deleted.

Compiles the Rust backend + UI into a single native binary and wraps it in a
`.app` / `.dmg` — no Node runtime, no external `protoc` (proto handling is pure
Rust). Bump `version` in `package.json`, `src-tauri/tauri.conf.json` and
`src-tauri/Cargo.toml` first; the
app icon comes from `src-tauri/icons/`: `icon.icns` for the bundle, `icon.png` for the window
(regenerate with `pnpm tauri icon <png>` and keep only those two; the rest it writes are for
other platforms).

The `.dmg` is universal: one app for Apple Silicon and Intel Macs, macOS 13 (Ventura) or later.
Releases ship it on the [Releases page](https://github.com/JieWei-114/Conduit/releases).

**Install:**

1. Download the `.dmg` from the [latest release](https://github.com/JieWei-114/Conduit/releases/latest),
   open it and drag `conduit` to Applications (run from the disk image, it cannot connect an
   assistant).
2. The app is signed ad hoc, not with an Apple Developer ID, so macOS stops the first launch
   ("cannot verify the developer"). Open **System Settings → Privacy & Security**, scroll to the
   message about conduit and choose **Open Anyway** (right-click → Open no longer does this since
   macOS 15). If macOS instead says the app "is damaged and can't be opened", or offers no
   **Open Anyway**, run in a terminal: `xattr -dr com.apple.quarantine /Applications/conduit.app`.
3. The first time Conduit keeps a secret, macOS asks whether it may use its Keychain item: enter
   your password and choose **Always Allow** (asked again after each new version, see above).

Each user points the gRPC proto folder at their own checkout (or uses reflection).

### Platforms

Conduit is built and tested on **macOS only** (`pnpm bundle` makes a `.dmg`). Windows is not
supported yet; what it needs, for when it is:

| Part | On Windows today | To do |
|---|---|---|
| Packaging | No Windows bundle | An msi or exe target, built on Windows or in CI |
| Commands panel | Refused ("commands are not supported on Windows") | A PowerShell or cmd runner: the placeholder lexer and its guarantee (a value is never run as code) are written for POSIX `sh` |
| Keychain | macOS only: every save with a secret would fail, since a secret is never written to the file | Windows Credential Manager (the `keyring` crate) |
| Data folder check | Unix permissions only, so nothing is checked | ACL checks: no other account may write in the folder |
| Ending a command | Unix process groups | Job objects |
| Tests | Several attack tests use `/bin/sh`, `chmod`, `pgrep` | Windows counterparts, run on Windows |

## Architecture

Rust backend (axum) in `src-tauri/src/server/`, one module per protocol or panel, grouped by
what it works on, all mounted under `/api/*` and served on loopback by the Tauri shell:

```
src-tauri/src/
  main.rs                 Tauri shell — spawns the axum server, opens the window (or runs the hook helper or the stdio bridge)
  lib.rs                  library root (the server is shared by the app and bin/serve.rs)
  hook_cli.rs             the built-in hook helper (`conduit-app hook`, `headers`) the assistants' hooks run
  stdio_bridge.rs         `conduit-app stdio`: the MCP endpoint over stdin/stdout, for Claude Desktop
  bin/serve.rs            headless server for development (feature `devserve`)
  server/
    mod.rs                router; the loopback/cross-site/tunnel guard; main and webhook-receiver listeners
    attempt.rs            what a failed call went through (DNS, TCP, TLS) and why
    keychain.rs           secrets kept out of the data file (macOS Keychain)
    notify.rs             /api/notify, /api/open  macOS notifications; pages opened in the browser
    settings.rs           /api/settings       ports and the data folder (conduit-settings.json)
    store.rs              /api/store          file-backed settings store (conduit-data.json)
    stream_ticket.rs      tickets for a stream's settings, so its address names only the ticket
    streams.rs            /api/streams        one WebSocket carrying every stream the window keeps open
    static_files.rs       the embedded UI
    text.rs               small text helpers (counts, shell quoting)
    scratch.rs            temporary folders for the tests
    protocols/
      http.rs             /api/http/*         server-side reqwest proxy (no CORS)
      encoding.rs         undoing a Content-Encoding (gzip, deflate, br, zstd), capped, for HTTP and the webhook
      grpc/mod.rs         /api/grpc/*         pure-Rust proto encode/decode; gateway (gRPC-Web) or direct (tonic); a server stream as NDJSON lines with `stream`
      grpc/reflect.rs     /api/grpc/reflect*  server reflection → prost-reflect dynamic encode/decode
      grpc/status.rs      google.rpc.Status error details
      ws.rs               /api/ws/proxy       WebSocket proxy (header/subprotocol passthrough)
      sse.rs              /api/sse/proxy      Server-Sent-Events passthrough proxy
      webhook.rs          /api/webhook/*      inbound request capture + SSE feed (receiver on its own port)
    data/
      db.rs               /api/db/*           tokio-postgres / mysql_async / mongodb / clickhouse (HTTP)
      redis/mod.rs        /api/redis/*        redis-rs: browse, batch cmds, pub/sub, INFO
      redis/connection.rs Redis connections, cluster detection
      kafka.rs            /api/kafka/*        rdkafka produce/consume (SSE) + topics
      pulsar.rs           /api/pulsar/*       pulsar-rs produce/consume + admin API
      broker_payload.rs   how a Kafka or Pulsar message's bytes are shown (text, base64, protobuf)
    observe/
      logs.rs             /api/logs/*         log files followed as they grow; lines kept for the assistant
      sls.rs              Alibaba Cloud SLS log sources
      metrics.rs          /api/metrics/*      Prometheus scrapes, PromQL, command tables; the assistant's reads and waits
      config.rs           /api/config/*       settings files and command output read into flat keys
      diag.rs             /api/diag/*         TCP / TLS / DNS / HTTP-ping
      safety.rs, safety/  /api/safety/*       weak spots of a site, a code folder, its history and its dependencies
    operate/
      kube.rs             /api/deploy/k8s/*   Kubernetes Deployments: rollouts, restarts, scaling
      ci.rs               /api/deploy/ci/*    CI pipelines: runs, triggers, cancels
      commands.rs         /api/commands/*     registered commands: run once, or stream their lines
      load.rs             /api/load/*         load tests of your own services, with their ceilings
      recipes/            /api/ops/*          the recipe engine (Utils recipes, request variables)
    ai/
      assistant.rs        /api/ai/*           what the assistant prepares and its results; what it may read
      mask.rs             what the assistant sees with secrets masked
      panel/              /api/ai-panel/*     the AI panel's store (SQLite): tasks, inbox, notes, rules, sessions, agents, overview; live SSE
      files/              /api/ai/files/*     what a PDF, scan, Word, Excel or web page says, page by page; searching the web
      code/               /api/code/*         the map of your code folders, in memory
      mcp/                /mcp, /api/mcp/*    the MCP server: its token, instructions, prompts and tools (tools/, one file per area);
                          /api/ai/now, /event the hooks' endpoints (hook.rs)
      claude/             /api/claude/*       the MCP & plugins page: Claude Code's servers and plugins, switched and checked
      clients/            /api/clients/*      the Connect page: each client's MCP entry, hooks and rules file
src/
  main.tsx                startup: loads the settings store, mirrors saves to it
  App.tsx                 tab shell (panels stay mounted across switches)
  style.css               every style
  panels/<name>/          one folder per panel: <Name>Panel.tsx with its own helpers and tests
  panels/streams/         the live feed, tabs and views the Kafka and Pulsar panels share
  ai/                     the assistant's side of the window: prepared requests (assistant.ts), notes, flags
  ai/panel/               the AI panel: one file per page, api.ts (types, calls, live changes), ui.tsx
  components/             shared UI (ui.tsx, AttemptLog, AuthBox, SaveAs, SavedSources, LineChart…)
  hooks/                  shared React hooks
  lib/                    pure helpers and shared types (json, url, share, vars, recipes, types…)
  lib/streams.ts          StreamSource (an EventSource) and streamFetch over the one /api/streams socket
```

Every stream the window keeps open (a Kafka or Pulsar consumer, Redis Pub/Sub, a followed log,
a rollout watch, the webhook feed, a command's output, an SSE tab, the assistant's events) rides
one WebSocket, `/api/streams`, as a channel of its own. A browser keeps at most six HTTP/1.1
connections to one host and a stream held one for as long as it was open, so a few open streams
left a DB query, a save or an "AI can read" box waiting behind them; WebSockets are outside that
pool. A channel is an ordinary API request run through the same router (session key, cross-site
and locked-secret checks included), its response sent back as it is produced; closing the channel
ends the stream on the server, as a closed connection would. Channels do not hold each other up:
each body is sent at most 1 MB ahead of what the window has read (a reader that stops pauses only
its own stream), from a queue of its own, and a request the socket cannot carry fails on its own
channel. If Conduit refuses the socket itself (an expired session key), every `StreamSource` ends
for good as an `EventSource` would, rather than retrying. A panel opens one with
`new StreamSource(url)` (it behaves as `EventSource`) or `streamFetch(path, init)` (a `fetch`
whose body is read as it arrives), never with `EventSource` or a streamed `fetch` directly.

Adding a protocol = one route module under `src-tauri/src/server/` + one
`src/panels/<x>/<X>Panel.tsx`, mounted in `server/mod.rs` and `App.tsx`.
