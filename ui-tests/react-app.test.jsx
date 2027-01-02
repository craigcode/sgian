import React from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, render, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { App } from "../ui/src/app.jsx";
import { createAppController } from "../ui/src/app-controller.js";
import { isZoomed } from "../ui/src/zoom.js";

class FakeTerminal {
  static instances = [];

  constructor(options) {
    this.options = options;
    this.cols = 80;
    this.rows = 24;
    this.disposed = false;
    this.input = null;
    FakeTerminal.instances.push(this);
  }

  open(host) {
    this.element = document.createElement("div");
    this.input = document.createElement("textarea");
    this.input.className = "xterm-helper-textarea";
    this.element.append(this.input);
    host.append(this.element);
  }

  loadAddon() {}
  onData(callback) {
    this.onDataCallback = callback;
  }
  onResize(callback) {
    this.onResizeCallback = callback;
  }
  write() {}
  reset() {}
  focus() {
    this.input?.focus();
  }
  refresh() {}
  hasSelection() {
    return false;
  }
  dispose() {
    this.disposed = true;
  }
}

class FakeResizeObserver {
  observe() {}
  unobserve() {}
  disconnect() {}
}

function createHarness({
  landing,
  access,
  loadTerminal,
  panes = [{ id: "pane-a", title: "term-a", kind: "shell", created_at_ms: 1 }],
  activePaneId = panes[0]?.id ?? null,
  leases = {},
  projects = {},
  outputWarnings = {},
  agentUsage = {},
  agentEvents = {},
  historyBefore = {},
  historyPage,
  writeError = null,
} = {}) {
  const listeners = new Map();
  const unlisten = vi.fn();
  let paneNumber = 1;
  const invoke = vi.fn(async (command, args) => {
    if (command === "agent_history") return historyPage(args);
    if (command === "bootstrap_workspace") {
      return {
        panes,
        served_access: access,
        pane_states: Object.fromEntries(panes.map((pane) => [pane.id, "live"])),
        active_pane_id: activePaneId,
        cwd: "/workspace/fresh",
        layout: null,
        scrollback: Object.fromEntries(
          panes.filter((pane) => pane.kind !== "agent").map((pane) => [pane.id, "ready\r\n"]),
        ),
        agent_states: {},
        agent_events: agentEvents,
        agent_history_before: historyBefore,
        leases,
        projects,
        output_warnings: outputWarnings,
        agent_usage: agentUsage,
      };
    }
    if (command === "client_holder") return "me@test";
    if (command === "write_to_pane" && writeError) throw new Error(writeError);
    if (command === "take_lease") {
      return { pane_id: "pane-a", holder: "me@test", since_ms: 1 };
    }
    if (command === "release_lease") return { pane_id: "pane-a", holder: null };
    if (command === "get_config") return { font_size: 13 };
    if (command === "ui_smoke_enabled") return false;
    if (command === "create_pane") {
      paneNumber += 1;
      return {
        id: `pane-${paneNumber}`,
        title: `term-${paneNumber}`,
        kind: "shell",
        created_at_ms: paneNumber,
      };
    }
    return { ok: true };
  });
  const listen = vi.fn(async (name, handler) => {
    listeners.set(name, handler);
    return unlisten;
  });
  const controller = createAppController({ nativeInvoke: invoke, nativeListen: listen, landing, served: !!access, loadTerminal });
  return { controller, invoke, listeners, unlisten };
}

beforeEach(() => {
  FakeTerminal.instances = [];
  globalThis.Terminal = FakeTerminal;
  globalThis.FitAddon = { FitAddon: class { fit() {} } };
  globalThis.ResizeObserver = FakeResizeObserver;
});

afterEach(() => {
  cleanup();
  delete globalThis.Terminal;
  delete globalThis.FitAddon;
  delete globalThis.ResizeObserver;
});

