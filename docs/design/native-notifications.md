# Agent notifications in the macOS app

Status: built in the macOS client, 2026-12-19 (ENHANCEMENTS.md, Workbench
UX). Windows notifications and the OSC 7501 status source are
not built yet.

## What it does

Agents run for minutes, often in a pane or window the person is not looking
at. The app tells them when an agent pane changes state in a way that needs
them, through the macOS notification centre:

- **Needs you:** a pane moves to `needs_input` (a permission prompt, a
  question). The banner names the pane and the agent, and the tool when a
  chat-style pane is asking to use one, and plays the default sound.
- **Finished:** a pane moves from `working` to `idle`: a turn ended. Silent.

Nothing is posted:

- for the pane the person is looking at: the app is frontmost, its window
  is key, and the pane is the selected one;
- for a pane whose process has exited (its last turn ending is not news);
- for state replayed when the app connects or reconnects to a daemon;
- for `needs_input` → `idle` (an answered question) or a new pane settling.

Clicking a notification brings that workspace's window forward on the pane,
leaving zoom if another pane is zoomed. The Dock badge counts panes waiting
on the person across every open window.

## How

The source is the attention the client already shows: the chat reducer for
chat-style panes (a pending permission, or busy), else the daemon's
`agent_state` (hooks, status line, screen classification). After each
`agent_state`, `agent_event`, `pane_ended` or `pane_created` event the
workspace model compares each pane's attention with what it last saw; a
snapshot applied on connect only records it. The rules live in
`AgentNotificationPolicy`, pure and tested; `AgentNotifier` posts, withdraws
and routes clicks (`AgentNotifications.swift`).

Each pane has one notification of each kind, identified by workspace, pane
and kind, so a newer one replaces the last. A "needs you" notification is
withdrawn when the pane stops needing the person or is closed.

macOS asks the person once whether Sgian may notify them, the first time
there is something to say. After that the app reads the current setting
before each notification and never caches an answer, so turning
notifications on or off in System Settings takes effect without a restart.
Settings → Notifications has a switch for each kind, both on by default.
Outside an app bundle (`swift run`, `swift test`) nothing is posted.

## Not built yet

1. Windows toast notifications in `apps/windows`.
2. The OSC 7501 program status sequence as another attention source in the
   daemon, once its format is checked against Rex's published docs.
3. Notification actions (approve or deny a permission from the banner):
   approving without seeing the pane is a choice for the person to make
   deliberately, so it waits for a design of its own.
