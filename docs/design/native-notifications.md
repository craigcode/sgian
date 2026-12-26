# Agent notifications in the native apps

Status: built in the macOS client, 2026-12-19 (ENHANCEMENTS.md, Workbench
UX). OSC 7501 reports feed attention, and their text the notifications,
since 2026-12-24. Windows toasts built 2026-12-24 with the same rules; CI
compiles and tests them, but they have not been tried on a Windows machine
yet.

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

## Windows

`apps/windows` posts Windows toasts through the Windows App SDK
(`AgentToasts.cs`). The rules are the ones above, in
`Sgian.Protocol/AgentNotifications.cs` so the protocol tests cover them.
"Looking" means the window is the foreground one and the pane is selected.
A toast is tagged with the pane id and grouped by kind and a hash of the
workspace, so a newer one replaces the last and two windows do not collide;
a "needs you" toast is withdrawn as on macOS. Clicking one brings the window
forward on the pane. The settings dialog has a switch for each kind, both on
by default; Windows Settings can turn Sgian's notifications off altogether.

The installer's build is unpackaged and registers itself at startup. A
packaged (MSIX) build would need its manifest to declare the toast
activator; without it, registering fails and that build runs without
notifications. Windows has no Dock badge; a taskbar count is not built.

## Not built yet

1. A taskbar count of panes waiting, on Windows.
2. Notification actions (approve or deny a permission from the banner):
   approving without seeing the pane is a choice for the person to make
   deliberately, so it waits for a design of its own.
