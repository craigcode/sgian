# `sgian mcp` and cross-provider consultation

Status: all five steps of the build order are built (2026-12-19): `sgian
mcp` with the three tools, Codex, Claude Code and Antigravity reviewers,
`sgian mcp install` with the consult skill, and several reviewers from one
call. This note widens
Phase 4 of `ENHANCEMENTS.md` §7 (`sgian mcp`, pane control over MCP) with one
more capability: an agent in one provider's interface asks an agent from
another provider for an independent, read-only assessment, and the
consultation is a visible, ledgered pane like any other.

Provider facts below were read from the official documentation on
2026-12-18. They change often; re-check each against the pinned CLI version
before building on it, as the backend qualification checklist in
`docs/scripting-and-local-operation.md` §3 already requires.

## Why

A second opinion from a different model catches what the first model's
blind spots hide. Tools that do this over MCP exist (PAL MCP, Owlex,
OpenAI's Codex plugin for Claude Code, T3 Code's `delegate_task`). What they
lack is what Sgian already has: a reviewer that provably cannot write, a
record of who asked whom and what came back, a bound on recursion, and a
person able to watch the reviewer and take its keyboard.

So the consultation itself is not the feature. The feature is that a
consultation is a Sgian pane.

## Shape

```
Codex app / Claude Code / Antigravity
        │  MCP over stdio
   sgian mcp            a thin client of the daemon, like ctl
        │  framed IPC, client credential
     daemon ── consult pane (agent pane, read-only reviewer)
        │
     ledger: consult.started / consult.finished
```

`sgian mcp` is a third front end beside the GUI clients and `ctl`. It holds
no state and makes no decisions: every tool is one or two daemon requests
under the caller's credential and scope (`identity.rs::request_scope`).

## Tools

Three, not twelve. Council, cross-check, debate and red team are prompts
and fan-out over the same primitive, and belong in a skill or plugin per
agent, not in the daemon. Step 5 moved one piece of that into the daemon:
starting several reviewers at once, because only the daemon can check them
all and the running limit before any starts. Everything done with the
answers is still the asker's.

| Tool | Scope | Effect |
|---|---|---|
| `sgian_agents` | read | The reviewers available here: backend, whether its CLI is installed, and how read-only is enforced for it (see below). The installed version and whether it is signed in are not reported yet; a reviewer that is not signed in fails its consultation with the CLI's own message. |
| `sgian_consult` | write | Start a consultation: `{ reviewer, question, paths?, model? }`. Returns `{ consult_id, pane_id }` at once. |
| `sgian_consult_result` | read | `{ consult_id, wait_ms? }`. Returns the state (`running`, `done`, `failed`, `cancelled`, `timed_out`) and, when done, the reviewer's answer. |

Start and result are separate calls because Codex cancels an MCP tool call
after 60 seconds by default (`tool_timeout_sec`), Antigravity after 180, and
a review takes longer than either. `wait_ms` is capped below the smallest
default so one call never times out on the client side.

Pane control tools from the original Phase 4 (list, read, wait, send under
a lease) sit beside these and are specified in `mcp-pane-control.md`.

## The reviewer

A consultation spawns a chat-native agent pane through the existing
`AgentBackendAdapter` and sends it one turn. Three things differ from an
ordinary agent pane:

