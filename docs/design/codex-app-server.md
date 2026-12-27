# Codex over the app-server

Status: steps 1 to 4 of the build order are built (2026-12-26): the
protocol module, `src-tauri/src/codex_app_server.rs`, the long-lived
backend that uses it, the prompt queue with steering, and Codex usage in
the usage badge, all with tests.
The backend is opt-in, so Codex panes run `codex exec` unless
`agent_codex_transport` says otherwise; the queue is for every agent pane.
Checked against the installed Codex 0.179.0: a turn, a declined command
approval, a restart that resumed the thread, an interrupt, a prompt
steered into a running turn, and a usage reading. What is still unverified
is listed at the end.

## Why

A Codex pane today runs one `codex exec --json` process per turn
(`agent_stream.rs`, `CODEX_BACKEND_ADAPTER`). That has four costs:

- **No approvals.** `exec` cannot ask. So the default mode runs Codex in a
  read-only sandbox, and letting it write means `workspace-write` with
  nobody asked.
- **No steering.** A second prompt while a turn runs is rejected
  ("agent turn already in progress").
- **Interrupt is a kill.** The turn's process is signalled and the turn is
  reported as interrupted.
- **Every turn starts cold.** Each process loads config and starts its MCP
  servers again (about 0.6 s here before the model is called).

`codex app-server` is the long-lived JSON-RPC server the Codex desktop app
and IDE extension use. Over stdio it offers threads, turns, steering,
interrupts and approval requests, which closes all four.

## What was checked

A probe ran `codex app-server` in an empty scratch directory with a
read-only sandbox and `approvalPolicy: "on-request"`:

- **The handshake can be written in one go.** `initialize`, the
  `initialized` notification and `thread/start` were sent before reading
  anything. The thread id came back in 0.8 s. Closing stdin ends the process
  with exit code 0.
- **A turn** arrives as `turn/started`, then per item `item/started`,
  `item/agentMessage/delta` (for text) and `item/completed`, then
  `thread/tokenUsage/updated` and `account/rateLimits/updated`, then
  `turn/completed` with `status`.
- **An approval** arrives as a server request. Asked to create a file, Codex
  sent `item/started` for the command, then
  `item/commandExecution/requestApproval` with the command, cwd and a reason.
  The probe replied `{"decision": "decline"}`; Codex sent
  `serverRequest/resolved`, completed the item with `status: "declined"` and
  told the user it was refused. Nothing ran.
- **Server request ids are JSON numbers** (the first was `0`). A reply must
  carry the id back in its original type.
- **The user's Codex hooks still run** (`hook/started`, `hook/completed`), so
  hook-based status keeps working.
- **Analytics are off by default** for the app-server
  (`--analytics-default-enabled` turns them on; Sgian never passes it).

The protocol's own schema comes from
`codex app-server generate-json-schema --out <dir>`: 110 client requests, 10
server requests and 88 notifications in 0.179.0. Sgian uses a small part.

## Process and handshake

The pane spawns `codex app-server` (stdio is the default transport) in the
pane's cwd and keeps it for the life of the session, like the Claude and
Droid backends (`per_turn_process: false`). The initial stdin is three
lines:

1. `initialize` with `clientInfo: { name: "sgian", title: "Sgian", version }`.
2. the `initialized` notification.
3. `thread/start`, or `thread/resume` when the pane has a saved session id.

`clientInfo.name` becomes part of the user agent Codex sends to its
provider. It names the client program and nothing about the person or the
workspace.

`thread/start` carries `cwd`, `model` (when the pane names one),
`approvalPolicy` and `sandbox`. Threads are not ephemeral, so they resume.

## Permission modes

The effective mode names shown on a pane stay as they are; what changes is
that the modes below the bypass one can now ask.

| Pane mode | Sandbox | `approvalPolicy` | Effect |
| --- | --- | --- | --- |
| manual (default) | `read-only` | `on-request` | Reads freely; asks before anything that writes or leaves the sandbox. |
| `plan` | `read-only` | `never` | Cannot write and cannot ask to. |
| `acceptEdits` | `workspace-write`, writable root = cwd | `on-request` | Edits inside the checkout; asks to go beyond it. |
| `auto`, `dontAsk` | `workspace-write`, writable root = cwd | `never` | As today: no questions, failures go back to the model. |
| `bypassPermissions` and its aliases | `danger-full-access` | `never` | Only when the person chose it for the pane. Never a default. |

The default stays read-only, as it is with `exec`. The gain is that a person
can now approve one write at a time instead of switching the whole pane to
`workspace-write`.

