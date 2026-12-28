# An ACP client

Status: all three steps of the build order are done (2026-12-27): the
protocol module, `src-tauri/src/acp.rs`, the backend that runs it for
Antigravity panes when `agent_antigravity_transport` is `acp`, and a check
in the Mac app. The default is unchanged, so a pane's behaviour changes
only for someone who sets the key. The message
shapes were checked against the installed Antigravity CLI, `agy` 1.6.4;
what was not checked is listed at the end.

This is step 5 of the build order in `codex-app-server.md`.

## Why

An Antigravity pane today runs one `agy --output-format stream-json -p=…`
process per turn (`agent_stream.rs`, `ANTIGRAVITY_BACKEND_ADAPTER`). That
has the costs the Codex `exec` path had:

- **No approvals.** The print mode cannot ask. A pane either uses the
  person's own Antigravity permission settings or passes a mode that
  approves a whole class of action.
- **Interrupt is a kill.**
- **Every turn starts cold.**
- **No usage reading.** The usage badge is empty for Antigravity panes.

`agy acp` is a long-lived stdio server that speaks the Agent Client Protocol
(ACP), JSON-RPC 2.0 with one message per line. ACP is not Antigravity's own:
other agents speak it too, so one client module can serve several backends.
Antigravity is the first because it is installed here and can be checked.

## What was checked

A probe ran `agy acp --disable-telemetry` in an empty scratch directory,
declaring no client capabilities (`fs` read and write false, `terminal`
false):

- **The handshake can be written in one go.** `initialize` and
  `session/new` were sent before reading anything. Both answered, in
  order, in 0.7 s. Closing stdin ends the process with exit code 0.
- **`initialize`** returned `protocolVersion: 1`, `agentInfo` (name and
  version), `agentCapabilities` and `authMethods`. The capabilities appear
  twice, in camelCase and snake_case; Sgian reads camelCase. (An earlier
  `agy` reported version 2 with a version 1 shape. 1.6.4 reports 1.)
- **`session/new`** with `cwd` and `mcpServers: []` returned `sessionId`,
  `modes` (`default`, `accept-edits`, `auto`, `plan`), `models` (23 entries
  and a `currentModelId`) and `configOptions` (`model`, `thought_level`,
  `mode`).
- **A turn** is the request `session/prompt`; its response ends the turn
  with `stopReason` (`end_turn`, `cancelled`) and a `usage` object. In
  between come `session/update` notifications, told apart by
  `update.sessionUpdate`: `agent_message_chunk` (text, with a `messageId`),
  `tool_call`, `tool_call_update`, `usage_update` (`used`, `size`),
  `session_info_update` (a title), `available_commands_update`,
  `current_mode_update` and `config_option_update`.
- **An approval** arrives as the request `session/request_permission`.
  Asked to create a file, Antigravity sent `tool_call` (`kind: "edit"`,
  `title`, `locations`, `rawInput`), then the request with the same tool
  call plus a diff, and two options: `allow` (`kind: "allow_once"`) and
  `deny` (`kind: "reject_once"`). The probe chose `deny`. The tool call
  failed with "user denied permission", the turn ended with `end_turn`, and
  no file was written. The request id was the JSON string `"1"`.
- **Cancel** is the notification `session/cancel`. Sent during a streaming
  reply, the `session/prompt` response came back at once with
  `stopReason: "cancelled"`.
- **Resume** works two ways in a new process. `session/load` replays the
  whole conversation as `user_message_chunk` and `agent_message_chunk`
  updates before it answers. `session/resume` answers with no replay. An
  unknown session id gets error `-32002` from either.
- **Mode and model** can be set on an open session: `session/set_mode` with
  `modeId`, `session/set_model` with `modelId`, and
  `session/set_config_option` with `configId` and `value`. Each returned a
  result and was followed by an update notification.
- **An unknown method** gets error `-32601`.

## The shape of the build

