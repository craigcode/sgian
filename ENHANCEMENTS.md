# Sgian — Enhancement Roadmap

This roadmap lists work that remains after the React migration and the macOS,
Linux, and Windows platform pass. Completed capabilities are documented in the
[README](README.md); they are not repeated here as future work.

## 1. Windows acceptance and hardening (release blocker)

The codebase now has a native Windows build, per-user named-pipe transport,
Windows agent panes, and a native WinUI3/MSIX client. The Tauri NSIS
installer remains a compatibility validation target. The current branch also:

- creates ConPTY with the same default flags as node-pty/VS Code instead of
  portable-pty's undocumented resize/input flags;
- treats `ERROR_PIPE_BUSY` as a bounded listener hand-off race and recreates
  unlimited owner-restricted pipe instances correctly; and
- exercises a 32-client named-pipe burst in native Windows CI.

What remains is acceptance on the Windows machine that originally reproduced
the failures. The [Windows handoff](docs/windows-acceptance.md) provides the
portable-build smoke and hands-on procedure for that later pass:

- Run Claude Code's full-screen TUI from the packaged app at several pane sizes,
  including repeated splits and resizes. Confirm that borders no longer
  staircase and that no row loses its first character.
- Repeat GUI attach/detach, pane creation, and concurrent `ctl panes` bursts.
  Confirm that error 231 does not recur and that the existing daemon remains
  responsive.
- If the TUI still staggers, capture the raw `.ansi` stream and run the same
  Claude build in VS Code's terminal. A clean VS Code control isolates the
  remaining difference to Sgian/ConPTY configuration; corruption in both
  terminals points to Claude Code/Ink.
- Keep the vendored portable-pty fork minimal and remove it as soon as upstream
  exposes supported ConPTY flags or adopts the default-zero behavior.

## 2. Release engineering

Native macOS (SwiftUI/AppKit/SwiftTerm) and Windows (WinUI3/WebView2 terminal)
are the shipping clients. Linux continues to use Tauri. See the
[native release runbook](docs/native-release.md) for the candidate workflow,
signing configuration, installation/update acceptance, and recovery.

- Provision the `native-release` signing environment and stable Sparkle public
  key. No production signing credentials are stored in this repository.
- Run the manual candidate workflow from protected main. It builds a notarized
  universal macOS DMG, signed Windows MSIX/App Installer, and signed Linux
  packages, and assembles a draft only after all platform artifacts validate.
- Install each candidate on clean machines and exercise an installed-version
  update. Complete the native acceptance checklist before publishing the draft.
- Verify anonymous downloads and all three updater feeds when publishing the
  first installer release. The repository is public; the existing `v0.1.0`
  release has source only and no feed assets. Use a fresh version.

## 3. Agent and orchestration improvements

Shipped:

- **Structured multi-pane results.** Batched `ctl run` / exec reports per-pane
  exit code, timeout, elapsed time, and a bounded output tail in text and JSON.
  `--timeout` also bounds setup (status/subscribe) before the run loop.
- **Non-PTY execution channel.** `ctl process [--cwd DIR] [--timeout MS] --
  <argv…>` runs exact argv outside a PTY with concurrent bounded stdout/stderr
  capture, process-group kill on timeout (Unix), and null exit code + signal
  metadata when the child is signal-terminated.
- **Agent diagnostics.** `ctl diagnostic` exports a support bundle (versions,
  pane/agent state, denylist-scrubbed log tail) without prompts, scrollback, or
  environment values. Scrubbing is best-effort, not a cryptographic guarantee.

## 3a. Keyboard lease and session ledger

Design and milestones: [docs/design/keyboard-lease-and-ledger.md](docs/design/keyboard-lease-and-ledger.md).

Shipped (M1, 2026-09-13):

- **Per-pane write lease in the daemon.** `take_lease` / `release_lease` /
  `lease_status` requests, `send_input_as` for attributed input, a
  `lease-state` event, `leases` in the bootstrap snapshot, persistence in
  `workspace.json`, and `lease_policy` (`open` default / `required`) in config.
- **Hash-chained ledger** at `ledger/<pane-id>.jsonl` (SHA-256 over
  sorted-key JSON with a version prefix), fsynced per record, kept across
  pane close. `ctl ledger --verify` names the first broken line.
