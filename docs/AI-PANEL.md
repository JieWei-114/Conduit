# The AI panel — design

The TODO panel becomes the **AI panel**: one place where the user sees and controls everything an
AI assistant does through Conduit. Decided with the user on 2026-12-08; this file is the spec the
work follows. When a decision changes, change it here first.

Conduit is the MCP server the assistant connects to. It never runs a model itself: everything
here is data the assistant reads and writes through tools, and controls Conduit enforces on those
tools.

## Pages

| Page | Holds |
|---|---|
| Overview | Live status and written summaries |
| Tasks | Work items, by topic, with sub-tasks |
| Notes | Knowledge, lessons, questions and notes, each a tab; by topic |
| Inbox | Questions from the assistant, proposals waiting for approval, fields to fill |
| Skills | Procedures for a kind of work, followed by every session |
| Agents | Specialist roles |
| Rules | Pause, tools, what the assistant may read, instructions, tokens, defaults, usage |
| Sessions | One per assistant connection, with its timeline and its review |
| Activity | Every call of every session, filterable |
| Connect | How to connect an assistant, and whether one is connected |

Start here gets a card "Use it with an AI assistant" leading to Connect.

## Storage

One SQLite database, `conduit-ai.db`, in the data folder (owner-only), with FTS5 full-text search
over tasks, notes and skills. No embeddings: a person's notes are hundreds to thousands of items;
what bears on a task is found by its words (Latin words, and Chinese two characters at a time),
and the assistant searches for more itself. The old `conduit-todo.json` is imported once on first
start and renamed `conduit-todo.json.imported`.

## Tasks

- Handoff ("Where it stands"): what is done, the next step, files, branch; the assistant writes it
  as the work goes (on any task, even a locked one), so a session can end at any time; `continue`
  picks it up in a new one, with what the last sessions did on the task. The briefing names each
  task in progress with its next step.
- Closed tasks are deleted after the days set in Rules (30 by default): what outlives them goes to
  Notes first. The store is copied once a day (the last 7 kept), and Conduit can open at login so
  an assistant can always reach it.
- Needs a look: a task overdue, urgent and untouched for 3 days (high: 7), or in progress with
  where it stands not written for 7 days. Shown in Overview and on the task (Still on it, Done,
  Won't do); the assistant asks about it once a session; once a day (from 9:00) a notification
  names them (Rules → Reminders). "Still on it" puts it off for 3 days.
- Status: open, in progress, blocked (with a reason), done, won't do.
- Fields: title, details (several lines), topic, tags, priority (none, low, medium, high, urgent),
  due date, checklist of steps, resolution ("how it was solved"), links to Conduit items (a saved
  request, a Logs source, a Deployment…), who created it.
- The assistant must write a resolution when it closes a task; the user may leave it empty.
- Per task "AI may edit" (default set in Rules). An edit the assistant makes to a task it may not
  edit becomes a proposal in the Inbox; the same for reopening a closed task or changing a
  resolution the user wrote.
- History of changes (who, when, what), shown to the user only, never sent to the assistant. The
  user can delete entries or a task's whole history; history older than N days can be trimmed
  automatically.
- Sub-tasks: topic → task → sub-task, no deeper (steps stay the checklist inside any task). A
  sub-task is in its task's topic; closing a task with open ones asks first (the assistant closes
  them first); deleting one asks whether its sub-tasks go too.
- Order: topics A to Z (no topic last); open work by priority, then due date, then as added, so an
  edit does not move a task; closed after, the latest closed first. Due soon in amber, overdue in red.

## Notes

- Two kinds: a note (kept on record) and a question (open until it is answered; its answer is
  written in, and it can be opened again with the answer kept as a draft). By topic; `N12`.
- One place for questions: every question the assistant asks (`ask`) is kept here. One asked of
  the user also waits in the Inbox until answered, on either page; one nobody can answer yet
  (`open`) stays here to be found out.
- The user writes them, or tells the assistant to ("note this down"); the assistant writes down a
  question it cannot answer yet, and the answer when it finds it.
- Never given to the assistant every session: see below. The nav shows the number of open
  questions.
- The assistant changes the note there rather than adding one like it; it writes no secret; only
  the user deletes.

## Notes, and what was memory

- Memory became Notes (12-10): its facts and references are knowledge, its lessons lessons, its
  decisions notes; its rules went to the instructions of their scope. Agent and session scopes are
  gone: a topic is a label on any note, not where it is kept.
