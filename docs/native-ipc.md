# Native client IPC contract

Sgian's desktop clients are intentionally thin. The Rust daemon owns workspace
state, PTYs, agent processes, scrollback and persistence; a client discovers the
workspace endpoint and communicates over authenticated JSON IPC.

This document records the stable subset used by the native macOS and Windows
clients. The authoritative server types remain
`DaemonRequest`, `DaemonEvent` and `WorkspaceSnapshot` in
`src-tauri/src/lib.rs`.

## Endpoint discovery

Native clients may ask the bundled helper to start/locate the daemon and return
non-secret discovery metadata:

```text
sgian ctl --workspace <path> --json ipc-endpoint
sgian ctl --machine <name> --json ipc-endpoint
```

The response includes `transport` (`"unix_socket"`, `"named_pipe"`, or
`"tcp_loopback"`), the concrete `endpoint`, `token_path`, the canonical
`workspace`, `workspace_key`, `protocol_version`, supported native client
capabilities, and optional `loopback_port` (present when the daemon has
`remote_loopback_port` / `--listen-loopback` enabled on `127.0.0.1`). It never
includes a raw token. On Windows, `endpoint` for local workspaces is the
owner-SID-scoped `\\.\pipe\...` name produced by the same Rust function used by
the daemon. When `--machine <name>` is passed, the CLI discovers the remote
daemon over SSH, starts or reuses a client-owned `ssh -N -L` tunnel under
`runtime/m-<first 24 hex digits of the destination ID>/`, and returns the local forwarded endpoint (`"unix_socket"`
on macOS/Linux or `"tcp_loopback"` `127.0.0.1:<port>` on Windows) with
`workspace_key: "machine:<name>"`. When the standard macOS path would
require 104 or more UTF-8 bytes before its terminator, both clients use a
short destination-specific directory under Darwin's private per-user
temporary root. The directory also depends on the application support root.

For Windows forwarded TCP endpoints, discovery returns `tunnel_process`
with the local helper's `pid` and creation `FILETIME` in `created`.
Clients must verify that process and the server half of each established
loopback connection before writing the hello. A port or PID by itself does
not identify the peer. If identity is missing or no longer matches, discard
the connection and rediscover the machine.

The macOS client also knows the stable Unix layout directly: canonicalize the
workspace, compute the 64-bit FNV-1a key, resolve the current/legacy application
support directory, read `daemon.token`, and connect to `daemon.sock`.

The macOS app asks its bundled Rust helper to run `ctl --workspace <path> sync
off` when no daemon is reachable. The Windows app uses `ipc-endpoint`, which
performs the same startup and legacy-data migration work before returning.

## Saved machine credentials and migration

A destination ID is the lowercase SHA-256 digest of six UTF-8 fields joined
by one NUL byte in this order. The fields are the saved name, transport
(default `ssh`), host, port in decimal, workspace and managed target.
Missing optional fields contribute an empty string. A machine's managed
credential is `machines/<destination ID>.token`. The login Keychain and
Windows vault use account `machine:v2:<destination ID>`. Discovery and
machine edits share the lock `machines/<name>.lock`. Native helpers receive
`SGIAN_MACHINE_DESTINATION` so a concurrent change fails before authentication.
Reconnecting to a different destination requires selecting it again.
Background macOS summaries only use the polled machine's own credential.

**After upgrading**, re-enter each saved machine credential once in Settings
or repeat `sgian ctl machine add` with its original destination and
`--token-stdin`. A configured `--token-file` continues to work if it passes
the checks below. The clients ignore older name-only tokens, vault entries
and tunnel paths because the name may have been reassigned. They leave
those legacy entries in place. Revoke obsolete credentials on the original
daemon. Changing an existing name to point at another destination through
`ctl machine add` requires explicit `--token-stdin` or `--token-file`.
On Windows, changing or forgetting a vault entry works even when the
current credential is expired or lacks admin scope. Forgetting a vault
entry leaves any configured token file in effect. Only a missing Keychain or
Windows vault entry permits fallback. A locked, inaccessible or malformed
entry stops connection setup so the client cannot silently acquire a
different identity.

A supplied `SGIAN_CLIENT_TOKEN` takes precedence over
`SGIAN_CLIENT_TOKEN_FILE`. An invalid explicit override stops the connection.
Token files must be regular files owned by the current user. Symlinks
and Windows reparse points are refused. Use mode `0600` on Unix. Windows
allows the user, SYSTEM and Administrators. Sgian creates new Windows token
files with the current user as owner and a protected access list granting
only that user access. It does not change ownership of existing files.
The file limit is 4,098 bytes
including line endings. Its first line must contain a nonempty UTF-8
credential of at most 4,096 bytes.

