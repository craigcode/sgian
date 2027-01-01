# Sgian

**Sgian is a tmux for coding agents: a terminal multiplexer whose daemon
watches the agents in its panes, tells you who needs you, and keeps a record
of who typed what.**

A Rust daemon owns your shells and agent sessions per workspace; the native
macOS and Windows clients, the Tauri Linux client and a phone-sized served
view are thin views over it, so closing a window never kills a session. Panes
are shells or chat-native agent panes (Claude Code, Factory Droid), and a
shell running an agent TUI is badged by attention state so you can see which
agent is waiting on you. A scriptable `ctl` command, keyboard leases with a
hash-chained ledger and per-client credentials make it a place to run several
agents at once without losing track of who typed what.

![The macOS client with two Claude Code agents side by side. One has finished and is marked unattended with the keyboard lease held; the other is waiting on a permission prompt. The sidebar shows the project and its attention roll-up.](docs/images/two-agents.png)

*Two Claude Code agents in one workspace: one running unattended with the
keyboard held, one waiting on a permission prompt, and the roll-up in the
sidebar.*

<img src="docs/images/phone-overview.png" alt="The session overview in the served web view at phone width: the project roll-up, then a card per pane with its agent state, keyboard holder and usage." width="340">

*The same session from a phone, through `sgian ctl serve` over an SSH tunnel.*

## Install