Two parts, as with Codex:

1. A protocol module, `src-tauri/src/acp.rs`, that knows nothing about
   panes: the handshake lines, encoders for the requests Sgian sends, and a
   function that turns one incoming line into Sgian events, an approval
   request, a usage reading or a reply to send. It is written for ACP, not
   for Antigravity. Anything Antigravity adds sits under `_meta` and is
   read only where this note says so.
2. A backend in `agent_stream.rs` that uses it, the same way
   `CodexAppServer` uses `codex_app_server.rs`: one process per pane, the
   handshake before the session is committed, and a fallback.

The backend kind is runtime-only, as `CodexAppServer` is: a pane's backend
is still recorded as `antigravity`, and the transport is a property of the
running session.

## Process and handshake

The pane spawns `agy acp --disable-telemetry` in the pane's cwd and keeps
it for the life of the session. `--disable-telemetry` is always passed:
Sgian adds no telemetry of its own and does not switch an agent's on.

Two requests open the session:

1. `initialize` with `protocolVersion: 1`,
   `clientInfo: { name: "sgian", title: "Sgian", version }` and
   `clientCapabilities` with `fs.readTextFile`, `fs.writeTextFile` and
   `terminal` all false. This is the only line written at start.
2. `session/new` with `cwd` and `mcpServers: []`, or `session/resume` or
   `session/load` with the saved session id when the pane has one. It is
   written when the `initialize` result arrives, because that result says
   which of the two ways to resume the agent has. (Antigravity accepts
   both requests written together; waiting costs well under a tenth of a
   second.)

The capabilities are false because the agent has its own file and shell
tools, and they are the ones its permission settings govern. Serving the
agent's file reads and terminals from Sgian is a separate piece of work
(see "Not doing").

`mcpServers` is empty: the agent loads the MCP servers from its own
configuration, which Sgian does not read or change.

The handshake must produce an `initialize` result with a `protocolVersion`
and a session result with a `sessionId` within 10 seconds, judged by shape.

## Sign-in

Sgian never signs in for the person and never handles a token. If the
agent answers `session/new` with an authentication error, the pane falls
back to the print path and the `error` event says to sign in with the
agent's own command (`agy acp --login`, or `agy` in a terminal). Sgian does
not call `authenticate` and does not show `authMethods`.

## Permission modes

| Pane mode | ACP mode | Effect |
| --- | --- | --- |
| manual (default) | `default` | Asks before edits and commands, per the person's Antigravity settings. Each question is a card in the pane. |
| `plan` | `plan` | Plans; does not act. |
| `acceptEdits` | `accept-edits` | Edits in the workspace without asking; asks for the rest. |
| `auto` | `auto` | Antigravity approves edits and safe commands itself and asks before irreversible ones. |
| `dontAsk`, `bypassPermissions` and aliases | none; the process is started with `--dangerously-skip-permissions` | Only when the person chose it for the pane. Never a default. |

The mode is set with `session/set_mode` straight after the session opens,
and only when it is not `default`. If the agent does not list the mode in
`modes.availableModes`, the pane stays on the agent's default and says so.

A pane's model, when it names one, is set with `session/set_model`. If the
agent's `models` list does not hold that id, the pane keeps the agent's
current model and says so.

## Sending a prompt

`session/prompt` with `sessionId` and `prompt: [{ type: "text", text }]`.
The request id is kept as the turn's id: the turn is running from the
moment the request is written until its response arrives.

## Steering and the prompt queue

ACP has no way to add to a running turn, so every prompt sent during a turn
goes on the queue that is already there, and is sent when the response to
the running `session/prompt` arrives. Nothing in the queue changes.

## Approvals

`session/request_permission` maps onto the existing `permission_request` /
`permission_resolved` flow, so the clients' approval cards work unchanged.

