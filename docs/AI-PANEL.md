# The AI panel — design

The **AI panel** (it replaced the TODO panel) is one place where the user sees and controls
everything an AI assistant does through Conduit. This file is its design; when a decision
changes, change it here first. What the assistant is told, its tools and how it connects are in
[`AI.md`](AI.md).

Conduit is the MCP server the assistant connects to. It never runs a model itself: everything
here is data the assistant reads and writes through tools, and controls Conduit enforces on those
tools.

## Pages

In the order of the panel's nav, in four groups (Work: Overview to Tasks; Library: Notes to
Pictures; How it works: Rules to Connect; History: Sessions to Recycle bin):

| Page | Holds |
|---|---|
| Overview | Live status and written summaries |
| Inbox | Questions from the assistant, proposals waiting for approval, fields to fill |
| Tasks | Work items, by topic, with sub-tasks |
| Notes | Knowledge, lessons, questions and notes, each a tab; by topic |
| Sources | Files and web pages the assistant may read and search: PDF, Word, Excel, pictures (their text), Markdown, code |
| Web | Search and read the web, choose the search engines, keep a site, and what the assistants looked up |
| Code | A map of the code folders added: what is defined where, what uses it, the parts most used |
| Pictures | Pictures and videos made by a paid maker, with the price before and the month's limit |
| Rules | What it may change by itself, reminders, what is kept, tools, what it may read and run, instructions, usage, tokens, pause |
| Skills | Procedures for a kind of work, followed by every session; each with tests, its versions, and Improve |
| Agents | Specialist roles |
| MCP & plugins | Claude Code's MCP servers and plugins in a project: source, on or off and where, reachable, a switch |
| Connect | How to connect an assistant, and whether one is connected |
| Sessions | One per conversation of an assistant, with its timeline and its review |
| Activity | Every call of every session, filterable |
| Recycle bin | Notes and tasks deleted in the last 30 days, each with why it went and who deleted it; Restore |

The pages with a list (Tasks, Notes and its Map, Sources, Skills, Agents, Sessions) share one shape
(`Split` and `DetailBar` in `src/components/Fold.tsx`): the list alone until something is picked, then
beside it what is open, closed by its button or Esc. What is folded is kept with the other settings
(`conduit.folds.v1`).

Start here gets a card "Use it with an AI assistant" leading to Connect. On a phone (680 px and
narrower) the pages are one menu, grouped and counted as the list is, like the panels above.
Markdown the assistant or the user writes keeps a single line break as typed (a handoff's
"Done: …" and "Next: …" lines), everywhere in the panel.

## Storage

One SQLite database, `conduit-ai.db`, in the data folder (owner-only), with FTS5 full-text search
over tasks, notes and skills. A search word in Chinese, Japanese or Korean (rare characters,
half-width kana and Hangul jamo included) is found anywhere in the text instead, since FTS5 reads a
CJK run as one word: its punctuation parts it as a space would (`“支付”` is `支付`, `支付，回调` is
both words), and letters in it match in any case, in every script (`École`, full-width `ＡＰＩ`).
The index is SQLite's own, kept by plain triggers, and the case folding is a function Conduit uses
only in its own queries, so `sqlite3`, DB Browser or an older Conduit on the same folder can still
write to the store. An older Conduit refuses to start on a newer store, and one already running
then finds no Chinese in its searches: quit it before starting a newer build (there is no way
back to an older store version but a backup, put in place by hand: the daily ones, and `before-<version>-<date>.db`, a copy made
just before an upgrade). The daily backups (`backups/`, a week kept)
have their search index built again from their own rows, so a copy put back finds what it holds.

**Restore** (Settings, **Backups**; `panel/backups.rs`) puts one of those copies back while Conduit
runs. The backup is copied beside the store and only that copy is worked on: SQLite's integrity
check, a version this Conduit knows, the upgrades it is behind by. Then, with the store held, what is
there now is copied to `backups/before-restore-<time>.db` (the newest 7 kept), and the store's content
is replaced in one SQLite transaction through the connection that has it open: a crash leaves the
old store or the new one. If any step before that fails, nothing has changed. These stay as they
are now, whatever the backup says:

