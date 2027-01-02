// The private link carries the per-run key in a fragment. Consume it once,
// before the first request, and keep it only in this page's closure.
export function isServedPage() {
  return typeof window !== "undefined" && !window.__TAURI__ && /^https?:$/.test(window.location?.protocol ?? "");
}

export const linkRequired = "Open the private link printed by sgian ctl serve. Reopen that link after refreshing.";

export function createWebBridge({
  fetchImpl = (...args) => globalThis.fetch(...args),
  page = window,
  retryMs = 2000,
} = {}) {
  const { hash, pathname } = page.location;
  const key = new URLSearchParams(hash.slice(1)).get("key");
  page.history.replaceState(null, "", pathname);
  if (!/^[a-f0-9]{48}$/.test(key ?? "")) throw new Error(linkRequired);

  const handlers = new Map();
  let source = null;
  let retry = null;

  // Neither cookies (shared across ports) nor redirects may carry authority.
  async function request(path, init) {
    const response = await fetchImpl(path, {
      ...init,
      credentials: "omit",
      mode: "same-origin",
      redirect: "error",
      cache: "no-store",
      headers: { ...init.headers, "X-Sgian-Key": key },
    });
    if (response.status === 401) throw new Error(linkRequired);
    if (!response.ok) throw new Error(`HTTP ${response.status}`);
    return response;
  }

  async function nativeInvoke(command, args = {}) {
    const response = await request("/api/invoke", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ command, args }),
    });
    const body = await response.json();
    if (body?.ok !== true) throw new Error(body?.error || `${command} failed`);
    return body.result;
  }

  // serve_http::sse_frame emits a name and a single JSON data line. A fetch
  // stream allows the same per-page header on events as on commands.
  function dispatch(frame) {
    const [event, data] = frame.split("\n");
    if (!event.startsWith("event: ") || !data?.startsWith("data: ")) return;
    const name = event.slice(7);
    let payload;
    try {
      payload = JSON.parse(data.slice(6));
    } catch {
      return;
    }
    for (const handler of handlers.get(name) ?? []) handler({ event: name, payload });
  }

  async function stream() {
    const connection = new AbortController();
    source = connection;
    try {
      const response = await request("/api/events", { signal: connection.signal });
      const reader = response.body.getReader();
      // Subscribe first so the recovery snapshot overlaps the live stream.
      if (retry !== null && source === connection) {
        retry = null;
        for (const handler of handlers.get("stream-reconnected") ?? []) handler();
      }
      const decoder = new TextDecoder();
      let pending = "";
      while (!connection.signal.aborted) {
        const { value, done } = await reader.read();
        if (done || connection.signal.aborted) break;
        const frames = (pending + decoder.decode(value, { stream: true })).split("\n\n");
        pending = frames.pop();
        for (const frame of frames) dispatch(frame);
      }
    } catch (error) {
      if (error.message === linkRequired) return;
      // Periodic snapshots recover updates missed during a disconnect.
    } finally {
      connection.abort();
    }
    if (source === connection) retry = setTimeout(stream, retryMs);
  }

  async function nativeListen(name, handler) {
    if (!handlers.has(name)) handlers.set(name, new Set());
    const set = handlers.get(name);
    set.add(handler);
    if (!source) void stream();
    return () => set.delete(handler);
  }

  function close() {
    clearTimeout(retry);
    source?.abort();
    source = null;
    handlers.clear();
  }

  return { nativeInvoke, nativeListen, close };
}