## Authentication and wire format

Every connection begins with one newline-terminated JSON hello:

```json
{"type":"hello","version":1,"token":"<workspace token>","client_token":"<optional per-client credential>"}
```

The daemon answers with an `IpcResponse`. The native client deliberately uses
the compatibility v1 wire: one newline-delimited request and response per
connection. `client_token` is additive (docs/design/client-identity.md): a
credential issued by `ctl identity issue` names the connection, fixes its
holder and limits it to its scopes (`read`, `write`, `admin`); with one, the
workspace token may be empty, which is how a client on another machine
connects over an SSH-forwarded socket. On opt-in loopback TCP listeners
(`remote_loopback_port` on `127.0.0.1`), `client_token` is **mandatory** and a
bare workspace `token` without `client_token` is rejected. A presented
credential is held to: a
revoked or unknown one is refused even beside a valid workspace token, and
a revocation cuts a live connection at its next request. Hook and
status-line reports (`agent_signal`, `agent_status`) are reads for the
workspace token but need `write` from a credential. The hello response carries
`identity` (`credential`, `holder`, `scopes`, `root`, `identity_policy`).
Under `identity: required` the workspace token has `read` and `admin` only.
The daemon checks the current policy on each request, including `whoami`
on an existing framed connection. Revocation and expiry stop live
subscriptions even if saving the credential file fails. A failed revoke
reports that it took effect in memory only. The daemon retries the save
on its expiry timer. Confirm that the revoke succeeds before restarting.
The daemon retains at most 256 active credentials and the 256 most recently
issued inactive credentials in `clients.json`. It closes expired streams
before pruning those records. Removing an inactive record leaves its token
unknown and unusable.
A refused request says `read-only credential: '<scope>' scope required for
<command>`; clients show it as the same read-only notice a lease refusal
gets. Clients read `SGIAN_CLIENT_TOKEN` (or `SGIAN_CLIENT_TOKEN_FILE`), then
a per-workspace stored credential (macOS login Keychain, Windows credential
vault), and take their holder from the hello.
A subscription sends `{"command":"subscribe"}` after the hello and
then receives newline-delimited events until disconnect. The native client
advertises `subscribe-ack`; when the daemon advertises the same capability, the
first event confirms registration before the client treats the stream as live.
Older daemons retain the historical acknowledgement-free behavior. The daemon's
v2 framed wire remains available for clients that need persistent request
connections.

Responses have this envelope:

```json
{"ok":true,"result":{},"error":null}
```

Clients must ignore additive object fields and unknown event tags. Agent events
carry a monotonically increasing per-pane `seq`; clients discard replayed events
whose sequence is not newer than the last applied sequence.

## Native client requests

`get_config` returns the effective configuration a settings form edits,
including the coordination keys a form may not show (`lease_policy`,
`agent_probe_interval_ms`, `kranz_bin`, `identity`, `scrub_env`,
`worktree_dir`, `auto_checkpoint`).
`write_config` replaces the workspace file with the payload, with one rule a
client can rely on: a key the payload omits keeps its current value, and a
key it carries, including an explicit `null`, `[]` or `{}`, replaces it. A
form should still load before it lets anyone save. Agent profiles name their
fields `agent_backend` and `agent_model`; unknown profile fields are
rejected.

The native clients currently use:

- `ping`, `bootstrap_workspace`, `subscribe`
- `update_workspace_layout`, `get_config`, `write_config`
- `create_pane`, `close_pane`, `rename_pane`
- `ensure_pane_terminal`, `restart_pane_terminal`
- `write_to_pane`, `resize_pane_terminal`, `set_active_pane`
- `create_agent_pane_with_spec`, `send_agent_message`
- `agent_approval`, `interrupt_agent`, `remove_queued_agent_message`

Daemons advertising the `lease` capability also accept
`take_lease {pane_id, holder, force?, why?}`, `release_lease {pane_id, holder,
note}`, `lease_status {pane_id}`, and `send_input_as {pane_id, input, holder}`;
the bootstrap snapshot carries a `leases` map for held panes and subscribers
receive `lease_state` events. A held lease's `LeaseInfo`, and the `taken`
event, carry `why` when the holder gave a reason (additive; absent
otherwise). Clients show it beside the holder, and name a holder that
starts with `mcp:` as an agent writing through `sgian mcp`. `write_to_pane` carries no holder and is refused
while a pane is held, so a client that wants to type into a held pane must
take the lease and use `send_input_as`. The daemon publishes a take,
forced takeover or release only after writing the ledger and the workspace.
If either write fails, the previous holder and generation remain in effect.
See [Keyboard lease and session ledger](design/keyboard-lease-and-ledger.md).