- agent tokens: one revoked since stays revoked. One whose agent is not in the backup is revoked
- the assistants connected now and their sessions
- a pause, and tools switched off (those switched off in the backup are off too)
- pictures and videos, whose files no backup holds, and what they cost this month
- the numbers given out: no T12 or N3 is given twice

The files under **Sources** are not in the store and are not touched.

The store itself holds no embeddings: a person's notes are hundreds to thousands of items. The few notes that bear on a
task as it starts are picked by the words they share with it (Latin words of three letters or
more, Chinese two characters side by side), not by search, and the assistant searches for more
itself. The old `conduit-todo.json` is imported once on first
start and renamed `conduit-todo.json.imported`.

Notes can also be found by meaning (`meaning.rs`), off until the user turns it on (in Rules, or
where a search finds nothing). A small
model, EmbeddingGemma 300M (4-bit, ONNX Runtime, Apple Silicon only), turns each part of a note and
the search into numbers that lie close when the meanings do. Turning it on downloads the model once
from Hugging Face (218 MB, checked by SHA-256, kept in `models/`); it runs on this Mac and no note
leaves it. It takes about 0.5 GB of memory while used and is let go after 2 minutes idle. The numbers
are in a file of their own, `conduit-meaning.db`, which can be deleted and is made again. Notes with
the words come first, as without it; those only close in meaning are listed apart (`near` in
`note_list`). Turning it off deletes the model and the numbers.

A question can be asked of the notes (`ask.rs`; Ask beside the search box). The user's own Claude Code
or Codex, picked there, answers from the (at most 8) notes the search on this Mac found; only when
none of them answers does it put the question in other words, for one more search.
It runs with its tools, settings, hooks and servers off, in an empty folder, and gets the notes through
its input; notes hidden from the AI are never among them, and secrets are masked. For each sentence it
copies the words of the note that say so, and Conduit looks for those words in that note: a sentence
without them is marked. The question and those notes go to that AI's provider, which the box says
before anything is sent. An answer can be kept as a draft: it waits in the inbox like anything the AI
learns.