0.1.0 is a source release: build it yourself, on macOS 13+, Windows 10
1809+ or a Linux distribution on the Ubuntu 22.04/WebKitGTK 4.1 baseline.
Signed installers (DMG, MSIX, Debian package and AppImage) with automatic
updates come in a later release from the workflow described under
[Distribution](#distribution). You need Node.js 22.12+ and the Rust
toolchain pinned in `rust-toolchain.toml`:

```bash
npm ci --ignore-scripts
npm run dev
```

## First five minutes

1. Open a workspace. The app asks for a project directory, or set
   `SGIAN_WORKSPACE=/path/to/project` before launching. One daemon per
   workspace starts on demand and outlives the window.
2. Split the view with Ctrl/Cmd+Shift+| (row) or Ctrl/Cmd+Shift+_ (column).
   Ctrl/Cmd+K opens the command palette; Ctrl/Cmd+Shift+N opens an agent
   pane in a new split.
3. Run `claude` in a shell pane. The tab badge follows the agent's state
   (working, needs input, idle) and flags unattended permission modes.
4. Script it from another terminal:

   ```bash
   sgian ctl panes
   sgian ctl new --agent --name reviewer
   sgian ctl send reviewer "summarise the failing tests"
   sgian ctl agent --watch
   ```

5. Take a pane's keyboard with Ctrl/Cmd+Shift+T before you type into an
   agent someone else is driving, and hand it back with Ctrl/Cmd+Shift+L.
   Watch from a phone with `sgian ctl serve` over an SSH tunnel.

Everything below is reference. Contributors should start with
[CONTRIBUTING.md](CONTRIBUTING.md).

## Run from source

Keep rustup ahead of any system Rust installation on `PATH`.
The React/Vite frontend lives in `ui/`; the Tauri backend lives in `src-tauri/`.
Tauri starts Vite automatically in development and builds `dist/` for packaged
applications. Linux development additionally requires Tauri's
[documented system dependencies](https://v2.tauri.app/start/prerequisites/#linux).

Supported native desktop targets are macOS 13+, Windows 10 version 1809+
(ConPTY), and Linux distributions compatible with the Ubuntu 22.04/WebKitGTK
4.1 build baseline. Every release is gated by native builds on all three
platforms.

### Native macOS and Windows clients

The macOS client in `apps/macos` uses SwiftUI/AppKit and the same
Rust daemon and authenticated IPC protocol as the Tauri client, embeds SwiftTerm
for native terminal rendering, and presents shell and agent panes in a macOS
sidebar interface.

`apps/windows` contains the non-Tauri Windows client: a C# WinUI 3 app with
native workspace/sidebar/chat/settings UI and a local WebView2+xterm terminal
surface. It talks to the same Rust daemon over its owner-restricted named pipe,
so ConPTY sessions and agents still survive the window closing.

```bash
# Build and exercise the Swift client against a real temporary daemon
scripts/verify-macos-native.sh

# Produce apps/macos/build/Sgian.app with the Rust daemon helper bundled inside
scripts/build-macos-native.sh
open apps/macos/build/Sgian.app

# On Windows: verify protocol logic, then build a portable app + unsigned MSIX
scripts\verify-windows-native.ps1
scripts\build-windows-native.ps1
```

CI packages and launches the native app against a temporary daemon, then
uploads an architecture-labelled `sgian-macos-native-*` ZIP. Those validation
artifacts use ad-hoc signing. Production native signing/notarization and updater
feeds are wired through the separate draft release workflow.

The macOS native client requires macOS 13+; the Windows native client targets
Windows 10 version 1809+ and is built with the stable Windows App SDK 2.4. Set
`SGIAN_WORKSPACE=/path/to/project` when launching from a terminal, or choose a
workspace from the app. See
`docs/native-ipc.md` for the client/daemon contract.

## Architecture

A single binary runs in three modes:

- **GUI** - the Tauri app (a thin client).
- **Daemon** (`--daemon`) - a long-lived, per-workspace background process that owns the
  pane registry, PTY sessions, layout, and persistence. It talks to clients over a
  token-authenticated Unix domain socket on macOS/Linux or a per-user named pipe
  on Windows. It detaches from the launching session and outlives the GUI
  (tmux-style), so closing the window leaves your shells running.
- **Control CLI** (`ctl`) - scriptable access to a workspace's daemon.

### Daemon

- Structured logging via `tracing` with bounded log rotation.
- Advisory `flock` locking so only one daemon owns a workspace.
- Subscribe catch-up: new clients receive recent scrollback on attach.
- Restore policy: `auto_respawn` (default, revives ended panes on bootstrap) or
  `restore_on_demand` (ended panes are restored but not auto-restarted until
  `ctl restart`).
- Workspace key collision detection across config layers.
- Workspace identity is canonical: `/a/b`, `/a/b/`, and symlinks to the same
  directory share one workspace and one daemon.
- Env scrubbing: vars in `scrub_env` are removed before spawning PTYs; explicit
  `env` values take precedence over the scrub list. Claude Code's own
  child-session markers (`CLAUDECODE`, `CLAUDE_CODE_CHILD_SESSION`,
  `CLAUDE_CODE_ENTRYPOINT`) are always dropped, so a daemon started from
  inside a Claude Code session does not make every pane's `claude` a child
  session with transcripts off.
- Closing a pane (or the daemon exiting) terminates the pane's whole process
  tree, not just its shell: descendants are found without forking (libproc on
  macOS, /proc on Linux) and signalled (SIGTERM, then SIGKILL after a grace
  period); on Windows the child is held in a kill-on-close Job Object.
- Config file-watch with live reload.
- Bounded log rotation so logs do not grow unbounded.
- Agent awareness (shell panes): the daemon classifies a pane's screen for known
  agent TUIs (Claude Code) and broadcasts `agent-state` transitions
  (working / needs input / idle), badged on the pane's tab. On Unix it also
  polls `claude agents --json` (`agent_probe_interval_ms`, default 2000) and
  maps sessions to panes through the process tree, so Claude Code's own
  state outranks screen scraping while fresh and a finished session clears
  the badge. The agent's permission mode is read off the same screen
  (`auto`, `bypass`, `accept-edits`, `plan`); a pane whose agent runs tools
  without approval is flagged `unattended` in every client, in `ctl agent`,
  and in the ledger as `mode.changed`, so an unattended run is never
  invisible. Agent-kind panes carry their configured permission mode the
  same way.
- Keyboard lease: one holder per pane. While a pane is held, input from
  anyone else is refused (`lease_policy: "open"`, the default) or every write
  needs the lease (`"required"`). Takeovers, forced revocations, and releases
  are appended to a per-pane hash-chained ledger with a mandatory hand-back
  note; keystrokes are never recorded, only counts. The lease is a
  coordination and audit record: every client still shares one workspace
  token, so it is not yet a security boundary. See
  [docs/design/keyboard-lease-and-ledger.md](docs/design/keyboard-lease-and-ledger.md).
- Agent panes: a daemon-owned Claude stream-json or Factory Droid JSON-RPC
  process per pane, selected when the pane is created. Both feed a normalized
  event stream with permission round-trips, bounded conversation logs, and
  session resume. They use the provider CLI's existing login.

### Control CLI

- Shell-aware exit codes: POSIX shells and fish both see correct status, with
  family-aware argument quoting (fish's single-quote escape rules differ).
- `ctl run --timeout MS` bounds the wait for the exit marker (a marker miss —
  e.g. a foreground TUI in the pane — then fails cleanly instead of hanging).
  Batched runs report per-pane exit code, timeout, elapsed time, and a bounded
  output tail (text or JSON).
- `ctl process` for non-PTY argv execution with exact exit codes (automation).
- `ctl diagnostic` produces a JSON support bundle with pane IDs, kinds and
  states, uptime, selected settings and a short list of known event names.
  It omits paths, pane titles, shell arguments, environment values, raw log
  messages, conversations and scrollback. Review the bundle before sharing.
- `ctl new --profile NAME` to create a pane from a named shell/agent profile.
- Batched multi-pane exec via `--all` / `--panes`.
- `--lf` / `--raw` literal LF flag for precise input control.
- `ctl lease take|release|status` to claim, hand back (with a note), or show a
  pane's keyboard lease; `ctl send --as HOLDER` attributes input to a holder.
  In the clients: `Ctrl/Cmd+Shift+T` takes the active pane's keyboard,
  `Ctrl/Cmd+Shift+L` releases it with a note. Every lease carries a
  generation; `--generation N` on `send` or `lease release` makes a late
  command from a previous holder fail as stale.
- `ctl ledger [PANE] [--verify]` to print or verify a pane's hash-chained
  ledger (lease handovers, attention transitions, pane exits); a closed
  pane's ledger stays readable by id.
- `ctl agent --watch [PANE] --json` to stream agent-state, lease and pane-end
  transitions to a script instead of polling.
- `ctl hook`: the command a Claude Code hook runs. It reads the hook payload
  from stdin, finds the pane that owns the calling process (this workspace
  first, then every running daemon) and sets the badge from the hook in
  well under a second: Notification (`permission_prompt`, `idle_prompt`,
  `elicitation_dialog`) → needs input, `UserPromptSubmit`/`PreToolUse` →
  working, `Stop` → idle. A `StopFailure` (the turn ended in an API error)
  shows as failed with the reason, and a `Stop` that leaves background
  tasks running shows as paused, until the agent does something else.
  Ledgered as `attention.changed` with evidence `hook`, plus
  `hook.received` with the message for Notifications and for a failed or
  paused stop. Always exits 0. Add it to `~/.claude/settings.json` (use the full path to the
  binary if `sgian` is not on `PATH`):

  ```json
  {
    "hooks": {
      "Notification":     [{ "hooks": [{ "type": "command", "command": "sgian ctl hook" }] }],
      "UserPromptSubmit": [{ "hooks": [{ "type": "command", "command": "sgian ctl hook" }] }],
      "PreToolUse":       [{ "hooks": [{ "type": "command", "command": "sgian ctl hook" }] }],
      "Stop":             [{ "hooks": [{ "type": "command", "command": "sgian ctl hook" }] }],
      "StopFailure":      [{ "hooks": [{ "type": "command", "command": "sgian ctl hook" }] }]
    }
  }
  ```

  A pane bound to a Kranz run needs no relay from Sgian: the run registers
  its own `kranz hook-status` hooks, so both lanes see the same signal.
- `ctl statusline`: the command Claude Code's status line runs. It reads the
  status-line payload from stdin after every turn (debounced by Claude Code
  at 300 ms), records the session's model, context fill and rate-limit
  windows against the pane that owns the calling process, then prints the
  line: your own status command's output when one follows `--exec` (fed the
  same payload), else a compact default like `Opus · 40% context · 5h 23%
  ↻ 1h10m`. Every client shows the same line beside the pane, amber past
  80%, and the project heading carries the account's freshest limit line.
  Push, not poll: no credentials, no scraping. Always exits 0.

  ```json
  { "statusLine": { "type": "command", "command": "sgian ctl statusline --exec ~/.claude/statusline-command.sh" } }
  ```

  Drop `--exec …` to use the default line. Rate limits appear
  only for Pro and Max subscriptions and only after the first turn.
- `ctl identity issue|list|revoke` and `ctl whoami`: per-client credentials
  (docs/design/client-identity.md). A credential fixes the holder the daemon
  attributes every keystroke and lease to, carries scopes (`read`, `write`,
  `admin`; default `read`), and is the credential a second machine presents
  over an SSH-forwarded socket. Set `identity: required` in the config and
  the workspace token can only read and administer: every write then needs
  a credential, so the ledger's "who" is evidence, not a claim. `--ttl`
  (seconds, or `30m`, `8h`, `7d`) issues one that stops working by itself,
  for a job that should not keep access after it ends.

  ```bash
  sgian ctl identity issue --holder craig@laptop --scope write   # prints the token once
  ssh -N -L /tmp/sgian.sock:$(sgian ctl --json ipc-endpoint | jq -r .endpoint) desk   # on the laptop
  SGIAN_CLIENT_TOKEN=sgc_… sgian ctl whoami
  ```

  The native apps also take a credential in Settings → Identity and keep it
  per workspace in the login Keychain (macOS) or the credential vault
  (Windows); the environment variable, when set, overrides the stored one.
  Saved machines now use a separate credential for each destination.
  Re-enter older name-only credentials once after upgrading. See the
  [migration instructions](docs/native-ipc.md#saved-machine-credentials-and-migration).
- `ctl serve [--port N] [--allow-write | --allow-management]` hosts the web
  client on `127.0.0.1:8321` by default. Build the client with
  `npm run frontend:build` before building the daemon to embed it.
  The page opens on a session overview. Select Focus to open a pane.

  - The default viewer can inspect output and review diffs.
  - `--allow-write` enables terminal input, agent messages, approvals,
    interruption, prompt removal and keyboard leases. Input can run commands.
  - `--allow-management` adds pane creation and changes, layout updates,
    worktree creation and removal, checkpoints and restores, commits, pushes,
    pull requests and check logs. Neither flag grants admin access.

  The daemon also checks the serving process's client credential or workspace
  token. The overview shows the effective access level.

  ```bash
  sgian ctl serve                         # Run on the desk machine
  ssh -N -L 8321:127.0.0.1:8321 desk      # Run on the viewing device
  ```

  Open the private link printed on the desk machine. The page removes its
  fragment and holds the key in memory. Reopen the link after refreshing.
  Treat the link like a password until you stop the serving process.
- `ctl project new|set|list|show|add|rm|delete|notes|note|ledger|dossier` for
  projects: a named group of panes serving one goal, persisted with the
  workspace, with an attention roll-up (needs input / working / idle /
  unattended / keyboard holders), shared context notes under
  `<repo>/.sgian/projects/<name>/notes/` (`ctl project note add|rm`, `ctl
  project notes`, and opt-in `[sgian] project notes changed: <file>` prompts
  via `ctl project set <name> --notify-notes`), the member panes' ledgers
  merged in time order, and a dossier: one JSON document with every pane's
  state, verified ledger, notes and scrollback tail for a reviewer or a Kranz
  gate. `ctl new --project NAME` creates a pane straight into one.
- Output guard: every pane's output is scanned for the tricks an agent can
  use to hide things from the person watching (SGR 8 conceal, OSC 52
  clipboard writes, OSC 8 hyperlinks whose visible text is a URL on another
  host, DCS/APC/PM/SOS strings, raw C1 controls). Counts are per pane, land
  in the ledger as `output.suspicious` (rate-limited), ride an
  `output_warning` event, and show as `HIDDEN-OUTPUT` in `ctl agent`.
  Ordinary redraws are never counted.
- `ctl search <PANE> [-i] [-n N] <NEEDLE>` for a substring search over a pane's
  whole scrollback with control sequences stripped, and `ctl lines <PANE> A:B`
  to print the cited range, so a ledger record or a search hit can point at
  exact output lines.
- `ctl kranz status|bind|unbind` for panes bound to a Kranz mission: the
  mission's pending questions and grants drive the badge, and a hand-back
  note is mirrored into the mission inbox with `kranz msg`. A Kranz worker
  run issues itself a `write` credential as `kranz:<run-id>` when it starts
  and revokes it when it ends, so its panes, leases and ledger records name
  the run rather than the operator.
- `ctl grant exec|output|wait|kill|release` for Kranz-authorized PTY execution
  grants (`docs/design/execution-grants.md`): verifies an HMAC-SHA256-signed
  grant against `<repo>/.kranz/serve.grant.key` (`0600`), confines `cwd` inside
  the bound repository, spawns verbatim `argv` with strict `env_allow`
  filtering under a `kranz:<run>` keyboard lease, and chains `grant.exec` /
  `grant.refused` receipts into the ledger.
- `ctl logs` to tail daemon logs.
- `ctl status --verbose` for detailed daemon state.
- `ctl write-config` to persist config changes.
- `ctl restart` to revive ended panes under `restore_on_demand`.
- `ctl ipc-endpoint --json` to start/locate a daemon and return non-secret
  native-client transport and token-file metadata.

See [docs/scripting-and-local-operation.md](docs/scripting-and-local-operation.md)
for reproducible `ctl --json` scripting, exact exit codes, local daemon storage
versus child-CLI provider network traffic, and agent backend qualification.

### Cross-Platform

- `dirs` crate for portable data directories.
- Transport trait with `cfg(unix)` / `cfg(windows)` gating.
- macOS runs the complete Rust and frontend suites and builds the native `.app`;
  native release candidates are signed, notarized, and packaged as a DMG.
- Linux runs the complete Rust suite plus a release-binary smoke test covering
  daemon auto-spawn, a 32-client Unix-socket burst, pane create/list/send,
  agent streaming, and shutdown. CI builds both `.deb` and AppImage artifacts
  on Ubuntu 22.04. If `$SHELL` is unset, Linux safely falls back to `/bin/sh`.
- Windows cross-compiles from macOS and also builds natively on
  `windows-latest`. CI compiles the complete Rust test harness, runs the
  Windows-only named-pipe security tests, and performs a runtime smoke covering
  daemon auto-spawn, a 32-client named-pipe burst, pane create/list/send, agent
  streaming, and shutdown. CI produces an **unsigned NSIS installer**. Shells default to
  `%COMSPEC%`/`cmd.exe`. Agent panes work on Windows too
  and are covered by the same CI smoke with a fake driver. Windows agent
  panes accept batch launchers for simple arguments only. For structured
  flags use a native executable or the standard Codex npm installation with
  Node.js. See [Windows launcher requirements](docs/scripting-and-local-operation.md)
  for details. CI additionally builds and launches the native WinUI 3
  client, and uploads its portable ZIP and unsigned MSIX beside the Tauri NSIS
  artifact. Release builds are GUI-subsystem, so on Windows
  PowerShell 7 `sgian ctl` is not awaited (output still attaches to the
  console; use `Start-Process -Wait` when scripting exit codes, or cmd.exe).
- Tagged artifacts are staged until all validation and signing jobs pass.
  A final job verifies updater signatures against the embedded public key,
  assembles all platforms and the update feed, uploads to a draft, then publishes.

### Daemon layout

`src-tauri/src` is split by concern; `docs/daemon-modules.md` maps each file
to what lives in it and says where a new request, scope, handler, ctl verb
and test go.

### Frontend

The frontend is a React view over an explicit application controller. React owns
the pane tree, agent chat, settings, search, command palette, session overview,
profiles, and application chrome; a dedicated terminal controller owns
persistent xterm instances, output buffering, and serialized PTY resizing so UI
renders never restart a terminal. Pure ES modules still implement layout,
keyboard, focus, config, events, search, clipboard, zoom, settings, and agent
reducers. Vitest, Testing Library, and happy-dom cover both isolated app
instances and the complete Tauri command/event contract.

### Distribution

The native SwiftUI macOS and WinUI Windows clients are the shipping targets;
Linux retains the Tauri client. The **Native release candidate** workflow runs
from protected `main`, validates the complete source, signs/packages all three
platforms, and assembles a draft release for acceptance before publication.

- macOS: universal Apple Silicon/Intel app, Developer ID signing, notarized DMG,
  Sparkle signed updates and a native Check for Updates menu.
- Windows: signed x64 MSIX installed through `Sgian.appinstaller`, with Windows
  App Installer updates and a manual check in Commands.
- Linux: Debian package and AppImage with the Tauri signed updater.

The public-launch checklist is `docs/public-readiness.md` and the release
procedure is `docs/releasing.md`; `scripts/audit-public-history.sh` is the
fail-closed history audit both require and CI runs on every push. The crate
names `sgian`, `sgian-pty` and `sgian-protocol` are reserved on crates.io as
placeholders under `crates/`.

Production credentials and installed version-to-version acceptance remain
required before public distribution. Local ad-hoc/unsigned builds and portable
CI ZIPs are development artifacts. See [the native release runbook](docs/native-release.md)
for build commands, signing configuration, release promotion and recovery.

See [ENHANCEMENTS.md](ENHANCEMENTS.md) for the prioritized roadmap.

See [SECURITY.md](SECURITY.md) for the security model and private reporting,
and [the release review](docs/release-review-2026-09-04.md) for verified fixes,
remaining limitations, and the public-release checklist.