`send_agent_message`, `agent_approval`, `interrupt_agent` and
`remove_queued_agent_message` accept optional top-level `holder` and
`generation` fields. Use the generation from `lease_status`, a successful
take or the `taken` event. An issued credential supplies its own holder.
Conflicting declarations fail. With a workspace token, a held pane requires
the matching holder. An unheld pane accepts these requests without a
generation under the open lease policy. Under the required policy, take the
keyboard first. A supplied generation must still be current. The daemon
keeps ownership stable through dispatch. Retry a lease change if an agent
command is still in progress.
Both `ctl send` and `ctl interrupt` accept `--as HOLDER` and
`--generation N` for agent panes.

For ordinary ledger listing, send `pane_ledger` with `verify: false`.
The response contains `records` in ascending order. When `next` is present,
send that cursor unchanged as `page` until the final response. A positive
`limit` selects the tail of the initial snapshot across all pages. Concurrent
appends stay out of this listing. The CLI streams one JSON array or one
line per record.

For remote verification, send `pane_ledger` with `pane_id`, `verify: true`
and `page: {"offset":0,"end":0}`. The first response includes the full
snapshot's `ok`, `records` count and `head`, plus a bounded array of
`items`. Return each optional `next` cursor unchanged as `page` until it is
absent. The cursor fixes the end of the ledger so later appends do not
change the result. `ctl ledger --verify` independently checks every record,
including links between pages, then compares the final count and head.
Requests without `page` return all items if they fit, or an explicit error.

The bootstrap snapshot may carry `projects` (name → `{ name, goal?, repo?,
notify_notes?, panes, created_at_ms }`), additive; the `project_*` requests
(`project_create`, `project_update`, `project_delete`, `project_assign`,
`project_unassign`, `project_list`, `project_show`, `project_ledger`,
`project_dossier`) manage them. `project_create` accepts optional `notify_notes`
(default `false`), and `project_update {name, goal?, repo?, notify_notes?}`
updates mutable project fields (an explicit empty `goal` or `repo` clears it).
Subscribers may receive `projects_changed` with the whole `projects` map after
any change (create, update, delete, assign, unassign, a member pane closing);
replace, do not diff. The Tauri client groups its session overview by project with a per-
project roll-up; the macOS sidebar groups its sections by project with the
roll-up in each header, and the Windows sidebar shows one roll-up line per
project above the list and names each pane's project in its subtitle.

`project_ledger` returns the most recent `limit` records in chronological
order across a project and its member panes. The default is 50 and the
maximum is 500. The response includes `project`, the full snapshot's
`total`, and `records`. If the selected tail exceeds one frame, the daemon
returns `truncated: true` and `next`. Pass `next` unchanged as `page` with
the same name and limit until `next` is absent. Offsets pin the original
records across later appends. A continuation referencing a pane that has
left the project fails. The CLI streams one JSON document or one line per
record.

`project_note_add {name, title, body, holder, pane_id?}`, `project_notes
{name}` and `project_note_remove {name, file, holder}` manage a project's
shared context notes (`docs/design/shared-context-notes.md`): Markdown files
under `<repo>/.sgian/projects/<name>/notes/` (the workspace directory when
the project names no repo; a relative `repo` is taken from the workspace, and
the root must exist and be the workspace or a git repository, since `repo` is
free text any write-scoped client can set). `project_notes` returns `{format:
"sgian.notes.v1", project, dir, total, bytes, tricks?, notes: [{file, title,
evidence, holder?, pane?, written_at_ms?, bytes, hash, body, tricks?}]}`,
newest first, with bodies scrubbed as agent output is and the hidden-text
tricks counted per note and in all; `evidence` is `daemon` when the file
carries the front matter the daemon wrote and `file` when something else
wrote it. Every write is a `note.added` / `note.removed` record with the
content hash in the project's own ledger (`ledger/project-<name>.jsonl`,
`pane_id: "project-<name>"`), which `project_ledger` merges with the member
panes' and `project_dossier` carries as `ledger`, beside the listing as
`notes`. A credentialed connection's `holder` must match its own, as for
input and leases; a read-only credential can list but not write.
Subscribers receive `project_notes_changed {project, file, hash?}` when a
note is written, changed or removed: the daemon's own writes announce at
once, and a file watch over each root's `.sgian/projects` tree covers edits
made outside it (an agent's file tools, an editor). `hash` is the SHA-256 of
the file now there and is absent once it is gone. The event never carries
the note's contents. The web bridge forwards it as `project-notes-changed`
and exposes `project_notes {name}` as a frontend command. All three clients
show a project's notes beside it on the board: a summary ("2 notes · 1 hid
text") and the newest few as one line each (title, writer or `file`, date,
⚠ when the guard removed hidden text), re-read on the event; bodies never
reach the board. When `notify_notes` is `true` on the project, the daemon also
delivers `[sgian] project notes changed: <file>` to live unleased member panes
other than the authoring pane, deduplicated by content hash across repeated
filesystem notifications, and records `note.notified {by: "sgian", project,
file, hash?, bytes?}` in each notified pane's ledger.

