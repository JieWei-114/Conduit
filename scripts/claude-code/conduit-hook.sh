#!/bin/bash
# Conduit's hook for Claude Code: SessionStart, PreCompact and SessionEnd call it (see docs/AI.md,
# "Carrying on across sessions"). It hands the hook's input to Conduit as it is, and prints what
# Conduit answers: at SessionStart a few lines (the task this project's assistant is on, its next
# step, where a session was cut off), which Claude Code adds to the assistant's context; nothing
# for the others. Conduit not running, no `conduit` MCP server set up, or anything else wrong: it
# prints nothing and exits 0, so a session never waits on it or sees an error from it.
#
# The URL and token come from Claude Code's own MCP setting for `conduit` (~/.claude.json, user
# or project scope). The token is never printed and never put on a command line (another
# program could read it there): curl reads the header from a pipe.
# For a test against another Conduit: CONDUIT_HOOK_URL (its /mcp URL) and CONDUIT_HOOK_TOKEN.
#
# Which session a hook is about: Claude Code's process. The hook sends its pid (CLAUDE_PID, which
# Claude Code sets for its hooks), and run as the `headersHelper` of the `conduit` MCP server
# (`conduit-hook.sh headers`) the script names the same process on every request of that
# connection (its parent: Claude Code, or a shell Claude Code started it with). With several
# Claude Code sessions in one folder, that is how Conduit tells them apart.

if [ "${1:-}" = headers ]; then
  pid=$PPID
  case "$(ps -o comm= -p "$pid" 2>/dev/null)" in
    *sh) pid=$(ps -o ppid= -p "$pid" 2>/dev/null | tr -d ' ') ;;
  esac
  case "$pid" in
    '' | *[!0-9]*) printf '{}\n' ;;
    *) printf '{"X-Conduit-Client-Pid":"%s"}\n' "$pid" ;;
  esac
  exit 0
fi

input=$(cat)
pid=${CLAUDE_PID:-$PPID}
url=${CONDUIT_HOOK_URL:-}
auth=${CONDUIT_HOOK_TOKEN:+Bearer $CONDUIT_HOOK_TOKEN}
if [ -z "$url" ] || [ -z "$auth" ]; then
  config=${CLAUDE_CONFIG_JSON:-$HOME/.claude.json}
  command -v jq >/dev/null 2>&1 && [ -r "$config" ] || exit 0
  cwd=$(printf '%s' "$input" | jq -r '.cwd // empty' 2>/dev/null)
  server=$(jq -c --arg cwd "$cwd" \
    '.mcpServers.conduit // .projects[$cwd].mcpServers.conduit // empty' "$config" 2>/dev/null)
  [ -n "$server" ] || exit 0
  url=$(printf '%s' "$server" | jq -r '.url // empty')
  auth=$(printf '%s' "$server" | jq -r '.headers.Authorization // .headers.authorization // empty')
fi
[ -n "$url" ] && [ -n "$auth" ] || exit 0
base=${url%/}
base=${base%/mcp}

out=$(printf '%s' "$input" | curl -s --fail --max-time 4 -X POST \
  -H @<(printf 'Authorization: %s\n' "$auth") \
  -H 'Content-Type: application/json' -H "X-Conduit-Client-Pid: $pid" \
  --data-binary @- "$base/api/ai/event?format=text" 2>/dev/null) || exit 0
[ -n "$out" ] && printf '%s\n' "$out"
exit 0
