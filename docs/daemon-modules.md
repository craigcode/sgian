# Daemon module map

`src-tauri/src` is one crate, `sgian_lib`, split by concern on 2026-09-19
(PRs #41 to #45). Every child module opens with `use super::*` and lib.rs
re-imports it with `use <name>::*`, so items keep their bare names across
the crate; cross-module visibility is `pub(crate)`. Nothing here is public
API: the wire contract is the JSON in `docs/native-ipc.md`.

| File | Lines | What lives there |
| --- | ---: | --- |
| `lib.rs` | 6,726 | Shared types and the wire contract (`DaemonRequest`, `DaemonEvent`, `WorkspaceSnapshot`, `Config`), `PaneRegistry`, `DaemonServer` and every request handler, the Tauri commands and `run()`. |
| `transport.rs` | 170 | `TransportStream`/`TransportListener` (Unix socket or Windows named pipe), connect/bind, pipe naming. |
| `windows_transport.rs` | 1,090 | The named-pipe implementation (`cfg(windows)`). |
| `frame.rs` | 118 | The v2 length-prefixed frame codec. |
| `identity.rs` | 255 | Per-client credentials (M6): scopes, policy, records, `ClientIdentity`, request scoping, holder binding. |
| `windows_job.rs` | 338 | Windows job ownership, suspended agent launch and process-tree regression tests. |
| `process_tree.rs` | 222 | Fork-free parent snapshots (libproc / procfs), descendant walks, tree termination. |
| `router.rs` | 1,590 | Agent screen classification, `AgentTracker`, `OutputRouter`: scrollback append, output-guard hook, attention and usage state, OSC 7501 reports applied over the screen heuristic, subscriber fan-out. |
| `program_status.rs` | 340 | The Program Status Protocol (OSC 7501): report parsing under the spec's limits, per-pane records, the summary they add up to, the probe reply, full resets, and the foreground watch that stands in for OSC 133 prompts. |
| `terminals.rs` | 930 | `TerminalStore`: PTY spawn, liveness, generation-scoped grant hooks, input queues, kill. |
| `grants.rs` | 1,162 | Kranz execution grants (`docs/design/execution-grants.md`): RFC 2104 HMAC-SHA256 verification, `.kranz/serve.grant.key` (`0600`) loader, canonical `cwd` confinement, `PATH`-only bare binary resolution, strict `env_allow` PTY spawn, `GrantStore`, and `grant_exec`/`grant_output`/`grant_wait`/`grant_kill`/`grant_release`. |
| `agent_stream.rs` | 2,900 | Chat-native agent panes: `AgentBackendAdapter` (`Claude`, `Droid`, `Codex`, `Gemini`, `Antigravity`), persistent + per-turn spawn planning, sessions and approvals, stream-json/JSON-RPC normalization, the conversation log, the reader threads. |
| `consult.rs` | 670 | Consultations (`docs/design/mcp-consult.md`): the reviewer spawn override, limits, the in-memory `ConsultStore`, reading an answer out of the conversation log, and `consult_agents`/`consult_start`/`consult_result` with their ledger records. |
| `acp.rs` | 780 | The Agent Client Protocol as a client (`docs/design/acp-client.md`): the `initialize` line, session, prompt and cancel requests, approval replies, and a `Session` that turns each line an agent writes into Sgian events. No I/O. `agent_stream.rs` runs it for Antigravity panes when `agent_antigravity_transport` is `acp`. |
| `codex_app_server.rs` | 700 | The Codex app-server protocol (`docs/design/codex-app-server.md`): the handshake, turn, steer and interrupt requests, approval replies, and a `Session` that turns each line Codex writes into Sgian events. No I/O. `agent_stream.rs` runs it for Codex panes when `agent_codex_transport` is `app-server`. |
| `submit.rs` | 80 | How text reaches what runs in a terminal pane: one write for a shell, a bracketed paste and a later Enter for a detected agent (`docs/design/warp-lessons.md`). No I/O. |
| `secret_scan.rs` | 140 | `redact_secrets`: recognisable credentials replaced in text an agent reads over MCP, including ones a screen wrapped across rows. |
| `mcp_install.rs` | 370 | `sgian mcp install` and `sgian mcp skill`: the per-agent registration command, the embedded consult and panes skills (`src-tauri/skills/sgian-consult/SKILL.md`, `src-tauri/skills/sgian-panes/SKILL.md`) and where they are written. Makes no daemon request. |
| `mcp.rs` | 1070 | `sgian mcp`: the stdio MCP server (JSON-RPC framing, the consultation and pane tool definitions, the `McpBackend` seam the tests record through, and the pane tools' setting, holder and conversation rendering; `docs/design/mcp-pane-control.md`). |
| `output_guard.rs` | 597 | `OutputTricks` and the scanner for output that hides something from a person. |
| `ledger.rs` | 469 | Keyboard leases (`LeasePolicy`, `HeldLease`, predicates), the hash-chained ledger writer and verifier, `AgentUsage` from the status line. |
| `notes.rs` | 538 | Per-project shared context notes under `<repo>/.sgian/projects/<name>/notes/`: ledgered writes, scrub on read, the `project_notes_changed` watch. |
| `git.rs` | 220 | The one place the daemon runs `git`: environment scrubbing, output capture, repository and commit helpers. |
| `worktree.rs` | 590 | Managed git worktrees: naming and layout, create with a `--no-track` branch and recorded base, `.worktreeinclude` copying, list, guarded remove. |
| `gitdiff.rs` | 430 | Review diffs: scopes, the scratch index that makes untracked files visible, `--name-status`/`--numstat` parsing, size limits. |
| `checkpoint.rs` | 310 | Working-tree checkpoints on hidden refs: capture, list, restore with an undo point, clear. |
| `probe.rs` | 450 | `claude agents --json` mapping, process-table and Kranz-worker parsing, projects and roll-ups, hook-to-attention, pid placement. |
| `serve.rs` | 1,560 | `run_daemon`, dual local + opt-in `127.0.0.1` loopback TCP accept loop (peer-uid check on Unix sockets, mandatory `client_token` on loopback TCP), the hello gate, subscriptions, the framed request loop. |
| `daemon_client.rs` | 1,540 | `DaemonConnection` and the ctl-side `DaemonClient` (local socket/pipe + loopback TCP), token and data-dir helpers. |
| `machines.rs` | 1,600 | Saved remote workspaces (`machines`, #114): `MachineEntry` validation, global `config.json` + `0600` token storage, SSH/SSM endpoint discovery, client-owned `ssh -N -L` and `--ssm-tunnel` lifecycle, `MachineReconnectSpec`, and `<machine>/<pane>` resolution. |
| `ssm.rs` | 3,450 | AWS SSM Session Manager M5 transport (#115): `AgentMessage` binary codec, `SsmStreamState` (deferred-ACK backpressure, out-of-order reassembly, EWMA retransmit, `ResumeSession` replay), AWS KMS AES-256-GCM session encryption (`KMSEncryption` / `EncChallenge`), `xtaci/smux` v1 port-forwarding multiplexer, `wss://` (`rustls`) MGS client with one handshake per session, `ClientLeaseTracker`, and `session-manager-plugin` capture shim. |
| `ctl.rs` | 6,350 | `sgian ctl`: option parsing (`--workspace`, `--machine`), every command (`ctl machine`, steering verbs, grants, projects, leases), its argument parser and printer, the help text. |
| `ctl_git.rs` | 620 | `sgian ctl worktree`, `diff` and `checkpoint`: parsers and printers. |
| `serve_http.rs` | 889 | `sgian ctl serve`: the loopback HTTP host for the web client (embedded assets, `/api/invoke`, `/api/events` as SSE, read-only gate, Host check). |
| `tests/` | ~21,000 | The unit and in-process integration suite: `mod.rs` (shared transport helpers), `harness.rs` (`TestDaemon`), and one file per area (terminal, env_scrub, ctl_parsers, ctl_run, observability, lifecycle, config, agents, lease_identity, notes, grants, gitops). |

Where to start for a change: a new request is a variant in `lib.rs`, a
scope in `identity.rs::request_scope`, a handler on `DaemonServer`, a ctl
verb in `ctl.rs`, and a test in the matching `tests/` file. A new client-visible field is
additive on the snapshot or an event, mirrored in `docs/native-ipc.md`.