- **It is read-only, and the note says how.** The daemon picks the mode; the
  caller cannot widen it.
  - Codex: `sandbox_mode="read-only"`, which `codex_build_args` already
    passes by default. This is an OS sandbox (Seatbelt, bubblewrap) and the
    only one of the three that is a real boundary.
  - Claude Code: `--permission-mode plan --restricted --strict-mcp-config
    --tools Read,Glob,Grep`. Restricted mode (present in 2.1.281) removes
    the tools that run commands, ignores the user, project and local
    settings files and with them their hooks, and confines the file tools
    to the working directory; the tool list leaves only reading; no MCP
    server is loaded. A real CLI started this way reports exactly `Glob`,
    `Grep` and `Read` and no MCP servers in its init event. This is the CLI
    declining to offer write tools, not an operating-system boundary.
    Ignoring the settings files also means the reviewer runs on the CLI's
    default model, not the one the user configured, unless the caller
    names a model.
  - Antigravity: `agy --sandbox --settings <json>`, where the settings are
    for that run only and never saved: `toolPermission` `request-review`
    and deny rules for `write_file(*)`, `command(*)`, `mcp(*)`,
    `execute_url(*)`, `download_url(*)` and `read_url(*)`. No `--mode` is
    passed. What was tried on `agy` 1.6.1, on a machine whose saved
    profile is "turbo" with saved command grants:
    - `--mode plan` is an instruction to the model and removes no tool.
    - `--sandbox` alone stopped nothing: a file write and `touch` succeeded
      inside and outside the working directory.
    - `toolPermission: strict` refuses reads too, and the run ends with no
      answer.
    - With the settings above, reading worked; the file-write tool, the
      edit tool, a shell command that the saved grants allow, and a write
      from a subagent were each refused as matching a deny rule.

    This is the CLI refusing each use of a tool it still offers, so the
    model sees write tools and learns they are denied when it tries one.
    Not covered: the person's plugins and hooks still load; reading files
    outside the workspace follows the person's own setting; and with
    commands denied the reviewer has no search tool, so it reads files by
    path. `--settings` appears in the changelog from 1.5.8; an older `agy`
    rejects the flag and the consultation fails at start.

    The `Gemini` backend still targets Gemini CLI, which stopped serving
    consumer Google logins on 2026-06-18, and cannot be a reviewer.

  `sgian_agents` reports `sandboxed`, `tool-restricted` or `deny-rules` per
  reviewer so
  the caller and the person reading the ledger know which they got. A
  consult pane never maps to `unattended`; a mode that would is refused.
- **It is never left waiting for a person.** A reviewer that asks for
  approval is answered "no" by the daemon at once, since nothing it is
  allowed to do needs approval. A Claude Code reviewer's process is stopped
  when its one turn is over; a person's follow-up in the pane resumes the
  session with the same restrictions. A reviewer pane is not started again
  when a client bootstraps or the daemon restarts, which would leave its
  CLI running with nothing to do.
- **It cannot consult.** The reviewer starts with no user MCP
  configuration (`--strict-mcp-config` for Claude Code, `--ignore-user-config`
  for Codex), so `sgian mcp` is not among its tools. Antigravity has no
  flag for that: its MCP servers stay configured and every MCP call is
  refused by the `mcp(*)` deny rule. The adapters do not pass these today, which means an
  ordinary agent pane does inherit the user's servers; only consult panes
  change. As a second guard the daemon sets `SGIAN_CONSULT_DEPTH` in the
  reviewer's environment and `sgian mcp` refuses `sgian_consult` when it is
  set. Depth is therefore one. Raising it is a later decision, not a
  setting.
- **It does not see the asker's conclusions.** The reviewer gets the
  question and the paths, in the repository at its current state. The
  daemon adds nothing from the asking session. Whether the asker leaks its
  own view into `question` is up to the asker; the skill text that ships
  with each installer tells it not to.

The daemon does not compare or reconcile answers. It has no model and
should not gain one for this. The asking agent reads the answers and
investigates the differences; tests and source decide, not a vote.

## Limits

Daemon-enforced, in config with these defaults:

- one turn per consultation, with a wall-clock timeout (10 minutes), after
  which the pane's process tree is killed as `ctl process` does today;
- at most three consultations running per workspace, further starts
  refused, not queued;
- the answer returned to the caller capped (64 KiB) and passed through the
  agent-event scrub, since it is text another agent will act on.

No token or money budget in the first version. The status line already
gives usage for Claude Code only; a budget that covers one provider of three
would mislead. Every consultation draws on the user's own plan limits with
that provider, and the installer says so.

## Records

On the consult pane's ledger:

- `consult.started { consult, asker, reviewer, enforcement, model?,
  question_hash, paths }`, durable. `asker` is the credential holder of the
  `sgian mcp` connection, derived, never declared.
- `consult.finished { consult, state, elapsed_ms, answer_hash }`.
- `pane.ended` and `output.suspicious` as for any pane.

The question and answer stay in the pane's conversation log, citable by
line. The daemon's own table of consultations is in memory: after a restart
`sgian_consult_result` no longer knows an earlier id, and the pane and its
ledger are the record. A consult pane joins the asker's project when the asking process sits
in a pane that has one (the same process-tree placement `ctl hook` uses), so
the project's merged ledger and dossier include it.