describe("React application instances", () => {
  it("boots from an injected bridge and keeps xterm mounted across UI renders", async () => {
    const { controller } = createHarness();
    const view = render(<App controller={controller} />);

    await waitFor(() => expect(view.container.querySelector("#app").dataset.ready).toBe("true"));
    expect(view.getByText("/workspace/fresh")).toBeTruthy();
    // One short-lived startup placeholder plus the snapshot pane. Only the
    // latter remains live after the snapshot merge.
    expect(FakeTerminal.instances).toHaveLength(2);
    expect(FakeTerminal.instances.filter((terminal) => !terminal.disposed)).toHaveLength(1);

    const host = view.container.querySelector('.terminal[data-pane-id="pane-a"]');
    // The terminal is a named group for assistive technology; xterm's own
    // rows are exposed only when the screen reader preference is on.
    expect(host.getAttribute("role")).toBe("group");
    expect(host.getAttribute("aria-label")).toMatch(/^Terminal /);
    controller.notify();
    expect(view.container.querySelector('.terminal[data-pane-id="pane-a"]')).toBe(host);
    expect(FakeTerminal.instances).toHaveLength(2);
  });

  it("routes React toolbar intent and cleans up native subscriptions on unmount", async () => {
    const user = userEvent.setup();
    const { controller, invoke, unlisten } = createHarness();
    const view = render(<App controller={controller} />);
    await waitFor(() => expect(view.container.querySelector("#app").dataset.ready).toBe("true"));

    await user.click(view.getByRole("button", { name: "Split right" }));
    await waitFor(() => expect(view.container.querySelector('[data-pane-id="pane-2"]')).toBeTruthy());
    expect(invoke).toHaveBeenCalledWith("create_pane", { title: undefined, profile: null });

    view.unmount();
    expect(unlisten).toHaveBeenCalled();
    expect(FakeTerminal.instances.every((terminal) => terminal.disposed)).toBe(true);
  });

  it("does not share pane or modal state between controller instances", () => {
    const first = createHarness().controller;
    const second = createHarness().controller;
    first.state.panes.set("only-first", { id: "only-first", title: "one" });
    first.openSettingsModal();

    expect(first.state.panes.has("only-first")).toBe(true);
    expect(second.state.panes.has("only-first")).toBe(false);
    expect(first.state.settingsModalOpen).toBe(true);
    expect(second.state.settingsModalOpen).toBe(false);

    first.stop();
    second.stop();
  });

  it("restores focus to the settings opener when the modal closes", async () => {
    const user = userEvent.setup();
    const { controller } = createHarness();
    const view = render(<App controller={controller} />);
    await waitFor(() => expect(view.container.querySelector("#app").dataset.ready).toBe("true"));

    const opener = view.getByRole("button", { name: "Settings" });
    await user.click(opener);
    await waitFor(() => expect(view.getByRole("dialog")).toBeTruthy());
    await user.click(view.getByRole("button", { name: "Close settings" }));

    await waitFor(() => expect(document.activeElement).toBe(opener));
  });

  it("opens the command palette from the keyboard shortcut and restores focus", async () => {
    const user = userEvent.setup();
    const { controller } = createHarness();
    const view = render(<App controller={controller} />);
    await waitFor(() => expect(view.container.querySelector("#app").dataset.ready).toBe("true"));

    const opener = view.getByRole("button", { name: "Settings" });
    opener.focus();
    await user.keyboard("{Control>}k{/Control}");
    await waitFor(() =>
      expect(view.getByRole("dialog", { name: "Command palette" })).toBeTruthy(),
    );
    expect(controller.state.paletteOpen).toBe(true);

    await user.keyboard("{Escape}");
    await waitFor(() => expect(controller.state.paletteOpen).toBe(false));
    await waitFor(() => expect(document.activeElement).toBe(opener));
  });

  it("opens session overview from the toolbar and restores focus", async () => {
    const user = userEvent.setup();
    const { controller } = createHarness();
    const view = render(<App controller={controller} />);
    await waitFor(() => expect(view.container.querySelector("#app").dataset.ready).toBe("true"));

    const opener = view.getByRole("button", { name: "Session overview" });
    await user.click(opener);
    await waitFor(() =>
      expect(view.getByRole("dialog", { name: "Session overview" })).toBeTruthy(),
    );
    const overview = view.getByRole("dialog", { name: "Session overview" });
    expect(overview.querySelector("td")?.textContent).toBe("term-a");

    await user.click(view.getByRole("button", { name: "Close session overview" }));
    await waitFor(() => expect(controller.state.overviewOpen).toBe(false));
    await waitFor(() => expect(document.activeElement).toBe(opener));
  });

  it.each([
    ["read_only", "Read-only", false, false],
    ["unrecognized", "Read-only", false, false],
    ["input", "Input and leases", true, false],
    ["manage", "Management", true, true],
  ])("uses the served %s capability across the board, terminal and chat", async (access, label, input, manage) => {
    const { controller, invoke } = createHarness({
      landing: "overview", access,
      panes: [
        { id: "pane-a", title: "Shell", kind: "shell" },
        { id: "pane-b", title: "Assistant", kind: "agent" },
      ],
    });
    const view = render(<App controller={controller} />);
    const board = await view.findByRole("dialog", { name: "Session overview" });
    expect(board.textContent).toContain(label);
    expect(view.container.querySelector("#boot-status").textContent).toBe(label);
    expect(board.textContent.includes("Restart")).toBe(manage);
    expect(!!board.querySelector(".overview-action.danger")).toBe(manage);
    expect(!!view.container.querySelector("#split-right")).toBe(manage);
    expect(!!view.container.querySelector(".pane-rename")).toBe(manage);
    expect(view.container.querySelector("#open-settings")).toBeNull();
    expect(!!view.container.querySelector(".chat-composer")).toBe(input);
    expect(FakeTerminal.instances.at(-1).options.disableStdin).toBe(!input);
    if (!input) {
      FakeTerminal.instances.at(-1).onDataCallback("test");
      expect(invoke.mock.calls.some(([command]) => command === "write_to_pane")).toBe(false);
    }
  });

  it("loads xterm after the board, then focuses an already selected shell with Enter", async () => {
    const user = userEvent.setup();
    const loadTerminal = vi.fn(async () => true);
    const { controller } = createHarness({ landing: "overview", access: "read_only", loadTerminal });
    const view = render(<App controller={controller} />);
    await view.findByRole("dialog", { name: "Session overview" });
    expect(loadTerminal).not.toHaveBeenCalled();
    expect(FakeTerminal.instances).toHaveLength(0);
    const focus = view.getByRole("button", { name: "Focus" });
    focus.focus();
    await user.keyboard("{Enter}");
    await waitFor(() => expect(document.activeElement?.className).toBe("xterm-helper-textarea"));
    expect(loadTerminal).toHaveBeenCalledTimes(1);
    const opener = view.getByRole("button", { name: "Session overview" });
    expect(opener.closest(".toolbar")).toBeNull();
    await user.click(opener);
    await user.keyboard("{Escape}");
    await waitFor(() => expect(document.activeElement).toBe(opener));
    expect(loadTerminal).toHaveBeenCalledTimes(1);
  });

  it("passes selected shell profile name into create_pane", async () => {
    const user = userEvent.setup();
    const { controller, invoke } = createHarness();
    const view = render(<App controller={controller} />);
    await waitFor(() => expect(view.container.querySelector("#app").dataset.ready).toBe("true"));
    controller.state.profiles = [{ name: "dev", kind: "shell", shell: "/bin/zsh" }];
    controller.setSelectedProfile("dev");
    await user.click(view.getByRole("button", { name: "Split right" }));
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("create_pane", {
        title: null,
        profile: "dev",
      }),
    );
  });

  it("keeps focus inside overview after closing a pane from the table", async () => {
    const user = userEvent.setup();
    const panes = [
      { id: "pane-a", title: "term-a", kind: "shell", created_at_ms: 1 },
      { id: "pane-b", title: "term-b", kind: "shell", created_at_ms: 2 },
    ];
    const { controller } = createHarness({ panes });
    const view = render(<App controller={controller} />);
    await waitFor(() => expect(view.container.querySelector("#app").dataset.ready).toBe("true"));

    await user.click(view.getByRole("button", { name: "Session overview" }));
    await waitFor(() =>
      expect(view.getByRole("dialog", { name: "Session overview" })).toBeTruthy(),
    );
    const closeButtons = view.getAllByRole("button", { name: "Close" });
    const rowClose = closeButtons.find((button) =>
      button.classList.contains("overview-action"),
    );
    expect(rowClose).toBeTruthy();
    await user.click(rowClose);
    await waitFor(() => expect(controller.state.panes.size).toBe(1));
    expect(controller.state.overviewOpen).toBe(true);
    await waitFor(() =>
      expect(
        view.getByRole("dialog", { name: "Session overview" }).contains(document.activeElement),
      ).toBe(true),
    );
  });

  it("does not open the palette with Ctrl+K while a terminal is focused", async () => {
    const user = userEvent.setup();
    const { controller } = createHarness();
    const view = render(<App controller={controller} />);
    await waitFor(() => expect(view.container.querySelector("#app").dataset.ready).toBe("true"));
    const helper = view.container.querySelector(".xterm-helper-textarea");
    expect(helper).toBeTruthy();
    helper.focus();
    await user.keyboard("{Control>}k{/Control}");
    expect(controller.state.paletteOpen).toBe(false);
    await user.keyboard("{Control>}{Shift>}p{/Shift}{/Control}");
    await waitFor(() => expect(controller.state.paletteOpen).toBe(true));
  });

  it("resizes a split via the separator keyboard controls", async () => {
    const user = userEvent.setup();
    const panes = [
      { id: "pane-a", title: "term-a", kind: "shell", created_at_ms: 1 },
      { id: "pane-b", title: "term-b", kind: "shell", created_at_ms: 2 },
    ];
    const { controller } = createHarness({ panes });
    const view = render(<App controller={controller} />);
    await waitFor(() => expect(view.container.querySelector("#app").dataset.ready).toBe("true"));
    // Ensure a row split exists (bootstrap with two panes yields a default layout).
    await waitFor(() =>
      expect(view.getByRole("separator", { name: "Resize split" })).toBeTruthy(),
    );
    const separator = view.getByRole("separator", { name: "Resize split" });
    const before = Number(separator.getAttribute("aria-valuenow"));
    expect(before).toBeGreaterThan(0);
    separator.focus();
    await user.keyboard("{ArrowRight}");
    await waitFor(() =>
      expect(Number(separator.getAttribute("aria-valuenow"))).toBe(before + 2),
    );
    await user.keyboard("{Shift>}{ArrowLeft}{/Shift}");
    await waitFor(() =>
      expect(Number(separator.getAttribute("aria-valuenow"))).toBe(before + 2 - 10),
    );
  });

  it("keeps Tab focus trapped inside settings and palette dialogs", async () => {
    const user = userEvent.setup();
    const { controller } = createHarness();
    const view = render(<App controller={controller} />);
    await waitFor(() => expect(view.container.querySelector("#app").dataset.ready).toBe("true"));

    await user.click(view.getByRole("button", { name: "Settings" }));
    const settings = await waitFor(() => view.getByRole("dialog", { name: "Settings" }));
    const settingsFocusable = settings.querySelectorAll(
      'button, [href], input, select, textarea, [tabindex]:not([tabindex="-1"])',
    );
    expect(settingsFocusable.length).toBeGreaterThan(1);
    settingsFocusable[settingsFocusable.length - 1].focus();
    await user.keyboard("{Tab}");
    expect(settings.contains(document.activeElement)).toBe(true);
    await user.keyboard("{Escape}");
    await waitFor(() => expect(controller.state.settingsModalOpen).toBe(false));

    await user.keyboard("{Control>}{Shift>}p{/Shift}{/Control}");
    const palette = await waitFor(() =>
      view.getByRole("dialog", { name: "Command palette" }),
    );
    const paletteFocusable = palette.querySelectorAll(
      'button, [href], input, select, textarea, [tabindex]:not([tabindex="-1"])',
    );
    expect(paletteFocusable.length).toBeGreaterThan(0);
    paletteFocusable[paletteFocusable.length - 1].focus();
    await user.keyboard("{Tab}");
    expect(palette.contains(document.activeElement)).toBe(true);
    await user.keyboard("{Escape}");
    await waitFor(() => expect(controller.state.paletteOpen).toBe(false));
  });

  it("runs the packaged UI smoke sequence when enabled", async () => {
    const { controller, invoke } = createHarness();
    invoke.mockImplementation(async (command, args) => {
      if (command === "ui_smoke_enabled") return true;
      if (command === "complete_ui_smoke") return { ok: true };
      if (command === "bootstrap_workspace") {
        return {
          panes: [{ id: "pane-a", title: "term-a", kind: "shell", created_at_ms: 1 }],
          pane_states: { "pane-a": "live" },
          active_pane_id: "pane-a",
          cwd: "/workspace/fresh",
          layout: null,
          scrollback: { "pane-a": "ready\r\n" },
          agent_states: {},
          agent_events: {},
        };
      }
      if (command === "get_config") return { font_size: 13 };
      if (command === "create_pane") {
        return { id: "pane-2", title: "term-2", kind: "shell", created_at_ms: 2 };
      }
      if (command === "write_to_pane") return { ok: true };
      return { ok: true };
    });
    render(<App controller={controller} />);
    await waitFor(() => expect(controller.state.booted).toBe(true));
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith(
        "complete_ui_smoke",
        expect.objectContaining({ ok: true }),
      ),
    );
    expect(invoke).toHaveBeenCalledWith("create_pane", expect.anything());
    expect(invoke).toHaveBeenCalledWith(
      "write_to_pane",
      expect.objectContaining({ data: "echo sgian-ui-smoke\n" }),
    );
  });

  it("fails the packaged UI smoke when the split cannot create a pane", async () => {
    const { controller, invoke } = createHarness();
    const baseImplementation = invoke.getMockImplementation();
    invoke.mockImplementation(async (command, args) => {
      if (command === "ui_smoke_enabled") return true;
      if (command === "create_pane") throw new Error("create failed");
      if (command === "complete_ui_smoke") return { ok: true };
      return baseImplementation(command, args);
    });

    render(<App controller={controller} />);
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith(
        "complete_ui_smoke",
        expect.objectContaining({ ok: false, error: expect.stringContaining("split") }),
      ),
    );
    expect(invoke).not.toHaveBeenCalledWith(
      "complete_ui_smoke",
      expect.objectContaining({ ok: true }),
    );
  });

  it("keeps workspace and agent messaging available when xterm is missing", async () => {
    delete globalThis.Terminal;
    const panes = [
      { id: "pane-shell", title: "shell", kind: "shell", created_at_ms: 1 },
      { id: "pane-agent", title: "agent", kind: "agent", created_at_ms: 2 },
    ];
    const { controller, invoke } = createHarness({ panes, activePaneId: "pane-agent" });
    const view = render(<App controller={controller} />);

    await waitFor(() => expect(view.container.querySelector("#app").dataset.ready).toBe("true"));
    expect(controller.state.terminalEngineAvailable).toBe(false);
    expect(view.getByText("/workspace/fresh")).toBeTruthy();
    expect(view.getByRole("alert").textContent).toContain("Terminal engine unavailable");

    controller.sendAgentMessage("pane-agent", "still works");
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("send_agent_message", {
        paneId: "pane-agent",
        text: "still works",
        messageId: expect.any(String),
      }),
    );
    await controller.restartPane("pane-shell");
    expect(controller.state.bootStatus).toBe("terminal engine unavailable");
  });
});