Consultations (`docs/design/mcp-consult.md`) add three additive requests.
`consult_agents` (`read`) returns `{reviewers: [{reviewer, available,
enforcement?, reason?}], timeout_ms, max_running, answer_max_bytes}`;
`enforcement` is `sandboxed` when an operating-system sandbox keeps the
reviewer read-only (Codex), `deny-rules` when its CLI refuses every write,
command, MCP call and network fetch by permission rule (Antigravity), and
`tool-restricted` when its CLI is started
without tools that write or run commands (Claude Code). `consult_start {holder, reviewer, question, paths?,
model?, pid?}` (`write`; `holder` is bound to the credential like a lease
holder) creates an agent pane whose `agent_specs` entry carries `consult:
true`, sends it one turn, and returns `{consult_id, pane_id, reviewer,
enforcement, timeout_ms}` at once. A consult pane is spawned read-only
whatever `agent_permission_mode` says, without the user's own CLI
configuration, and with `SGIAN_CONSULT_DEPTH=1` in its environment; its
`mode` in `agent_states` says so and it is never `unattended`.
`consult_start` also takes `reviewers` (two or more distinct names) in
place of `reviewer`, without `model`: every reviewer is asked the same
question, and it returns `{group_id, consults: [{consult_id, pane_id,
reviewer, enforcement} | {reviewer, state: "failed", error}], timeout_ms}`.
Nothing is started unless every reviewer can review, is installed, and all
fit under `consult_max_running`. `consult_result` given a `group_id` as
`consult_id` returns `{group_id, state: "running" | "finished", running,
consults: [...]}` with one result per reviewer, each carrying `group_id`;
`consult.started` gains `group`.
`consult_result {consult_id, wait_ms?}` (`read`) returns `{consult_id,
pane_id, reviewer, enforcement, state, elapsed_ms, answer?, truncated?,
error?}` with `state` one of `running`, `done`, `failed`, `cancelled`,
`timed_out`; `wait_ms` blocks until it finishes, capped at 45000. A
permission request from a consult pane is denied by the daemon, and a
Claude Code reviewer's process is stopped when its turn ends, so the pane
shows as ended while its conversation stays; `bootstrap_workspace` does not
start a consult pane's session again, and a message to it does. The pane's
ledger gets `consult.started {consult, asker, reviewer, enforcement, model?,
question_hash, paths}` and `consult.finished {consult, state, elapsed_ms,
answer_hash?, truncated?, error?}`. Consultation records are held in memory:
after a daemon restart `consult_result` no longer knows an earlier id, and
the pane, its conversation and its ledger remain. Config gains
`consult_timeout_ms` (default 600000) and `consult_max_running` (default 3).
`sgian mcp` (also `sgian ctl mcp`) serves these as the MCP tools
`sgian_agents`, `sgian_consult` and `sgian_consult_result` over stdio. It
starts a daemon only for `sgian_consult`; with none running it answers
`sgian_agents` itself, with the same fields `consult_agents` returns.
`consult_agents` also returns `workspace`, the directory the daemon serves,
so an agent can tell which workspace it is consulting in.

`sgian mcp` also serves five pane tools (`docs/design/mcp-pane-control.md`):
`sgian_panes`, `sgian_pane_read`, `sgian_pane_wait`, `sgian_pane_keyboard`
and `sgian_pane_send`. They use `list_panes`, `lease_status`, `snapshot`,
`mcp_pane_read`, `wait`, `take_lease` (never forced), `release_lease`,
`send_input_as` and `send_agent_message`, and they never
start a daemon. The server writes under the holder `mcp:<client name>`, or
its credential's holder when it has one. Config gains `mcp_pane_control`
(`off`, `read` or `write`; unset is `read`), which `get_config` returns and
`sgian mcp` reads before each pane tool: taking a keyboard and sending
need `write`. The key is applied by `sgian mcp`, not by the daemon.

