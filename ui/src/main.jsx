import { loadBundledXtermRuntime } from "./xterm-runtime.js";
import React from "react";
import { createRoot } from "react-dom/client";
import { App } from "./app.jsx";
import { createAppController } from "./app-controller.js";
import { createWebBridge, isServedPage } from "./web-bridge.js";
import "./styles.css";

export let controller = null;
export let root = null;
export let __test = null;

async function initializeApplication() {
  const rootElement = document.querySelector("#root");
  if (!rootElement) throw new Error("Sgian root element is missing");

  let options = {};
  if (isServedPage()) {
    // Pasting the link into an already open tab only changes its fragment.
    // Start a fresh page for that key, even after a keyless refresh.
    window.addEventListener("hashchange", () => {
      if (new URLSearchParams(window.location.hash.slice(1)).has("key")) window.location.reload();
    });
    // Start the board immediately. Only a visitor leaving it needs xterm.
    try {
      const bridge = createWebBridge();
      options = {
        ...bridge, nativeClose: bridge.close, landing: "overview", served: true,
        loadTerminal: loadBundledXtermRuntime,
      };
    } catch (error) {
      rootElement.textContent = error.message;
      rootElement.setAttribute("role", "alert");
      return;
    }
  } else {
    try {
      await loadBundledXtermRuntime();
    } catch (error) {
      // Agent panes remain usable if the terminal assets fail.
      console.error("[sgian] failed to initialize xterm", error);
    }
  }
  controller = createAppController(options);
  // Begin native event subscription/snapshot loading before the initial xterm
  // layout effect can emit a resize. start() is idempotent when App mounts.
  controller.start();
  root = createRoot(rootElement);
  root.render(<App controller={controller} />);

  __test = {
    state: controller.state,
    syncTerminalSize: controller.syncTerminalSize,
    applyWorkspaceSnapshot: controller.applyWorkspaceSnapshot,
    resyncWorkspace: controller.resyncWorkspace,
    startPeriodicResync: controller.startPeriodicResync,
    stopPeriodicResync: controller.stopPeriodicResync,
    render: controller.notify,
    capBufferedOutput: controller.capBufferedOutput,
    controller,
  };
}

export const ready = initializeApplication();
