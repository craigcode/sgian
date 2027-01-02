# Execution grants: Kranz authorizes, Sgian executes and displays

**Status:** Shipped end-to-end — Sgian daemon and `ctl grant` surface (`src-tauri/src/grants.rs`) + Kranz `SgianTerminalProvider` (`crates/engine/src/sgian_terminal.rs`) behind `AcpBackend::with_sgian_terminals` and automatic `MissionEngine` / `runner` per-run attachment (`AcpBackend::for_mission_worker` when `KRANZ_SGIAN_BIN` and `.kranz/serve.grant.key` are present on uncontained `sandbox.enforce: off` host sessions) with `.kranz/serve.grant.key` (`0600`) rotation.
**Depends on (Kranz side):** a `kranz-acp` crate (ACP client transport + neutral events)
extracted from `kranz-engine`, and a `TerminalProvider` seam in Kranz's ACP
client that advertises `terminal` capability only when a provider is
configured.

## 1. Boundary

Kranz decides what an agent may do and records what it did. Sgian shows a
human what is happening in a terminal and lets them take the keyboard. When
an ACP worker under Kranz asks for a terminal, the command runs in a Sgian
pane, and both sides keep a receipt that names the same grant.

Three corrections from the Kranz review are baked in:

- A terminal provider gives visibility into **routed** commands only. An
  adapter routes through `terminal/*` when it chooses to; anything the agent
  runs internally stays invisible to both projects. Containment stays with
  Kranz's sandboxing; Sgian's process-tree kill and output guard are defence
  in depth for what does flow through a pane.
- ACP terminals are create / output / wait_for_exit / kill / release. They
  have no stdin and no resize. The lease on an ACP session therefore governs
  prompt submission, permission answers and cancellation, not keystrokes.
  A pane showing an agent-created terminal is **read-only to humans by
  default**; typing into it is a takeover outside the protocol and needs an
  explicit `lease take` with a why, which is ledgered.
- A permission request proves that one request is pending. Its absence
  proves nothing, so the screen and probe heuristics stay alongside
  protocol signals rather than being replaced by them.

## 2. The grant

Kranz mints a grant per terminal request and Sgian verifies it before
executing anything. A grant is a compact JSON object plus an HMAC over its
canonical form with a key both sides hold (see §4):

```json
{"grant":"g-01J9…","mission":"m-3cda6a","run":"r-07","repo":"/abs/path",
 "cwd":"/abs/path/sub","argv":["cargo","test"],"env_allow":["PATH","HOME"],
 "expires_ms":1789600000000,"issued_ms":1789599990000}
```

Sgian's execution endpoint refuses the request unless:

- the HMAC verifies and `expires_ms` is in the future. The issue time may be
  at most 60 seconds ahead of the daemon clock and must precede or equal
  expiry. The grant lifetime cannot exceed 24 hours.
- `repo` is a workspace Sgian serves and `cwd` is inside it after
  canonicalisation (no symlink escape);
- `argv` is executed verbatim, never through a shell;
- the environment is Sgian's configured spawn environment filtered to
  `env_allow`, never values from the request;
- the grant ID is absent from the unexpired replay table.

The daemon atomically replaces `grant-replay.json` in its private data
directory (mode `0600` on Unix) before spawning. It keeps at most 16,384
unexpired IDs and prunes expired entries on load and reservation. Restarting
the daemon preserves replay protection. An unreadable or malformed table
blocks execution grants. A failed reservation write also prevents launch.
If launch fails after a successful reservation, issue a fresh grant.

Nothing in the request can widen what Kranz allowed; Sgian can only narrow
it (refuse). This is why the grant is a real boundary where per-client
identity for humans on one machine was not: the grant is a capability Kranz
mints, not a claim a caller makes.

## 3. The Sgian surface

Daemon requests, additive:

| Request | Effect |
|---|---|
| `grant_exec { grant, signature, pane? }` | verify, spawn in a fresh pane (or the given one) as a PTY child, return `{ terminal_id, pane_id, persistence_warning? }` |
| `grant_output { terminal_id }` | output so far (bounded, control sequences intact), `exit_status` (`{ exit_code, signal }`, strict XOR) once finished |
| `grant_wait { terminal_id, timeout_ms? }` | block until exit or timeout, returning `exit_status` (`{ exit_code, signal }`, strict XOR) once exited |
| `grant_kill { terminal_id }` | SIGTERM then SIGKILL after a grace across root + descendants, bound-wait for PTY reap + scrollback drain, and return `CleanupReceipt` fields (`descendants_reaped`, `output_drained`, `released: false`, `exit_status`) |
| `grant_release { terminal_id }` | terminate if still running, bound-wait for PTY reap + scrollback drain, drop the handle while keeping the pane and ledger, and return `CleanupReceipt` (`descendants_reaped`, `output_drained`, `released: true`, `exit_status`) |

The last handle sharing a grant-acquired keyboard releases it through the
normal ledger and workspace commit. Both holder and lease generation must
still match. Preexisting leases and human takeovers remain in place.
If the process is still exiting or the lease commit fails, retry
`grant_release` with the same terminal ID. `grant_kill` keeps the handle
and lease until release.

Kranz's `TerminalProvider` implementation maps `terminal/create` →
`grant_exec`, `terminal/output` → `grant_output`, `terminal/wait_for_exit` →
`grant_wait`, `terminal/kill` → `grant_kill`, `terminal/release` →
`grant_release`. Sgian's existing `RunProcess` (non-PTY exec, bounded
capture, timeout, kill) is the closest code; the delta is a PTY-backed
variant with output-by-id and release semantics. "A few hundred lines plus
tests" is an estimate until it is written.

## 4. Receipts

Before starting a PTY child, Sgian commits the keyboard lease, workspace
state and `grant.authorized { grant, mission, run, terminal_id }` to disk.
A storage failure here prevents launch. A reservation may already have
consumed the grant ID. Authorization alone does not establish that a process
started.

The pane ledger also records the outcome.

- `grant.exec { grant, mission, run, terminal_id, argv, cwd }` after launch.
- `grant.refused { grant?, reason }` when refused. If the request did not
  name an existing pane, this goes to `ledger/grants.jsonl`.
- `pane.ended { exit_code, agent, attention, mode, unattended, holder,
  output_tricks? }` as today, which closes the receipt;
- `output.suspicious` as today if the command's output hides anything.

If the command started but a final write failed, `grant_exec` returns the
terminal ID and pane ID with `persistence_warning`. Keep the handle and
avoid rerunning the command. Refusal errors include any receipt failure.
The daemon retries failed receipt writes every five seconds and at shutdown.
The retry queue lives in memory and holds up to 128 receipts or 8 MiB of
payloads. A full queue produces an explicit failure. Restore writable storage
and verify the ledger before stopping the daemon. A restart loses any receipts
that still could not be saved.

Kranz records the grant it issued and the terminal id it received. The two
records share the grant id, so an auditor can walk from a mission event to
the exact pane, its scrollback lines (`ctl lines`), and who held the
keyboard at the time.

Key distribution: Kranz already writes a read token to
`.kranz/serve.read.token` (0600). The grant key is a sibling file the
daemon reads at bind time (`ctl kranz bind --repo`), rotated by Kranz. Not
a network exchange.

## 5. Not in scope

Interactive takeover of an agent-created terminal (no ACP contract for it),
cloud execution, and any change to Kranz's policy or gate model.
