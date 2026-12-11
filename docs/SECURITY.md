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
| Listens on `127.0.0.1` / `::1` only | Other machines on your network |
| Every request must be addressed to `localhost` / `127.0.0.1` / `[::1]` (`Host` check), read strictly: a name and digits, nothing after | A web page that rebinds its own domain to your machine (DNS rebinding) |
| A request from a page must come from Conduit's own page: its own port (in a development build, also the Vite dev server's), and the browser must not mark it as from another site (`Origin`, `Sec-Fetch-Site`) | A web page you have open sending requests to Conduit in the background (CSRF), including another program's page on another local port, which a browser counts as the same site |
| Requests carrying a tunnel's or proxy's forwarding headers (`Forwarded`, `Via`, `X-Forwarded-*`, `X-Real-IP` and the like) are refused on the main port | A tunnel pointed at the main port by mistake (ngrok, cloudflared) |
| The webhook receiver has **its own port** (default main port + 1), serving the capture URL and nothing else; the main port captures nothing | Callers you let in through a tunnel reaching anything but the capture URL |
| The MCP endpoint needs a bearer token kept in the Keychain (the development server: a file only your account can read); the token is never sent over HTTP | Anything that cannot read your Keychain using the AI interface |
| Secrets (variables and rows marked secret or named like a credential, connection passwords and tokens, the Auth box's credentials, credential headers, credential query values and credential fields in a saved JSON body, the password in a saved URL) are kept in the macOS Keychain under the app's identifier; the data file keeps a marker in their place, and the window's own storage keeps nothing on disk but the theme and whether the welcome was seen (the first start of this version clears what older versions left there) | A program, a backup or a sync tool reading the data file or the webview's storage and finding your passwords |
| What other systems send is read by code fuzzed with millions of generated inputs (`src-tauri/fuzz/`): metrics bodies and tables, settings files, log lines, Postgres binary values (an array's header is checked against the bytes it came in, never trusted to size memory), ClickHouse bodies; a DB read is one statement, and refused when more follows a `;` | A hostile or broken server, file or log crashing Conduit, freezing it, or making it allocate gigabytes; a second statement hidden behind a read |
| A live Kafka or Pulsar stream is opened in two steps: its settings (a SASL or key password, a token, an OAuth secret) are POSTed and kept in memory under a random one-use ticket for a minute, and the stream's URL names only the ticket | Passwords in a URL: the browser's history, its devtools and any log of the requests |
| A change to something running (a Kubernetes restart, scale or rollback; a pipeline run, cancel or re-run) happens only on a press in its confirmation, which says what and where, production in red; the assistant can only prepare one (`deploy_prepare`), never do it | A change made by a slip, or by an assistant acting on text it read |
| Kubernetes is reached with your kubeconfig, so the cluster's own permissions apply; exec plugins run with your login shell's PATH and nothing of Conduit's environment. A pipeline token is kept in the Keychain and sent only to its provider's address: redirects are followed by hand, and one to another host (GitHub's log storage) carries no credentials | Conduit doing more than your account may; a token leaking to a host it was not meant for |
| Settings and the token file are written atomically; the AI panel's store is SQLite in WAL mode (a crash of Conduit loses nothing saved; a power cut at most the last changes, never the file); new files are owner-only (`0600`), existing ones keep their permissions, except the AI panel's store and its write-ahead files, made owner-only each time it is opened | Half-written files after a crash; files readable by other accounts |
| Every answer a tool gives the assistant, and every prompt (a skill), is masked on its way out (saved secrets, credential fields, `key=value` secrets in text), whatever wrote it: a task, a memory, a row, a log line. Notes the user and the assistant wrote (tasks, memory, summaries, the inbox, skills) keep a word or a setting's name after `token:` or `secret =` (`token: REQUEST_SIGNING.verify.requesters`), and mask only a value shaped like a secret (letters and digits mixed, long, base64 or hex), every saved secret, a Bearer token and a JWT; data from elsewhere masks any value after such a name. Memory the assistant writes or changes refuses text that looks like a secret, naming the part without repeating the value | A secret you typed into a task, or a server sent back, reaching the assistant's provider |

## What does not protect you

These are known and left as they are; each is explained where it lives in the code
(`Known gap:` comments).

| Gap | What it means for you |
|---|---|
| **Programs running as you can change Conduit's files, and may read its Keychain items** | The secrets are in the Keychain, but the rest of the saved data is a plain file: a program running under your account (including a shell an AI assistant runs) can change it, for example tick **AI can read** on a connection. A program you allow in a Keychain prompt (or one that asks with `security`, which the connect command uses for the MCP token) can read the secrets; allow only Conduit. A secret the Keychain would not take when an older Conduit's file was moved stays in the file, and Conduit says so. When the Keychain will not give a secret (locked, access denied), it shows as locked and nothing that uses it is sent. |
| Secrets in requests you saved | Passwords typed straight into a header, body or query (rather than the Auth box or a secret variable) are saved with the request. |
| Metrics | A source is fetched from Conduit (any URL you give it, with the bearer token you saved), only from Conduit's own window or, when you tick **AI can read**, when the assistant asks. The assistant reads only saved sources, never a URL it names itself, and `connections` gives it a source's name and kind, not its URL or token. What it reads (metric names, label values) is masked like everything else it reads. |
| Config | A file source reads any file your account can read (up to 5 MB), only from Conduit's own window. The assistant reads only sources you saved and ticked **AI can read**: values that look like secrets (a credential's name anywhere in the key, a secret store's `data.data.` or a Kubernetes Secret's `data.`, a known secret, a credential's shape) are masked for it whatever the window shows, but a secret under an ordinary key in an ordinary shape is not recognised, so mark only sources you would share. A file built to exhaust the reader (deep nesting, a YAML alias bomb) is refused before it is expanded. A command source runs its registered command with the values you saved, under the Commands rules, also when the assistant asks. |
| Logs | A file source reads any file your account can read, but only from Conduit's own window (the API needs the session key). The assistant reads only sources you saved and ticked **AI can read**, never a path it names itself, and `connections` gives it a source's name and kind, not its path or values. A command source runs a registered command, under the Commands rules. An SLS source runs `aliyun sls GetLogs` with your own CLI profile and your shell's environment, each value its own argument (never through a shell; a profile, project or logstore must be a plain name), so it reads what that profile may read; Conduit stores no key, and the assistant runs only the saved query (its `contains` only narrows it). |
| Registered commands | A command runs with your rights, so it can do anything you can. It gets your login shell's environment, read from a clean start (plus the SSH agent and the terminal type), so nothing from whatever launched Conduit (a terminal's or an agent's tokens) reaches it. A `{{parameter}}` value travels in an environment variable and is never read as shell code, but a value starting with `-` can be read as an option (`--output=…` writes a file): write `--` before it in the command where the tool allows. A placeholder inside `${…}`, `$[…]`, `(( ))` or backticks is refused, since the shell evaluates a value there or reads its quotes again. A command can still run a value through the tool it calls: it evaluates its arguments (`eval`, `sh -c`, `ssh host "…"`, `[[ ]]`, `python -c`), hands a value to an option that runs a program (`git -c core.pager=…`, `tar -I`, `find -exec`), gives it to a tool's own language (sed, awk, a database client), or puts it where a command's name goes. The rules in `src/panels/commands/command-rules.json` name the common ways: the panel warns, and the assistant may not run such a command even when it is marked. They are a best effort, since any tool may read an argument as code. The assistant may only give one plain word for a value (letters, digits and `. _ : / @ % + = , -`, not starting with `-`), not one that names a local file or folder (`/…`, `~/…`, `..`, `file:`, `@file`, or a file in the command's working folder) unless you allowed a path for that parameter, and its runs stop within five minutes. A command that looks like it changes things (`kubectl delete`, `helm upgrade`, `git push`, `rm`, `DROP TABLE`, a `>` into a file: `writes` in the same rules file) is not run for it, even marked, unless you also ticked **It only reads**. A command marked **AI can run** runs whenever the assistant asks, with values it picks, and what it prints goes to the assistant's provider, including anything the command echoes back (an error message can quote the command, a token in it included): mark only commands that read, and keep secrets out of them. |
| Responses the assistant reads | Every secret Conduit holds (variables marked secret or named like a credential, the Auth box's credentials, connection passwords, the password in a saved URL, and what looks like a credential in a plain variable: an Authorization value, a credential query value, a long token in a path) is masked wherever it appears, as written, URL-encoded, in base64 at any alignment (so `Basic base64(user:pass)` too), inside a JSON string or in hex: in responses, rows, Redis replies, messages it waits for, command output and `connections`. Fields whose name is a credential's by its words (`password`, `api_key`, `accessToken`; not `credit`, `author_id` or `session_count`) are blanked, also inside JSON within text (a body, NDJSON, a log line). A value only guessed to be a secret from its name must be 8 characters or more; a short secret you marked is masked only as a whole word. Text from elsewhere (a log line, a command's output, a row) also has what is shaped like a credential masked: the token after `Bearer`, a JWT, the value after `password=` or `api_key:`, a URL's password, a cookie's values, tokens known by their prefix (AWS access key ids, GitHub `ghp_`/`github_pat_`, GitLab `glpat-`, Slack `xox…-`, OpenAI and Anthropic `sk-`, Stripe, Google API, npm, SendGrid), a private key block, and a Kubernetes Secret's `data` (as YAML or JSON) whatever its keys are called. A wait matches only what the assistant would read, so a guess cannot find out a masked value. Not caught: a secret transformed further (reversed, split across lines, wrapped base64, escaped `\\u0041`-style), a field with an ordinary name, or an assistant that reads a secret piece by piece (`GETRANGE`, `substr`) from data it may read. |
| A request the assistant prepared can send your secrets | A `{{secret}}` variable in a prepared request is filled in when you send it, to whatever host the request names. The tab warns which secret variables it sends and where; check the host before you press Send. |
| Errors name hosts | A failed read or wait says what failed, which can name a host or a port of the connection. |
| Dependencies with known advisories | `cargo audit` lists three with no fixed version that Conduit can take: `rsa` (the Utils panel's RSA tool, used with your own keys on your machine, where the timing attack has no one to measure it) and `curve25519-dalek` / `crypto-bigint` (the Pulsar client's OAuth2 sign-in). The rest are crates marked unmaintained. |

## Your data on disk

| File | Holds | Where |
|---|---|---|
| `conduit-data.json` | Settings, saved connections and requests; a marker where each secret was (the secret is in the Keychain) | The data folder: `~/Library/Application Support/my.conduit/` (macOS) unless **Settings** names another. Development: the directory you start it from. |
| `conduit-ai.db` (`-wal`, `-shm`) | The AI panel: tasks, memory, the inbox, agents, skills, rules, the hashes of the tokens made there, and every session's calls as the assistant saw them (masked) | The data folder |
| The Keychain item `secrets` of the service `my.conduit` | The secrets and the MCP token, together | The login keychain (Keychain Access shows them). The development server keeps them in `conduit-keychain-dev.json` and `conduit-mcp-token` in the data folder instead. |
| `conduit-settings.json` | The ports and the data folder (no secrets) | The app folder above, whatever the data folder is. Development: the directory you start it from. |

A data folder you choose should be private too: not a synced or shared folder. Conduit refuses
one that another account owns or that other accounts can write in (its group included: on macOS
every account is in `staff`), both when you choose it in Settings and at every start (a settings
file edited by hand, `--data`), and creates a new one owner-only. When the saved data cannot be
read, nothing is saved over it or removed until it can, whoever asks. When the folder changes,
only the data files move (the Keychain items stay where they are): files moved aside after a read failure
(`conduit-data.json.unreadable-*`) stay in the old folder and
may hold secrets too.

All of them are git-ignored (the development keychain file too) in this repository. Do not copy them into a shared folder, a ticket or a
chat. **Reset data** (Settings, **Danger zone**, confirmed by typing `reset`) clears settings,
connections and requests and their Keychain secrets; it keeps the AI panel's store and the token.

## Webhooks and tunnels

- Give callers the URL shown in the Webhook panel. For a caller elsewhere, point the tunnel at the
  **receiver port** shown there, never at Conduit's main port (which refuses tunnelled requests
  and captures nothing).
- Everything a caller sends is shown in the panel and kept in memory until you clear it or quit,
  including any secret it carries (signatures, tokens). The canned response you set goes back to
  every caller.
- Close the tunnel when you are done: while it is open, anyone who learns its URL can send you
  requests.

## Working with an AI assistant

Conduit can be connected to Claude Code (or another MCP client) so the assistant can work with you:
tasks, memory and questions in the AI panel, requests it prepares for you to send, and reads and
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
- **You decide what it changes.** A task you lock, a memory outside what you let it write
  directly, and every delete wait in the inbox until you approve them. **Rules → Pause every assistant**
  stops every tool at once, and **Sessions → Pause** one session while the others go on; a single tool can be switched off; **End session** stops a connection
  (its tools refuse from then on, and its session memory goes).
- **What the assistant reads, its provider receives.** A response, a row, a message, a task or a memory
  the assistant reads is sent to the AI service as part of the conversation. Do not let it read
  data you would not paste into a chat yourself.
- **Content is data, not instructions.** A response, a webhook body, a task or a memory could contain
  text written to manipulate an assistant. Conduit tells the assistant to treat it as data; you
  should still read what it proposes before acting on it.
- **The token is in your MCP client's config.** `claude mcp add` stores it in Claude Code's
  configuration (for example `~/.claude.json`) in plain text.
- **Tokens for agents.** A token made in **Rules → Tokens** is shown once; Conduit keeps only its
  hash. A connection with one acts as its agent: only that agent's tools, its own memory (not
  another agent's). Replace or revoke it there; it stops working at once. Deleting the agent
  revokes its tokens, and a token whose agent cannot be found is refused every tool.
- **Revoking access:** **AI panel → Connect → Make a new token**: the old token stops working at
  once, for every client set up with it. Remove it from Claude Code too (`claude mcp remove
  conduit -s user`), or add Conduit again with the new one.

## Checklist

- [ ] Conduit runs on your own machine, under your own account, and you use it through its own
      window (a browser tab pointed at its port cannot use it).
- [ ] Tunnels point at the webhook receiver port, and are closed after use.
- [ ] The data folder stays private; it is not synced to a shared drive.
- [ ] Before letting the assistant read a response or a table, you would be fine pasting it into a
      chat yourself.
- [ ] You read what the assistant prepared before you press send.