describe("earlier agent messages", () => {
  const panes = [{ id: "a", title: "assistant", kind: "agent" }];

  it("recovers a completed turn on reconnect without replacing drafts or duplicating the tail", async () => {
    const agentEvents = { a: [{ seq: 1, kind: "user_message", text: "question" }] };
    const { controller, listeners } = createHarness({ panes, agentEvents, access: "input" });
    const view = render(<App controller={controller} />);
    await view.findByText("question");
    const chat = controller.state.chats.get("a");
    expect(chat.busy).toBe(true);
    controller.setChatDraft("a", "next question");
    agentEvents.a.push(
      { seq: 2, kind: "message_start" },
      { seq: 3, kind: "text_delta", text: "recovered" },
      { seq: 4, kind: "message_complete" },
      { seq: 5, kind: "turn_complete" },
    );
    await controller.resyncWorkspace();
    expect(chat.lastSeq).toBe(5);
    expect(chat.busy).toBe(false);
    await view.findByText("recovered");
    expect(view.getByRole("textbox", { name: "Message the agent" }).value).toBe("next question");
    listeners.get("agent-event")({ payload: { pane_id: "a", event: agentEvents.a[2] } });
    await controller.resyncWorkspace();
    expect(chat.messages.map(m => m.text)).toEqual(["question", "recovered"]);
  });

  it("repairs a gap even if a later live event arrived before the snapshot", async () => {
    const agentEvents = { a: [{ seq: 1, kind: "user_message", text: "first" }] };
    const { controller, listeners } = createHarness({ panes, agentEvents, access: "input" });
    const view = render(<App controller={controller} />);
    await view.findByText("first");
    const live = { seq: 5, kind: "turn_complete" };
    listeners.get("agent-event")({ payload: { pane_id: "a", event: live } });
    const chat = controller.state.chats.get("a");
    await controller.resyncWorkspace(); // The old snapshot must not win.
    expect(chat.busy).toBe(false);
    controller.sendAgentMessage("a", "next prompt");
    agentEvents.a.push(
      { seq: 2, kind: "permission_request", request_id: "expired" },
      { seq: 3, kind: "permission_resolved", request_id: "expired" },
      { seq: 4, kind: "text_delta", text: "missed" },
      live,
    );
    await controller.resyncWorkspace();
    expect(chat.messages.map(m => m.text)).toEqual(["first", "missed", "next prompt"]);
    expect(chat.messages.at(-1).pending).toBe(true);
    expect(chat.pendingPermission).toBeNull();
    expect(chat.busy).toBe(true);
  });

  it("pages from the first retained live message when the cap advances", async () => {
    const historyPage = vi.fn().mockResolvedValue({
      events: [{ seq: 3, kind: "user_message", text: "previous" }], has_more: false,
    });
    const { controller, listeners } = createHarness({ panes, historyPage });
    const view = render(<App controller={controller} />);
    await view.findByText(/No messages yet/);
    const emit = seq => listeners.get("agent-event")({ payload: {
      pane_id: "a", event: { seq, kind: "user_message", text: "msg-" + seq },
    } });
    for (let i = 1; i <= 503; i++) emit(i);
    const chat = controller.state.chats.get("a");
    expect(chat.history?.before).toBe(4);
    await controller.loadEarlierMessages("a");
    expect(historyPage).toHaveBeenCalledWith({ paneId: "a", beforeSeq: 4 });
    emit(504);
    expect(chat.history.page.messages[0].text).toBe("previous");
    controller.showLiveChat("a");
    expect(chat.history.before).toBe(5);
    expect(chat.messages.at(-1).text).toBe("msg-504");
  });

  it("pages separately from live state and never restores historical actions", async () => {
    const user = userEvent.setup();
    const historyPage = vi.fn()
      .mockResolvedValueOnce({ events: [{ kind: "user_message", text: "prior", seq: 3 }], has_more: true })
      .mockResolvedValueOnce({ events: [
        { kind: "user_message", text: "earliest", seq: 1 },
        { kind: "permission_request", request_id: "old", tool_name: "old tool", seq: 2 },
      ], has_more: false });
    const { controller } = createHarness({ panes, historyBefore: { a: 4 }, historyPage,
      agentEvents: { a: [{ kind: "user_message", text: "newest", seq: 4 }] } });
    const view = render(<App controller={controller} />);
    const earlier = await view.findByRole("button", { name: "Earlier messages" });
    await user.click(earlier);
    await view.findByText("prior");
    expect(historyPage).toHaveBeenCalledWith({ paneId: "a", beforeSeq: 4 });
    await user.click(earlier);
    await view.findByText("earliest");
    expect(historyPage).toHaveBeenLastCalledWith({ paneId: "a", beforeSeq: 3 });
    const back = view.getByRole("button", { name: "Back to chat" });
    expect(document.activeElement).toBe(back);
    expect(view.container.querySelector(".chat-permission")).toBeNull();
    expect(controller.state.chats.get("a").lastSeq).toBe(4);
    expect(controller.state.chats.get("a").pendingPermission).toBeNull();
    await user.click(back);
    await view.findByText("newest");
    expect(view.queryByText("prior")).toBeNull();
  });

  it("requests an omitted replay without a zero cursor and allows retry", async () => {
    const historyPage = vi.fn().mockRejectedValueOnce(new Error("private detail"))
      .mockResolvedValueOnce({ events: [{ kind: "user_message", text: "history", seq: 1 }], has_more: false });
    const { controller } = createHarness({ panes, historyBefore: { a: 0 }, historyPage, access: "read_only" });
    const view = render(<App controller={controller} />);
    const earlier = await view.findByRole("button", { name: "Earlier messages" });
    const user = userEvent.setup();
    await user.click(earlier);
    await view.findByText(/Couldn’t load history/);
    expect(view.queryByText(/private detail/)).toBeNull();
    await user.click(earlier);
    expect(historyPage).toHaveBeenLastCalledWith({ paneId: "a" });
    await view.findByText("history");
    expect(view.queryByRole("textbox")).toBeNull();
  });

  it("drops a late history response when switching to another workspace with the same pane ID", async () => {
    let finish;
    const historyPage = () => new Promise(resolve => { finish = resolve; });
    const { controller } = createHarness({ panes, historyBefore: { a: 4 }, historyPage });
    const view = render(<App controller={controller} />);
    await view.findByRole("button", { name: "Earlier messages" });
    const loading = controller.loadEarlierMessages("a");
    const replacement = { messages: [], history: { before: 7 } };
    controller.state.chats.set("a", replacement);
    finish({ events: [{ kind: "user_message", text: "old workspace", seq: 1 }], has_more: false });
    await loading;
    expect(replacement.history).toEqual({ before: 7 });
  });
});