- `tool_name` is the tool call's `kind` (`edit`, `execute`, `read`,
  `fetch`, `other`, …), and the input holds `title`, `locations`,
  `rawInput` and any diff from `content`.
- Allow answers with the option whose `kind` is `allow_once`. Deny answers
  with the one whose `kind` is `reject_once`. The reply is
  `{ outcome: { outcome: "selected", optionId } }`.
- If there is no `allow_once` option, the request cannot be allowed from
  the card and is answered as a denial with a notice. If there is no
  `reject_once` option, a denial answers `{ outcome: "cancelled" }`.
- `allow_always` and `reject_always` are not offered: approval in Sgian is
  per action.
- The request id is kept as the JSON value it arrived as and sent back
  unchanged.
- A timeout, a closed session or a dead process denies, as now. An
  interrupt answers any open request with `{ outcome: "cancelled" }`,
  which is what the protocol asks of a client that cancels.

Any other request from the agent (`fs/*`, `terminal/*`, anything unknown)
gets JSON-RPC error `-32601`, so the agent is never left waiting. With the
capabilities off it should not send them.

## Events

| From the agent | Sgian event |
| --- | --- |
| `session/new` or `session/resume` result | `session` with `session_id` and `model` (`models.currentModelId`) |
| `agent_message_chunk`, first with a new `messageId` | `message_start`, then `text_delta` |
| `agent_message_chunk`, same `messageId` | `text_delta` |
| a different `messageId`, a tool call, or the end of the turn | `message_complete` for the open message |
| `tool_call` | `tool_use`, name from `kind`, input from `title`, `locations` and `rawInput` |
| `tool_call_update` with `status` `completed` or `failed` | `tool_result` (`failed` is an error) |
| `tool_call_update` with `pending` or `in_progress` | none |
| `usage_update` | context fill for the usage badge |
| `session/prompt` result | `turn_complete`, `subtype` from `stopReason` |
| `session/prompt` error | `error`, then `turn_complete` with subtype `failed` |
| `user_message_chunk` | dropped; Sgian has already recorded the prompt |
| `agent_thought_chunk`, `plan` | not shown at first |
| `session_info_update`, `available_commands_update`, `current_mode_update`, `config_option_update` | ignored |

`stopReason` maps as: `end_turn` to `completed`; `cancelled` to
`interrupted`; `max_tokens`, `max_turn_requests` and `refusal` to `failed`,
with the reason in an `error` event first.

A chunk with no `messageId` belongs to the open message, or starts one.
Only `text` content is shown; other content types in a chunk are dropped.

## Usage

`usage_update` carries `used` and `size` in tokens. Their ratio is the
context reading in the pane's `agent_usage` record, the one Claude and
Codex feed, so the badge shows `model · N% context` with no client change.
No `size`, no percentage.

ACP has no rate-limit reading, so an ACP pane shows none. Antigravity's
per-turn token counts (under `_meta.antigravity.turnUsage`, and in the
`session/prompt` result) are not kept: the badge has no place for them.

## Interrupt and resume

- **Interrupt:** the notification `session/cancel` with the session id,
  after answering any open approval with `cancelled`. The response to the
  running `session/prompt` then ends the turn as `interrupted`. With no
  turn running the interrupt is refused, as now. If the agent never
  answers, restarting the pane ends the process; there is no automatic
  kill yet.
- **Resume:** `session/resume` when the agent lists it under
  `sessionCapabilities`, because it does not replay. Otherwise
  `session/load` when `loadSession` is true, with every update dropped
  until its response arrives: the pane already has the transcript. If the
  agent does not know the session (`-32002`, or any error), the pane sends
  `session/new` on the same connection and says a new conversation was
  started.

The session id is saved the way the print path saves the conversation id.
Whether the two are the same store is in the list at the end.

## Fallback

If the binary has no `acp` subcommand, exits early, or the handshake fails
or times out, the pane falls back to the print path and says why in an
`error` event. It stays on the print path until it is closed or restarted;
a restart tries ACP again.