## State

The adapter table in `agent_stream.rs` is a set of pure functions
(`encode_user_message(seq, text)`). The app-server needs three things they
do not have:

- the **thread id**, which is the session id `AgentShared` already keeps;
- the **active turn id**, new in `AgentShared`, set on `turn/started` and
  cleared on `turn/completed`;
- a **request id counter**, which the existing `AGENT_INTERRUPT_SEQ` covers.

So the encode functions take a small context (`session_id`, `turn_id`) and
may refuse (no thread yet, no turn to interrupt). The other backends ignore
it.

## Sending a prompt

`turn/start` with `threadId`, `input: [{ type: "text", text }]` and
`clientUserMessageId` set to the client's `message_id`.

The handshake finishes before the session is committed, so the thread is
open by the time a prompt can be sent. If the handshake fails, the prompt
goes through the fallback instead.

## Steering and the prompt queue

A prompt sent while a turn runs is no longer an error:

- **Codex over the app-server:** `turn/steer` with `threadId`,
  `expectedTurnId` and the input, when nothing is already waiting (a prompt
  never jumps ahead of queued ones). Codex answers with the turn id; the
  prompt's `user_message` event, marked `steered`, is written then. If
  Codex refuses because the turn has just ended ("no active turn to
  steer"), the prompt goes to the front of the queue. A steer sent before
  the turn's id is known is queued.
- **Every other backend:** the prompt goes on the queue and is sent as a
  turn of its own when the running one ends.

The queue is per pane, in memory, bounded (8 prompts, each under the
existing size cap) and visible: the snapshot lists the queued prompts
(`agent_queues`), an `agent_queue` event reports each change, and a client
can remove one (`remove_queued_agent_message`). It does not survive a
daemon restart, and it goes when the pane is closed or restarted or its
process exits. An interrupt stops the turn and leaves the queue alone, so
the next prompt starts; a person who wants neither removes what is queued.

The daemon's loop sends the next prompt: every pass it looks for a live
pane with something waiting and no turn running, and hands those to a
short-lived thread (sending can take a checkpoint first). A prompt that
cannot be sent when its turn comes is dropped with an `error` event.

When Codex is steered mid-message, it starts a new `agentMessage` item
without completing the one it was writing. The pane shows that as a new
message start, which closes the old one.

## Approvals

Server requests map onto the existing `permission_request` /
`permission_resolved` flow, so the clients' approval cards work unchanged.

| Server request | Sgian |
| --- | --- |
| `item/commandExecution/requestApproval` | `permission_request`, `tool_name: "command_execution"`, input `{ command, cwd, reason }`. Reply `accept` or `decline`. |
| `item/fileChange/requestApproval` | `permission_request`, `tool_name: "file_change"`, input from the `fileChange` item already announced, plus `reason` and `grantRoot`. Reply `accept` or `decline`. |
| `item/permissions/requestApproval` | Declined, with a notice. Granting a wider permission profile is a larger choice than one action and needs its own card. |
| `item/tool/requestUserInput` | Cancelled at once with a notice, as Droid's `ask_user` is today. Structured questions are later work. |
| `mcpServer/elicitation/request` | Declined. |
| `account/chatgptAuthTokens/refresh`, `attestation/generate` | JSON-RPC error. Sgian never handles tokens. |
| `applyPatchApproval`, `execCommandApproval` (older shapes) | Declined. |
| anything else | JSON-RPC error `-32601`, so Codex is never left waiting. |

The request id is kept as the JSON value it arrived as and sent back
unchanged. A timeout, a closed session or a dead process declines, as now.

`acceptForSession` is not offered at first: approval in Sgian is per action.

## Events

| From Codex | Sgian event |
| --- | --- |
| `thread/started` | `session` with `session_id` and `model` |
| `turn/started` | none; records the turn id |
| `item/started` `agentMessage` | `message_start` |
| `item/agentMessage/delta` | `text_delta` |
| `item/completed` `agentMessage` | `message_complete` |
| `item/started` / `item/completed` `commandExecution` | `tool_use` / `tool_result` (`declined` and non-zero exits are errors) |
| `fileChange`, `mcpToolCall`, `webSearch` items | `tool_use` / `tool_result` under those names |
| `item/*` `userMessage` | dropped; Sgian has already recorded the prompt |
| `error` | `error`; not the end of the turn while `willRetry` is true |
| `turn/completed` | `turn_complete`, `subtype` from `status` (`completed`, `interrupted`, `failed`) |
| `thread/tokenUsage/updated` | context fill for the usage badge |
| `account/rateLimits/updated` | the rate-limit window (`usedPercent`, `resetsAt`) for the usage badge |

Reasoning items are not shown at first. Everything else (MCP startup,
skills, hooks, account, remote control, realtime) is ignored.

The last two rows give Codex usage tracking through the binary's own
protocol. The credit balance in the same notification is not kept or shown.

The readings go into the pane's `agent_usage` record, the one Claude Code's
status line feeds, so every client shows them with no change:

- **Model:** the thread's model, known as soon as the thread opens.
- **Context:** the last request's input tokens against the model's context
  window, as a percentage. No window size, no percentage.
- **Rate limits:** Codex sends a primary and a secondary window. Each goes
  by its length: 300 minutes is the five-hour reading and 10080 the
  seven-day one. A window with no length goes by position. Any other
  length is left out, because the badge has no honest label for it. (The
  account checked has a weekly primary window and no five-hour one.)
- Codex can report other quotas, each with a `limitId`. Only the account's
  own (`codex`, or none) is read; another would overwrite it with numbers
  that mean something else.

Codex's updates are sparse, so each is merged into the last reading. The
reading goes with the pane. Only app-server panes have one: `codex exec`
does not report rate limits.

## Interrupt and resume

- **Interrupt:** `turn/interrupt` with the thread and turn ids;
  `turn/completed` with `status: "interrupted"` follows and ends the turn.
  An approval that is open at that moment is declined with reason
  `interrupted`. An interrupt sent before Codex has reported the turn's id
  is refused, and can be sent again. If Codex never answers an interrupt,
  restarting the pane ends the process; there is no automatic kill yet.
- **Resume:** `thread/resume` with the saved thread id in place of
  `thread/start`. If Codex does not know the thread, the pane starts a new
  one and says so.

## Version pinning and fallback

The app-server is marked experimental, so the pane judges by shape, not
version number. The handshake must produce an `initialize` result with a
`userAgent` and a `thread/start` result with `thread.id` within 10 seconds.
If the binary has no `app-server`, exits early, or the handshake fails, the
pane falls back to `codex exec` and says why in an `error` event. It stays
on `exec` until it is closed or restarted; a restart tries the app-server
again. A refused `thread/resume` is not a failed handshake: the pane sends
`thread/start` on the same connection.

The handshake runs before the session is committed, off the store lock, so
the thread is open by the time the pane exists and a prompt never has to
wait for it.

The Codex version from `userAgent` is logged when the process answers. Each version
checked gets a fixture of its message shapes in the tests, written by hand
from the schema (real captures hold account details).

## Opt-in first

A config key `agent_codex_transport` (`exec` | `app-server`) and
`SGIAN_CODEX_TRANSPORT` choose the transport; the key wins. The default stays `exec` until
the app-server path has had real use, then flips. Consultation panes stay on
`exec`: they are read-only and one-shot.

## Not doing

- Reading anything under `~/.codex` (auth, config) from Sgian.
- `--analytics-default-enabled`.
- The websocket and daemon transports (`--listen ws://`, `app-server daemon`)
  and Codex remote control.
- `thread/fork`, `review/start`, realtime and the plugin and filesystem
  requests. Possible later, each on its own merits.

## Build order

1. The protocol module: handshake, encoders, event and request mapping, with
   tests. No behaviour change. Built.
2. The long-lived backend behind `agent_codex_transport`, with approvals,
   interrupt, resume and the fallback. Built.
3. The prompt queue and steering, in the daemon, the wire contract and the
   clients. Built.
4. Codex usage in the usage badge. Built.
5. The ACP client (Antigravity and the registry agents), in a note of its
   own: `acp-client.md`. Its protocol module is built; its backend is not.

## Still to verify

- The queue list and the Queue button in a running client. The web and
  macOS code is covered by tests, not by a look at the app; the Windows
  code is compiled by CI only.
- The writable root under `workspace-write`. The module sends the pane's
  cwd as the thread's `cwd` and no explicit root, on the understanding that
  Codex makes the cwd writable in that mode. The `exec` path pins the root
  explicitly; if the app-server needs the same, it goes in `sandboxPolicy`
  on `turn/start`.
- The decline shapes for `item/permissions/requestApproval` (an empty
  grant) and `item/tool/requestUserInput` (no answers) come from the schema
  and have not been seen live.
- `thread/resume` after a daemon restart. (After a pane restart it works:
  the resumed thread recalled an earlier answer.)
- An accepted approval against the real Codex. The tests accept one against
  the fake; the live check only declined.
- The app-server on Windows (it has sandbox setup requests of its own).