describe("keyboard lease UI", () => {
  it("pins every agent control to the observed generation, including same-holder retakes", async () => {
    const lease = { holder: "me@test", since_ms: 1, generation: 7 };
    const { controller, invoke, listeners } = createHarness({
      panes: [{ id: "a", title: "agent", kind: "agent", created_at_ms: 1 }],
      leases: { a: lease },
    });
    const view = render(<App controller={controller} />);
    await waitFor(() => expect(view.container.querySelector("#app").dataset.ready).toBe("true"));
    controller.sendAgentMessage("a", "test");
    expect(invoke).toHaveBeenCalledWith("send_agent_message",
      expect.objectContaining({ paneId: "a", generation: 7 }));
    listeners.get("lease-state")({
      payload: { ...lease, pane_id: "a", transition: "taken", generation: 8 },
    });
    controller.sendAgentApproval("a", "request", true);
    controller.interruptAgent("a");
    controller.removeQueuedPrompt("a", "queued");
    for (const command of ["agent_approval", "interrupt_agent", "remove_queued_agent_message"]) {
      expect(invoke).toHaveBeenCalledWith(command,
        expect.objectContaining({ paneId: "a", generation: 8 }));
    }
    listeners.get("lease-state")({ payload: { pane_id: "a", transition: "released" } });
    controller.interruptAgent("a");
    expect(invoke).toHaveBeenLastCalledWith("interrupt_agent", { paneId: "a" });
  });

  it("shows the holder badge from the bootstrap snapshot and clears it on release", async () => {
    const { controller, listeners } = createHarness({
      leases: { "pane-a": { holder: "bob", since_ms: 1 } },
    });
    const view = render(<App controller={controller} />);
    await waitFor(() => expect(view.container.querySelector("#app").dataset.ready).toBe("true"));
    const badge = view.container.querySelector('.lease-badge[data-holder="bob"]');
    expect(badge).toBeTruthy();
    expect(badge.textContent).toContain("bob");

    listeners.get("lease-state")({
      payload: { pane_id: "pane-a", transition: "released", holder: null, note: "done" },
    });
    await waitFor(() => expect(view.container.querySelector(".lease-badge")).toBeNull());
    view.unmount();
  });

  it("labels the client's own lease as you", async () => {
    const { controller, listeners } = createHarness();
    const view = render(<App controller={controller} />);
    await waitFor(() => expect(view.container.querySelector("#app").dataset.ready).toBe("true"));
    await waitFor(() => expect(controller.state.holder).toBe("me@test"));
    listeners.get("lease-state")({
      payload: { pane_id: "pane-a", transition: "taken", holder: "me@test", since_ms: 2 },
    });
    await waitFor(() =>
      expect(view.container.querySelector(".lease-badge-mine")?.textContent).toContain("you"),
    );
    view.unmount();
  });

  it("turns a refused keystroke into a toast, not terminal output", async () => {
    const { controller } = createHarness({
      writeError: "pane keyboard is held by bob (pane-a)",
    });
    const view = render(<App controller={controller} />);
    await waitFor(() => expect(view.container.querySelector("#app").dataset.ready).toBe("true"));
    const terminal = FakeTerminal.instances.find((instance) => !instance.disposed);
    terminal.onDataCallback("x");
    await waitFor(() => expect(view.container.querySelector(".lease-toast")).toBeTruthy());
    expect(view.container.querySelector(".lease-toast").textContent).toContain("held by bob");
    expect(controller.state.terminalBuffers.get("pane-a") || "").not.toContain("failed to write");
    view.unmount();
  });

  it("requires a note to release and sends it to the backend", async () => {
    const user = userEvent.setup();
    const { controller, invoke } = createHarness();
    const view = render(<App controller={controller} />);
    await waitFor(() => expect(view.container.querySelector("#app").dataset.ready).toBe("true"));
    controller.openReleaseDialog("pane-a");
    await waitFor(() => expect(view.getByRole("dialog")).toBeTruthy());
    const submit = view.getByRole("button", { name: "Release keyboard" });
    expect(submit.disabled).toBe(true);
    await user.type(view.getByLabelText(/Hand-back note/), "answered the prompt");
    expect(submit.disabled).toBe(false);
    await user.click(submit);
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("release_lease", {
        paneId: "pane-a",
        note: "answered the prompt",
      }),
    );
    await waitFor(() => expect(controller.state.leaseDialog).toBeNull());
    view.unmount();
  });

  it("opens the take dialog when the daemon asks for --force", async () => {
    const user = userEvent.setup();
    const { controller, invoke } = createHarness({
      leases: { "pane-a": { holder: "bob", since_ms: 1 } },
    });
    invoke.mockImplementationOnce(async () => ({
      panes: [{ id: "pane-a", title: "term-a", kind: "shell", created_at_ms: 1 }],
      pane_states: { "pane-a": "live" },
      active_pane_id: "pane-a",
      cwd: "/workspace/fresh",
      layout: null,
      scrollback: { "pane-a": "" },
      agent_states: {},
      agent_events: {},
      leases: { "pane-a": { holder: "bob", since_ms: 1 } },
    }));
    const view = render(<App controller={controller} />);
    await waitFor(() => expect(view.container.querySelector("#app").dataset.ready).toBe("true"));
    invoke.mockImplementationOnce(async () => {
      throw new Error("pane keyboard is held by bob; use --force --why REASON to revoke it");
    });
    await controller.takeLease("pane-a");
    await waitFor(() => expect(view.getByRole("dialog")).toBeTruthy());
    expect(view.getByRole("dialog").textContent).toContain("from bob");
    await user.type(view.getByLabelText(/Why are you taking/), "bob is away");
    await user.click(view.getByRole("button", { name: "Take keyboard" }));
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("take_lease", {
        paneId: "pane-a",
        force: true,
        why: "bob is away",
      }),
    );
    view.unmount();
  });
});

