# End-to-end and attack tests

These run the real backend (the development server, on free ports, with a temporary data folder)
and a real browser, and act as each kind of caller: the person in Conduit's window, a stranger (a
script, another web page, a tunnel), and the AI assistant over MCP. They never touch your real data
or the installed app.

```bash
pnpm e2e                 # build the UI and the server, then run every test
node --test --test-concurrency=1 e2e/security.test.mjs   # one file, after a build
```

Needs Node 20 or newer, and Playwright's Chromium (`npx playwright-core install chromium` once, if
it is not installed already).

`pnpm hooks` (once per clone) makes every `git push` run the unit tests and these first
(`.githooks/pre-push`); a failure stops the push.

## What each file holds

| File | What it proves |
|---|---|
| `security.test.mjs` | **Attacks.** Forged hosts (DNS rebinding), other web sites, tunnels, missing or forged session keys, path tricks, the webhook port used as a way in, the MCP token, the assistant reading or running what it was not given, writes dressed as reads (SQL, MongoDB, Redis), secrets leaking to the assistant, shell injection through command parameters, processes left behind, and HTML injected into the window |
| `xss.test.mjs` | **Attacks.** What a server, broker, database, Redis, gRPC reply or stream sends (bodies, headers, keys, column and table names, JSON with `__proto__`) is shown as text in every panel, never run, and never pollutes `Object.prototype`; the service parts run only when named below, gRPC with `CONDUIT_E2E_GRPC` |
| `commands.test.mjs` | The Commands panel: run, save, mark for the assistant, stream, stop |
| `keychain.test.mjs` | Secrets leave the data file for the keychain wherever they are saved, come back exactly, a locked one is never sent, a deleted one leaves the keychain, and the window keeps none on disk |
| `logs.test.mjs` | The Logs panel: a file followed through truncation and rotation (each notice a row of its own), a command's output, filters and levels, one timeline from several sources, Restart without showing lines twice, an SLS custom window and a pod's Since checked before opening, FIFOs that would hang the reader, and the assistant reading a marked source |
| `config.test.mjs` | The Config panel: files and command output compared key by key and line by line, secrets masked, files built to exhaust the reader refused, and the assistant reading marked sources without their secrets |
| `metrics.test.mjs` | The Metrics panel against an endpoint and a Prometheus API it serves itself: rates, quantiles, a line that turns a chart red, PromQL, a command's table, and the assistant reading and watching |
| `aiflags.test.mjs` | Fields the assistant asks the user to fill: marked in any panel, noted inside the field (never over its label, hidden under a menu) and listed above, kept across a reload, gone when typed in; a mark stays in the request tab it was made in and the list goes there; a row is named by its name only; a header line's mark goes once that line is changed; a prepared request asks before sending, again in each tab; the list on a phone |
| `deploy.test.mjs` | The Deploy panel. Pipelines against a GitHub, a GitLab and a Jenkins it serves itself: a workflow started with its inputs only after the confirmation and followed to its end, its log read from storage elsewhere without the token, a cancel the user declines, a GitLab log that grows, Jenkins' crumb and queue, the assistant reading and preparing. Kubernetes on a real cluster (`CONDUIT_E2E_K8S`): a rollout followed live, one whose pods crash called out with its log before the restart, restart, scale and roll back only through the confirmation, a production context in red, the assistant reading pod logs, waiting and preparing |
| `ai.test.mjs` | The assistant prepares a request, the person sends it, the assistant reads the response with secrets masked |
| `aipanel.test.mjs` | The AI panel: tasks both sides edit (locks, proposals, history, search), the inbox (an answer the assistant waits for, approving as edited, rejecting, keeping a session review), memory (secrets refused, session memory gone with its session), agent tokens, pause and tools off, sessions and activity (masked calls, ending a session), Connect, the overview, phone width |
| `store-and-settings.test.mjs` | Broken saved data is kept aside, never overwritten; Settings move the data folder and the ports safely |
| `layout.test.mjs` | Every panel fits from a phone to a wide screen |
| `services.test.mjs` | Against real databases and brokers, each only when named below |
| `brokers.test.mjs` | The Kafka and Pulsar panels against real brokers (named below): reading with no group leaves none behind, Start at an offset or a time, a topic created after connecting, a tombstone, binary values and a header twice, consumer groups and their lag measured without joining, a partitioned Pulsar topic listed, peeked and measured once, a stream's settings sent by ticket (never in its URL), and in the panels a second click before publishing to production, a masked token and one filter |
| `data-panels.test.mjs` | The Webhook, DB and Redis panels as the user works them: a call answered by the saved response, its headers, delay and rules, kept across a restart; previews and the whole body, Send to HTTP, the assistant's `webhook_read` and look-back; NULL shown apart, quoted table names, columns, a script, Cancel stopping the query on the server, a query the user ran in place of the assistant's; MongoDB `$out`, projection and skip; a Redis string edited with its TTL kept, a module type and a panel that fails to draw, Commands that block cancelled, SUBSCRIBE refused, a huge reply cut, Pub/Sub without the URL in the stream address, the assistant's GETRANGE and MGET bounded (database and Redis parts only when named below) |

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
(`command_text`), what is masked before the assistant sees it (`secrets_text`: a `password=` line
after anything must come out masked), and what a database server sends back (`db_replies`:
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
| `CONDUIT_E2E_MONGO` | `mongodb://127.0.0.1:27020/test?directConnection=true` |
| `CONDUIT_E2E_REDIS` | `redis://127.0.0.1:6381` |
| `CONDUIT_E2E_KAFKA` | `127.0.0.1:9094` |
| `CONDUIT_E2E_PULSAR` | `pulsar://127.0.0.1:6650` |
| `CONDUIT_E2E_GRPC` | `127.0.0.1:9000` (a `moul/grpcbin` server, plaintext; `xss.test.mjs` only) |
| `CONDUIT_E2E_K8S` | a kubeconfig whose `default` context reaches a cluster where the test may create and delete a namespace: `sandbox/k3s/kubeconfig.yaml` (`deploy.test.mjs` only) |

`sandbox/docker-compose.yml` starts all of them. Two Rust tests need the brokers too: they prove
that records and messages a producer compressed (every codec each client offers: gzip, Snappy,
LZ4, zstd; LZ4, ZLIB, ZSTD, Snappy) are read. `cargo test --lib` lists them as ignored; with
`CONDUIT_E2E_KAFKA` and `CONDUIT_E2E_PULSAR` set, `cargo test --lib -- --ignored` runs them.
