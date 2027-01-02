# Security

Sgian is a local terminal and agent process manager. Commands run with the
permissions of the logged-in OS account. It does not sandbox shells, agent
providers, repositories, or tools. A workspace is an organizational boundary,
not an isolation boundary against another process running as the same user.

The daemon listens by default on a local Unix socket or an owner-restricted
Windows named pipe; it never exposes a public network TCP service. Clients must
authenticate before any command is dispatched. On Unix, runtime and data
directories are owner-only and a connection from another uid is dropped before
the hello. Beyond the workspace token, the daemon issues per-client credentials
(`ctl identity`) with `read`, `write` and `admin` scopes; a credential's holder
is fixed by the daemon, so lease and refusal records attribute actions to a
credential rather than a self-declared name. Only credential hashes are stored.
With `identity: required`, the workspace token can read and administer but every
write needs a credential. Remote access (`ctl --machine` / saved `machines` in
user-global `config.json`) uses a client-owned `ssh -N -L` tunnel (`BatchMode`,
strict `--` host/command separation, shell-metacharacter validation on remote
workspace paths, and `0600` non-symlinked token files or OS credential vaults)
or an AWS Systems Manager Session Manager (`transport: "ssm"`, #115) `wss://`
data-channel tunnel forwarding `127.0.0.1:<loopback_port>` over `smux` v1
(authenticating AWS control-plane calls with the operator's ambient IAM/SSO
credentials via `aws ssm`, verifying SHA-256 `PayloadDigest` on every binary
`AgentMessage` frame with a strict `10 MiB` pre-allocation cap, negotiating
AES-256-GCM session encryption when KMS `EncChallenge` is requested (and failing
closed on invalid or tampered KMS challenges), and still requiring a valid Sgian
`client_token` on the forwarded loopback IPC stream). The daemon never listens
on `0.0.0.0` or external interfaces.

Discovery and forwarding require TLS even when KMS is enabled. Only test
builds accept plaintext mock channels on literal loopback IPs. Each SSM
session can negotiate once. Resuming that session preserves its keys and
handshake state. Repeated negotiation, out-of-order control frames, invalid
message digests and failed data writes stop the session. SSM transport
ledger events require write scope. A read-only connection stays read-only
and logs a warning when the daemon declines an event. On a normal stop the
helper gives the final event a short window for acknowledgement before
requesting AWS termination. A broken channel, timeout or forced exit can
leave a missing receipt. The helper records the termination result and
shutdown audit acknowledgement separately, without identifiers or raw
provider messages. Removing or retargeting a saved machine reports
incomplete cleanup before discarding runtime files. In JSON output,
`ok` describes the configuration change and `ssm_cleanup` describes the
retired tunnel. A missing or invalid result is reported as unknown.
Confirm the session's status in AWS when termination fails or is unknown.

Two opt-in `127.0.0.1`-only loopback listeners exist for SSH port forwarding:
1. `remote_loopback_port` (`--listen-loopback <PORT>`, #116), primarily so a
   Windows daemon whose named pipe cannot be forwarded by OpenSSH `-L` can be
   reached over `ssh -N -L`: binds strictly to `127.0.0.1` and **requires** a
   valid per-client `client_token` on every connection (rejecting a bare
   workspace `daemon.token`, since loopback TCP carries no kernel peer-UID/SID
   check).
2. `sgian ctl serve` hosts a static web client on loopback for use over an
   SSH tunnel. Only the static assets are public. A per-run bearer key travels
   in the private link's fragment. The page removes the fragment and uses a
   same-origin header on commands and the event stream. The key stays in
   memory. Anyone who has the link and can reach the port can use the view
   until the serving process ends. Stop older servers before upgrading.
   Reopen the link after a refresh. MCP reads redact recognized private
   links, including wrapped links and older query strings. The original
   text can still appear in local recordings. Keep links out of shared
   panes and stop the server if a link is exposed.

   The default is read-only. `--allow-write` permits terminal input, agent
   controls (including permission decisions) and keyboard leases. These are
   powerful operations that can run commands. `--allow-management` additionally
   permits pane and layout changes, worktree removal, checkpoint restoration,
   commits, pushes, pull requests and check logs. The daemon still enforces
   the serving credential's scopes. Admin operations are always blocked.

Read-only credentials can inspect the workspace, its panes and managed
worktrees. Selecting other repositories directly requires write or admin
scope. An explicitly configured invalid credential stops the connection.
See [saved machine credentials](docs/native-ipc.md#saved-machine-credentials-and-migration)
for target binding, file permissions and upgrade steps.

Treat the application data directory as private. It holds tokens, configuration,
conversation logs and scrollback. Ledgers survive pane closure and can contain
session identifiers, hook messages and hand-back notes. Keep these files out
of public bug reports. Review the reduced `ctl diagnostic` bundle before sharing.
If revocation reports a storage error, repair storage and confirm revocation
before restarting. Active streams close immediately and the running daemon
retries persistence.

Agent permissions default to manual approval. More permissive modes are an
explicit operator choice and are badged `unattended` across clients, `ctl
agent`, and the ledger. `scrub_env` removes inherited environment variables
from shell panes, agent panes, and `ctl process`; explicit `env` values take
precedence. This is environment hygiene, not protection against a process that
can read the user's files or credentials. Kranz execution grants (`ctl grant`,
[docs/design/execution-grants.md](docs/design/execution-grants.md)) verify an
HMAC-SHA256 capability against `<repo>/.kranz/serve.grant.key` (`0600`),
confine canonical `cwd` inside the served repository, execute `argv` verbatim
without a shell, clear the environment to `env_allow` names only, reject
replays across daemon restarts, hold a `kranz:<run>` keyboard lease by
default, and require a durable `grant.authorized` record before launch.
A failed `grant.exec` or `grant.refused` receipt raises a warning or error.
The daemon retries pending receipts in memory. Fix storage and verify the
ledger before restarting. A `persistence_warning` response means the grant
already started. Keep the returned terminal ID and avoid rerunning it.
A grant can last up to 24 hours and may be issued at most 60 seconds
ahead of the daemon clock. The daemon reserves each ID in its private
`grant-replay.json` before launch. Keep this file with the workspace data.
A failed reservation prevents launch. Invalid configuration prevents
daemon startup, and a failed live reload preserves the last valid policy.

Sgian itself sends no telemetry and proxies no model calls, **but child agent
CLIs (`claude`, `droid`, or tools run inside shells) connect directly over the
network to their configured model providers** with prompts, tool inputs, and
repository context. Do not assume that Sgian's local IPC boundary keeps a child
agent CLI's provider traffic on the machine; see
[docs/scripting-and-local-operation.md](docs/scripting-and-local-operation.md)
for the separation between local daemon storage, provider traffic, and
loopback-only SSH remote access.

The web UI renders agent output as text and a restricted Markdown subset.
The native Windows terminal only accepts bridge messages from its bundled
terminal document and blocks other navigation, frames, downloads, and popups.
Native macOS terminal links are limited to HTTP(S); clipboard access via OSC 52
uses SwiftTerm's deny-by-default delegates.

Updates require the embedded minisign public key. Release CI builds without
restoring compiled Rust caches in signing jobs. Only the final publication job
can write releases, after all platform builds and signature checks succeed.
Validation builds receive no signing secrets. The updater feed is a public
GitHub Releases asset; changing a repository's visibility or deleting its
release assets affects existing installations' ability to update.

## Reporting a vulnerability

Use GitHub's **Security → Report a vulnerability** on
[craigcode/sgian](https://github.com/craigcode/sgian/security/advisories/new)
when private vulnerability reporting is enabled. If that option is unavailable,
open a minimal issue asking the maintainer for a private reporting channel;
keep exploit details, tokens, prompts, and private files out of the issue.
Private vulnerability reporting is enabled.

Only the latest released version is intended to receive security fixes. No
response-time guarantee is currently offered.

## Audit scope and limitations

See [the release review](docs/release-review-2026-09-04.md). Automated dependency
checks do not cover the OS webview, every reachable function, or the security
of user-selected agent CLIs. Keep the operating system, webview runtime, and
provider CLIs updated. The review is a source review with automated and local
runtime checks, not an independent penetration-test certification.