describe("unattended agent badge", () => {
  it("marks a pane whose agent runs without approval", async () => {
    const { controller, listeners } = createHarness();
    const view = render(<App controller={controller} />);
    await waitFor(() => expect(view.container.querySelector("#app").dataset.ready).toBe("true"));
    listeners.get("agent-state")({
      payload: { pane_id: "pane-a", agent: "claude", attention: "idle", mode: "auto", unattended: true },
    });
    await waitFor(() => expect(view.container.querySelector(".agent-badge-unattended")).toBeTruthy());
    const badge = view.container.querySelector(".agent-badge-unattended");
    expect(badge.getAttribute("title")).toContain("without your approval");
    expect(badge.dataset.mode).toBe("auto");
    listeners.get("agent-state")({
      payload: { pane_id: "pane-a", agent: "claude", attention: "idle", mode: "plan", unattended: false },
    });
    await waitFor(() => expect(view.container.querySelector(".agent-badge-unattended")).toBeNull());
    view.unmount();
  });
});

describe("project board and output guard", () => {
  it("groups the overview by project with a roll-up heading and follows projects-changed", async () => {
    const panes = [
      { id: "pane-a", title: "term-a", kind: "shell", created_at_ms: 1 },
      { id: "pane-b", title: "term-b", kind: "shell", created_at_ms: 2 },
      { id: "pane-c", title: "term-c", kind: "shell", created_at_ms: 3 },
    ];
    const { controller, listeners } = createHarness({
      panes,
      leases: { "pane-b": { holder: "alice", since_ms: 1 } },
      projects: { feat: { name: "feat", goal: "ship it", panes: ["pane-b", "pane-a"] } },
    });
    const view = render(<App controller={controller} />);
    await waitFor(() => expect(view.container.querySelector("#app").dataset.ready).toBe("true"));
    const user = userEvent.setup();
    await user.click(view.getByRole("button", { name: "Session overview" }));
    const overview = await view.findByRole("dialog", { name: "Session overview" });

    const groups = Array.from(overview.querySelectorAll("tbody.overview-group"));
    expect(groups.map((group) => group.dataset.project ?? null)).toEqual(["feat", null]);
    const heading = groups[0].querySelector(".overview-group-row th");
    expect(heading.querySelector(".overview-group-name").textContent).toBe("feat");
    expect(heading.querySelector(".overview-group-goal").textContent).toBe("ship it");
    expect(heading.querySelector(".overview-group-rollup").textContent).toBe("2 panes · ⌨ alice");
    // Members in project order, then the unassigned pane under its own heading.
    expect(
      Array.from(groups[0].querySelectorAll("tr[data-pane-id]")).map((row) => row.dataset.paneId),
    ).toEqual(["pane-b", "pane-a"]);
    expect(groups[1].querySelector(".overview-group-name").textContent).toBe("No project");
    expect(groups[1].querySelector("tr[data-pane-id]").dataset.paneId).toBe("pane-c");
    // The keyboard column names the holder.
    expect(groups[0].querySelector('tr[data-pane-id="pane-b"] .overview-keyboard').textContent).toBe("alice");
    expect(groups[0].querySelector('tr[data-pane-id="pane-a"] .overview-keyboard').textContent).toBe("—");

    // The daemon moves pane-c in and drops pane-a: the board follows.
    listeners.get("projects-changed")({
      payload: { projects: { feat: { name: "feat", panes: ["pane-b", "pane-c"] } } },
    });
    await waitFor(() => {
      const rows = Array.from(
        overview.querySelectorAll('tbody[data-project="feat"] tr[data-pane-id]'),
      ).map((row) => row.dataset.paneId);
      expect(rows).toEqual(["pane-b", "pane-c"]);
    });
    expect(overview.querySelector('tbody[data-project="feat"] .overview-group-goal')).toBeNull();
    // Every project deleted: a single group with no heading, like before.
    listeners.get("projects-changed")({ payload: { projects: {} } });
    await waitFor(() => expect(overview.querySelectorAll("tbody.overview-group")).toHaveLength(1));
    expect(overview.querySelector(".overview-group-row")).toBeNull();
    expect(overview.querySelector("td")?.textContent).toBe("term-a");
  });

  it("shows the output-guard badge from the snapshot and grows it on output-warning", async () => {
    const { controller, listeners } = createHarness({
      outputWarnings: { "pane-a": { conceal: 2 } },
    });
    const view = render(<App controller={controller} />);
    await waitFor(() => expect(view.container.querySelector("#app").dataset.ready).toBe("true"));
    const badge = view.container.querySelector('.pane .output-badge[data-total="2"]');
    expect(badge).toBeTruthy();
    expect(badge.title).toBe("Output hid something: 2 concealed text");
    listeners.get("output-warning")({
      payload: { pane_id: "pane-a", added: { clipboard: 1 }, total: { conceal: 2, clipboard: 1 } },
    });
    await waitFor(() =>
      expect(view.container.querySelector('.pane .output-badge[data-total="3"]')).toBeTruthy(),
    );
    const user = userEvent.setup();
    await user.click(view.getByRole("button", { name: "Session overview" }));
    const overview = await view.findByRole("dialog", { name: "Session overview" });
    expect(overview.querySelector(".overview-output-warning").textContent).toBe(
      "⚠ 2 concealed text, 1 clipboard writes",
    );
    expect(overview.querySelector(".overview-group-rollup")).toBeNull();
  });
});