- **ctl surface**: `lease`, `lease take`, `lease release -m`, `ledger`,
  `send --as`.

Shipped (M2, 2026-09-14):

- **Clients.** All three clients write as `user@host` (the `ctl` default, so
  the operator is one principal across surfaces) via `send_input_as`, with a
  fallback to `write_to_pane` against a pre-lease daemon. The pane header
  shows the holder (`you` when it is this client), a refused keystroke shows a
  transient read-only notice instead of an error, `Ctrl/Cmd+Shift+T` takes
  (opening a why prompt when someone else holds it) and `Ctrl/Cmd+Shift+L`
  releases with a mandatory note. Tauri: vitest; macOS: `swift test` plus the
  live daemon round trip; Windows: compiled and exercised only by the Windows
  CI job (no .NET toolchain on the development Mac).

Shipped (M3a, 2026-09-14):

- **Attention in the ledger.** Every agent-attention transition is appended
  as `attention.changed { agent, from, to, evidence }` (`screen` today,
  `process ended` when the pane's process exits) and every pane exit as
  `pane.ended { exit_code, agent, attention, mode, unattended, holder,
  output_tricks? }`, best-effort and unsynced (lease events stay fsynced).
  A closed pane's ledger is its full session record.
- **`ctl project dossier NAME [--lines N] [--out FILE]`.** One JSON document
  per project for a reviewer or a Kranz gate: the roll-up, each member
  pane's state, its full ledger with the chain verified, and the last N
  scrollback lines with citable numbers (`docs/design/execution-grants.md`).
- **`ctl agent --watch [PANE] [--json]`.** Streams agent-state, lease and
  pane-end transitions after a baseline line per pane, so CI, notification
  glue, or a mission orchestrator can react to needs-input without polling.

Shipped (M3b, 2026-09-14):

- **Official agent signals.** On Unix the daemon polls `claude agents --json`
  (every `agent_probe_interval_ms`, default 2000; `0` disables) and maps each
  session to the shell pane whose child process is its ancestor. While a
  reading is fresh it outranks screen classification, transitions are
  ledgered with evidence `claude-agents`, and a session that disappears from
  the listing for two rounds clears the badge (evidence
  `claude-agents: session gone`) instead of leaving a stale "claude · idle"
  over the shell prompt. Manual marks are untouched. Verified live against
  an interactive Claude Code session inside a pane.

Shipped (M4, lean, 2026-09-14):

- **Kranz-bound panes.** A shell pane whose process tree contains a Kranz
  worker loop (`kranz run` / `exec` / `work`) is bound to the mission at the
  pane's cwd; `ctl kranz bind [PANE] [--repo PATH]` binds by hand and
  `ctl kranz status` lists bindings. While bound, `kranz status --json`
  (read-only, no lock) drives the pane's badge as an official reading
  (`needs input` for a pending question, grant or revision, or a paused or
  blocked mission), and a released lease's hand-back note is mirrored into
  the mission inbox with `kranz msg`; `kranz.bound` / `kranz.mirrored` land
  in the ledger with the outcome. This uses the Kranz CLI in the sibling
  checkout rather than an HTTP client, so the daemon gains no async runtime;
  the WebSocket transcript tail and message mode from the draft remain open.

Shipped (2026-09-15):

- **Unattended-mode badge.** The permission mode is read off a Claude Code
  screen (`⏵⏵ auto mode on`, `⏵⏵ bypass permissions on`, `accept edits on`,
  `plan mode on`) and an agent pane's configured mode is overlaid at
  bootstrap; `AgentPaneInfo` gains `mode` and `unattended`, every client
  marks an unattended pane (amber ⚠ / shield), `ctl agent` prints
  `UNATTENDED`, and mode transitions are ledgered as `mode.changed`.
  Verified live by cycling modes with Shift+Tab in a real session.

Shipped (2026-09-15):

- **Scrollback search and citations.** `search_scrollback` and
  `scrollback_lines` requests, `ctl search <PANE> [-i] [-n N] <NEEDLE>` and
  `ctl lines <PANE> A:B`, over the whole scrollback file with CSI/OSC/DCS and
  other control sequences stripped so search sees what a person saw.
- **Output-flood regression test** with a measured 1.7 MB/s baseline (#18).

Shipped (2026-09-16):

- **Projects.** A named group of panes serving one goal (the historical
  design reference was Cursor's Projects, 2026-09-10):
  persisted with the workspace, a pane in at most one, `project.assigned` /
  `project.unassigned` on the pane's ledger, an attention roll-up (panes,
  live, needs input, working, idle, unattended, keyboard holders), a
  per-pane detail view, and the members' ledgers merged in time order to
  record project-level actions and attribution. Daemon requests
  plus `ctl project …` and `ctl new --project`; a `projects_changed` event
  carries the whole table after any change, and the Tauri session overview
  is the board: one group per project with the roll-up in its heading,
  keyboard-holder and output-guard columns.
- **Output guard.** Per-pane counts of output tricks that hide content from
  a human (conceal, clipboard write, mismatched hyperlink, string controls,
  C1), rate-limited into the ledger (`output.suspicious`) and an
  `output_warning` event, in `find --json` and `ctl agent`
  (`HIDDEN-OUTPUT …`), and in the bootstrap snapshot's `output_warnings`.

- **Served view (M7).** `ctl serve` hosts the web client on loopback for
  a device that reaches the machine over `ssh -L`: the same controller over
  fetch + SSE, read-only unless `--allow-write`, acting as the process's
  credential so every action is attributed (`docs/design/served-view.md`).
- **Per-client identity (M6).** `ctl identity issue|list|revoke` mints
  bearer credentials with `read`/`write`/`admin` scopes; a credential fixes
  its holder (the daemon rewrites unattributed input to it and refuses any
  other `--as`), rides the hello as `client_token`, and lands as
  `credential` on lease ledger records. `identity: required` turns the
  workspace token into read+admin so every write is attributed. Peer-uid
  check on the socket. Remote is an SSH-forwarded socket, never a listener.
  Kranz runs are their own holders; there is no impersonate scope.
- **Usage from the status line.** `ctl statusline` is the command Claude
  Code's status line runs: it records the session's model, context fill and
  rate-limit windows against the pane that owns the calling process (same
  process-tree placement as hooks), then prints the user's own status
  command's output or a compact default so nothing is lost. `agent_usage`
  in the snapshot and as an event; one shared summary line across `ctl
  agent`, the Tauri badge and overview, the macOS row and the Windows
  subtitle; the freshest rate-limit line per project heading. Push, not
  poll: no credentials, no scraping. Enjoy's "usage left, resets at"
  without its account coupling.
- **Hook ingestion.** `ctl hook` is the command a Claude Code hook runs:
  it reads the payload from stdin, finds the pane that owns the calling
  process by walking its ancestry (this workspace's daemon first, then
  every running daemon) and applies the hook as an official reading
  (Notification → needs input, `UserPromptSubmit`/`PreToolUse` → working,
  `Stop` → idle; evidence `hook`, 20 s over the screen heuristic;
  `hook.received` with the message for Notifications). Sub-second
  needs-input without polling. Kranz-bound panes need no relay: the run's
  own `kranz hook-status` hooks post to Kranz's lane.
- **Lease generations.** Every held lease carries a monotonic generation
  (never repeated across restarts); `send --generation N` and
  `lease release --generation N` are refused as stale once the lease has
  changed hands, so a previous holder's late command cannot land on the
  current holder's session. `docs/design/execution-grants.md` records the
  Kranz-authorizes / Sgian-executes boundary agreed with the Kranz side.

- **Project board in the native clients** (#29). The macOS sidebar groups
  panes by project with the roll-up in each section header and marks
  output-guard hits with an eye-slash icon; the Windows sidebar shows one
  roll-up line per project and names each pane's project and hidden-output
  count in its subtitle. Both follow `projects_changed` and
  `output_warning`.
- **Kranz runs as their own credential holders**
  ([craigcode/kranz#72](https://github.com/craigcode/kranz/pull/72)). Each
  worker run issues itself a `write` credential as `kranz:<run-id>` before
  its session and revokes it after, so panes, leases and ledger records
  name the run; no `impersonate` scope exists. The exchange was verified
  against a real daemon (`docs/design/client-identity.md`).
- **Two pre-launch reviews closed.** The trust-surface review
  (`docs/trust-surface-review-2026-09-19.md`) and the full-repo review
  (`docs/review-2026-09-20.md`, fourteen findings) are recorded with the
  PR that closed each finding, followed by the 23-finding full-stack security
  hardening sweep (#101).
- **Per-project shared context notes under git**
  (`docs/design/shared-context-notes.md`, steps 1–4). The daemon writes, lists
  and removes notes under `<repo>/.sgian/projects/<name>/notes/`, ledgers each
  write with its hash, caps sizes and scrubs on read (`ctl project notes`,
  `ctl project note add|rm`), broadcasts `project_notes_changed` from its own
  writes and a file watch over each root, renders each project's notes summary
  on the board across all three clients, and supports the opt-in per-project
  prompt line (`notify_notes` via `ctl project set <name> --notify-notes`,
  skipping authoring and leased panes and ledgering `note.notified`). Agent
  pane output-guard stripping shipped alongside (`invisible` bidi/zero-width
  counter and escape stripping before log or broadcast).
- **Execution grants — Sgian half** (`docs/design/execution-grants.md`,
  `src-tauri/src/grants.rs`). `grant_exec`, `grant_output`, `grant_wait`,
  `grant_kill`, and `grant_release` (plus `ctl grant`) verify HMAC-SHA256
  grants against `<repo>/.kranz/serve.grant.key` (`0600`), confine canonical
  `cwd` inside the bound repo, spawn verbatim `argv` in a PTY with strict
  `env_allow` filtering under a `kranz:<run>` held lease, reject replays,
  report `exit_status: { exit_code, signal }` (strict XOR) and `CleanupReceipt`
  fields (`descendants_reaped`, `output_drained`, `released`) aligned with
  `kranz-acp`, and record durable `grant.exec` / `grant.refused` ledger
  receipts.
- **Agent-to-agent steering spike and `ctl` refinements**
  (`docs/design/agent-steering-and-machines.md`, #117). Documented the
  steering and saved-machine design and shipped `ctl lines <PANE> (-n|--last) N`
  and `ctl wait <PANE> --attention <working|needs_input|idle[,...]>`.
- **Saved remote workspaces (`machines`, #114).** User-global `machines` config
  (`ctl machine add|list|remove`), `0600` per-machine client token files plus
  macOS Keychain / Windows PasswordVault integration, client-owned `ssh -N -L`
  tunnel management with automatic tunnel-drop recovery (`src-tauri/src/machines.rs`,
  `src-tauri/src/agent_stream.rs`), `--machine <name>` / `SGIAN_MACHINE` /
  `<machine>/<pane>` targeting across `sgian ctl`, and saved machine switchers
  across all three desktop clients (Tauri Linux/desktop, native macOS, and
  native Windows).
- **Windows daemon as a remote target (#116).** Opt-in `127.0.0.1` loopback TCP
  IPC listener (`remote_loopback_port` / `--listen-loopback <PORT>`, publishing
  `daemon.loopback_port` and `ipc-endpoint.loopback_port`), strict per-client
  `client_token` enforcement on loopback TCP handshakes, `"tcp_loopback"` client
  transport in Rust and `Sgian.Protocol`, and Task Scheduler S4U / Session 0
  ConPTY operational guidance (`docs/scripting-and-local-operation.md`).
- **M5 AWS SSM Session Manager transport framing, KMS envelope encryption, and mock MGS harness (part of #115).**
  `src-tauri/src/ssm.rs` implements the AWS SSM `AgentMessage` binary wire codec
  (`116..=4096`-byte big-endian header, half-swapped `[LSB_8 | MSB_8]` UUID wire
  layout, SHA-256 `PayloadDigest`, `10 MiB` pre-allocation cap), reliable sequence
  and EWMA-retransmit stream engine (`SsmStreamState`) with deferred-ACK
  backpressure, AWS KMS session encryption (`KMSEncryption` / `EncChallengeRequest`
  / `EncChallengeResponse` via `aws kms generate-data-key` 64-byte directional key
  split and `ring::aead` AES-256-GCM authenticated encryption, preserved across
  `ResumeSession` reconnects and rotated on `channel_closed`), `xtaci/smux` v1
  multiplexing over `AWS-StartPortForwardingSession`, synchronous `ws://`/`wss://`
  (`rustls`) MGS client, `ClientLeaseTracker` (`Requested` / `Releasing`),
  `session-manager-plugin` capture shim, `ResumeSession` blip recovery with durable
  `session.started` / `session.resumed` / `session.terminated` ledger entries,
  remote `ctl --machine <name> ledger --verify`, 10,000-iteration PRNG frame +
  cipher fuzzing, and an in-process Mock MGS WebSocket integration suite
  (`src-tauri/src/tests/ssm.rs`).
- **Execution grants — Kranz `TerminalProvider` consumer.** Kranz provisions and
  rotates `<repo>/.kranz/serve.grant.key` (`0600`, non-symlink, authority-denied
  and scrubbed) and implements `SgianTerminalProvider`
  (`kranz_acp::terminal::TerminalProvider`) behind
  `AcpBackend::with_sgian_terminals` and automatic `MissionEngine` / `runner`
  per-run attachment (`AcpBackend::for_mission_worker` when `KRANZ_SGIAN_BIN` and
  `<repo>/.kranz/serve.grant.key` are present on uncontained `sandbox.enforce: off`
  host sessions, never combined with contained profiles), minting RFC 2104
  HMAC-SHA256-signed canonical JSON `ExecutionGrant`s and routing
  `terminal/create|output|wait_for_exit|kill|release` through
  `sgian ctl --workspace <repo> --json grant exec|output|wait|kill|release` with
  full one-call consent, scope/generation fencing, lifetime/retention budgets,
  verified `PaneObservation` projection, and fail-closed `CleanupReceipt`
  confirmation (`docs/design/execution-grants.md`).

Open, in order:

- **M5 SSM / ECS Exec live AWS host sign-off** (#115): framing, `KMSEncryption` /
  `EncChallenge` AES-256-GCM session encryption, `smux` port forwarding,
  `ResumeSession`, and Mock MGS integration tests are in place; live Linux EC2 +
  Windows WorkSpace host sign-off remains open.
- **Hands-on acceptance on a phone** (#83): the served view over `ssh -L` from
  a real device (the phone-width layout was checked in a desktop browser at
  375×812 only).

## 4. Workbench UX

Shipped:

- **Command discovery.** Command palette via `⌘/Ctrl+Shift+P` always, and
  `⌘/Ctrl+K` when focus is not inside a terminal (so shell kill-line stays
  intact). Combobox + `aria-activedescendant` for the filtered list.
- **Profiles.** Named shell/agent profiles in config/settings; toolbar select
  and palette “New pane with profile”; `ctl new --profile NAME`. Shell profiles
  apply shell/args/env at create time as a frozen per-pane override; that
  snapshot persists across daemon restarts and in-process pane restarts.
  Agent profiles select backend/model (already persisted via `agent_specs`).
  Contradictory kind/field mixes are rejected.
- **Session overview.** Compact workspace view for pane type, runtime state,
  and activity since this GUI attach, with focus / restart / close actions.
  Closing a pane keeps focus inside the overview dialog.
- **Modal accessibility.** Dialog roles, labelled titles, Tab focus traps, Escape
  close, and focus restoration for settings, palette, and session overview.
- **Keyboard split resize.** Separators expose `role="separator"` with arrow-key
  resize and `aria-valuenow`; Vitest covers keyboard resize and modal Tab traps.
- **Agent notifications (macOS).** A notification when an agent pane needs
  input or finishes a turn, except for the pane being looked at; clicking it
  opens the pane, and the Dock badge counts panes waiting. Design:
  `docs/design/native-notifications.md`. Windows toasts since 2026-12-24
  (untested on a Windows machine so far); open: a taskbar count on Windows.

Still open (manual):

- Real assistive-tech validation (VoiceOver / Narrator / Orca) on packaged
  builds across macOS, Windows, and Linux — not CI-automatable in this suite.

## 5. Reliability and test depth

Shipped:

- Framed IPC fault coverage (truncated/oversized/stalled frames); subscriber
  connect/disconnect soak returns to a zero baseline; `ctl process` unit
  coverage; palette + large-layout filter/reconcile performance budgets in
  Vitest; bootstrap/reattach wall-clock baseline in Rust.
- **Long-running transport soak.** `scripts/transport-soak.{sh,ps1}` run
  multi-round 32-client bursts with pane create/restart/send and loose
  handle/thread checks; wired into Linux and Windows CI after the packaged
  daemon smoke.
- **Packaged-app UI smoke.** Env-gated self-test (`SGIAN_UI_SMOKE=1`) splits,
  opens/closes settings, writes terminal input, re-bootstraps, writes a marker,
  and exits. CI launches the packaged macOS `.app`, Linux binary under `xvfb`,
  and Windows NSIS-installed `sgian.exe` via `scripts/ui-smoke.{sh,ps1}`.
- **Broader fault injection.** Daemon death mid-agent-turn recovers on restart;
  Windows listener left handle-less after recreate failure fails the next accept
  cleanly; updater check classification skips network/signature errors without
  panicking.

## 6. Control-plane and permission follow-ups (2026-08-04)

Source: the historical [Warp CLI engineering notes](REVIEW-2026-08-04-warp.md).
These candidates record implementation scope; later shipped-status entries
above and the current acceptance work determine what remains to build.

- **Document scripting.** Shipped in
  `docs/scripting-and-local-operation.md` (§1): `ctl --json`, exact exit codes
  (`0`, `1..=255` on `ctl process`/`ctl run`, `1` on timeouts/refusals),
  bounded runs, and generation-fenced lease automation.
- **Document local operation.** Shipped in
  `docs/scripting-and-local-operation.md` (§2) and `SECURITY.md`: separates
  local daemon persistence/storage, `scrub_env`/`env` composition, outbound
  provider connections made directly by child agent CLIs, and loopback-only
  `ssh -L` remote access.
- **Permission visibility.** Shipped: panes running under `auto`, `bypass`,
  `dontAsk` or `bypassPermissions` are badged `unattended` across all clients,
  `ctl agent`, and `mode.changed` ledger records; configuration layer
  composition and `scrub_env`/`env` precedence are audited and documented.
- **Machine-readable agent-state stream.** Shipped: `ctl agent --watch --json`
  streams `agent_state` (working / needs_input / idle / mode / unattended),
  `lease_state`, `pane_ended`, `output_warning`, and `project_notes_changed`
  transitions over the event subscription without polling.
- **Additional agent backends.** Shipped: `AgentBackendAdapter`
  (`src-tauri/src/agent_stream.rs`, documented in
  `docs/scripting-and-local-operation.md` §3) implements `Claude`, `Droid`,
  `Codex` (`codex exec --json` / `codex exec resume --json`), and `Gemini`
  (`gemini --output-format stream-json` / `--resume`) across `sgian ctl`, Tauri,
  `apps/macos`, and `apps/windows`, with per-turn stdin prompt streaming,
  process-group/Job-Object containment, effective sandbox/approval `unattended`
  badges, and TUI screen classification.

## 7. Parity with other agent workbenches (2026-12)

From a review of T3 Code, Orca, Herdr and Rex against Sgian. Persistent
sessions, agent status, chat-native panes, the scripting CLI and remote
access were already level; the gaps are below, in build order.

**Phase 1: worktrees, diff review, checkpoints.** Design:
`docs/design/worktrees-diff-checkpoints.md`.

- Shipped in the daemon and `sgian ctl`: managed worktrees with
  `.worktreeinclude`, panes started in a worktree (`cwd`), review diffs with
  untracked files, checkpoints on hidden refs with restore and undo, an
  automatic checkpoint at the start of each agent turn in a worktree pane
  (chat-style panes on send, shell panes through the `UserPromptSubmit`
  hook), ledger records for every worktree and checkpoint change, and a
  `.worktreesetup` script run in a pane in each new worktree once its exact
  content is approved.
- Shipped in the web client (served page and Linux app): a review panel with
  the diff, worktree controls, checkpoints, line comments sent to an agent
  pane, and commit, push and pull requests with a failed check's log sent
  to an agent after you have read it.
- Shipped in the macOS app: a Review window with worktrees, diffs,
  checkpoints, line comments sent to an agent pane, and commit, push and pull
  requests with a failed check's log sent to an agent after you have read it,
  and a setup script shown in full for approval before it runs.
- Open: the same panel in the native Windows client; pull requests on hosts
  other than GitHub; setup scripts on Windows, and approving one from the web
  client.

**Phase 2: notifications and status.** Native macOS and Windows
notifications on needs-input and done. Read the OSC 7501 program status
sequence that Rex, Herdr's newer runtime and Orca all use, as a status
source beside hooks and screen classification.

- Shipped: macOS notifications, and OSC 7501 in the daemon (spec revision
  0.4), which outranks the screen heuristic and answers the feature query.
  A report's `msg`, `title` and `kind` reach the macOS, web and Windows
  clients and their notifications. Windows toasts, with the same rules as
  macOS (built 2026-12-24; CI compiles and tests them, but no one has seen
  them on a Windows machine yet). `progress` reaches every client as a bar
  under the pane. A full reset (`RIS`) clears a pane's records.
- Open: the Tauri Linux client gets the text and bar through the web UI.

**Phase 3: structured backends.** Codex app-server in place of one
`codex exec` per turn (steering, approvals, resume), with schemas pinned to
the installed Codex version. An ACP client, which adds Antigravity
(`agy acp`) and the registry agents; judge an agent by the shape of its
answers, not its version number. A visible prompt queue:
steer when the provider supports it mid-turn, queue otherwise.

- Design: `docs/design/codex-app-server.md`, checked against Codex 0.179.0.
  `docs/design/acp-client.md`, checked against Antigravity (`agy`) 1.6.4.
- Shipped: the app-server protocol module (`codex_app_server.rs`), and the
  long-lived Codex backend on top of it: one process per pane, approvals
  per action, interrupt, resume, and a fallback to `exec`. Opt-in with
  `agent_codex_transport = "app-server"`; the default is still `exec`.
  The prompt queue: a prompt sent during a turn is steered into it (Codex
  over the app-server) or waits its turn (every backend), with the queue
  shown, and removable, in the web, macOS and Windows clients.
  Codex usage: an app-server pane's model, context fill and rate-limit
  windows show in the usage badge, as Claude's do.
  The ACP client: an Antigravity pane runs on one long-lived `agy acp`
  when `agent_antigravity_transport = "acp"`, with approvals per action,
  interrupt, resume and context usage; the default is still the print
  path.
  The ACP backend was checked in the Mac app with real Antigravity turns;
  the results are in `docs/design/acp-client.md`.
- Open: making the app-server and ACP the defaults once they have had
  real use.

**From Warp (2026-12-28).** Warp's client is open source under AGPL-3.0,
so ideas only. Built, in `docs/design/warp-lessons.md`: a failed or
paused stop shown on the pane, a two-second grace after an interrupt key,
pastes with a separate Enter for terminal agents, an idle lapse for
agents' keyboard leases, credentials that expire, a dependency policy in
CI, numbered invariants in design notes, and credentials replaced in what
an agent reads over MCP. Not built: single-request credentials, and a
record per shell command.

**Phase 4: `sgian mcp`.** An MCP server exposing pane control under the
existing identity scopes and ledger, with an installer per agent and app.
This is what lets an agent inside the Claude, Codex or Antigravity desktop
app drive Sgian panes, and so each other.

- Design: `docs/design/mcp-consult.md` and `docs/design/mcp-pane-control.md`.
- Shipped: `sgian mcp` with read-only consultations of an agent from
  another provider, and `sgian mcp install` per agent. Pane tools: list,
  read and wait on panes, and send to one while holding its keyboard lease
  under the agent's own holder. Sending is off until
  `mcp_pane_control = "write"`. A skill for the pane tools, installed
  beside the consult skill. The clients show who holds a keyboard and the
  reason they gave, and name an agent holding one over MCP.
- Checked with Claude Code as a real MCP client on a shell pane, and the
  keyboard badge in the web client.
- Open: Codex and Antigravity as the client, and the keyboard badge in the
  running macOS and Windows apps.

**Phase 5: desktop app bridge.** App sessions shown in the sidebar through
hooks, hand-off by deep link (`claude://code/new`, `codex://threads/<id>`;
both prefill and never send), and tiling app windows beside Sgian through
the Accessibility API. Not planned: embedding another app's window (no
public macOS API) or driving app interfaces by Accessibility (breaks with
each vendor update).

**Later.** A mobile client or relay, a browser pane, usage tracking beyond
Claude, plugins.

**Not copying.** Reading a provider's OAuth token file to fetch usage,
launching agents with permission-bypass flags by default, pre-approving our
own hooks in an agent's config, telemetry.

## Prioritization note

Use §1 and the current release checklist for platform acceptance status.
Windows ConPTY, attach/detach and packaged-client behavior need their own
execution receipts before a platform release is considered qualified.