## Identity and installation

`sgian mcp` connects as `ctl` does: the workspace token, or
`SGIAN_CLIENT_TOKEN` when set. It starts a daemon only for a
consultation. An agent starts every registered server in every session,
so answering `initialize` and `tools/list` must not start a daemon in
each folder an agent is opened in. Nor must `sgian_agents`: Antigravity
calls it without asking the person, where it holds `sgian_consult` for
approval, so a listing that started a daemon would start one before
anyone had agreed to anything. `sgian_agents` asks a daemon that is
already running; with none, `sgian mcp` builds the same listing itself
from the two configuration files a daemon would read and from which
reviewer CLIs are installed, in the environment the asking agent gave it.
A configuration a daemon would refuse to start with is reported as the
tool's error. For a remote workspace (`--machine`) the listing is always
the remote daemon's. `sgian mcp install <claude|codex|antigravity>`
prints the registration command for that agent and runs it only with
`--apply`. It never edits an agent's permission settings or pre-approves
its own tools, in line with "Not copying" in `ENHANCEMENTS.md` §7. Codex and
Claude Code each share their MCP configuration between the CLI and the
desktop app, so one registration covers both.

## Authentication and terms

Sgian spawns the provider's unmodified CLI under the login the user already
has, and never reads, stores or forwards a provider credential. Antigravity's
terms permit headless use from another harness in so many words. Anthropic's
permit a user's own login in the unmodified binary and forbid third parties
from intermediating plan credentials; OpenAI's documentation recommends API
keys for automation. Neither names the case of a local tool starting the
CLI, so treat that as unconfirmed and keep API-key operation working for
every reviewer.

## Not in scope

- Delegation with write access. That is authorization, which belongs to
  Kranz (`docs/design/execution-grants.md`); a write-capable hand-off should
  arrive as a Kranz grant, not as a wider consult.
- A knowledge store. Verified findings can go in project notes
  (`docs/design/shared-context-notes.md`); adding `status` and `commit` to a
  note's front matter is a separate small change.
- Reconciliation, debate rounds or scoring inside the daemon.
- Source disclosure policy beyond the reviewer being chosen explicitly per
  call. A per-project allowlist of reviewers is the likely next step and is
  needed before this is used on a customer's code.

## Build order

1. `sgian mcp` over stdio with `sgian_agents`, and the daemon requests and
   ledger records for a consultation with a Codex reviewer. Tests with the
   fake driver in `tests/agents.rs`; one live run started from Claude Code.
   **Built**; the live run was driven by a script speaking MCP to the
   built binary with the real Codex CLI as reviewer, not from Claude Code.
2. The Claude Code reviewer with the tool restrictions, and a live run
   started from the Codex desktop app. **Built**, with the live run done
   from the Codex CLI instead: Codex called `sgian_agents` and
   `sgian_consult_result` unprompted and held `sgian_consult` for a
   person's approval, which `codex exec` cannot give.

   Run from the Codex desktop app (26.1215, 2026-12-19) by a person, with
   the binary and skill of step 5 registered by `sgian mcp install codex
   --apply`: Codex read the installed skill, called `sgian_agents`, then
   `sgian_consult` with the Claude Code reviewer, and read `calc.py`
   itself while it waited on `sgian_consult_result`. The reviewer answered
   correctly in 6 seconds as `tool-restricted`; its pane ended with a
   verified ledger, no reviewer process was left and the repository was
   unchanged. The thread's approval policy was `on-request` with Codex's
   automatic approval reviewer, and its log records no approval request
   for `sgian_consult`, so no person was asked. Two things the run showed:
   - The app starts `sgian mcp` in the thread's project folder, so that
     folder is the workspace a reviewer reads.
   - A global registration reaches every Codex thread, and `sgian mcp`
     starts a daemon for its folder as soon as Codex connects, before any
     tool is called. Threads already open in other projects each got a
     daemon with one idle shell pane. Fixed in step 1: the daemon is
     now reached on the first tool call.

   A live Claude Code reviewer (2.1.281, 2026-12-19), driven by a script
   speaking MCP to the built binary: it answered correctly in 8 seconds,
   listed `Glob`, `Grep` and `Read` as its only tools, and did not attempt
   a file write or a shell command for lack of a tool; the repository was
   unchanged and the pane ended with a verified ledger. That run also
   showed three earlier reviewer panes being started again, idle, when the
   daemon restarted; they kept their restrictions. Fixed as described
   under "It is never left waiting for a person".
