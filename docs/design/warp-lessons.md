# What Sgian took from Warp

Status: built 2026-12-28. Checked in part with a real Claude Code pane on
2026-12-31 (see the table). Not looked at in a running app.

## Problem

Warp's client became open source in 2026 (`warpdotdev/warp`, AGPL-3.0). It
runs other vendors' terminal agents and manages several of them, which is
Sgian's ground. A read of the repository on 2026-12-28 found eight things
it does that Sgian did not. Warp's licence means its code cannot be used
here: each item below was built from a description of the behaviour, and
nothing was copied.

## Non-goals

- Anything that edits an agent's own settings. Warp marks folders as
  trusted and turns off an agent's approval prompts for runs it manages.
  Sgian does neither (`SECURITY.md`).
- New agent states on the wire. `attention` stays `working`,
  `needs_input` or `idle`; what a stop said travels in the status note
  clients already show.
- Hiding secrets from the person at the pane. Redaction applies to the
  copy an agent reads over MCP.
- Credentials good for one request. A credential can now expire; it is
  still good for any number of requests until then.
- Timing out a person's keyboard lease.

## Invariants

1. A Claude Code turn that ends in an API error shows as failed, with the
   reason, until the agent does something else.
2. A turn that stops while background work is still running shows as
   paused, with the number of tasks, until the agent does something else.
3. Only the count of background tasks leaves the hook; their contents do
   not reach the daemon.
4. After an interrupt key is sent to a pane whose agent a hook reported as
   working, the pane stops showing "working" within about two seconds
   unless another hook arrives.
5. An interrupt key changes nothing for a pane that no hook reported as
   working.
6. Text sent over MCP to a terminal pane with a known agent in it arrives
   as one paste, and Enter is a separate, later write.
7. Text sent to a plain shell pane arrives exactly as before: one write.
8. Text inside a paste cannot end the paste early or press a key.
9. A keyboard that an MCP client took and then left without input for
   `mcp_lease_idle_secs` is taken back, and the ledger records it.
10. A person's lease never lapses.
11. A credential issued with a time to live is refused once that time has
    passed: on a new connection and on the next request of an open one.
12. A credential issued without one is unaffected.
13. Every dependency's licence is on the list in `src-tauri/deny.toml`,
    and every dependency comes from crates.io or this repository.
14. Text an agent reads from a pane over MCP has recognisable credentials
    replaced, and says how many.
15. A credential that the terminal wrapped across two rows of a screen is
    replaced whole.
16. Replacing a credential does not change the number of lines.

## Design

**Stop notes (1 to 3).** `sgian ctl hook` now also reads a hook payload's
`error` and `background_tasks`, and sends the error's name and the number
of tasks with `agent_signal`. `StopFailure` joins `Stop` as an idle
reading. `stop_note_from_hook` (`probe.rs`) turns a `StopFailure` into a
status note with state `error` and a `Stop` with running tasks into one
with state `idle`, and the router keeps it per pane (`hook_note`) as the
status to show when the program in the pane has not reported one over OSC
7501. The next hook replaces it; a move away from idle and a respawn drop
it. One hook is the exception: Claude Code sends an `idle_prompt`
Notification a minute after any stop, to say it is still waiting. That is
not the agent doing something else, so the note stays. The check with a
real agent found this: without it a failed turn's note lasted a minute. A failed or paused stop is ledgered as `hook.received`. Chat-style
agent panes are not involved: their turn's end already carries its
subtype in the conversation.

**Interrupt grace (4, 5).** A hook's reading outranks the screen for 20
seconds. An interrupted turn fires no hook, so the badge stayed on
"working" for that long. Input that is exactly Ctrl-C or Escape now
shortens the window to two seconds (`note_interrupt_key`, `router.rs`),
after which the screen is classified again. A hook inside the window
renews it as usual.

**Submit strategies (6 to 8).** `submit_plan` (`submit.rs`) turns a text
and a "press Enter" flag into writes. With no agent detected in the pane
it is one write. With one, the text is wrapped in bracketed-paste markers
after control characters other than tab and line break are removed, and
Enter follows after a delay chosen per agent. `sgian_pane_send` asks the
daemon which agent is in the pane (`snapshot`) and runs the plan. The
delays are starting values, not measurements.

