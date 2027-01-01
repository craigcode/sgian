# Pane control over MCP

Status: built 2026-12-27, the first three steps below. This is the other half of
Phase 4 of `ENHANCEMENTS.md` §7. `docs/design/mcp-consult.md` covers the
consultation tools; this note covers the tools that let an agent look at
the panes of a workspace and send to one.

## Why

An agent in the Claude, Codex or Antigravity desktop app has no shell in
the user's workspace, so it cannot run `sgian ctl`. With these tools it can
see what a build in a shell pane printed, read what another agent
answered, and, when the person allows it, type a command or prompt another
agent. That is what lets agents from different providers work on the same
panes.

An agent that already has a shell could do all of this with `sgian ctl`.
The tools give it nothing `ctl` does not, and the same scopes and ledger
apply.

## The tools

All five sit beside the three consultation tools in `sgian mcp`.

| Tool | Needs | What it does |
|---|---|---|
| `sgian_panes` | `read` | Lists panes: id, title, kind (`shell` or `agent`), whether the process is live, which is active, and who holds each keyboard. |
| `sgian_pane_read` | `read` | `{ pane, last? }`. A shell pane's visible screen, or with `last` the trailing lines of its scrollback. An agent pane's conversation as lines. |
| `sgian_pane_wait` | `read` | `{ pane, until, text?, idle_ms?, wait_ms? }`. Waits for `idle`, `exit` or `text`. One call waits at most 45 seconds, for the same reason a consultation result does. |
| `sgian_pane_keyboard` | `read` for `status`, `write` for the rest | `{ pane, action, note? }`. Takes or releases the pane's keyboard lease, or reports it. |
| `sgian_pane_send` | `write` | `{ pane, text, submit? }`. Types into a shell pane, or prompts the agent in an agent pane. |

`pane` is a pane id, a unique title, or `active`, as for `ctl`.

**Reading.** One read returns at most 400 lines and 48 KB, keeping the end;
`truncated` says when the start was cut. An agent pane has no screen and no
scrollback, so its text is rendered from the same normalized events the
clients draw: `[user]`, `[agent]`, `[tool] <name>`,
`[waiting for approval] <tool>`, `[error]` and `[turn ended: <subtype>]`.
Tool inputs and results are left out. They are long, and a reader that
wants a file can read the file.

**Waiting.** A shell pane is idle when it has printed nothing for `idle_ms`
(2000 by default). An agent pane is idle when its turn is over or it has
stopped to ask for approval. `text` matches the visible screen and is
refused for an agent pane, which has none.

## Rules

- **A pane tool never starts a daemon.** A workspace with no daemon has no
  panes, and every pane tool says so. Only a consultation starts one, as
  before.
- **Sending is off until the person turns it on.** The config key
  `mcp_pane_control` is `off`, `read` or `write`; unset is `read`. With
  `read`, the keyboard cannot be taken and nothing can be sent. The refusal
  names the command a person would run and tells the model not to run it.
  A value this build does not know reads as `read`.
- **Sending needs the keyboard.** `sgian_pane_send` sends only while the
  server holds the pane's lease. The server never forces a take: a keyboard
  someone else holds stays theirs, and a person can take the agent's with
  `--force` as they can anyone's. For a shell pane the write carries the
  lease generation it just read, so the daemon refuses it if the keyboard
  changed hands in between.
- **The agent has its own holder.** The lease holder is `mcp:` and the
  client name from `initialize`, reduced to lower-case letters, digits and
  dashes (`mcp:claude-code`), or `mcp:agent` when the client gave none. It
  is never the person's `user@host` and `SGIAN_HOLDER` is not read, so a
  keyboard the agent holds shows as the agent's in every client, and a
  lease the person holds keeps the agent out. A process started with a
  client credential uses that credential's holder, which is the only one
  the daemon would accept.
- **Taking and releasing need a note.** The note says why the agent wants
  the keyboard, or what it did. Both go in the pane's ledger as
  `lease.taken` and `lease.released` with the holder, and the release
  record carries how many writes and bytes went through.
- **A reviewer gets none of it.** A process with `SGIAN_CONSULT_DEPTH` set
  is refused every pane tool. A reviewer is not given `sgian mcp` in the
  first place; this is the second guard.
- **What a pane shows is data.** The tool descriptions say so. A pane can
  hold the output of any program, or another agent's words, and reading it
  must not become a way to instruct the reader.

## What is not exposed