describe("usage from the status line", () => {
  it("shows the usage badge from the snapshot, updates it on agent-usage, and lists it in the overview", async () => {
    const { controller, listeners } = createHarness({
      panes: [
        { id: "pane-a", title: "term-a", kind: "shell", created_at_ms: 1 },
        { id: "pane-b", title: "term-b", kind: "shell", created_at_ms: 2 },
      ],
      projects: { feat: { name: "feat", panes: ["pane-a", "pane-b"] } },
      agentUsage: {
        "pane-a": { model: "Opus", context_used_percentage: 40, five_hour: { used_percentage: 23 }, updated_at_ms: 1 },
      },
    });
    const view = render(<App controller={controller} />);
    await waitFor(() => expect(view.container.querySelector("#app").dataset.ready).toBe("true"));
    const badge = view.container.querySelector('.pane[data-pane-id="pane-a"] .usage-badge');
    expect(badge).toBeTruthy();
    expect(badge.textContent).toBe("40% · 23% limit");
    expect(badge.title).toBe("Opus · 40% context · 5h 23%");
    expect(badge.classList.contains("usage-badge-hot")).toBe(false);
    listeners.get("agent-usage")({
      payload: {
        pane_id: "pane-a",
        usage: { model: "Opus", context_used_percentage: 85, five_hour: { used_percentage: 23 }, updated_at_ms: 2 },
      },
    });
    await waitFor(() =>
      expect(view.container.querySelector('.pane[data-pane-id="pane-a"] .usage-badge-hot')).toBeTruthy(),
    );
    const user = userEvent.setup();
    await user.click(view.getByRole("button", { name: "Session overview" }));
    const overview = await view.findByRole("dialog", { name: "Session overview" });
    expect(overview.querySelector('tr[data-pane-id="pane-a"] .overview-usage').textContent).toBe(
      "Opus · 85% context · 5h 23%",
    );
    expect(overview.querySelector('tr[data-pane-id="pane-b"] .overview-usage').textContent).toBe("—");
    expect(overview.querySelector(".overview-group-limit").textContent).toBe("5h 23%");
  });
});

describe("served page landing", () => {
  it("opens the overview after boot when landing is overview, with labelled cells for the card layout", async () => {
    const { controller } = createHarness({ landing: "overview" });
    const view = render(<App controller={controller} />);
    await waitFor(() => expect(view.container.querySelector("#app").dataset.ready).toBe("true"));
    await waitFor(() => expect(controller.state.overviewOpen).toBe(true));
    const overview = view.getByRole("dialog", { name: "Session overview" });
    const labels = Array.from(overview.querySelectorAll('tr[data-pane-id="pane-a"] td')).map(
      (cell) => cell.dataset.label,
    );
    expect(labels).toEqual(["Pane", "Kind", "Runtime", "Agent", "Keyboard", "Output", "Usage", "Activity", "Actions"]);
    // Focus is one tap: it closes the overview and shows the pane, zoomed
    // when the screen is narrow.
    const originalMatchMedia = window.matchMedia;
    window.matchMedia = () => ({ matches: true });
    try {
      const user = userEvent.setup();
      await user.click(overview.querySelector('tr[data-pane-id="pane-a"] .overview-action'));
      await waitFor(() => expect(controller.state.overviewOpen).toBe(false));
      expect(isZoomed(controller.state.zoom)).toBe(true);
    } finally {
      window.matchMedia = originalMatchMedia;
    }
  });

  it("stays on the panes by default", async () => {
    const { controller } = createHarness();
    const view = render(<App controller={controller} />);
    await waitFor(() => expect(view.container.querySelector("#app").dataset.ready).toBe("true"));
    expect(controller.state.overviewOpen).toBe(false);
  });
});

describe("controller lifecycle", () => {
  it("closes the served bridge on stop", () => {
    const nativeClose = vi.fn();
    const controller = createAppController({
      nativeInvoke: async () => ({}),
      nativeListen: async () => () => {},
      nativeClose,
    });
    controller.stop();
    expect(nativeClose).toHaveBeenCalledTimes(1);
  });
});