The read-scoped request `mcp_pane_read { pane_id, last? }` scans the retained
conversation or scrollback, or the visible shell screen when `last` is
omitted, before selecting the tail. It returns `pane_id`, `title`, `kind`,
`state`, `source`, `first_line` (1-based for scrollback, 0 when empty, null
otherwise), `truncated`, `redacted_secrets` and `text`. The text is limited
to 400 lines and 48 KiB, even for a single long line. An agent conversation
defaults to 200 lines. The new MCP client requires a daemon with this
request to read a pane. Redaction recognizes specific formats and can miss
arbitrary passwords or fragments without identifying markers.

Additions from `docs/design/warp-lessons.md`, all additive:

- `agent_signal` takes `error` (the API error a `StopFailure` hook names)
  and `background_tasks` (how many a `Stop` hook lists as running).
  `StopFailure` is an idle reading. A failed or paused stop is carried in
  the pane's `status` note (`AgentPaneInfo.status`, and `status` on
  `agent_state`) with state `error` or `idle` and a `msg`, when no OSC
  7501 record speaks for the pane. So `status` can now be present while
  the screen or a hook, not the program, decides `attention`.
- Config gains `mcp_lease_idle_secs` (unset 1800, 0 never). A lease whose
  holder starts with `mcp:` and that has had no input for that long is
  removed by the daemon: a `lease_state` event with transition `revoked`,
  no holder, and a `note` saying why.
- `identity_issue` takes `ttl_secs` (1 to 31536000). The record, and each
  entry of `identity_list`, carries `expires_at_ms` when one was given.
  An expired credential is refused exactly like a revoked one, and is
  then marked revoked.
- `sgian_pane_read` returns `redacted_secrets`, the number of credentials
  it replaced in the scanned source and title before clipping.
  `sgian_pane_send` to a terminal pane returns
  `agent` when it found one there and sent the text as a paste.
An agent backend, wherever one is named (`agent_backend` on a profile, the
backend of an agent pane's spec, a `reviewer`), may now be `antigravity`
beside `claude`, `droid`, `codex` and `gemini`; a client that decodes the
backend as a closed set must add it, since a consultation can put such a
pane in any workspace's snapshot. Config gains `agent_antigravity_bin`.
Config gains `agent_codex_transport`: `"exec"`, `"app-server"`, or absent
(the daemon then reads `SGIAN_CODEX_TRANSPORT`, else uses `exec`); any other
value is refused. It changes how the daemon runs Codex, not the wire: a
Codex pane's backend is `codex` either way and its events keep their shapes.
With `app-server`, a Codex pane can send `permission_request` (request ids
look like `n:0`; treat them as opaque), and `permission_resolved` may carry
the reason `interrupted` when an interrupt declined an open request.
Config gains `agent_antigravity_transport`: `"print"`, `"acp"`, or absent
(the daemon then reads `SGIAN_ANTIGRAVITY_TRANSPORT`, else uses `print`);
any other value is refused. Like the Codex key it changes how the daemon
runs the CLI, not the wire: the pane's backend is `antigravity` either way.
With `acp`, an Antigravity pane can send `permission_request` (request ids
look like `s:1`; treat them as opaque) and `permission_resolved` with the
reason `interrupted`, and its `agent_usage` reading carries the model and
context fill.
`sgian mcp install <claude|codex|antigravity> [--apply] [--no-skill]
[--scope local|user|project]` and `sgian mcp skill [consult|panes]` are
local commands that make no daemon request: the first prints (and with
`--apply` runs) the agent's own command that registers `sgian mcp`, and
writes the consult and panes skills; with `--json` it prints `{agent,
command, skill_path, skill_paths, applied}`, where `skill_path` is the
consult skill and `skill_paths` lists both.

Kranz execution grants (`docs/design/execution-grants.md`) add five additive
`write`-scoped requests: `grant_exec {grant, signature, pane?}` (verifies the
HMAC-SHA256 signature against `<repo>/.kranz/serve.grant.key`, spawns verbatim
`argv` in a fresh or named PTY pane held under a `kranz:<run>` lease, ledgers
`grant.authorized` before launch and `grant.exec` after launch, and
returns `{terminal_id, pane_id, persistence_warning?}`), `grant_output {terminal_id}`, `grant_wait
{terminal_id, timeout_ms?}`, `grant_kill {terminal_id}`, and `grant_release
{terminal_id}`. Finished grants report `exit_status: {exit_code, signal}`
satisfying `kranz-acp`'s strict XOR invariant (`exit_code != null` xor
`signal != null`), and `grant_kill` / `grant_release` bound-wait for PTY
process-tree reap and scrollback drain to return `descendants_reaped`,
`output_drained`, and `released` (`CleanupReceipt`). A grant can last up to
24 hours and its issue time can be at most 60 seconds ahead of the daemon.
The daemon persists unexpired grant IDs and the lease before spawning.
A `persistence_warning` means the process started and a later write failed.
Keep the terminal ID. Do not retry the command. A refusal writes
`grant.refused` on the requested pane or in `ledger/grants.jsonl` if there
is no such pane. A missing refusal receipt is reported in the error.
Releasing the last handle returns a keyboard acquired by that grant only if the holder and
generation still match. A release that cannot finish cleanup is retryable.
`scrollback_lines`
accepts an additive `last` count (`1..=2000`, mutually exclusive with
`from`..`to`), and `wait` accepts `{kind: "attention", value: [...]}` across
both PTY-hosted and native `agent` panes. `kranz_bind` registers the bound
repository root with the grant
store and includes additive `grant_key: bool` in its response and `kranz.bound`
ledger record.
The bootstrap snapshot may carry `output_warnings` (pane_id → per-kind
counts of output that hides content: `conceal`, `clipboard`,
`hyperlink_mismatch`, `string_controls`, `c1_controls`, and `invisible` for
bidi overrides and zero-width characters, which the daemon counts in agent
panes), and subscribers may
receive `output_warning` events with `added` and `total`, plus `sample` (the
kind and a bounded, escaped prefix of the pane's first opaque DCS/APC/PM/SOS
string, present only when one was counted) so a badge can say what was
seen; all additive, and a client should mark such a pane (the Tauri client shows an amber `⚠ N` badge
beside the agent badge, with the per-kind counts in its title; macOS an
orange eye-slash icon in the pane row; Windows `⚠ N hidden` in the subtitle).

