# End-to-end and attack tests

These run the real backend (the development server, on free ports, with a temporary data folder)
and a real browser, and act as each kind of caller: the person in Conduit's window, a stranger (a
script, another web page, a tunnel), and the AI assistant over MCP. They never touch your real data
or the installed app.

```bash
pnpm e2e                 # build the UI and the server, then run every test
node --test --test-concurrency=1 e2e/security.test.mjs   # one file, after a build
```

Needs Node 20.11 or newer (as the [README](../README.md) says), and Playwright's Chromium (`npx playwright-core install chromium` once, if
it is not installed already).

`pnpm hooks` (once per clone) makes every `git push` run the unit tests and these first
(`.githooks/pre-push`); a failure stops the push.

## What each file holds

| File | What it proves |
|---|---|
| `security.test.mjs` | **Attacks.** Forged hosts (DNS rebinding), other web sites, tunnels, missing or forged session keys, path tricks, the webhook port used as a way in, the MCP token, the assistant reading or running what it was not given, writes dressed as reads (SQL, MongoDB, Redis), secrets leaking to the assistant, shell injection through command parameters, processes left behind, and HTML injected into the window |
| `xss.test.mjs` | **Attacks.** What a server, broker, database, Redis, gRPC reply or stream sends (bodies, headers, keys, column and table names, JSON with `__proto__`) is shown as text in every panel, never run, and never pollutes `Object.prototype`; the service parts run only when named below, gRPC with `CONDUIT_E2E_GRPC` |
| `commands.test.mjs` | The Commands panel: run, save, mark for the assistant, stream, stop |
| `keychain.test.mjs` | Secrets leave the data file for the keychain wherever they are saved, come back exactly, a locked one is never sent, a deleted one (and every one on Reset data) leaves the keychain, and the window keeps none on disk; at start, what an older Conduit left in the file is moved out, a body it broke is mended with no copy left behind, and data that only reads like a credential comes back into the file |
| `logs.test.mjs` | The Logs panel: a file followed through truncation and rotation (each notice a row of its own), a command's output, filters and levels, one timeline from several sources, Restart without showing lines twice, an SLS custom window and a pod's Since checked before opening, FIFOs that would hang the reader, and the assistant reading a marked source |
| `config.test.mjs` | The Config panel: files and command output compared key by key and line by line, secrets masked, files built to exhaust the reader refused, and the assistant reading marked sources without their secrets |
| `metrics.test.mjs` | The Metrics panel against an endpoint and a Prometheus API it serves itself: rates, quantiles, a line that turns a chart red, PromQL, a command's table, and the assistant reading and watching |
| `aiflags.test.mjs` | Fields the assistant asks the user to fill: marked in any panel, noted inside the field (never over its label, hidden under a menu) and listed above, kept across a reload, gone when typed in; a mark stays in the request tab it was made in and the list goes there; a row is named by its name only; a header line's mark goes once that line is changed; a prepared request asks before sending, again in each tab; the list on a phone |
| `deploy.test.mjs` | The Deploy panel. Pipelines against a GitHub, a GitLab and a Jenkins it serves itself: a workflow started with its inputs only after the confirmation and followed to its end, its log read from storage elsewhere without the token, a cancel the user declines, a GitLab log that grows, Jenkins' crumb and queue, the assistant reading and preparing. Kubernetes on a real cluster (`CONDUIT_E2E_K8S`): a rollout followed live, one whose pods crash called out with its log before the restart, restart, scale and roll back only through the confirmation, a production context in red, the assistant reading pod logs, waiting and preparing |
| `ai.test.mjs` | The assistant prepares a request (every part of it), the person sends it, the assistant reads the response with secrets masked; a secret or a wrong variable refused from it; streams it prepares (SSE, WebSocket, Socket.IO) and network checks (TCP, a health board) that probe nothing until the person acts; the webhook's canned response; Utils steps run without a key and a recipe with one only once allowed; what it prepared waits without taking the person away (counted on its tab, a notice, the Overview, ⌘K) and survives a reload; nothing prepared when no window is open |
| `aipanel.test.mjs` | The AI panel: tasks both sides edit (locks, proposals, history, search, sub-tasks, handoffs), the inbox (an answer the assistant waits for, approving as edited, rejecting, keeping a session review as knowledge, lessons and rules), notes (knowledge and lessons waiting for a yes, questions kept with their answers, tidying notes that say the same), topics merged with their notes, sub-tasks, skills and instructions, agent tokens, pause and tools off, sessions and activity (masked calls, ending a session), Connect, the overview, the recycle bin (notes deleted once approved, restored with their numbers), phone width |
| `claude.test.mjs` | The AI panel's MCP & plugins page on a home folder of its own: every server and plugin of a project with where each is set, secrets never on the page or in the answer, a stranger refused (no switch, no command run), a plugin switched in the local file with one key added and a copy kept, a user server off for one project in `~/.claude.json` with every other key kept, the team file only when its scope is picked, a change another file would undo refused, Check counting tools and a command Claude Code would not start run only after a yes to exactly what runs, nothing a project in a folder Claude Code does not trust defines run or reached (with or without a yes, a shell profile's variable never sent), a project's URL asked about once as written with the variables it fills, a folder given by a link or `..` kept as its real path, descriptions kept across a reload, a broken file named and never written, a phone's width |
| `mcp-restart.test.mjs` | An assistant's connection outlives a restart of Conduit: the same session carries on, and what it asked is still its own; one whose client never came back is ended by the next Claude Code session in its folder (the hooks' `/api/ai/event`), which is told where it stopped; a compact, a clear and an exit are noted once on the task; a hook touches only its own token's sessions and none the user paused; **Connect** for Claude Code (on a home folder of its own) writes the whole entry with Conduit's own program as its headers helper and its three hooks, and the hook lands on its own Claude Code's session among two in one folder |
| `clients.test.mjs` | The Connect page's one-click setup on a home folder of its own (never the real client settings): each client (Claude Code, Codex, Cursor, Claude Desktop, Antigravity) connected from the page, twice the same as once, the owner's settings and a security tool's Codex hooks kept byte for byte, a changed setup named and put right, a broken file refused with nothing written, Remove back to the owner's bytes; the capability table and start hint per client; a rules file shown first, added once, removed alone; light, dark, phone (`CONDUIT_SHOTS`). Then each installed CLI sees its server, no login and no model request: `claude mcp list`, `codex mcp list` and Codex's app server (tools, and Conduit's hooks trusted), `cursor-agent mcp list-tools`, and Claude Desktop's entry run as a stdio server (each skipped when not installed; the page's Codex part needs `codex` installed) |
| `guide.test.mjs` | The guide the assistant reads (`conduit_guide`) has every panel, and names each field as the window shows it, found there by `flag_fields` the way the assistant marks one |
| `http.test.mjs` | The HTTP panel against a local echo server: one Authorization, any method, redirects, cURL import, no file content kept; a gzip answer decoded, a text body as text/plain, tabs named by path and asking before an unsent one closes, deletes and Clear history on a second click, saving over another request asked first, History small (a 5 MB body cut and not sent cut) and restored as shown, variables previewed masked and copied filled in, the response shown after Send on a phone |
| `grpc.test.mjs` | The gRPC panel against a real server (`CONDUIT_E2E_GRPC`): server streams from a .proto, History restored whole, saved calls with their auth, the assistant's prepared calls; a stream read message by message, metadata chips and bad lines, echoed credential metadata masked in History, Delete on a second click |
| `ws.test.mjs` | WS/SSE against a local server: variables, Auth, binary, keepalive, Socket.IO, SSE with POST and Last-Event-ID, prepared connections; Connect in the bar, Delete on a second click, a saved connection opened from ⌘K |
| `diag.test.mjs` | Diag: certificates near or past their end, TCP, put back, health boards (saved, deleted on a second click, `{{variables}}`, skipped lines named, Stop polling), an internationalised host checked by its ASCII name |
| `utils.test.mjs` | Utils: a Random size out of range said beside the field without taking the panel down; ⌘K opens a tool |
| `store-and-settings.test.mjs` | Broken saved data is kept aside, never overwritten, and a page without the session key gets nothing; Settings move the data folder and the ports safely, refusing a bad port or a relative folder as it is typed, and a folder others can write in or one holding Conduit's files unless told to use them; Reset data asks for the word, stops what runs and leaves the store empty; a backup of the AI panel restored from Settings with no restart, and Conduit killed at any moment of a restore leaves the old data or the new, whole |
| `layout.test.mjs` | Every panel fits from a phone to a wide screen, the top bar and every tab reachable (a phone's one Panel menu), no control nested inside a tab; no AI page scrolls sideways with a task whose title, next step and tags are long (the title two lines in the list, the next step one line cut with an ellipsis, the whole title when open) |
| `streams.test.mjs` | More than eight streams open at once across panels (followed logs, a command's output, the webhook feed, the assistant's events), all on the window's one `/api/streams` WebSocket and none over HTTP, while a DB query, a store save and an "AI can read" box still answer at once |
| `sources.test.mjs`, `ask.test.mjs` | Files, folders and web pages read, found and shown; a question answered from them, each sentence checked against its source |
| `code.test.mjs` | The code map: folders added and left out, definitions found by words, what uses them |
| `evolve.test.mjs` | A skill's tests, a better text offered and taken, going back, no worse one ever offered (a stand-in for the AI) |
| `draw.test.mjs` | A page its own program draws is read as a browser shows it, and that program reaches nothing on this Mac |
| `media.test.mjs` | Pictures and videos against a stand-in maker: the price before, the month's limit, nothing sent twice, the key never shown |
| `load.test.mjs` | Load tests of a service written there: counts equal to what it saw, a rate kept, the stops, the ceilings, whose address it is, no credential kept |
| `safety.test.mjs` | Safety checks on a site and a folder with planted weak spots, and on clean ones where nothing may be found |
| `services.test.mjs` | Against real databases and brokers, each only when named below |
| `brokers.test.mjs` | The Kafka and Pulsar panels against real brokers (named below): reading with no group leaves none behind, Start at an offset or a time, a topic created after connecting, a tombstone, binary values and a header twice, consumer groups and their lag measured without joining, a partitioned Pulsar topic listed, peeked and measured once, a stream's settings sent by ticket (never in its URL), a peek of fewer messages than asked with their properties, a refused port said at once, and in the panels a second click before publishing to production, a masked token, one filter (and "No records match"), a fresh feed per Connect, header and property lines flagged, a long value opened whole; every topic and group a run creates, and only those (never the `conduit-…` groups of an installed Conduit on the same broker), is deleted at the end, each step even when one before it fails, a group still closing asked again and a topic that cannot go reported (`lib/brokers.mjs`) |
| `mongo-script.test.mjs` | mongosh scripts in DB against a real MongoDB: each write asked about with its command, what it matches and the ids it holds; a yes to every one of a kind kept to that kind and collection; nothing written after a stop, whatever the script catches; a late answer ignored; types kept, more than one batch read, a server error given to the script; the same in the window |
| `redis-lua.test.mjs` | Redis → Lua: replies counted over many runs, keys before and after, a read-only run refused its write, no overflow at three widths; a script that hangs the server stopped (on a `redis-server` it starts itself) |
| `flow.test.mjs` | Checks, Send many, Flow, Preview changes, Why slow: a claim that can be raced found by sending it 25 times, and lost answers never called a pass; a burst that follows no redirect; saved requests run in order, the token passed on and never shown or kept, the run stopped where one fails; a DB step refused its write; a change tried on Postgres and MySQL and the rows found unchanged, and one refused when a trigger would outlive the rollback; no overflow at four widths |
| `data-panels.test.mjs` | The Webhook, DB and Redis panels as the user works them: a call answered by the saved response, its headers, delay and rules, kept across a restart; previews and the whole body, Send to HTTP (real values, the address it arrived at), the capture URL as shown, a gzip body and a Chinese path decoded, a long query kept to its card, the assistant's `webhook_read` and look-back; NULL shown apart, quoted table names, columns, a script, Cancel stopping the query on the server, a query the user ran in place of the assistant's; MongoDB `$out` and `$merge` saying what they wrote, projection and skip; a MySQL script showing its last statement, a typo asked about as unknown, the query timeout, a query saved, opened (never run, never on another connection unsaid), renamed, replaced and deleted, a wide result scrolling sideways on a phone, a CSV Excel reads as UTF-8, what a reload does not keep; a ClickHouse write counted; a driver's own example and a masked URL that keeps what is typed; a Redis string edited with its TTL kept, a module type and a panel that fails to draw, Commands that block cancelled, SUBSCRIBE refused, a huge reply cut, Pub/Sub without the URL in the stream address, the assistant's GETRANGE and MGET bounded (database and Redis parts only when named below) |

## If a security test fails

A protection broke. **Do not loosen the test to make it pass.** Find what changed and put the
protection back. If the design really changed, write in [`docs/SECURITY.md`](../docs/SECURITY.md)
what protects now, and replace the test with one that checks that. Each test says, in its name and
its comments, the attack it stands for.

When you add a way in (a route, a tool, a panel that shows what others send), add its attack here:
the request without the session key, the request from another site, the hostile value, the
payload a caller could send.

A test must fail when its protection is taken away. Before trusting a new one, remove the
protection it stands for, rebuild (`pnpm e2e:build`), and watch it fail. Assert on what the attack
would get (the data, the marker file, the secret), not only on a status code: a page or another
error can answer with the same code.

Seed the store before opening a page: an open page saves its own copy over the store when it
leaves (`seed()` in `lib/conduit.mjs`).

## Fuzzing

`src-tauri/fuzz/` feeds millions of generated inputs to what reads other people's text: a
`/metrics` body or a command's table (`metrics_text`), a settings file in every format
(`config_text`), a DB query and the read-only check (`sql_read_only`: anything with no quotes,
comments or brackets before `; DELETE FROM t` must be refused), a registered command's text
(`command_text`), what is masked before the assistant sees it and log lines split (`secrets_text`: a
`password=` line after anything must come out masked), and what a database server sends back (`db_replies`:
Postgres binary values, a ClickHouse body, a connection string, Redis arguments).

```bash
cargo install cargo-fuzz          # once; needs the nightly toolchain (rustup toolchain install nightly)
cd src-tauri/fuzz
cargo +nightly fuzz build --sanitizer none --fuzz-dir .
./target/aarch64-apple-darwin/release/sql_read_only corpus/sql_read_only -max_total_time=600 -timeout=5 -rss_limit_mb=2048
```

A crash is written to `artifacts/`; run the target on that file (`RUST_BACKTRACE=1`) to see
where. Fix it with a unit test that reproduces it (the `fuzz_found` tests in `data/db.rs` and
`ai/mask.rs` started that way). The targets reach private functions through each module's `fuzz`
module, which only a `cargo fuzz` build (`--cfg fuzzing`) has.

## Load tests

`pnpm load` (after `pnpm e2e:build`; `pnpm load logs` for one) puts Conduit under a busy
service's volume and prints, every 10 s, how long the window's main thread was blocked (a timer
set every 50 ms firing late; headless Chromium reports no long tasks), its longest frame gap, its
JS heap, the browser's memory (typed arrays are outside the JS heap) and the server's: two log files written at 10 000 and
5 000 lines a second for 90 s, and a metrics endpoint with 20 000 series scraped every second for
3 min (`pnpm load metrics 480` for 8). They measure rather than pass or fail; compare a change's
numbers with the last ones (2026-12-08, Apple Silicon):

| Scenario | Main thread blocked at worst | Frame gap | Memory |
|---|---|---|---|
| Logs, 15 000 lines/s into the merged timeline, 90 s | 28 ms | 18 ms | JS heap 66–147 MB, no climb; server 26–30 MB |
| Metrics, 20 000 series every second, 8 min | 16 ms | 18 ms | browser 573–768 MB, no climb; server 70 MB; one scrape a second |


## Real services

`services.test.mjs` runs a part only when its variable is set; use throwaway services, since the
tests create and drop data (named `e2e_<pid>`). A part that does not run is reported as
`SKIP NOT VERIFIED: …`: the databases' own guards (the read-only transaction, MySQL's one
statement, Redis's bounds against real data) are then unproven, and a green run proves only
Conduit's own early checks. Run with the services before a release.

| Variable | With the sandbox (`sandbox/docker-compose.yml`) |
|---|---|
| `CONDUIT_E2E_POSTGRES` | `postgres://conduit:conduit@127.0.0.1:5433/conduit` |
| `CONDUIT_E2E_MYSQL` | `mysql://root:conduit@127.0.0.1:3307/conduit` |
| `CONDUIT_E2E_CLICKHOUSE` | `http://default@127.0.0.1:8125/default` (`data-panels.test.mjs` only) |
| `CONDUIT_E2E_MONGO` | `mongodb://127.0.0.1:27020/test?directConnection=true` |
| `CONDUIT_E2E_REDIS` | `redis://127.0.0.1:6381` |
| `CONDUIT_E2E_KAFKA` | `127.0.0.1:9094` |
| `CONDUIT_E2E_PULSAR` | `pulsar://127.0.0.1:6650` |
| `CONDUIT_E2E_GRPC` | `127.0.0.1:9000` (a `moul/grpcbin` server, plaintext; `grpc.test.mjs` and `xss.test.mjs`) |
| `CONDUIT_E2E_K8S` | a kubeconfig whose `default` context reaches a cluster where the test may create and delete a namespace: `sandbox/k3s/kubeconfig.yaml` (`deploy.test.mjs` only) |

`sandbox/docker-compose.yml` starts all of them (`docker compose -f sandbox/docker-compose.yml up -d`;
`down` after). Besides `services.test.mjs`, `data-panels.test.mjs`, `brokers.test.mjs` and
`xss.test.mjs` use the database and broker variables, and `streams.test.mjs` the Postgres one.
Three Rust tests need them too: two prove that records and messages a producer compressed (every
codec each client offers: gzip, Snappy, LZ4, zstd; LZ4, ZLIB, ZSTD, Snappy) are read, one that a
MySQL script shows its last statement. `cargo test --lib` lists them as ignored; with
`CONDUIT_E2E_KAFKA`, `CONDUIT_E2E_PULSAR` and `CONDUIT_E2E_MYSQL` set, `cargo test --lib -- --ignored`
runs them. Three more ignored ones measure rather than test, each on what its variables name (the
comment above it says which), and do nothing without them: how files are read, how code is found,
and what the safety check says of a folder.

`CONDUIT_SHOTS=<folder>` makes the tests that take screenshots save their screenshots
(light, dark, phone) there, to look at by eye.
