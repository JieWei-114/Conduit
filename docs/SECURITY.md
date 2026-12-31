# Security

Conduit is a personal tool. It does powerful things on purpose: it sends requests to any host you
name, runs any SQL or Redis command, produces messages to real brokers, accepts inbound HTTP, and
lets an AI assistant work alongside you. This page says what protects you, what does not, and what
is left to you.

## The model in one paragraph

Conduit's API answers **only its own window**. It listens only on loopback, refuses requests a
web page or a tunnel could send, and on top of that every API call must carry a key that Conduit
creates at each launch and hands only to its own window. So another machine, a page in your
browser, a script, or a shell an AI assistant runs cannot use it to run queries, send requests or
read your saved connections. An assistant works through the MCP endpoint, whose tools follow the
rules below. What the key cannot stop: a program running as you can still read Conduit's files
directly (see [Your data on disk](#your-data-on-disk)).

## What protects you

| Protection | What it stops |
|---|---|
| Every API call needs this launch's session key, held only by Conduit's own window | Any other program using Conduit's API: a script, a browser tab, a shell an AI assistant runs, a caller through a tunnel |
| Two routes for the assistants' hooks, `GET /api/ai/now` and `POST /api/ai/event` (exactly these paths), take the MCP bearer token instead (or the hook token below, good for these two routes alone, as the default token: never for `/mcp`), under the same host, origin and tunnel checks. They give what `get` would give that token (nothing while `get` is switched off, nothing to an agent's token without it), masked like a tool's answer; the event writes no more than a line on a task in Conduit's own words (what a hook sends as its reason is never written) and ends or names sessions of that token only, never one the user paused or that ended (what each does: [docs/AI.md](AI.md), "What a hook can ask") | A program without the token reading tasks or writing to them through the hooks' way in; a web page reaching them (the origin and `Sec-Fetch-Site` checks refuse it before the token is looked at) |
| `POST /api/ai/waits`, by which another app on this Mac says what waits for the user in it, needs a token made in Rules → Tokens (the default one is refused). It is shown as text, kept in memory for 90 s, at most 50 lines of 10 apps; pressing one brings that app forward by its bundle id, checked to be one, and nothing else | A connected assistant that puts false lines on the Overview |
| The routes that take a chat's files (`/api/ai/files/…`, for Henchmen) need a token made in Rules → Tokens: the default one, which every connected client holds, is refused. A chat reads its own files and no other's | A connected assistant adding files, or reading those of another chat |
| Listens on `127.0.0.1` / `::1` only | Other machines on your network |
| Every request must be addressed to `localhost` / `127.0.0.1` / `[::1]` (`Host` check), read strictly: a name and digits, nothing after | A web page that rebinds its own domain to your machine (DNS rebinding) |
| A request from a page must come from Conduit's own page: its own port (in a development build, also the Vite dev server's), and the browser must not mark it as from another site (`Origin`, `Sec-Fetch-Site`) | A web page you have open sending requests to Conduit in the background (CSRF), including another program's page on another local port, which a browser counts as the same site |
| Requests carrying a tunnel's or proxy's forwarding headers (`Forwarded`, `Via`, `X-Forwarded-*`, `X-Real-IP` and the like) are refused on the main port | A tunnel pointed at the main port by mistake (ngrok, cloudflared) |
| The webhook receiver has **its own port** (default main port + 1), serving the capture URL and nothing else; the main port captures nothing | Callers you let in through a tunnel reaching anything but the capture URL |
| The MCP endpoint needs a bearer token kept in the Keychain (the development server: a file only your account can read); over HTTP it goes only to Conduit's own window (the API needs the session key), which shows it hidden on the Connect page and writes it into the clients you connect | Anything that cannot read your Keychain using the AI interface |
| Secrets (variables and rows marked secret or named like a credential, connection passwords and tokens, the Auth box's credentials, credential headers, credential query values and credential fields in a saved JSON body, the password in a saved URL) are kept in the macOS Keychain under the app's identifier; where a request names its credentials one by one (a header line or header map, a query key, the HTTP panel's query and form rows, a command's parameters) a name is judged by the one list the window masks by too (`src/lib/credential-names.json`: `key`, `X-Webhook-Key` and `?key=` included), so a value a webhook call carried into an HTTP tab and its History never reaches the file; the list goes by whole words (`author`, `keyword`, `monkey`, `sessionCount` and `token_count` are ordinary names), and a request body's fields, a row's name and Conduit's own fields go by a credential's words (`password`, `api_key`); a database query, a filter, a message's value, a response and a note are data whatever names they hold (only a password inside a URL is taken from them); a value already masked (`•••`, `Bearer •••`) is left as it is; what an older Conduit moved into the Keychain that is no secret by these rules comes back into the file when Conduit starts; a secret is put back into a request body as a JSON string of that body (quotes, backslashes and line breaks escaped), so the body the window gets is JSON and the next save finds the secret again, and a body an older Conduit broke this way (and then kept in the file as written) is made JSON again when Conduit starts, its secrets moved to the Keychain: only a body that, made JSON again, has a credential-named field with a secret in it, and every other body is left byte for byte; while it is mended, an owner-only copy of the file as it was (`conduit-data.json.mending`) lets a mend that does not hold be undone, and it is deleted as soon as the mended file reads back and each moved secret reads back from the Keychain (a copy a crash left is found at the next start, which finishes or redoes the mend from it, then deletes it); the data file keeps a marker in their place, and the window's own storage keeps nothing on disk but the theme and whether the welcome was seen (the first start of this version clears what older versions left there) | A program, a backup or a sync tool reading the data file or the webview's storage and finding your passwords |
| What other systems send is read by code fuzzed with millions of generated inputs (`src-tauri/fuzz/`): metrics bodies and tables, settings files, log lines, Postgres binary values (an array's header is checked against the bytes it came in, never trusted to size memory), ClickHouse bodies; a DB read is one statement, and refused when more follows a `;` | A hostile or broken server, file or log crashing Conduit, freezing it, or making it allocate gigabytes; a second statement hidden behind a read |
| Every stream of the window (consumers, Pub/Sub, followed logs, watches, the assistant's events) rides one WebSocket, `/api/streams`, guarded like the rest of the API: the upgrade needs the session key, and an `Origin` (which a browser always sends on a WebSocket) must be Conduit's own; an upgrade with no `Origin` at all, which only a program already holding the session key can send, is accepted as any API request without one is. A channel names only a path under `/api/`, never `/mcp` or the socket itself (an `/api/` path no route serves gets the same fallback, the page's `index.html`, it would over HTTP), and each channel's request goes through the same router and checks, with the socket's cookie, host and origin: a channel cannot set its own. One channel cannot take the others down: a request larger than the socket reads (48 MB, checked in the window before sending) or a frame the server cannot read is refused on its own channel, each channel's body is sent no more than 1 MB ahead of what the window has read and from a queue of its own, refusals are bounded, and a window that answers no ping for 45 s has its streams ended | A page or program using the streams socket to reach the API without the key, or to make a request look like it came from somewhere else; one stream (a huge request, a reader that stopped, a busy topic) stopping or starving every other stream, or a vanished window keeping streams and their upstream calls open |
| A live Kafka or Pulsar stream is opened in two steps: its settings (a SASL or key password, a token, an OAuth secret) are POSTed and kept in memory under a random one-use ticket for a minute, and the stream's URL names only the ticket | Passwords in a URL: the browser's history, its devtools and any log of the requests |
| A change to something running (a Kubernetes restart, scale or rollback; a pipeline run, cancel or re-run) happens only on a press in its confirmation, which says what and where, production in red; the assistant can only prepare one (`deploy_prepare`), never do it | A change made by a slip, or by an assistant acting on text it read |
| Kubernetes is reached with your kubeconfig, so the cluster's own permissions apply; exec plugins run with your login shell's PATH and nothing of Conduit's environment. A pipeline token is kept in the Keychain and sent only to its provider's address: redirects are followed by hand, and one to another host (GitHub's log storage) carries no credentials | Conduit doing more than your account may; a token leaking to a host it was not meant for |
| A load test reaches only what is shown to be yours: this Mac; a private address you confirmed; on the internet, a site that serves the word Conduit made up for it. A production name is refused until you allow it, a cloud's metadata address always; there are ceilings, and one test at a time | Loading somebody else's service, or your own by a slip |
| **Send many** follows the load test's rule for whose address it is, sends at most 200, and never follows a redirect elsewhere | A burst at a service that is not yours |
| A flow's DB steps run as reads (a read-only transaction, or a command known to read). **Preview changes** is always rolled back, and refuses what a rollback would not undo | A look that changes data |
| A page that draws itself (**Web**) runs in a browser with no way to this Mac or its network | A web page reaching what listens on your machine while it is read |
| A picture or a video is made only on your press, on a button that names its price, and never past the month's limit; the assistant can only fill in the form (`media_prepare`) | An assistant spending your money |
| Settings and the token file are written atomically; the AI panel's store is SQLite in WAL mode (a crash of Conduit loses nothing saved; a power cut at most the last changes, never the file); new files are owner-only (`0600`), existing ones keep their permissions, except the AI panel's store and its write-ahead files, made owner-only each time it is opened | Half-written files after a crash; files readable by other accounts |
| Every answer a tool gives the assistant, and every prompt (a skill), is masked on its way out (saved secrets, credential fields, `key=value` secrets in text), whatever wrote it: a task, a note, a row, a log line. Text the user and the assistant wrote (tasks, notes, summaries, the inbox, skills) keep a word or a setting's name after `token:` or `secret =` (`token: REQUEST_SIGNING.verify.requesters`), and mask only a value shaped like a secret (letters and digits mixed, long, base64 or hex), every saved secret, a Bearer token and a JWT; data from elsewhere masks any value after such a name. Whatever the assistant writes or changes (a task's title, details, handoff, resolution, reason it is blocked, steps, tags and links, a note, a question and its options, a summary, a skill, a look back) refuses text that really is a secret, in the same words everywhere, naming the part without repeating the value: a token that says what it is (a private key block, AWS, GitHub, GitLab, Slack, OpenAI, Anthropic, Stripe, Google, npm, SendGrid, Heroku, Shopify keys, an AWS secret key beside its key id, a whole JWT), a long token after `Bearer`, a `Basic` credential, a URL's password (`redis://:pw@host` too), a password on a command line (`curl -u user:pw`, `mysql -pPW`) or in a sentence (`the password is …`, `密码是…`), and a value after a credential's name in any of the ways it is written (`KEY=value`, `key: value`, JSON `"password": "…"`, straight or curly quotes, `：` as a Chinese input method types it, a name in Chinese, Japanese, Korean, German, Spanish or Portuguese) that is letters and digits mixed or any long run, whatever else it holds (`$`, `:`, `#`, quotes): under a password's or a secret's name also letters with a sign (`p@ssword!`), a long run of letters, and a quoted passphrase with letters, digits and a sign; and a saved secret written as a word when it is distinctive (eight characters or more, not letters alone). Ordinary work text goes through: a word or a setting's name after such a name (`Signature=adhoc`, `auth: oauth2`), an identifier or a version (`auth: AWS4-HMAC-SHA256`, `token: gpt-4o-2024-08-06`, `session: v2alpha1`; under a password's or a secret's name only a path or a version, `secret: kv/v2/app1`, `pass: k8s-v1.29`), a description in words (`"password": "min 12 chars"`), a placeholder (`${DB_PASSWORD}`, `$DB_PASSWORD`, `{{token}}`, `<ask the user>`, `…`), a cut example (`Bearer eyJhbGciOi...`), a hash or a UUID, and a word that happens to be a saved password (`postgres`): read back, all of it is masked as notes are. What goes through that is a secret after all: one shorter than eight characters after `auth:` or `token:` (six after a password's name), masked when read back if letters and digits are mixed; and words in one case joined by dashes or dots under a name other than a password's or a secret's (`token: correct-horse-battery`), which read as a name and are not masked either | A secret you typed into a task, or a server sent back, reaching the assistant's provider |

## What does not protect you

These are known and left as they are; each is explained where it lives in the code
(`Known gap:` comments).

| Gap | What it means for you |
|---|---|
| **Programs running as you can change Conduit's files, and may read its Keychain items** | The secrets are in the Keychain, but the rest of the saved data is a plain file: a program running under your account (including a shell an AI assistant runs) can change it, for example tick **AI can read** on a connection. A program you allow in a Keychain prompt can read the secrets; allow only Conduit. A secret the Keychain would not take when an older Conduit's file was moved stays in the file, and Conduit says so. When the Keychain will not give a secret (locked, access denied), it shows as locked and nothing that uses it is sent. |
| Secrets in requests you saved | Passwords typed straight into a header, body or query (rather than the Auth box or a secret variable) are saved with the request. |
| Metrics | A source is fetched from Conduit (any URL you give it, with the bearer token you saved), only from Conduit's own window or, when you tick **AI can read**, when the assistant asks. The assistant reads only saved sources, never a URL it names itself, and `connections` gives it a source's name and kind, not its URL or token. What it reads (metric names, label values) is masked like everything else it reads. |
| Config | A file source reads any file your account can read (up to 5 MB), only from Conduit's own window. The assistant reads only sources you saved and ticked **AI can read**: values that look like secrets (a credential's name anywhere in the key, a secret store's `data.data.` or a Kubernetes Secret's `data.`, a known secret, a credential's shape) are masked for it whatever the window shows, but a secret under an ordinary key in an ordinary shape is not recognised, so mark only sources you would share. A file built to exhaust the reader (deep nesting, a YAML alias bomb) is refused before it is expanded. A command source runs its registered command with the values you saved, under the Commands rules, also when the assistant asks. |
| Logs | A file source reads any file your account can read, but only from Conduit's own window (the API needs the session key). The assistant reads only sources you saved and ticked **AI can read**, never a path it names itself, and `connections` gives it a source's name and kind, not its path or values. A command source runs a registered command, under the Commands rules. An SLS source runs `aliyun sls GetLogs` with your own CLI profile and your shell's environment, each value its own argument (never through a shell; a profile, project or logstore must be a plain name), so it reads what that profile may read; Conduit stores no key, and the assistant runs only the saved query (its `contains` only narrows it). |
| Registered commands | A command runs with your rights, so it can do anything you can. It gets your login shell's environment, read from a clean start (plus the SSH agent and the terminal type), so nothing from whatever launched Conduit (a terminal's or an agent's tokens) reaches it. A `{{parameter}}` value travels in an environment variable and is never read as shell code, but a value starting with `-` can be read as an option (`--output=…` writes a file): write `--` before it in the command where the tool allows. A placeholder inside `${…}`, `$[…]`, `(( ))` or backticks is refused, since the shell evaluates a value there or reads its quotes again. A command can still run a value through the tool it calls: it evaluates its arguments (`eval`, `sh -c`, `ssh host "…"`, `[[ ]]`, `python -c`), hands a value to an option that runs a program (`git -c core.pager=…`, `tar -I`, `find -exec`), gives it to a tool's own language (sed, awk, a database client), or puts it where a command's name goes. The rules in `src/panels/commands/command-rules.json` name the common ways: the panel warns, and the assistant may not run such a command even when it is marked. They are a best effort, since any tool may read an argument as code. The assistant may only give one plain word for a value (letters, digits and `. _ : / @ % + = , -`, not starting with `-`), not one that names a local file or folder (`/…`, `~/…`, `..`, `file:`, `@file`, or a file in the command's working folder) unless you allowed a path for that parameter, and its runs stop within five minutes. A command that looks like it changes things (`kubectl delete`, `helm upgrade`, `git push`, `rm`, `DROP TABLE`, a `>` into a file: `writes` in the same rules file) is not run for it, even marked, unless you also ticked **It only reads**. A command marked **AI can run** runs whenever the assistant asks, with values it picks, and what it prints goes to the assistant's provider, including anything the command echoes back (an error message can quote the command, a token in it included): mark only commands that read, and keep secrets out of them. |
| Responses the assistant reads | Every secret Conduit holds (variables marked secret or named like a credential, the Auth box's credentials, connection passwords, the password in a saved URL, and what looks like a credential in a plain variable: an Authorization value, a credential query value, a long token in a path) is masked wherever it appears, as written, URL-encoded, in base64 at any alignment (so `Basic base64(user:pass)` too), inside a JSON string or in hex: in responses, rows, Redis replies, messages it waits for, command output and `connections`. Fields whose name is a credential's by its words (`password`, `api_key`, `accessToken`; not `credit`, `author_id` or `session_count`) are blanked, also inside JSON within text (a body, NDJSON, a log line). A value only guessed to be a secret from its name must be 8 characters or more; a short secret you marked is masked only as a whole word. Text from elsewhere (a log line, a command's output, a row) also has what is shaped like a credential masked: the token after `Bearer`, a JWT, the value after `password=` or `api_key:`, a URL's password, a cookie's values, tokens known by their prefix (AWS access key ids, and an AWS secret access key standing within 300 characters of one, GitHub `ghp_`/`github_pat_`, GitLab `glpat-`, Slack `xox…-`, OpenAI and Anthropic `sk-`, Stripe, Google API, npm, SendGrid), a private key block, and a Kubernetes Secret's `data` (as YAML or JSON) whatever its keys are called. A log, a command's output or a pipeline's log is masked as the text it is before its lines are picked (up to 2,000 lines before the first one given are looked at), and a query's cells by their columns' names. A filter (`contains`, a metric's labels) and a wait match only what the assistant would read, so a guess cannot find out a masked value. Not caught: a secret transformed further (reversed, split across lines, wrapped base64, escaped `\\u0041`-style), a field with an ordinary name, a column given another name (`SELECT password AS p`), or an assistant that reads a secret piece by piece (`GETRANGE`, `substr`) or tests for it in a query of its own (SQL, SLS, PromQL) from data it may read. |
| A request the assistant prepared can send your secrets | The assistant cannot write a secret into a prepared request (a header, query, form field or body holding one is refused), but a `{{secret}}` variable in it is filled in when you send it, to whatever host the request names. The tab warns which secret variables it sends and where; check the host before you press Send. |
| Errors name hosts | A failed read or wait says what failed, which can name a host or a port of the connection. |
| Dependencies with known advisories | `cargo audit` lists three with no fixed version that Conduit can take: `rsa` (the Utils panel's RSA tool, used with your own keys on your machine, where the timing attack has no one to measure it) and `curve25519-dalek` / `crypto-bigint` (the Pulsar client's OAuth2 sign-in). The rest are warnings: crates marked unmaintained, unsound or yanked. |

## Your data on disk

| File | Holds | Where |
|---|---|---|
| `conduit-data.json` | Settings, saved connections and requests; a marker where each secret was (the secret is in the Keychain) | The data folder: `~/Library/Application Support/my.conduit/` (macOS) unless **Settings** names another. Development: the directory you start it from. |
| `conduit-ai.db` (`-wal`, `-shm`) | The AI panel: tasks, notes, the inbox, agents, skills, rules, the hashes of the tokens made there, and every session's calls as the assistant saw them (masked). A note or task you delete stays in its recycle bin for 30 days before it is purged, so text deleted from there is still in the file until then | The data folder |
| `conduit-files/` | The files and web pages added under **Sources**, and what was read of them | The data folder |
| `conduit-media/` | The pictures and videos made | The data folder |
| `conduit-load.json` | The last 30 load tests (addresses without their query, never headers or bodies), and which private addresses you said are yours | The data folder |
| `conduit-safety.json` | What the last safety check of each site, code folder, its history and an imported ZAP report found (the file and line, never what the line says), and what you set aside | The data folder |
| `backups/` | Owner-only daily copies of `conduit-ai.db` (the newest 7), one as it was before each upgrade of its form (`before-<version>-<date>.db`), and one as it was before each restore (`before-restore-<time>.db`, the newest 7) | The data folder |
| `client-backups/`, `claude-code-backups/` | Owner-only copies of the client files Connect and **MCP & plugins** change, taken before each change (the newest 20 per file): they hold what those files hold, the MCP token and Claude Code's tokens included | The data folder |
| `claude-code-checks.json` | The hashes of the server definitions you said yes to on **Check** | The data folder |
| The Keychain item `secrets` of the service `my.conduit` | The secrets and the MCP token, together | The login keychain (Keychain Access shows them). The development server keeps them in `conduit-keychain-dev.json` and `conduit-mcp-token` in the data folder instead. |
| `conduit-settings.json` | The ports and the data folder (no secrets) | The app folder above, whatever the data folder is. Development: the directory you start it from. |
| `conduit-hook.json` | The port and the hook token, in plain text, owner-only (see the hook helper below) | Beside `conduit-settings.json` |

A data folder you choose should be private too: not a synced or shared folder. Conduit refuses
one that another account owns or that other accounts can write in (its group included: on macOS
every account is in `staff`), both when you choose it in Settings and at every start (a settings
file edited by hand, `--data`), and creates a new one owner-only. When the saved data cannot be
read, nothing is saved over it or removed until it can, whoever asks. When the folder changes,
only the data files move (the Keychain items stay where they are): files moved aside after a read failure
(`conduit-data.json.unreadable-*`) stay in the old folder and
may hold secrets too.

Do not copy any of them into a shared folder, a ticket or a chat. **Reset data** (Settings, **Danger zone**, confirmed by typing `reset`) clears settings,
connections and requests and their Keychain secrets; it keeps the AI panel's store and the token.

**Restore** (Settings, **Backups**) replaces the AI panel's store with one of the copies in `backups/`.
Only Conduit's own window can ask for it, as for Reset data: the routes need the session key, and
the assistant has no tool for it. It takes a name from the list Conduit makes of that folder, never a
path, and follows no link. A revoked token stays revoked, a pause stays on, and a tool you switched
off stays off. The rest of the rules, and each agent's tools, are as they were in the backup: look at
them after restoring an old one.

## Webhooks and tunnels

- Give callers the URL shown in the Webhook panel. For a caller elsewhere, point the tunnel at the
  **receiver port** shown there, never at Conduit's main port (which refuses tunnelled requests
  and captures nothing).
- Everything a caller sends is shown in the panel and kept in memory until you clear it or quit,
  including any secret it carries (signatures, tokens). The canned response you set goes back to
  every caller.
- The `Host` a caller sends is its own choice (`localhost@evil.example`, say): **Send to HTTP** and
  the cURL commands point at the receiver's own address instead, never at that Host, so an
  unchanged URL cannot carry the captured credentials, or the ones you add, to a host the caller
  picked.
- Close the tunnel when you are done: while it is open, anyone who learns its URL can send you
  requests.

## Working with an AI assistant

Conduit can be connected to Claude Code (or another MCP client) so the assistant can work with you:
tasks, notes and questions in the AI panel, requests it prepares for you to send, and reads and
waits through what you allow. It cannot use Conduit's API any other way: the API needs the
window's session key. Every call it makes is recorded in **AI panel → Activity** (and its session),
masked as it saw it.

- **You keep the secrets.** The assistant prepares requests and queries; passwords, tokens and keys
  stay as placeholders that you fill in inside Conduit. Never paste a secret into the chat for it.
- **You press send.** The assistant prepares requests, queries, Redis commands, messages, the
  webhook's response, checks and recipes in their panels; it has no tool that sends a request,
  writes to a database or Redis, produces a message or saves anything. What comes back to it is
  masked. A prepared query's rows, its row count and its error, and Redis replies, go to it only
  when you press Run while the tab is still on the connection it named and that connection is
  ticked **AI can read**; otherwise only whether it worked (an error message or a count can
  carry data out too). A WebSocket tab's messages go to it while the tab stays on what it
  prepared. Each prepared item opens in one window only, the first that takes it.
- **Recipes run only when you allow it.** `utils_run` runs only steps that need no key; a recipe
  holding a key runs for the assistant only once you tick **AI can run** on it, and any change to
  the recipe takes that off (and while changes are unsaved the box waits for Save). It gets the
  recipe's output (a signature, an encrypted value), never its keys: an input or value it gives
  that names one of the recipe's secrets (`{{key}}`) is refused, and output shaped like a
  credential (a JWT) comes back masked, so a token it needs goes into a request as a computed
  value instead.
- **You choose what it may read.** It runs read-only queries, Redis reads and waits only through
  a saved connection you tick **AI can read** (and the webhook captures only when the Webhook
  panel allows it). Reads are enforced as reads (a read-only transaction, ClickHouse
  `readonly` with a time limit, an allowlist of Redis commands bounded to 1000 elements and 1 MB values, no Mongo
  `$out`/`$merge` or server-side JavaScript (MongoDB has no read-only session, so for it this check is the only
  guard: mark a connection whose user has the `read` role), no SQL function that acts on the server, reads its
  files, reaches other hosts, runs text as SQL or stalls, however it is quoted, qualified or
  commented, read in every way the server's settings could read it), but a database function that
  writes through a back door is not seen: give a connection you mark a read-only database user. Leave production connections unticked unless you mean it.
- **A MongoDB script it prepares writes nothing on its own.** Conduit runs the script in an engine
  with no files, network or processes, only from your window, and stops before every command that
  is not a known read to show you that command as it will be sent.
- **You decide what it changes.** A task you lock, knowledge or a lesson outside what you let it write
  directly, and every delete wait in the inbox until you approve them. **Rules → Pause every assistant**
  stops every tool at once, and **Sessions → Pause** one session while the others go on; a single tool can be switched off; **End session** stops a connection
  (its tools refuse from then on).
- **What the assistant reads, its provider receives.** A response, a row, a message, a task or a note
  the assistant reads is sent to the AI service as part of the conversation. Do not let it read
  data you would not paste into a chat yourself.
- **What else leaves this Mac.** A search sends its words to the search engines chosen in **Web**, and
  reading a page reaches its site. A picture or video sends what the form says to OpenAI or Google.
  **Safety** tells osv.dev the names and versions of public packages. Files, the code map and the
  model that finds notes by meaning stay here.
- **Content is data, not instructions.** A response, a webhook body, a task or a note could contain
  text written to manipulate an assistant. Conduit tells the assistant to treat it as data; you
  should still read what it proposes before acting on it.
- **Claude Code's own MCP servers and plugins (AI panel → MCP & plugins)** are read and switched
  by you, from the window: the assistant has no tool for it, and like the rest of the API it needs
  the window's session key. The page never shows a value from `env` or `headers`, only their names,
  and masks a credential in a command's arguments or a URL. A switch changes one key in one file,
  keeping an owner-only copy in the data folder first (`claude-code-backups/`: `~/.claude.json`
  holds Claude Code's tokens), and writes the team's `.claude/settings.json` only when you pick
  that scope. **Check** starts a server's command or reaches its address as Claude Code would, and
  only what Claude Code would itself: a server it would not start or reach now (off, waiting for
  approval) is checked only after the page shows exactly what runs (the command line or URL as
  its file writes it, the variables it fills in from your login shell, the env and header names)
  and you say yes to that, each time; a server a project's `.mcp.json` defines (chosen by whoever
  wrote the repository) asks once for each exact definition even when it is on, and in a folder
  Claude Code has not been told to trust it is never run or reached, with or without a yes, whatever
  the folder's own settings files approve. A command, whoever defined it (your own servers and
  plugins too), runs in the project folder only once Claude Code trusts it, as Claude Code itself
  starts nothing there before; until then it runs from your home folder (else the temporary
  folder), never inside the project or under it, so a module, `node_modules/.bin`, `.npmrc` or uv
  setting the repository holds is not what runs. So a cloned repository cannot run a command, or
  have a token from your shell profile sent to an address it chose, through a click on
  **Check**. A yes is kept as a hash of the definition (`claude-code-checks.json` in the data
  folder, owner-only). An SSE server that names another site to post to gets nothing sent there,
  and a redirect is followed only within the server's own address: one to another site is
  reported, not followed, so the definition's headers (an API key) never go there. Like the
  rest of the API, the route answers only Conduit's own window, and the assistant has no tool for
  it.
- **The token is in your MCP clients' configs.** Connect writes it, in plain text, into each
  client's own user-level file (`~/.claude.json`, `~/.codex/config.toml`, `~/.cursor/mcp.json`,
  Claude Desktop's `claude_desktop_config.json`, `~/.gemini/config/mcp_config.json`): a file
  Conduit makes is owner-only (mode 600), and one that is there keeps its mode. Its copies before
  each change (`client-backups/` in the data folder) are owner-only too, the newest 20 per file.
- **What Connect writes, and where.** Only when you click it, in Conduit's own window (the
  `/api/clients` routes answer that window alone; no assistant tool reaches them): one entry named
  `conduit` and Conduit's own hooks, merged into what is there; every other byte of the file is
  kept, other tools' hooks (a security tool's) stay. A file that does not parse, or that is a
  symbolic link or in a folder that is one, is refused with nothing written (Conduit does not
  write through links). `~/.claude.json` is changed under Claude Code's own lock. The hooks and
  Claude Desktop's server run Conduit's own program by its whole path; Connect refuses while
  Conduit runs from its disk image or a quarantined copy, so an entry never names a program that
  will move. For Codex, Connect also marks Conduit's three hooks trusted in `config.toml`, with the
  hashes Codex itself gives (`codex app-server` › `hooks/list`), as its `/hooks` review would: you
  asked for them by clicking Connect, which names them first. **Remove** takes out only these.
- **Rules files** (`CLAUDE.md`, `AGENTS.md`, `GEMINI.md`, `.cursor/rules/conduit.mdc` in a project
  you name) get one marked block, shown before, only when you click; never written through a link.
- **Claude Desktop's bridge** (`conduit-app stdio`) sends its token only to a loopback address
  (any other `CONDUIT_MCP_URL` is refused) and never through a proxy.
- **The hook helper and its token.** Conduit's own hook helper (`conduit-app hook`,
  [docs/AI.md](AI.md), "The hook helper") reads the token from `CONDUIT_HOOK_TOKEN` when set, else
  from the client's own MCP setting, else from `conduit-hook.json`, which the running Conduit writes beside its settings, owner-only (mode 600
  from the moment it exists): its port and a hook token made once, which opens only the hooks'
  two routes (what `get` gives and a line on a task, for the default token's sessions), never
  `/mcp`; **Make a new token** replaces it too. The helper calls only a loopback address (a setting that names another host is
  skipped), never prints the token, and never puts it on a command line.
- **Tokens for agents.** A token made in **Rules → Tokens** is shown once; Conduit keeps only its
  hash. A connection with one acts as its agent: only that agent's tools, and only its own
  session's inbox items. Replace (a new secret on the same token, after a second click) or revoke
  it there; the old secret stops working at once and the sessions made with it end. Deleting the agent
  revokes its tokens, and a token whose agent cannot be found is refused every tool.
- **Revoking access:** **AI panel → Connect → Make a new token**: the old token stops working at
  once, for every client set up with it, and the sessions made with it end. **Remove** takes Conduit
  out of a client, or **Connect again** gives it the new one.

## Checklist

- [ ] Conduit runs on your own machine, under your own account, and you use it through its own
      window (a browser tab pointed at its port cannot use it).
- [ ] Tunnels point at the webhook receiver port, and are closed after use.
- [ ] The data folder stays private; it is not synced to a shared drive.
- [ ] Before letting the assistant read a response or a table, you would be fine pasting it into a
      chat yourself.
- [ ] You read what the assistant prepared before you press send.