describe("saved remote machines switcher", () => {
  it("renders zero machine chrome when no saved machines are configured", async () => {
    const { controller } = createHarness();
    const view = render(<App controller={controller} />);
    await waitFor(() => expect(view.container.querySelector("#app").dataset.ready).toBe("true"));
    expect(view.container.querySelector("#machine-targets")).toBeNull();
    expect(view.container.querySelector("#active-machine-badge")).toBeNull();
    expect(view.container.querySelector("#target-error-banner")).toBeNull();
  });

  it("switches between local workspace and a saved remote machine and disposes old xterm views", async () => {
    let activeMachine = null;
    const listeners = new Map();
    const invoke = vi.fn(async (command, args) => {
      if (command === "bootstrap_workspace" || command === "connect_local_workspace") {
        activeMachine = null;
        return {
          panes: [{ id: "pane-local", title: "local-shell", kind: "shell", created_at_ms: 1 }],
          pane_states: { "pane-local": "live" },
          active_pane_id: "pane-local",
          cwd: "/workspace/local-repo",
          layout: null,
          scrollback: { "pane-local": "local ready\r\n" },
        };
      }
      if (command === "connect_machine") {
        activeMachine = args.name;
        return {
          panes: [{ id: "pane-remote", title: "remote-shell", kind: "shell", created_at_ms: 2 }],
          pane_states: { "pane-remote": "live" },
          active_pane_id: "pane-remote",
          cwd: "/srv/remote-repo",
          layout: null,
          scrollback: { "pane-remote": "remote ready\r\n" },
        };
      }
      if (command === "list_saved_machines") {
        return {
          local_workspace: "/workspace/local-repo",
          active_machine: activeMachine,
          credential_from_env: false,
          machines: [
            {
              name: "gpu-box",
              destination_id: "gpu-id",
              transport: "ssh",
              host: "dev@gpu.internal",
              port: 22,
              workspace: "/srv/remote-repo",
              token_configured: true,
              tunnel_present: activeMachine === "gpu-box",
            },
          ],
        };
      }
      if (command === "client_holder") return activeMachine ? "laptop-op" : "me@local";
      if (command === "get_config") return { font_size: 13 };
      if (command === "ui_smoke_enabled") return false;
      return { ok: true };
    });
    const controller = createAppController({
      nativeInvoke: invoke,
      nativeListen: async (name, handler) => {
        listeners.set(name, handler);
        return () => {};
      },
    });
    const view = render(<App controller={controller} />);
    await waitFor(() => expect(view.container.querySelector("#app").dataset.ready).toBe("true"));
    await waitFor(() =>
      expect(view.container.querySelector('button[data-machine="gpu-box"]')).toBeTruthy(),
    );

    const localBtn = view.container.querySelector("#machine-target-local");
    expect(localBtn.dataset.active).toBe("true");
    expect(localBtn.textContent).toContain("local-repo");

    const liveBeforeSwitch = FakeTerminal.instances.filter((t) => !t.disposed);
    expect(liveBeforeSwitch).toHaveLength(1);

    const user = userEvent.setup();
    await user.click(view.container.querySelector('button[data-machine="gpu-box"]'));

    await waitFor(() =>
      expect(view.container.querySelector("#active-machine-badge")?.textContent).toContain(
        "gpu-box",
      ),
    );
    expect(view.container.querySelector("#workspace-cwd").textContent).toBe("/srv/remote-repo");
    expect(liveBeforeSwitch[0].disposed).toBe(true);
    expect(FakeTerminal.instances.filter((t) => !t.disposed)).toHaveLength(1);

    // Local button still preserves the local workspace basename while attached remotely.
    expect(view.container.querySelector("#machine-target-local").textContent).toContain(
      "local-repo",
    );

    await user.click(view.container.querySelector("#machine-target-local"));
    await waitFor(() =>
      expect(view.container.querySelector("#workspace-cwd").textContent).toBe(
        "/workspace/local-repo",
      ),
    );
    expect(view.container.querySelector("#active-machine-badge")).toBeNull();
  });

  it("binds drafts, saves and clears to the displayed destination when an alias changes", async () => {
    let destination = "first";
    const { controller, invoke } = createHarness();
    const original = invoke.getMockImplementation();
    invoke.mockImplementation(async (command, args) => {
      if (command === "list_saved_machines") {
        return {
          active_machine: "dev",
          active_destination_id: "first",
          machines: [{
            name: "dev",
            host: destination,
            destination_id: destination,
            token_configured: true,
          }],
        };
      }
      if (command === "set_machine_client_token" && args.destinationId !== destination) {
        throw new Error("machine changed destination");
      }
      return original(command, args);
    });
    const view = render(<App controller={controller} />);
    const user = userEvent.setup();
    await waitFor(() => expect(controller.state.activeMachine).toBe("dev"));
    await user.click(view.getByRole("button", { name: "Settings" }));
    const token = () => view.getByLabelText("Client token for dev");
    const save = view.getByRole("button", { name: "Save token" });
    await user.type(token(), "draft");
    destination = "second";
    await controller.refreshWorkspaceTargets();
    await waitFor(() => expect(token().value).toBe(""));
    expect(save.disabled).toBe(true);
    expect(view.container.querySelector('[data-machine="dev"]').dataset.active).toBe("false");

    // A second change has not yet reached the UI. The server must receive the
    // previously displayed ID so it can reject this stale write under lock.
    await user.type(token(), "another-draft");
    destination = "third";
    await user.click(save);
    await waitFor(() => expect(view.getByText(/changed destination/)).toBeTruthy());
    expect(invoke).toHaveBeenCalledWith("set_machine_client_token", {
      name: "dev", destinationId: "second", token: "another-draft",
    });
    await waitFor(() => expect(token().value).toBe(""));
    await user.click(view.getByRole("button", { name: "Forget token" }));
    expect(invoke).toHaveBeenCalledWith("set_machine_client_token", {
      name: "dev", destinationId: "third", token: null,
    });
    expect(invoke.mock.calls.some(([command]) => command === "connect_machine")).toBe(false);
  });

  it("surfaces connect_machine auth errors in #target-error-banner and reconnects after saving a token in Settings", async () => {
    let tokenStored = false;
    let activeMachine = null;
    const invoke = vi.fn(async (command, args) => {
      if (command === "bootstrap_workspace") {
        return {
          panes: [{ id: "pane-a", title: "term-a", kind: "shell", created_at_ms: 1 }],
          pane_states: { "pane-a": "live" },
          active_pane_id: "pane-a",
          cwd: "/workspace/local",
          layout: null,
          scrollback: { "pane-a": "ready\r\n" },
        };
      }
      if (command === "connect_machine") {
        activeMachine = args.name;
        if (!tokenStored) {
          throw new Error("authentication refused: missing client_token");
        }
        return {
          panes: [{ id: "pane-win", title: "pwsh", kind: "shell", created_at_ms: 2 }],
          pane_states: { "pane-win": "live" },
          active_pane_id: "pane-win",
          cwd: "C:\\Users\\op\\repo",
          layout: null,
          scrollback: { "pane-win": "PS> \r\n" },
        };
      }
      if (command === "set_machine_client_token") {
        tokenStored = Boolean(args.token);
        return { ok: true };
      }
      if (command === "list_saved_machines") {
        return {
          local_workspace: "/workspace/local",
          active_machine: activeMachine,
          credential_from_env: false,
          machines: [
            {
              name: "winbox",
              destination_id: "win-id",
              transport: "ssh",
              host: "op@win.internal",
              workspace: "C:\\Users\\op\\repo",
              token_configured: tokenStored,
              tunnel_present: false,
            },
          ],
        };
      }
      if (command === "client_holder") return "laptop-op";
      if (command === "get_config") return { font_size: 13 };
      if (command === "ui_smoke_enabled") return false;
      return { ok: true };
    });
    const controller = createAppController({
      nativeInvoke: invoke,
      nativeListen: async () => () => {},
    });
    const view = render(<App controller={controller} />);
    await waitFor(() =>
      expect(view.container.querySelector('button[data-machine="winbox"]')).toBeTruthy(),
    );

    const user = userEvent.setup();
    await user.click(view.container.querySelector('button[data-machine="winbox"]'));

    await waitFor(() =>
      expect(view.container.querySelector("#target-error-banner")?.textContent).toContain(
        "authentication refused",
      ),
    );

    await user.click(view.container.querySelector("#target-error-set-token"));
    await waitFor(() => expect(controller.state.settingsModalOpen).toBe(true));

    const tokenInput = view.container.querySelector("#settings-machine-token");
    await user.type(tokenInput, `sgc_${"b".repeat(16)}`);
    await user.click(view.container.querySelector("#settings-machine-token-save"));

    await waitFor(() => expect(view.container.querySelector("#target-error-banner")).toBeNull());
    const connections = invoke.mock.calls.filter(([command]) => command === "connect_machine");
    expect(connections).toHaveLength(2);
    expect(connections.every(([, args]) => args.destinationId === "win-id")).toBe(true);
    expect(view.container.querySelector("#workspace-cwd").textContent).toBe(
      "C:\\Users\\op\\repo",
    );
    expect(view.container.querySelector("#active-machine-badge")?.textContent).toContain("winbox");
    expect(view.container.querySelector("#active-machine-badge")?.getAttribute("aria-label")).toBe(
      "Attached to remote machine winbox",
    );
  });
});