**Idle lapse (9, 10).** `expire_idle_agent_leases` (`lib.rs`) removes
leases whose holder starts with `mcp:` and whose last input, or take, is
older than `mcp_lease_idle_secs` (unset 1800, 0 never). It runs every five
seconds and before each lease read, take, release and write. Each lapse is
a `lease.revoked` record by `daemon` and a `revoked` lease event. A prompt
sent to an agent pane restarts the clock.

**Expiring credentials (11, 12).** `identity issue --ttl` (seconds, or
`30m`, `8h`, `7d`; at most a year) stores `expires_at_ms` on the record.
`ClientRecord::is_active` is the one test every lookup uses. The same
five-second timer revokes expired records, which ends their event streams.

**Dependency policy (13).** `src-tauri/deny.toml`, checked in CI with
`cargo deny check licenses bans sources`. Known vulnerabilities stay with
`cargo audit` in the same job.

**Redaction (14 to 16).** `redact_secrets` (`secret_scan.rs`) matches
formats that identify themselves: private key blocks, AWS, GitHub, Slack,
Google and Stripe keys, `sk-` API keys, Sgian client tokens and JSON web
tokens. `sgian_pane_read` applies it and returns `redacted_secrets`. For a
screen read it is given the pane's width, joins full rows and scans again
for matches that cross a row end. A token that ends exactly at the right
edge cannot be told from one that carries on, so the word after it is
replaced too.

## Checks

| # | Check | How | Verified |
| --- | --- | --- | --- |
| 1 | `hook_signal_sets_the_owning_pane_badge_over_ipc` | test | 2026-12-28 |
| 1 | A real Claude Code turn ending in an API error | manual | 2026-12-31: an expired sign-in showed "Turn failed: sign-in failed", ledgered, and still there after the one-minute reminder |
| 2 | same test | test | 2026-12-28 |
| 2 | A real turn stopping with a background task | manual | no |
| 3 | `hooks_map_onto_attention_and_panes` (the task list is reduced to a count) | test | 2026-12-28 |
| 4 | `an_interrupt_key_cuts_a_hooks_working_short` | test | 2026-12-28 |
| 4 | Pressing Escape in a real Claude Code pane with hooks installed | manual | no: needs a turn that runs, and the sign-in on the test machine had expired |
| 5 | same test | test | 2026-12-28 |
| 6 | `a_shell_gets_one_write_and_an_agent_gets_a_paste_then_enter` | test | 2026-12-28 |
| 6 | A real agent submitting a multi-line prompt sent this way | manual | 2026-12-31: Claude Code 2.1.281 took a three-line prompt as one message and submitted it. Codex and Antigravity not tried |
| 7 | same test; the in-process send test still passes | test | 2026-12-28 |
| 8 | same test | test | 2026-12-28 |
| 9 | `an_agents_idle_keyboard_lease_lapses_and_a_persons_does_not` | test | 2026-12-28 |
| 10 | same test | test | 2026-12-28 |
| 11 | `a_credential_with_a_ttl_stops_working_by_itself` | test | 2026-12-28 |
| 11 | An open event stream is cut at expiry | none | no |
| 12 | same test | test | 2026-12-28 |
| 13 | `cargo deny --offline check licenses bans sources` | manual | 2026-12-28, locally; CI not yet run |
| 14 | `recognisable_secrets_are_replaced_and_ordinary_text_is_not` | test | 2026-12-28 |
| 14 | `sgian_pane_read` on a pane showing a token | none | no |
| 15 | same test | test | 2026-12-28 |
| 16 | same test | test | 2026-12-28 |

## Open

- The Enter delay for Claude Code (150 ms) worked once. The ones for
  Codex and others are guesses until a real agent is driven this way. If
  an agent drops the Enter, raise its delay in `enter_delay`.
- When the reminder arrives, clients get one `agent_state` without the
  note and then one with it. The note is right afterwards; a client that
  redraws on every event may blink.
- `StopFailure` is not in the hook list most people have installed; the
  README's example now includes it.
- Redaction covers what an agent reads over MCP. The served web client,
  `ctl` output and consultations are unchanged.
- From the same review, not built: single-request credentials, and a
  structured record per shell command (exit code, directory, timing).