Notes also shows them as a map, laid out by meaning (at most the newest 1000), with the pairs worth
comparing (each the other's closest, well ahead of any third) and the notes whose closest are nearly
all in one other topic. An open note names the ones closest to it. All of it is worked out from the
numbers already kept: the model does not run for it.

## Tasks

- Handoff ("Where it stands"): what is done, the next step, files, branch; the assistant writes it
  as the work goes (on any task, even a locked one), so a session can end at any time; `continue`
  picks it up in a new one, with what the last sessions did on the task. The briefing names each
  task in progress with its next step.
- Handoff log, under it: dated lines, newest first (the latest five, **Show all** for the rest; the
  latest 100 kept). Each session adds its own (`handoffAdd`), so two on one task never overwrite
  each other; Conduit adds one itself, marked **Cut off**, **Compacted**, **Cleared** or **Ended**,
  when a session stops without wrapping up: when, why (the connection closed, its client went
  away, Conduit restarted and it did not come back, idle, it kept no stream open and went quiet,
  its Claude Code process had exited, its client ended the conversation, you ended it) and what it was doing. The next step on a task's row is the newest "Next:" among
  the lines added since the handoff was written, else the handoff's.
- Closed tasks are deleted after the days set in Rules (30 by default): what outlives them goes to
  Notes first. The store is copied once a day (the last 7 kept), and Conduit can open at login so
  an assistant can always reach it.
- Needs a look: a task overdue, urgent and untouched for 3 days (high: 7), or in progress with
  where it stands not written for 7 days. Shown in Overview, under What to do first, and on the task (Still on it, Done,
  Won't do); the assistant asks about it once a session; once a day (from 9:00) a notification
  names them (Rules → Reminders). "Still on it" puts it off for 3 days.
- Status: open, in progress, blocked (with a reason: the assistant's is refused without one), done,
  won't do.
- Fields: title, details (several lines), topic, tags, priority (none, low, medium, high, urgent),
  due date, checklist of steps, resolution ("how it was solved"), links to Conduit items (a saved
  request, a Logs source, a Deployment…), who created it.
- The assistant must write a resolution when it closes a task; the user may leave it empty.
- Per task "AI may edit" (default set in Rules, for the assistant's own new tasks too). An edit the
  assistant makes to a task it may not edit becomes a proposal in the Inbox; the same for reopening a closed task or changing a
  resolution the user wrote.
- History of changes (who, when, what), shown to the user only, never sent to the assistant. The
  user can delete entries or a task's whole history; history older than N days can be trimmed
  automatically.
- Sub-tasks: topic → task → sub-task, no deeper (steps stay the checklist inside any task). A
  sub-task is in its task's topic; closing a task with open ones asks first (the assistant closes
  them first); deleting one asks whether its sub-tasks go too (the question stays until it is
  answered, cancelled or left: Esc, or the focus going elsewhere).
- Order: topics A to Z (no topic last); open work by priority, then due date, then as added, so an
  edit does not move a task; closed after, the latest closed first. Due soon in amber, overdue in red.

## Notes

- Four kinds, each a tab: **knowledge** (how a system or the business works, where something
  is), **lessons** (a mistake and the rule it became; one learned again counts up), **questions**
  (open until answered; the answer is written in, and it can be opened again with the answer kept
  as a draft, whoever reopens it) and **notes** (records, reports, decisions). By topic; `N12`. A
  question the assistant takes back (`inbox_withdraw`) reads Withdrawn: closed, not counted open,
  and it may be opened again like an answered one.
- Memory became Notes (12-10): its facts and references are knowledge, its lessons lessons, its
  decisions notes; its rules went to the instructions of their scope. A topic is a label on any
  note, not where it is kept.
- One place for questions: every question the assistant asks (`ask`) is kept here. One asked of
  the user also waits in the Inbox until answered, on either page; one nobody can answer yet
  (`open`) stays here to be found out.
- The user writes them, or tells the assistant to ("note this down"); the assistant writes down a
  question it cannot answer yet, and the answer when it finds it.
- Never given to the assistant every session: the briefing counts them (with a topic, the
  knowledge and lessons that bear on it, by number and title), and those that bear on a task come
  with it when it reads or starts it; it reads one whole when it needs it. The nav shows the
  number of open questions.
- What it learns (knowledge, a lesson), and making a note either, waits in the inbox for the
  user's yes, unless Rules lets it write directly; it says so in the chat.
- A note can be hidden from the assistant: it is not there for it at all (lists, reads, counts).
- Knowledge naming a file or path is checked before use; one whose target is gone is marked
  "may be stale". Only knowledge the user wrote is checked: checking a path the assistant wrote
  would tell it whether any file on the machine exists.
- The assistant changes the note there rather than adding one like it (a question like one there,
  by its title or what it asks, is refused with its number, and one answered already with its
  answer); it writes no secret. It deletes nothing itself: `note_delete` proposes several at once,
  each with its reason (duplicate of or merged into another, stale, answered), which the user
  approves in the Inbox in one go or with some left out; the briefing names notes that look
  duplicate or stale once a session (`tidy`) so they do not pile up.
- Notes of a kind that may say the same (titles sharing two in three words, or long texts alike)
  are shown in groups where each is like every other: never chained, so A like B and B like C put
  C with A only when C is like A too (C is then shown with B as a pair). The user ticks which go
  into the note kept (the newest unless another is picked); only those merge. A merge keeps the
  merged notes whole (`note_merges`, the latest 300) with what the kept note held before and
  after; **Merged recently** takes one back: the notes return with their numbers and dates, and
  what the merge added to the kept note (its text, a lesson's count, a topic or hiding that came
  with it) comes out again, keeping what was changed in it since. When the merged text can no
  longer be found there (rewritten, or the note itself merged on or deleted), the notes come back
  and the user is told the text stays.

## Session review

When a session ends, the assistant may propose a review (`session_review`) in three parts: what
it learned, what it got wrong (what, why, the rule that would have prevented it), and what it
could do better. In the Inbox the user takes each item as is, edits it, or drops it, and keeps it
as knowledge, a lesson or a note in Notes, a rule in their instructions, or (when the session
worked as an agent) one of that agent's standards; all of it is kept at once, or none.

## Recycle bin

- A note or a task deleted, by the user (Delete, or a note moved to the instructions or made a
  skill) or by a proposal they approved (`note_delete`, `task_delete`), goes to the recycle bin
  (`recycle_bin`, store version 20): its rows whole as JSON (a task's tags, steps, links, history
  and handoff log with it, and its sub-tasks when they went too), its number, why it went (the
  proposal's reason, or what became of it) and who deleted it.
- **Restore** puts it back with its number, its dates, a lesson's count and (a task) its steps;
  a topic or parent deleted since is left off; sub-tasks that became tasks of their own as it went
  are put back under it while still on their own. It is searchable again at once.
- Kept 30 days, then purged (at start, every hour, and as the page is read). The bin is the
  user's page: the assistant never reads it, so a note hidden from it stays hidden there too.
- Not in the bin: closed tasks trimmed after the days set in Rules, notes merged (Merged recently
  takes those back), skills and summaries (the user deletes those, and summaries keep only their
  latest versions on their own).

## Inbox

- Holds: questions from the assistant, proposals (task edits, knowledge and lessons, deletions, reviews), fields to fill
  (`flag_fields`).
- A question may offer options and say which the assistant recommends; the user picks one or
  several, or writes an answer. A question may be marked blocking.
- The assistant asks with `ask`; every question is kept in Notes with its answer, and one asked of
  the user waits here too until it is answered (here, or in Notes). It waits for the answer, or
  reads it later, with `read_result` (up to 15 minutes).
- The top tab shows the count waiting; a blocking question sends a macOS notification.
- A proposal shows its change as a before/after diff, both sides as the panel shows them (a
  priority's name, Yes or No, "none"), each field by its label; approve, reject, or edit then
  approve. Several options picked are kept in the question's order. A proposal to delete notes
  lists each with its reason (duplicate of N3, stale, merged into N3, answered), knowledge and
  lessons with their whole text; unticking one keeps it, and the rest go to the recycle bin.
- Each item links to its task, topic, agent and session. Its topic is its task's, else its own (the
  topic a proposed note, change or review names), else its question's in Notes, else the session's. Handled items move to "handled" and are
  kept 30 days.

## Agents and skills

- An agent: name, what it does, how it works (steps), its standards, the skills it uses, the
  topics it works on, the tools it may use. Built-in templates (reviewer, debugger, deployer,
  writer) to start from and change.
- The user says "use agent A"; the assistant reads it with `agent_get` and works by it; Conduit
  records which agent a call was made as.
- Tool limits are enforced only for a connection made with that agent's own token; otherwise an
  agent's tool list is guidance. Such a connection is given only its tools (`connections` with
  them, none for an agent with no tool), and its instructions and rules name only those.
- **Copy as a Claude Code agent**: the agent as a Claude Code agent file, for the user to save as
  `.claude/agents/<name>.md`.
- A skill: a reusable procedure (steps, checks) the assistant lists and reads; also offered as an
  MCP prompt, which Claude Code shows as a slash command. One the assistant proposes is named in
  lowercase words joined by `-`, and refused at once when one like it is there or waits already.

### Testing and improving a skill (`evolve.rs`)

A skill's tests are questions with what a right answer has. **Improve** needs four or more. Some are
kept apart; the user's own Claude Code or Codex answers the others with the skill, reads why it
failed, and rewrites the skill, twice at most. The new text is then set against the old on the
tests kept apart, by a judge who is not told which is which. The page says whether it
did better, and only the user's yes puts it in use; every older text is kept to go back to. It tests answers, not work
done with tools. `skill_test_add` proposes a test, which waits for the user.

## Sources (`sources.rs`, `ai/files`)

The originals are in `conduit-files/` in the data folder, each once whatever it is called, with what
every page says in `files.db` beside them. A file may be 500 MB, plain text 50 MB. PDFs, scans and
pictures are read by what macOS has built in (PDFKit, Vision), Word, Excel and CSV by Conduit:
nothing is sent. A page is what an answer points to: a PDF's page, a sheet's rows, a document's
section. A scan takes seconds a page, so files are read in the background, one at a time. Ask
answers from them as from the notes. `source_list` and `source_read` give them to an assistant.

## Web (`web.rs`, `ai/files`)

The user searches and reads with what the assistants use (`web_search`, `web_read`, `web_check`).

- **Searching**: up to 4 wordings at once, in several places, put together by how well each ranks a
  page. No key is needed; Tavily and Serper take the user's own key (kept in the Keychain), SearXNG
  the address where they run it. `web_check` says whether words really stand on a page.
- **Reading**: public sites only, at most 10 MB a page, and only what a site lets programs read. The
  address is looked up once, checked, and that very one is connected to, again at each redirect (5
  at most), so a site cannot lead to this Mac or its network.
- **A page its own program draws** is drawn by macOS's WebKit in a process that ends with it, and
  all it asks for goes through a proxy held to the same rule.
- **Keeping a site**: up to 50 pages, a second apart. They become Sources.

## Code (`ai/code`)

Definitions and uses are read with tree-sitter (TypeScript, JavaScript, Rust, Go, Java, Python)
from the folders the user adds, on this Mac, and ranked by how much of the code leads to them. The
map goes by names, not types: two functions of one name are both shown. `code_find` finds a
definition by words, `code_map` gives an overview; both stay off the tool list until a folder is
added.

## Pictures (`media.rs`)

OpenAI (GPT Image) and Google (Gemini image and video), each with the user's own key, kept in the
Keychain. The price shown is the maker's list price as read on 2026-12-24; nothing is sent until
the user presses the button that names it. What is spent counts towards a limit a month ($10 unless
changed), also after a picture is deleted. A request that failed on the way is not sent again by
itself, since it may have been charged. Google is asked not to keep the request (`store: false`);
a video at 1080p or 4K can only be fetched from its storage, so that copy is deleted right after.
`media_prepare` fills the form for the user; it cannot send.

## Rules

- Pause: one switch; every tool answers "paused by the user" until it is switched back.
- Tools: each with on/off, last use, uses today; grouped by panel (Tasks, notes and the inbox;
  HTTP, gRPC, WS/SSE, Webhook; DB and Redis; Kafka and Pulsar; Logs, Metrics and Config; Diag;
  Deploy and CI; Commands; Utils; the rest shared by every panel), a group switched off together.
  A tool switched off is left out of the assistant's list.
- What it may read and run: every "AI can read" and "AI can run" across the panels in one list;
  take back one or all.
- Instructions: the user's own, given at every connect; also per topic and per agent.
- Usage: calls per minute and data read, charted over the last hour (a minute with no call is 0,
  the axis never below 0, the user's line dashed and named in the legend); above it it turns amber.
  It only warns: it never blocks.
- Tokens: name, agent, last use; add, revoke, replace. Replacing gives the same token a new secret
  (one row, no revoked ones piling up); replace and revoke each ask a second click, and the
  sessions using the old secret end. The existing MCP token is the default token (no agent, every
  tool); making a new one ends its sessions too.
- Reminders: the daily notification of tasks that need a look, on or off.
- What is kept: ended sessions and their calls (30 days), closed tasks (30 days after closing),
  task history (kept; 0 always means kept).
- What it may change by itself: whether the assistant may edit tasks, and keep the knowledge and
  lessons it learns without asking; otherwise its change is a proposal. New tasks locked holds for the tasks the
  assistant adds too (decided 12-14: the setting is the user's say over every new task); it is told
  so when it adds one, and still writes the handoff and "still on it".

## Sessions and activity

- A session is on one task: the one it picked up (`briefing` with `task`, `continue`) or last
  started or handed off. Its calls default to it, a line goes on it when the session is cut off,
  and what needs a look is told once a session, of its topic. Sessions shows it under each
  session's name (**On T12 …**) and in its detail, opening the task.
- When a session ends and when it counts as gone (its connection closed, its client's hook said
  so, its stream dropped, 30 minutes quiet, 8 hours idle, Conduit quit, the user ended it or
  replaced its token), and when a client calling again is taken back: [`AI.md`](AI.md), "What
  counts as gone" and the paragraph before "Tools". The review is asked for once it ends.

- A session is one conversation of an assistant: client name, token, agent, start and end. Most
  clients run one per MCP connection; Claude Desktop, Cursor and Antigravity keep one connection
  for every chat, and each chat is a session of its own, told apart by its key (`chat`, C12) that
  its first briefing or its client's hook gave (docs/AI.md, "Conversations"). It is named by what it
  worked on: the tasks it wrote and their topic ("T39 · claim"), else the topic of its first call
  (or the one it took up), else its project, else its client without the version; numbered (2,
  3…) only when several share a name, counted over every session kept so a name does not change as
  others come and go. Its project and client are said beside the name.
- A connection that made no call (a client's probe beside the one it works in) is not a session to
  show: the list shows those with calls (or working now, or every session, which still folds a
  no-call one opened within seconds of one of the same client that called), and one ends without a
  call is not kept.
- The list shows the ones running, calls, data read, tasks and topics touched, proposals rejected;
  how long each was at work (its start to its last call), with when it ended apart when that was
  much later (closed when Conduit next started).
- A session's timeline: each call, its arguments, a summary of its result (masked), how long it
  took; errors in red.
- Activity: every call of every session on one timeline, filtered by session (newest first, by
  name), tool, agent, topic, outcome; what was sent to the assistant and how much. A call's topic is
  the one it names, else that of the task or note it names, else the session's.
- Kept 30 days by default (Rules → What is kept); delete a call or a session; export a session as Markdown
  (titled by its name, times in the user's local time with the offset, each call with its outcome
  and what came back). Deleting a session says first how many calls go from Activity and how many of
  its questions and proposals still wait: those stay in the inbox for the user, but belong to no
  session, so no assistant can read their answers (decided 12-14: the user asked for the delete;
  the confirmation says what it costs rather than keeping a session they deleted).

## Overview

- What to do first: one ranked list with the reason of each line (`src/ai/panel/today.ts`):
  what an assistant stands still for, here and in other apps (`waits.rs`), red pipelines, what is
  late, due and waiting in the inbox, then work under way.
- Live status, computed: tasks in progress, blocked (and why), overdue, waiting in the Inbox, due
  soon, done this week, sessions connected, whether the assistant is paused, usage above its line.
  Each number opens its page on what it counts (Tasks filtered on in progress, blocked, overdue or
  done this week). A task the user is still on ("Still on it") is not counted overdue until that
  day. Working now names who, in a few words ("Claude Code ×2, conduit, 3 more").
- Summaries, written by the assistant (at a session's end or when the user asks) and editable by
  the user, versioned with a diff between versions: one overall, one per topic, one per agent.
- The assistant gets the latest summaries (overall, its topic's, its agent's) with its briefing.

## Connect

What each client's **Connect**, **Remove**, **Or set it up by hand**, **What it gets**, **Rules
file**, **Test the connection** and **Make a new token** do, and the files they write, is in
[`AI.md`](AI.md), "Connecting" (code: `src-tauri/src/server/ai/clients/`, `/api/clients`). The
page itself:

- Pick the assistant (Claude Code, Codex, Cursor, Claude Desktop, Antigravity, other; a dot on
  the ones connected, amber when changed since). The card names the files and what Conduit keeps
  there before the click, shows **Not connected**, **Connected** or **Connected, changed since**
  with why, and after a click what was written and where the copies are. The state is read again
  when a client is picked and when the window comes back to the front.
- By hand: the token hidden until shown; one click to copy.
- What it gets: on a phone each row is a block. The start hint is in the client's words:
  `/mcp__conduit__start` in Claude Code, the + menu in Claude Desktop, else "ask it to call
  Conduit's briefing".
- Rules file: the project folders offered are the MCP & plugins page's; exactly what Add writes is
  shown first.
- Whether an assistant is connected now, and which (one that made no call yet is counted, not
  listed).
- In plain words: what the assistant reads goes to its provider; secrets are always masked; every
  change waits for the user.

## MCP & plugins

Claude Code's own configuration, read where Claude Code reads it (`src-tauri/src/server/ai/claude/`,
`/api/claude`), for the project folders the user adds (kept with the window's data, with the
descriptions the user writes, under `conduit.claude.v1`; no store table).

- **Read** (`inventory.rs`): `~/.claude.json` (user servers, and per folder: local servers,
  `disabledMcpServers`, approvals), `.mcp.json`, `.claude/settings.json`,
  `.claude/settings.local.json`, `~/.claude/settings.json`, managed settings and managed MCP
  servers when present, `~/.claude/plugins/installed_plugins.json` and each plugin's
  `.claude-plugin/plugin.json` and `.mcp.json`. `$CLAUDE_CONFIG_DIR` moves the folder and
  `.claude.json` as it does for Claude Code. A file that cannot be read is named and left out.
- **The rules** were checked against Claude Code itself (`claude mcp list`, `claude plugin list` on
  files made for it), not only its documentation: for a plugin the most precedent file that names
  it decides (the settings reference says a user `false` wins; the CLI does not do that), named
  nowhere it is off; `disabledMcpServers` in `~/.claude.json` turns off a `.mcp.json` server too;
  any `disabledMcpjsonServers` wins over every enable. A folder is taken as its real path (links
  and `..` resolved), its choices are kept under the root of the git repository it is in (else the
  folder), as Claude Code keys them, and it is trusted when that entry, or the entry of a folder
  between it and that root, has `hasTrustDialogAccepted`; until then its `.mcp.json` servers show
  as **Folder not trusted**, whatever its settings files say.
- **Write** (`write.rs`, `jsonedit.rs`): one key in one file, the text edited in place (order,
  indentation, line endings kept) and checked against the same change made on the parsed value
  before it is written; one switch at a time, `~/.claude.json` under Claude Code's own lock
  (`~/.claude.json.lock`, waited for at most 5 seconds, a little longer each try, before the
  switches' own turn is taken, so a switch waiting for it keeps no other waiting; one left by a
  process that ended is taken over once, and one that cannot be removed is named in the error),
  and each file read again just before it is written, so neither a second switch nor a save by
  Claude Code is lost; a copy first, owner-only; a symlinked file
  written where it lives. The team's `.claude/settings.json` only when the user
  picks the project scope. No MCP tool: switching is the user's.
- **Check** (`check.rs`): `initialize`, then `tools/list` (paged), within 25 seconds, over stdio
  (its own process group, ended with what it started; in the project folder only when Claude Code
  trusts it, else from the home folder or the temporary one, never inside or under the project,
  whoever defined the server: `run_in`), streamable HTTP, SSE (requests only to the server's own
  origin, as the MCP SDK does) or WebSocket; over HTTP a redirect is followed only within the
  origin, one elsewhere is reported (the definition's headers go with every request). `gate` decides: what Claude Code would
  start or reach itself runs at once; anything else (off, waiting for approval, turned on only by
  an untrusted folder's own settings) answers with `ask`, the command line or URL exactly as
  written (`${VAR}` left as written), the variables it would fill from the login shell and the
  env and header names, and runs only when `confirm` carries that answer's fingerprint; a
  project's own `.mcp.json` server asks the first time even when on (the yes is kept by
  fingerprint in `claude-code-checks.json`, owner-only, and a changed definition asks again), and
  in a folder Claude Code does not trust it is refused outright.