Agent events (`agent_event`) are scrubbed by the daemon before they are
logged or sent: escape sequences and control characters are removed from
every string, and the characters the `invisible` counter covers are removed
too. When anything was counted, the event carries `scrubbed`, an
`OutputTricks` object with those counts, so a client can mark the text
beside which characters were removed. Additive; the per-pane conversation
log holds the scrubbed text.

Daemons advertising the `prompt-queue` capability accept
`send_agent_message` while the pane's turn is running. The prompt is not
refused; the reply says what became of it:

- `{ ok: true }`: no turn was running, and the prompt started one.
- `{ ok: true, steered: true }`: it was added to the running turn. Only
  Codex over the app-server does this, and only when nothing is waiting
  ahead of it. Its `user_message` event carries `steered: true` and arrives
  once Codex accepts it; if Codex refuses (the turn had just ended), the
  prompt goes to the front of the queue.
- `{ ok: true, queued: true, queue_id }`: it waits in the pane's queue and
  is sent as a turn of its own when the running turn ends, oldest first.
  Its `user_message` event arrives when it is sent, not when it is queued,
  so a client must not show it in the conversation before then.

The queue holds 8 prompts a pane; a ninth is an error. It is in memory:
it does not survive a daemon restart, and closing or restarting the pane,
or its process exiting, empties it. An interrupt ends the turn and leaves
the queue, so the next waiting prompt then starts. A prompt that cannot be
sent when its turn comes is dropped with an `error` event in the pane.
The daemon checks keyboard ownership again before starting a queued turn.
If the original lease was released or replaced, even by the same holder,
the prompt leaves the queue with an error and never reaches the provider.
An unleased prompt can start only while the pane is unheld under open policy.