- The assistant gets none of them every session: the briefing counts them (with a topic, the
  knowledge and lessons that bear on it, by number and title), and those that bear on a task come
  with it when it reads or starts it. It reads one whole when it needs it.
- What it learns (knowledge, a lesson) waits in the inbox for the user's yes, unless Rules lets it
  write directly; it says so in the chat. A lesson learned again counts up.
- A note can be hidden from the assistant: it is not there for it at all (lists, reads, counts).
- Knowledge naming a file or path is checked before use; one whose target is gone is marked
  "may be stale".

## Session review

When a session ends, the assistant may propose a review in three parts: what it learned, what it
got wrong (why, and how the user corrected it), and what it could do better. The user takes each
item as is, edits it, or drops it: learned → facts or references; mistakes → lessons (mistake →
rule); improvements → rules, or into an agent's standards. A lesson that recurs is marked with how
many times.

## Inbox

- Holds: questions from the assistant, proposals (task edits, knowledge and lessons, reviews), fields to fill
  (`flag_fields`).
- A question may offer options and say which the assistant recommends; the user picks one or
  several, or writes an answer. A question may be marked blocking.
- The assistant asks with `ask`; every question is kept in Notes with its answer, and one asked of
  the user waits here too until it is answered (here, or in Notes). It waits for the answer, or
  reads it later, with `read_result` (up to 15 minutes).
- The top tab shows the count waiting; a blocking question sends a macOS notification.
- A proposal shows its change as a before/after diff; approve, reject, or edit then approve.
- Each item links to its task, topic, agent and session. Handled items move to "handled" and are
  kept 30 days.

## Agents and skills

- An agent: name, what it does, how it works (steps), its standards, the skills it uses, the
  topics it works on, the tools it may use. Built-in templates (review, debug,
  deploy, write docs) to copy and change.
- The user says "use agent A"; the assistant reads it with `agent_get` and works by it; Conduit
  records which agent a call was made as.
- Tool limits are enforced only for a connection made with that agent's own token; otherwise an
  agent's tool list is guidance.
- Export an agent as a Claude Code agent file (`.claude/agents/<name>.md`).
- A skill: a reusable procedure (steps, checks) the assistant lists and reads; also offered as an
  MCP prompt, which Claude Code shows as a slash command.

## Rules

- Pause: one switch; every tool answers "paused by the user" until it is switched back.
- Tools: each with on/off, last use, uses today; by category (read, prepare changes, tasks and
  notes).
- What the assistant may read: every "AI can read" across the panels in one list; take back one
  or all.
- Instructions: the user's own, given at every connect; also per topic and per agent.
- Usage: calls per minute and data read, charted; above a line the user sets it turns amber. It
  only warns: it never blocks.
- Tokens: name, agent, last use; add, revoke, regenerate. The existing MCP token is the default
  token (no agent, every tool).
- Defaults: whether the assistant may edit tasks, and keep the knowledge and lessons it learns
  without asking; otherwise its change is a proposal.

## Sessions and activity

- A session is one MCP connection: client name, token, agent, start and end.
- The list shows the ones running, calls, data read, tasks and topics touched, proposals rejected.
- A session's timeline: each call, its arguments, a summary of its result (masked), how long it
  took; errors in red.
- A session ends when its connection closes, or by the user; then the review is asked for.
- Activity: every call of every session on one timeline, filtered by session, tool, agent, topic,
  outcome; what was sent to the assistant and how much.
- Kept 30 days by default (configurable); delete a call or a session; export a session as Markdown.

## Overview

- Live status, computed: tasks in progress, blocked (and why), waiting in the Inbox, due soon,
  sessions connected, whether the assistant is paused, usage above its line.
- Summaries, written by the assistant (at a session's end or when the user asks) and editable by
  the user, versioned with a diff between versions: one overall, one per topic, one per agent.
- The assistant gets the overall summary and its topic's at connect.

## Connect

- Pick the assistant (Claude Code, Codex, Cursor, Claude Desktop, other): its setup, command or
  JSON, with the token filled in and hidden until shown; one click to copy.
- Whether an assistant is connected now, and which.
- Test the connection: Conduit calls its own MCP endpoint with the token.
- In plain words: what the assistant reads goes to its provider; secrets are always masked; every
  change waits for the user.

## Order of work

Storage → Tasks → Notes → Inbox → Rules → Agents and skills → Sessions and activity → Overview →
Connect and Start here. Each part with its tests and screenshots (light, dark, phone), then a
review.
