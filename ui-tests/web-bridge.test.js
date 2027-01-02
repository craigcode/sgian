import { describe, it, expect, vi } from "vitest";
import { createWebBridge, isServedPage } from "../ui/src/web-bridge.js";

function pageFor(key = "a".repeat(48)) {
  return {
    location: { hash: "#key=" + key, pathname: "/" },
    history: { replaceState: vi.fn() },
  };
}

describe("web bridge", () => {
  it("consumes the fragment before any request and ignores query or cookie credentials", () => {
    const fetchImpl = vi.fn();
    for (const key of ["", "invalid"]) {
      const page = pageFor(key);
      page.location.search = "?key=" + "a".repeat(48);
      expect(() => createWebBridge({ page, fetchImpl })).toThrow("private link");
      expect(page.history.replaceState).toHaveBeenCalledWith(null, "", "/");
    }
    expect(fetchImpl).not.toHaveBeenCalled();
  });

  it("posts invokes to /api/invoke and unwraps the daemon's answer", async () => {
    const calls = [];
    const fetchImpl = vi.fn(async (url, init) => {
      calls.push({ url, headers: init.headers, body: JSON.parse(init.body) });
      const { command } = JSON.parse(init.body);
      if (command === "boom") return { ok: true, json: async () => ({ ok: false, error: "read-only view: boom" }) };
      if (command === "http") return { ok: false, status: 500, json: async () => ({}) };
      return { ok: true, json: async () => ({ ok: true, result: { command } }) };
    });
    const page = pageFor();
    const bridge = createWebBridge({ fetchImpl, page });
    expect(page.history.replaceState).toHaveBeenCalledWith(null, "", "/");
    expect(fetchImpl).not.toHaveBeenCalled();
    expect(await bridge.nativeInvoke("bootstrap_workspace")).toEqual({ command: "bootstrap_workspace" });
    expect(calls[0]).toEqual({
      url: "/api/invoke",
      headers: { "Content-Type": "application/json", "X-Sgian-Key": "a".repeat(48) },
      body: { command: "bootstrap_workspace", args: {} },
    });
    const second = createWebBridge({ fetchImpl, page: pageFor("b".repeat(48)) });
    await second.nativeInvoke("get_config");
    expect(calls[1].headers["X-Sgian-Key"]).toBe("b".repeat(48));
    await expect(bridge.nativeInvoke("boom", { paneId: "p" })).rejects.toThrow("read-only view: boom");
    await expect(bridge.nativeInvoke("http")).rejects.toThrow("HTTP 500");
    for (const [, init] of fetchImpl.mock.calls) {
      expect(init).toMatchObject({ credentials: "omit", mode: "same-origin", redirect: "error", cache: "no-store" });
    }
    expect(calls[2].headers["X-Sgian-Key"]).toBe("a".repeat(48));
    expect(calls[2].body.args).toEqual({ paneId: "p" });
  });

  it("shares one authenticated stream, handles split UTF-8 and dispatches by event name", async () => {
    let stream;
    const body = new ReadableStream({ start(controller) { stream = controller; } });
    const fetchImpl = vi.fn(async () => ({ ok: true, body }));
    const bridge = createWebBridge({ fetchImpl, page: pageFor() });
    const seen = [];
    const off = await bridge.nativeListen("pty-output", (e) => seen.push(["a", e.payload]));
    await bridge.nativeListen("pty-output", (e) => seen.push(["b", e.payload]));
    await bridge.nativeListen("lease-state", (e) => seen.push(["lease", e.payload]));
    expect(fetchImpl).toHaveBeenCalledTimes(1);
    const [url, init] = fetchImpl.mock.calls[0];
    expect(url).toBe("/api/events");
    expect(init).toMatchObject({
      headers: { "X-Sgian-Key": "a".repeat(48) }, credentials: "omit", mode: "same-origin", redirect: "error",
    });
    const encode = (text) => new TextEncoder().encode(text);
    const data = encode(': connected\n\nevent: pty-output\ndata: {"data":"λ"}\n\n');
    for (const byte of data) stream.enqueue(Uint8Array.of(byte));
    stream.enqueue(encode('event: lease-state\ndata: broken\n\nevent: lease-state\ndata: {"holder":"a"}\n\n'));
    await vi.waitFor(() => expect(seen).toEqual([
      ["a", { data: "λ" }], ["b", { data: "λ" }], ["lease", { holder: "a" }],
    ]));
    off();
    stream.enqueue(encode('event: pty-output\ndata: {"data":"y"}\n\n'));
    await vi.waitFor(() => expect(seen).toHaveLength(4));
    expect(seen[3]).toEqual(["b", { data: "y" }]);
    bridge.close();
    stream.close();
    expect(init.signal.aborted).toBe(true);
  });

  it("requests snapshot recovery only after a successful resubscription", async () => {
    const recovered = vi.fn();
    let stream;
    const fetchImpl = vi.fn()
      .mockResolvedValueOnce({ ok: true, body: new ReadableStream({ start(c) { c.close(); } }) })
      .mockResolvedValueOnce({ ok: false, status: 503 })
      .mockResolvedValueOnce({ ok: true, body: new ReadableStream({ start(c) { stream = c; } }) });
    const bridge = createWebBridge({ fetchImpl, page: pageFor(), retryMs: 1 });
    await bridge.nativeListen("stream-reconnected", recovered);
    await vi.waitFor(() => expect(recovered).toHaveBeenCalledTimes(1));
    expect(fetchImpl).toHaveBeenCalledTimes(3);
    bridge.close();
    stream.close();
  });

  it("reconnects on EOF, stops after rejection and never retries a closed page", async () => {
    const fetchImpl = vi.fn()
      .mockResolvedValueOnce({ ok: true, body: new ReadableStream({ start(c) { c.close(); } }) })
      .mockResolvedValue({ ok: false, status: 401 });
    const bridge = createWebBridge({ fetchImpl, page: pageFor(), retryMs: 1 });
    await bridge.nativeListen("pty-output", vi.fn());
    await vi.waitFor(() => expect(fetchImpl).toHaveBeenCalledTimes(2));
    bridge.close();
    expect(fetchImpl.mock.calls[1][1].headers["X-Sgian-Key"]).toBe("a".repeat(48));
    await expect(bridge.nativeInvoke("get_config")).rejects.toThrow("private link");
  });

  it("claims to be served only over http without the Tauri bridge", () => {
    // happy-dom loads the page at an http: origin, like `sgian serve` does.
    expect(isServedPage()).toBe(true);
    window.__TAURI__ = {};
    try {
      expect(isServedPage()).toBe(false);
    } finally {
      delete window.__TAURI__;
    }
  });
});