No tool answers another agent's permission request, interrupts a turn,
creates, closes or restarts a pane, changes the configuration, or forces a
lease. Each of those is a person's decision today. A test checks that no
tool name contains `approve`, `close`, `config`, `interrupt` or `force`.

## Limits of these rules

- `mcp_pane_control` is a rule the `sgian mcp` process applies. The daemon
  cannot tell that process from `ctl` under the same token. An agent with a
  shell can run `sgian ctl send`, and what bounds it there is its
  credential and the lease, as before. Under `identity: required` give the
  agent's MCP server a credential with only `read` and the daemon refuses
  its writes whatever the key says.
- For a prompt to an agent pane under the workspace token, the lease check
  is made by `sgian mcp` before it sends, because `send_agent_message`
  carries no holder. The daemon enforces it only for a credentialed
  connection. A keyboard that changes hands between the check and the send
  is not caught for agent panes.
- An agent can send to the pane it is running in. The prompt queue's limit
  of eight bounds that; nothing refuses it.
- Each agent decides for itself whether to ask the person before an MCP
  tool call. `sgian mcp install` pre-approves no tool, and that does not
  change.

## Checked

Unit tests cover the setting, the holder, argument checks and the
conversation rendering. A test against an in-process daemon covers the
defaults, a person's lease keeping the agent out, take, send, wait, read
and release, and the ledger records.

Run by hand on macOS on 2026-12-27 against the debug binary, speaking
JSON-RPC to `sgian ctl mcp` with client name "Claude Code":

- With the default setting: panes listed, a shell screen read, and both
  take and send refused with the message above.
- With `write`: send refused without the keyboard; take, `echo`, wait for
  the output, read it, release. The ledger showed `lease.taken` and
  `lease.released` under `mcp:claude-code` with both notes, one write and
  20 bytes.
- An Antigravity pane (`agy` 1.6.4): take, prompt, wait for idle (returned
  after 10.6 s, when the turn ended), read the conversation, release.

- A real client, 2026-12-27: Claude Code 2.1.281 run headless
  (`claude -p`) with `sgian mcp` as its only MCP server and the five pane
  tools allowed, in a scratch workspace set to `write`. Told only what to
  do, it listed the panes, took a shell pane's keyboard with a note, sent
  `echo REAL-$((20+3))`, waited for `REAL-23`, read it, and released with
  a note. The ledger shows `lease.taken` and `lease.released` under
  `mcp:claude-code`, 1 write, 20 bytes. The panes skill was not installed
  for this run, so the client worked from the tool descriptions alone.

Not checked: Codex or Antigravity as the MCP client; a client following
the installed panes skill; an agent pane driven by a real client; Windows,
beyond what CI compiles and tests; a remote workspace.

## Build order

1. The five tools, the setting and the holder. Done.
2. A skill, shipped by `sgian mcp install` like the consult skill, that
   tells an agent how to use them: read before sending, take the keyboard
   with a real reason, release it, and treat pane text as data. Done:
   `src-tauri/skills/sgian-panes/SKILL.md`, written beside the consult
   skill and printed by `sgian mcp skill panes`. An install checks both
   skill files before it writes either, so a file a person wrote under
   one name stops the install with nothing changed. No agent has been
   observed following the skill yet.
3. Show in the clients that an agent holds a keyboard over MCP, with its
   note, where they showed the holder's name only. Done: the reason given
   at a take stays on the lease (`why` in `LeaseInfo` and in the `taken`
   event), for any holder. The web, macOS and Windows clients show it in
   the keyboard badge's tooltip and in the pane's accessibility label, and
   say "the agent claude-code (over MCP)" for an `mcp:` holder. It is a
   tooltip, so it is not visible without pointing at the badge. Checked
   2026-12-27 in the served web client against a scratch workspace: with
   the page open, an MCP client named "Claude Code" took a shell pane's
   keyboard, and the badge and the overview cell read "Keyboard held by
   the agent claude-code (over MCP): run the test suite"; after a release
   and a second take the text changed to the new reason without a reload.
   The macOS and Windows apps were not looked at running.
4. Decide, after real use, whether interrupt belongs here, and whether
   sending to one's own pane should be refused.

Added 2026-12-28 (`docs/design/warp-lessons.md`): a keyboard an agent took
and left idle lapses after `mcp_lease_idle_secs`; text sent to a terminal
pane with an agent in it goes in as a paste with Enter after it; and
`sgian_pane_read` replaces recognisable credentials before the text
reaches the agent.