## Opt-in first

A config key `agent_antigravity_transport` (`print` | `acp`) and
`SGIAN_ANTIGRAVITY_TRANSPORT` choose the transport; the key wins. The
default stays `print` until the ACP path has had real use. Consultation
panes stay on the print path: they are read-only and one-shot.

## Other ACP agents

The module is the same for any agent that speaks ACP over stdio. Adding
one is a row, not a module: the command to run, the flags that start its
ACP server, and how its modes map to pane modes. Candidates are the Gemini
CLI and the agents in the public ACP registry.

None is added in the first build. Each needs its own check against the
installed binary, as Antigravity had here, and each is added only as the
unmodified binary with the person's own login. Sgian does not download
agents or adapters from the registry.

## Not doing

- Calling `authenticate`, or reading the agent's credentials or settings.
- Passing `--dangerously-skip-permissions` for any mode but the one the
  person chose for the pane.
- The client-side file and terminal methods (`fs/read_text_file`,
  `fs/write_text_file`, `terminal/*`). Running an agent's commands in a
  Sgian pane is what `execution-grants.md` does for Kranz workers; doing it
  for an interactive pane is later work with its own note.
- Images, audio and embedded context in a prompt, though the agent accepts
  them.
- `session/list`, `session/fork`, `session/close` and extra directories.
- Slash commands from `available_commands_update`, the thinking-level
  option, and showing thoughts or plans. Possible later.
- Passing MCP servers to the agent.

## Build order

1. The protocol module with tests, from fixtures written by hand from the
   probe (real captures hold local paths and a model list). No behaviour
   change. Built.
2. The long-lived backend behind `agent_antigravity_transport`, with
   approvals, interrupt, resume, context usage and the fallback, tested
   against a fake agent as the Codex backend is. Built. Opening a session
   and resuming it after a restart were also run against the real `agy`
   (no prompt was sent).
3. A check in a running client: a turn, an approval allowed and one
   denied, an interrupt, a queued prompt, a restart that resumes. Done
   in the Mac app; the results are below.

## Checked in the Mac app

Run on 2026-12-27 against `agy` 1.6.4 with `agent_antigravity_transport`
set to `acp`, in a debug build of the Mac app.

- A turn streams and ends, and the sidebar shows the model and context fill.
- A file write asks for approval (`kind: "edit"`); allowing it writes the file.
- A shell command asks for approval (`kind: "execute"`, with the command in
  `raw_input.CommandLine`); denying it runs nothing and the turn ends.
- A prompt sent during a turn waits under "Next" and runs when the turn ends.
- Interrupt ends a running turn, and ends a turn that has an approval open,
  without writing the file. The `agy acp` process stays and the next prompt
  is answered with the conversation intact.
- Restarting the pane starts a new `agy acp` that resumes the conversation.
- A session started over ACP resumes in print mode, and the turns taken
  there are present when the pane goes back to ACP. A pane that falls back
  keeps its conversation.

Seen in that run and fixed since:

- An interrupted turn had no marker in the conversation. Each client now
  writes "Interrupted" where the turn stopped.
- The composer placeholder offered "Add to this turn" during a turn, though
  an ACP pane can only queue. It now reads "Message the agent while it
  works".
- A Markdown link in agent text was shown as source in the Mac app, which
  drew agent text as plain text. It now draws inline Markdown; a link opens
  only if it is a plain web link.
- In print mode the turn footer showed a time that grew across turns
  (`289.8s`, then `331.9s`): `agy` counts from the session's start. The
  figure is no longer shown.

## Still to verify

- What an expired or missing sign-in looks like on `session/new`.
- `agent_thought_chunk` and `plan` updates were not seen in these turns.
- Whether `session/set_mode` before the first prompt holds for the whole
  session, and what `auto` asks about in practice.
- Windows: `agy acp` was run on macOS only.