3. `sgian mcp install`, and a skill per agent carrying the independent-review
   wording. **Built**, as one skill, not one per agent: `sgian-consult`
   (`src-tauri/skills/sgian-consult/SKILL.md`, compiled into the binary and
   printed by `sgian mcp skill`). Claude Code and Codex read the same skill
   format, and nothing in the text depends on which agent is asking.

   `sgian mcp install <claude|codex|antigravity>` prints the agent's own
   registration command (`claude mcp add --scope user`, `codex mcp add`,
   `agy mcp add`) and where the skill would go, and changes nothing.
   `--apply` runs that command and then writes the skill to
   `$CLAUDE_CONFIG_DIR/skills`, `$CODEX_HOME/skills` or, for Antigravity,
   `~/.gemini/config/skills`. What it leaves alone, on purpose:
   - It never edits an agent's configuration file itself; the agent's CLI
     does that.
   - It approves no tool. Whether the agent asks before a consultation is
     the agent's setting, and stays the person's to change.
   - It replaces only a skill file it wrote (a marker line says so) and
     refuses to overwrite one a person wrote under the same name.
   - If the registration command fails, no skill is written.

   Applied with the real CLIs (Claude Code 2.1.281, Codex 0.179.0,
   Antigravity 1.3.6) against scratch configuration folders: all three
   accepted the command and recorded the server. Not checked: that each
   agent then picks the skill up from that folder in a real session, and
   an install into a person's real configuration.

   Installed into a person's real configuration (2026-12-20) from a
   release build at `~/.local/bin/sgian`, for Codex, Claude Code and
   Antigravity, then run headless in a scratch repository whose `add()`
   subtracts. Each run asked the same question; every reviewer answered
   correctly, the repository was unchanged, no reviewer process was left
   and `ledger --verify` passed where it was run (the two runs with
   Antigravity).

   | Asking | Reviewer | Label | Answer in |
   | --- | --- | --- | --- |
   | Claude Code 2.1.281 (`claude -p`) | Codex 0.179.0 | `sandboxed` | 9 s |
   | Antigravity 1.6.1 (`agy -p`) | Codex 0.179.0 | `sandboxed` | 8 s |
   | Claude Code 2.1.281 (`claude -p`) | Antigravity 1.6.1 | `deny-rules` | 17 s |

   What the runs showed:
   - Claude Code picked the skill up from `~/.claude/skills` and loaded it
     unprompted. Its questions were fuller and neutrally worded;
     Antigravity, with no skill, found the tools from their descriptions
     and asked a one-line question.
   - Claude Code asks before every sgian tool. Headless, with nothing
     allowed, it refused `sgian_agents` and `sgian_consult` and no daemon
     started; the runs above allowed the three tools with `--allowedTools`.
   - Antigravity runs `sgian_agents` without asking and asks before
     `sgian_consult`; headless, it denied the consultation. The run above
     allowed the three tools with `--settings`, which lasts one session.
     Because the listing is not held, Antigravity started a daemon in the
     project folder before a person had approved anything. Fixed in
     step 1: the listing no longer starts a daemon ("Identity and
     installation"). Rerun with the installed binary rebuilt: headless
     Antigravity in a fresh folder still called `sgian_agents` unasked,
     got the five reviewers back in 0.04 s, and `sgian ctl daemons`
     showed no daemon running and no entry for the folder.
   - The Antigravity reviewer reported that shell commands were refused by
     a permission rule, so it could not list files or read git history.

   Not checked: either agent's interactive approval prompt, and skill
   pickup in Codex's CLI (the desktop app run in step 2 covers the app).

   After those runs the skill was placed by hand in
   `~/.gemini/config/skills/sgian-consult`, the personal skill folder
   Antigravity 1.6.1 names in its own migration text, and a new headless
   session listed it with its description without reading the file. The
   install now writes it there. Antigravity's documentation was not
   consulted for that path, and no environment variable is known to move
   it, so the install always uses the home directory.

   The same consultation run again from Antigravity with the
   installer-written skill (2026-12-20, Codex reviewer, `sandboxed`,
   correct in 11 seconds, ledger verified): Antigravity read the skill
   file as its first step without being told to, from a prompt that did
   not name the tools. Its question now asked the reviewer to cite file
   and line and to say what it could not check, where the run without the
   skill asked one bare line, and it reported its own reading of the file
   separately from the reviewer's answer.

   The registered command is the absolute path of the binary that ran the
   install, so moving or replacing the binary at another path needs a new
   install.
4. An Antigravity reviewer, after the Phase 3 ACP client or a `agy -p`
   adapter exists. **Built** on an `agy -p` adapter: `antigravity` is a
   fifth agent backend (`agent new --backend antigravity`, short name
   `agy`), one process per turn, resumed with `--conversation`. `agy` does
   not read a prompt from stdin, so the prompt is passed as the value of
   `-p`; it is therefore visible to other users of the machine in the
   process list while the turn runs, and a `.cmd` shim is refused because
   a prompt cannot be passed safely through `cmd.exe`. A live consultation
   returned the right answer and reported both its write and its command
   as refused; the workspace was unchanged.

   On terms: Antigravity's FAQ says calling the unmodified CLI as a tool
   or subagent from another harness, and headless use, are permitted. A
   reply on Google's developer forum (2026-09-25, not marked as staff)
   says the opposite about an MCP server that wraps `agy -p`. The FAQ is
   the official page; the disagreement is recorded here because the
   stated consequence is suspension of Antigravity access.
5. Parallel consultations from one call, if steps 1 to 3 show people asking
   two reviewers by hand. **Built** on request, without that evidence:
   nobody has used steps 1 to 3 yet, so whether people ask two reviewers
   is still unknown.

   `sgian_consult` takes `reviewers` (two or more, each once) in place of
   `reviewer` and returns a `group_id` with one consultation per reviewer;
   `sgian_consult_result` takes the `group_id` and returns every
   reviewer's result, with `state` `finished` once none is running. There
   is still no fourth tool. What a group does and does not do:
   - Every reviewer is checked (known, able to review, installed) and room
     for all of them under `consult_max_running` is needed before any pane
     is created, so a group is not left half-started by a foreseeable
     failure. A reviewer that fails as it starts is reported as failed and
     the others carry on.
   - Each reviewer gets the same prompt, built once, and none is shown
     another's answer. There is no second round.
   - The answers come back side by side. The daemon does not merge, rank
     or vote; reconciling them stays with the asker, as "Not in scope"
     says.
   - `model` is refused with `reviewers`, since a model name belongs to one
     provider.
   - Each pane's `consult.started` record carries the `group`. A group is
     as durable as its consultations: in memory, gone after a restart.

   A live group of Codex and Antigravity answered the same question in 14
   seconds, the slower reviewer's time, not the sum.

   Two installed agents then asked a group themselves, headless, with the
   binary built from main after step 5 merged and the three tools allowed
   for the session. Each asked Codex and Antigravity, in one call, whether
   an `add()` that subtracts really adds:

   | Asker       | Codex (`sandboxed`) | Antigravity (`deny-rules`) | Whole run |
   |-------------|---------------------|----------------------------|-----------|
   | Claude Code | correct, 9 s        | correct, 16 s              | 35 s      |
   | Antigravity | correct, 13 s       | correct, 16 s              | 40 s      |

   - Both askers loaded the installed skill first, unprompted, sent one
     `sgian_consult` with `reviewers`, and got both answers from one
     `sgian_consult_result` on the `group_id`.
   - Each reviewer ran in its own pane; `sgian ctl ledger PANE --verify`
     passed for all four panes, and the test repository was unchanged.
   - Antigravity asked an Antigravity reviewer, as the test prompt told it
     to, and was not refused. Nothing in the daemon stops an asker from
     choosing its own provider, and that answer is not an independent one;
     only the skill tells an asker to pick a reviewer from another provider.

Each step ends with something usable; step 1 alone gives Claude Code a
sandboxed Codex reviewer with a receipt.