The bootstrap snapshot may carry `agent_queues` (pane_id → `[{ id, text,
message_id? }]`, oldest first, only for panes with something waiting).
Subscribers receive `agent_queue { pane_id, queue }` after every change,
with the whole list (empty when nothing waits).
`remove_queued_agent_message { pane_id, id }` takes one prompt off; it
fails if that prompt is no longer waiting. Under a keyboard lease it needs
the same write access as `send_agent_message`. A daemon without the
capability answers a send during a turn with an error ("agent turn already
in progress"), as before.

The 8 MiB IPC limit applies to the complete bootstrap and close response.
When necessary, the daemon shortens queued prompt previews with a
`[truncated]` suffix, preserving the IDs and full live prompts. It shares
the remaining space among recent `agent_events` for each pane. A pane can
have an empty replay when its latest event exceeds that share.

When earlier records were omitted, `agent_history_before` maps each
affected pane ID to its first replayed sequence. Zero means the replay is
empty and the first request should omit `before_seq`. Read history separately
from the live chat so old permissions cannot become actionable.

The read-scoped `agent_history { pane_id, before_seq? }` request returns
`{ events, has_more }` from one agent pane's retained conversation. Omit
`before_seq` for the newest page. For older events, pass the first returned
`seq` as the exclusive upper bound. Each page is in ascending sequence
order and contains at most 500 events. The usual page budget is 1 MiB.
One larger event may occupy a page by itself.

A per-turn agent uses its session's original transport and effective
permission mode until restart. Restart the pane to apply changes to those
settings. Inherited environment variables follow the current workspace's
scrub list on every spawn, including restored shell profiles.

The bootstrap snapshot may carry `agent_usage` (pane_id → `{ model?,
model_id?, context_used_percentage?, context_window_size?, five_hour?,
seven_day?, total_cost_cents?, session_id?, updated_at_ms }`, windows as
`{ used_percentage, resets_at? }`), fed by `sgian ctl statusline` from a
Claude Code session's status-line payload, and for a Codex pane on the
app-server by what Codex itself reports (model, context and rate-limit
windows; never a cost); subscribers receive `agent_usage { pane_id,
usage }` when a reading changes. Additive. A client shows it as one line
("Opus · 40% context · 5h 23% ↻ 1h10m") beside the pane and treats a
reading past 80% as hot; the Tauri overview and the macOS sidebar also show
the freshest rate-limit line once per project heading (limits are per
account).

`agent_states` entries and `agent_state` events may carry `mode` (the
agent's observed permission mode) and `unattended` (true when tools run
without a person approving them); both are additive and clients must mark an
unattended pane visibly. A current daemon always sends `unattended` on the
event; a client talking to an older daemon should derive it from `mode`
(`auto`, `bypass`, `bypassPermissions`, `dontAsk`, `yolo`,
`danger-full-access`, `workspace-write`, `full-auto`, `never`) when the key is
absent, so a live transition and the bootstrap snapshot agree.

`agent_states` entries and `agent_state` events may also carry `status`,
present while OSC 7501 reports from the program in the pane decide its
attention: `{ state, kind?, msg?, title?, progress? }`, where `state` is
`idle`, `working`, `done`, `blocked` or `error`, `kind` is `permission`,
`question` or `auth` (only with `blocked`), `msg` (up to 2048 bytes) and
`title` (up to 192 bytes) are decoded text with no control characters, and
`progress` is an integer from 0 to 100 (only with `working` or `blocked`;
absent means busy with no percentage). It is the record that decides
attention: the newest blocked one, else the newest working one, else the
newest. A changed message or progress under the same attention is sent as a
new `agent_state`; an event without `status` clears it.
Additive. The text is the program's own: clients render it as plain text,
never as markup or a link.

The bootstrap snapshot supplies the pane registry, active pane, scrollback,
recorded PTY dimensions, runtime state, agent attention, provider/model specs
and bounded normalized agent-event replay. Clients size their terminal emulator
to those dimensions before replaying raw ANSI scrollback.

`send_agent_message` accepts an optional `message_id` (1–128 bytes). Clients
generate a unique ID for each prompt and attach it to the optimistic user bubble.
After enqueueing the provider input, the daemon persists and broadcasts an
`agent_event` with `kind: "user_message"`, `text`, the supplied `message_id`
(or null), and the next pane sequence. This shares the provider-output log and
ordering lock, so the accepted prompt precedes its reply in live and replayed
history. A rejected enqueue does not create a history entry. The ID correlates
the event with a local bubble; it is not a server-side idempotency key.

Clients reconcile by ID rather than text, preserving distinct identical prompts
sent by different clients. Only pending local bubbles may be rolled back after
a failed request. Older daemons ignore the additive ID, and their history cannot
restore prompts that were never saved.

### Worktrees, diffs and checkpoints

Design and behaviour: `docs/design/worktrees-diff-checkpoints.md`. All of
these are additive; a daemon that predates them answers
`unknown variant`.

`create_pane` and `create_agent_pane` accept an optional `cwd` (absolute, or
relative to the workspace). The pane's process starts there, the directory
is persisted with the workspace, and the pane's environment gains
`SGIAN_WORKSPACE`. Without `cwd` nothing changes.

| Request | Scope | Fields | Result |
| --- | --- | --- | --- |
| `worktree_create` | write | `name`, optional `repo`, `branch`, `base`, `skip_setup` | The worktree (`name`, `path`, `branch`, `head`, `base`, `dirty`, ...), `branch_created`, the `.worktreeinclude` paths `copied` and `skipped` (`path`, `reason`), and `setup`: null without a `.worktreesetup`, else as `worktree_setup` returns, or `error` |
| `worktree_setup` | write | `name`, optional `repo`, `approve` (the script's SHA-256) | `file`, `hash`, `approved`; `pane_id` of the shell pane it runs in when approved, else `content` to read and approve |
| `worktree_list` | read | optional `repo` | `worktrees`: every worktree of the repository, main checkout first, each with `managed`, `main`, `dirty` and the `panes` started in it |
| `worktree_remove` | write | `name`, optional `repo`, `force`, `delete_branch` | `path`, `branch`, `forced`, `branch_deleted`, `branch_kept` with the reason when the branch was not deleted, and `closed_panes`: with `force`, panes started in the worktree are closed first (each gets a `pane_closed` event) |
| `git_diff` | read | optional `target`, `scope`, `base`, `path`, `stat_only`, `from_checkpoint`, `to_checkpoint` | `root`, `scope`, `branch`, `base`, `from`, `to`, `files`, `additions`, `deletions`, `patch`, `truncated` |
| `checkpoint_create` | write | optional `target`, `label` | `id`, `commit`, `label`, `created_at_ms`, `unchanged`, `root` |
| `checkpoint_list` | read | optional `target` | `root` and `checkpoints`, oldest first |
| `checkpoint_restore` | write | `id` (a number, or `latest`), optional `target` | `restored`, `undo` (the checkpoint taken just before), `removed_count` and a bounded preview of `removed` paths. Compare the count with the preview length to detect omitted paths. Older daemons return the entire array without a count. |
| `checkpoint_clear` | write | optional `target` | `cleared`: how many were deleted |
| `git_branch_status` | read | optional `target` | `root`, `branch` (null when detached), `head`, `dirty`, `remote`, `remote_repo`, `upstream`, `ahead`, `behind`, `default_branch`, `pr_base`, `commits` (`commit`, `subject`; newest first, at most 50) and `push_blocked` (why a push would be refused, or null) |
| `git_commit` | write | `message`, optional `target`, `staged_only` | `root`, `commit`, `branch`, `subject`, `files` |
| `git_push` | write | optional `target` | `root`, `branch`, `remote`, `commit`, `set_upstream` |
| `pr_status` | read | optional `target` | `branch` (as `git_branch_status`) and `pull_request`: null, or `number`, `url`, `title`, `state`, `draft`, `base`, `head`, `checks` (`name`, `workflow`, `state`, `url`, `job_id`) |
| `pr_create` | write | `title`, optional `target`, `body`, `base`, `draft` | `url`, `branch` |
| `pr_check_log` | write | `job_id`, optional `target` | `job_id`, `text`, `truncated` |

The write requests also return `ledger`, the key of the repository's ledger
(`git-<12 hex>`), where each change is recorded as `worktree.created`,
`worktree.removed`, `worktree.setup_approved`, `worktree.setup_started`,
`checkpoint.created`, `checkpoint.restored` or `checkpoint.cleared`,
`git.committed`, `git.pushed` or `pr.created`; read it with `pane_ledger`.
`worktree_list` returns
the key too. A change made through a pane is also in that pane's ledger.

`repo` is a directory relative to the workspace (or absolute); the workspace
itself when absent. `target` is an object naming the working tree to act on:
`pane_id` (that pane's directory), else `worktree` (a managed worktree by
name, looked up in `repo`), else `repo`, else the workspace.

A `read` credential can omit `repo`, select the workspace explicitly
with `.` or its canonical path, or use a `pane_id` or managed `worktree`
name. A selected pane may itself be working in a different repository.
Other repository paths require the workspace token or a credential with
`write` or `admin` scope. A diff can include untracked, non-ignored files.

`scope` is `uncommitted` (default), `staged`, `unstaged` or `branch`; `base`
applies to `branch`. With `from_checkpoint` the diff runs from that
checkpoint to `to_checkpoint`, or to the working tree when that is absent,
and `scope` reads `range`. Each entry of `files` has `path`, `status`
(`added`, `modified`, `deleted`, `renamed`, `copied`, `type_changed`,
`unmerged`), `additions` and `deletions` (null for a binary file), `binary`,
and `old_path` for a rename.

## Event handling

The native clients handle `pty_output`, `pane_ended`, `pane_created`,
`pane_closed`, `pane_renamed`, `agent_state`, `agent_event`, `lease_state`,
`projects_changed`, `output_warning`, `agent_usage` and `agent_queue`.
Unknown events are
ignored for forward compatibility. Subscription disconnects are retried;
the daemon and its sessions are never tied to the client process lifetime.

Native split layouts use the same binary JSON tree as Tauri. Clients validate
tree depth, directions, ratios and unique pane IDs, reconcile stale membership,
and debounce persisted resize changes. See [native release](native-release.md).