describe("accessibility landmarks, live alerts, and badge labels", () => {
  it("exposes screen-reader labels on pane tabs, workbench panes, status badges, and permission cards", async () => {
    const user = userEvent.setup();
    const panes = [
      { id: "pane-a", title: "term-a", kind: "shell", created_at_ms: 1 },
      { id: "pane-agent", title: "planner", kind: "agent", created_at_ms: 2 },
    ];
    const { controller, listeners } = createHarness({
      panes,
      activePaneId: "pane-a",
      leases: { "pane-a": { holder: "bob", since_ms: 1 } },
      outputWarnings: { "pane-a": { conceal: 2 } },
      agentUsage: {
        "pane-a": {
          model: "Opus",
          context_used_percentage: 40,
          five_hour: { used_percentage: 23 },
          updated_at_ms: 1,
        },
      },
    });
    const view = render(<App controller={controller} />);
    await waitFor(() => expect(view.container.querySelector("#app").dataset.ready).toBe("true"));

    const tabGroup = view.getByRole("group", { name: "Pane list" });
    const tabs = tabGroup.querySelectorAll(".pane-tab");
    expect(tabs[0].getAttribute("aria-current")).toBe("true");
    expect(tabs[1].getAttribute("aria-current")).toBeNull();

    const firstPane = view.container.querySelector('article.pane[data-pane-id="pane-a"]');
    expect(firstPane.getAttribute("aria-label")).toBe("Pane term-a");

    listeners.get("agent-state")({
      payload: {
        pane_id: "pane-a",
        agent: "claude",
        attention: "needs_input",
        mode: "auto",
        unattended: true,
      },
    });
    await waitFor(() =>
      expect(firstPane.querySelector(".agent-badge")?.getAttribute("aria-label")).toBe(
        "claude needs input · auto: tools run without your approval",
      ),
    );
    expect(firstPane.querySelector(".agent-badge")?.getAttribute("role")).toBe("img");
    expect(firstPane.querySelector(".lease-badge")?.getAttribute("aria-label")).toBe(
      "Keyboard held by bob",
    );
    expect(firstPane.querySelector(".output-badge")?.getAttribute("aria-label")).toBe(
      "Output hid something: 2 concealed text",
    );
    expect(firstPane.querySelector(".usage-badge")?.getAttribute("aria-label")).toBe(
      "Opus · 40% context · 5h 23%",
    );

    listeners.get("agent-event")({
      payload: {
        pane_id: "pane-agent",
        event: {
          kind: "permission_request",
          request_id: "req-1",
          tool_name: "Bash",
          input: { command: "ls" },
        },
      },
    });
    const permRegion = await view.findByRole("region", { name: "Permission request: Bash" });
    await user.click(permRegion.querySelector(".chat-deny"));
    expect(view.getByLabelText("Denial reason (optional)")).toBeTruthy();

    listeners.get("agent-event")({
      payload: {
        pane_id: "pane-agent",
        event: { kind: "error", message: "rate limit exceeded" },
      },
    });
    await waitFor(() =>
      expect(
        Array.from(view.getAllByRole("alert")).some((node) =>
          node.textContent.includes("rate limit exceeded"),
        ),
      ).toBe(true),
    );
  });
});

describe("program status text", () => {
  it("shows what the program says about itself, as text", async () => {
    const { controller, listeners } = createHarness();
    const view = render(<App controller={controller} />);
    await waitFor(() => expect(view.container.querySelector("#app").dataset.ready).toBe("true"));
    listeners.get("agent-state")({
      payload: {
        pane_id: "pane-a",
        agent: "deploy",
        attention: "needs_input",
        unattended: false,
        status: { state: "blocked", kind: "permission", title: "Deploy", msg: "<b>Apply</b> 3 changes?" },
      },
    });
    await waitFor(() => expect(view.container.querySelector(".agent-status")).toBeTruthy());
    const text = view.container.querySelector(".agent-status");
    expect(text.textContent).toBe("Deploy: <b>Apply</b> 3 changes?");
    expect(text.querySelector("b")).toBeNull();
    expect(text.classList.contains("agent-status-loud")).toBe(true);
    expect(view.container.querySelector(".agent-badge").getAttribute("title")).toContain("Apply");
    listeners.get("agent-state")({
      payload: { pane_id: "pane-a", agent: "deploy", attention: "working", unattended: false,
        status: { state: "working", msg: "Applying" } },
    });
    await waitFor(() => expect(view.container.querySelector(".agent-status")?.textContent).toBe("Applying"));
    expect(view.container.querySelector(".agent-status-loud")).toBeNull();
    listeners.get("agent-state")({
      payload: { pane_id: "pane-a", agent: "deploy", attention: "idle", unattended: false },
    });
    await waitFor(() => expect(view.container.querySelector(".agent-status")).toBeNull());
    view.unmount();
  });

  it("draws a bar when the program says how far along it is", async () => {
    const { controller, listeners } = createHarness();
    const view = render(<App controller={controller} />);
    await waitFor(() => expect(view.container.querySelector("#app").dataset.ready).toBe("true"));
    listeners.get("agent-state")({
      payload: { pane_id: "pane-a", agent: "build", attention: "working", unattended: false,
        status: { state: "working", progress: 40 } },
    });
    await waitFor(() => expect(view.container.querySelector(".agent-progress")).toBeTruthy());
    const bar = view.container.querySelector(".agent-progress");
    expect(bar.getAttribute("value")).toBe("40");
    expect(bar.getAttribute("aria-label")).toBe("build: 40%");
    expect(view.container.querySelector(".agent-status")).toBeNull();
    expect(view.container.querySelector(".agent-badge").getAttribute("title")).toContain("40%");
    listeners.get("agent-state")({
      payload: { pane_id: "pane-a", agent: "build", attention: "working", unattended: false,
        status: { state: "working", msg: "Linking", progress: 90 } },
    });
    await waitFor(() => expect(view.container.querySelector(".agent-progress")?.getAttribute("value")).toBe("90"));
    expect(view.container.querySelector(".agent-status").textContent).toBe("Linking");
    listeners.get("agent-state")({
      payload: { pane_id: "pane-a", agent: "build", attention: "working", unattended: false,
        status: { state: "working", msg: "Linking" } },
    });
    await waitFor(() => expect(view.container.querySelector(".agent-progress")).toBeNull());
    view.unmount();
  });
});
