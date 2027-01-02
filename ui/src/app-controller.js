import {
  leaf,
  split,
  replaceLeaf,
  pruneLeaf,
  firstPaneId,
  layoutLeafIds,
  layoutMatchesPanes,
  defaultLayoutForPanes,
  makeUniqueId,
  reconcileLayout,
  swapLeaves,
  clampRatio,
  isValidLayoutNode,
} from "./layout.js";
import { resolveKeyAction } from "./keyboard.js";
import { resolveDirectionalFocus, resolveFocusIndex } from "./focus.js";
import { mergeAppearance } from "./config.js";
import {
  setPaneRuntimeState,
  paneRuntimeState,
  paneIsEnded,
  normalizeAgentState,
  agentStateEquals,
  handlePtyOutput,
  handlePaneEnded,
  handlePaneCreated,
  handlePaneClosed,
  handlePaneRenamed,
  handleAgentState,
  handleAgentEvent,
  handleLeaseState,
  normalizeLeaseInfo,
  leaseEquals,
  handleOutputWarning,
  handleProjectsChanged,
  handleProjectNotesChanged,
  handleAgentUsage,
  handleAgentQueue,
} from "./events.js";
import {
  normalizeOutputWarning,
  outputWarningEquals,
  normalizeProjects,
  projectsEqual,
  normalizeProjectNotes,
  projectNotesEqual,
  normalizeUsage,
  usageEquals,
} from "./projects.js";
import {
  createAgentChat,
  replayAgentEvents,
  reconcileAgentReplay,
  applyAgentEvent,
  appendUserMessage,
  removeUserMessage,
  clearAgentPermission,
  clampAgentChatToPaneEnded,
  normalizeAgentQueue,
  agentQueueEquals,
  dropQueuedBubbles,
} from "./agent.js";
import {
  populateFormFromConfig,
  validateSettingsForm,
  serializeSettingsForm,
  settingsPassthroughConfig,
} from "./settings.js";
import {
  activeSearchAddon,
  findNext,
  findPrevious,
  createSearchState,
  openSearch,
  closeSearch,
} from "./search.js";
import { activeHasSelection, copySelection, pasteClipboard } from "./clipboard.js";
import {
  createZoomState,
  isZoomed,
  toggleZoom,
  syncZoomWithActive,
  handleZoomedPaneClosed,
  swapPartner,
} from "./zoom.js";
import { getTauriInvoke, getTauriListen, withTimeout } from "./tauri.js";
import { capBufferedOutput, createTerminalController } from "./terminal-controller.js";
import { normalizeWorkspaceTargets } from "./machines.js";
import { createReviewController, createReviewState } from "./review.js";

const LEASE_TOAST_MS = 3000;
const BOOTSTRAP_TIMEOUT_MS = 15_000;
const CONNECT_MACHINE_TIMEOUT_MS = 45_000;
const SEND_AGENT_MESSAGE_TIMEOUT_MS = 60_000;
const RESYNC_INTERVAL_MS = 30_000;
const LAYOUT_PERSIST_FAILURE_NOTICE = 3;

export function formatError(error) {
  if (!error) return "unknown error";
  if (error instanceof Error) return error.message;
  return String(error);
}

function initialState() {
  const pane = {
    id: "pane-1",
    title: "term-1",
    kind: "shell",
    created_at_ms: Date.now(),
  };
  return {
    panes: new Map([[pane.id, pane]]),
    paneStates: new Map([[pane.id, "live"]]),
    agentStates: new Map(),
    // Keyboard leases (docs/design/keyboard-lease-and-ledger.md): pane_id →
    // { holder, sinceMs, why, generation? } for HELD panes only. `holder` is this client's own
    // label (from the backend) so the badge can say "you".
    leases: new Map(),
    holder: null,
    leaseToast: null,
    leaseDialog: null,
    // Output guard (docs/design/keyboard-lease-and-ledger.md §7): pane_id →
    // { counts, total } for panes whose output hid something, else absent.
    outputWarnings: new Map(),
    // Usage per pane from Claude Code's status line (model, context fill,
    // rate-limit windows); absent until a session under the pane reports.
    agentUsage: new Map(),
    // Prompts waiting for a pane's running turn to end (pane id →
    // [{ id, text, messageId }]); absent when nothing waits.
    agentQueues: new Map(),
    // Projects (name → { name, goal, repo, panes }) for the overview board.
    projects: new Map(),
    // Shared context notes per project (docs/design/shared-context-notes.md).
    notes: new Map(),
    agentSpecs: new Map(),
    newAgentBackend: "claude",
    newAgentModel: "",
    profiles: [],
    selectedProfile: null,
    activePaneId: pane.id,
    cwd: "starting workspace",
    layout: leaf(pane.id),
    terminalBuffers: new Map([[pane.id, ""]]),
    terminalSizes: new Map(),
    terminalResizeSyncs: new Map(),
    terminalViews: new Map(),
    terminalEngineAvailable: null,
    servedAccess: null,
    get canManage() { return !this.servedAccess || this.servedAccess === "manage"; },
    get canInput() { return this.canManage || this.servedAccess === "input"; },
    get accessLabel() {
      return { read_only: "Read-only", input: "Input and leases", manage: "Management" }[this.servedAccess];
    },
    chats: new Map(),
    chatViews: new Map(),
    chatDrafts: new Map(),
    backendEventsReady: false,
    booted: false,
    ready: "booting",
    bootStatus: "booting",
    appearance: { fontFamily: null, fontSize: null, theme: null, screenReader: readScreenReaderPreference() },
    settingsModalOpen: false,
    settingsFocusRestore: null,
    paletteOpen: false,
    paletteFocusRestore: null,
    overviewOpen: false,
    overviewFocusRestore: null,
    // Review panel: worktrees, diff and checkpoints (review.js).
    review: createReviewState(),
    lastActivityMs: new Map(),
    settingsDirty: false,
    settingsLoadFailed: false,
    // True once get_config has answered for the open dialog. Save stays off
    // until then: a submit before the load would write a near-empty config
    // over the workspace's settings (issue #33).
    settingsLoaded: false,
    // Fields the person edited since the dialog opened; a load that lands
    // late fills every other field instead of being discarded.
    settingsTouched: new Set(),
    settingsPassthroughConfig: {},
    settingsValues: populateFormFromConfig(null),
    settingsErrors: {},
    settingsError: "",
    search: createSearchState(),
    zoom: createZoomState(),
    updateVersion: null,
    localWorkspace: null,
    savedMachines: [],
    activeMachine: null,
    activeDestinationId: null,
    credentialFromEnv: false,
    switchingTarget: null,
    targetError: null,
    machineTokenStatus: "",
    renamingPaneId: null,
    dragging: false,
    drag: null,
  };
}

/**
 * @param {object} [options]
 * @param {Function} [options.nativeInvoke]
 * @param {Function} [options.nativeListen]
 * @param {"panes"|"overview"} [options.landing] The first screen after boot.
 *   The served page (`sgian ctl serve`) lands on the overview: on a phone the
 *   board is the useful screen and a pane is one tap away.
 */
const SCREEN_READER_KEY = "sgian.screenReaderMode";

/**
 * The client's screen-reader preference: xterm's screen-reader mode exposes
 * each terminal's rows to assistive technology at a cost on heavy output, so
 * it is off until asked for, and remembered per client rather than per
 * workspace. Storage may be unavailable (private mode, served view in a
 * strict browser); then it is simply off for the session.
 */
export function readScreenReaderPreference() {
  try {
    return globalThis.localStorage?.getItem(SCREEN_READER_KEY) === "1";
  } catch {
    return false;
  }
}

function writeScreenReaderPreference(enabled) {
  try {
    if (enabled) globalThis.localStorage?.setItem(SCREEN_READER_KEY, "1");
    else globalThis.localStorage?.removeItem(SCREEN_READER_KEY);
  } catch {
    // best effort
  }
}

export function createAppController({
  nativeInvoke,
  nativeListen,
  nativeClose,
  landing = "panes",
  served = false,
  loadTerminal,
} = {}) {
  const state = initialState();
  if (served) state.servedAccess = "read_only";
  let loadingTerminal = false;
  const fallbackPanes = new Map();
  const subscribers = new Set();
  const unlisteners = [];
  const chatRenderFrames = new Map();
  let revision = 0;
  let started = false;
  let stopped = false;
  let resyncTimer = null;
  let resyncInFlight = false;
  let reconcileTimer = null;
  let leaseToastTimer = null;
  let pendingLocalCreates = 0;
  let layoutPersistFailures = 0;
  const activeSync = { inFlight: false, pending: null };

  const bridgeInvoke = nativeInvoke ?? getTauriInvoke();
  const bridgeListen = nativeListen ?? getTauriListen();

  function notify() {
    revision += 1;
    for (const subscriber of subscribers) subscriber();
  }

  function subscribe(subscriber) {
    subscribers.add(subscriber);
    return () => subscribers.delete(subscriber);
  }

  function getSnapshot() {
    return revision;
  }

  function fallbackPane(title) {
    const id = makeUniqueId("local");
    const pane = {
      id,
      title: title || `term-${fallbackPanes.size + 1}`,
      kind: "shell",
      created_at_ms: Date.now(),
    };
    fallbackPanes.set(id, pane);
    return pane;
  }

  async function invoke(command, args = {}) {
    if (bridgeInvoke) return bridgeInvoke(command, args);
    if (command === "bootstrap_workspace") {
      if (fallbackPanes.size === 0) fallbackPane("term-1");
      const panes = Array.from(fallbackPanes.values());
      return {
        panes,
        active_pane_id: panes[0]?.id ?? null,
        cwd: window.location.pathname,
      };
    }
    if (command === "create_pane") return fallbackPane(args.title);
    if (command === "create_agent_pane") {
      const pane = fallbackPane(args.title || "agent");
      pane.kind = "agent";
      pane.agentSpec = {
        backend: args.backend || "claude",
        ...(args.model ? { model: args.model } : {}),
      };
      return pane;
    }
    if (command === "close_pane") fallbackPanes.delete(args.paneId);
    if (command === "rename_pane") {
      const pane = fallbackPanes.get(args.paneId);
      if (pane) pane.title = args.title;
      return pane;
    }
    if (command === "write_to_pane") terminals.append(args.paneId, args.data);
    if (command === "get_config") return null;
    if (command === "client_holder") return "you";
    if (command === "list_saved_machines") {
      return {
        local_workspace: window.location.pathname,
        active_machine: null,
        credential_from_env: false,
        machines: [],
      };
    }
    if (command === "connect_local_workspace") {
      if (fallbackPanes.size === 0) fallbackPane("term-1");
      const panes = Array.from(fallbackPanes.values());
      return {
        panes,
        active_pane_id: panes[0]?.id ?? null,
        cwd: args.workspace || window.location.pathname,
      };
    }
    if (command === "set_machine_client_token") return { ok: true };
    if (command === "take_lease") {
      return { pane_id: args.paneId, holder: "you", since_ms: Date.now() };
    }
    if (command === "release_lease" || command === "lease_status") {
      return { pane_id: args.paneId, holder: null };
    }
    const accepted = new Set([
      "send_agent_message",
      "agent_approval",
      "interrupt_agent",
      "remove_queued_agent_message",
      "close_pane",
      "write_to_pane",
      "ensure_pane_terminal",
      "restart_pane_terminal",
      "resize_pane_terminal",
      "set_active_pane",
      "update_workspace_layout",
      "write_config",
      "install_update",
    ]);
    if (accepted.has(command)) return { ok: true };
    throw new Error(`Unknown command: ${command}`);
  }

  async function invokeWithTimeout(command, args = {}, timeoutMs) {
    if (!bridgeInvoke) return invoke(command, args);
    return withTimeout(invoke(command, args), command, timeoutMs);
  }

  const terminals = createTerminalController({
    state,
    invoke: invokeWithTimeout,
    write: writeToPane,
    getAppearance: () => state.appearance,
    hasPane: (paneId) => state.panes.has(paneId),
  });

  function setBootStatus(message) {
    if (state.bootStatus === message) return;
    state.bootStatus = message;
    notify();
  }

  function paneIsAgent(paneId) {
    return state.panes.get(paneId)?.kind === "agent";
  }

  function resolveProfile(name) {
    if (!name) return null;
    return state.profiles.find((profile) => profile?.name === name) ?? null;
  }

  function resolveSelectedProfile() {
    return resolveProfile(state.selectedProfile);
  }

  function loadProfilesFromConfig(config) {
    state.profiles = Array.isArray(config?.profiles) ? config.profiles : [];
    if (
      state.selectedProfile &&
      !state.profiles.some((profile) => profile?.name === state.selectedProfile)
    ) {
      state.selectedProfile = null;
    }
  }

  function profileIsAgent(profile) {
    if (!profile || profile.kind === "shell") return false;
    if (profile.kind === "agent") return true;
    return Boolean(profile.agent_backend || profile.agent_model);
  }

  function agentOptionsFromProfile(profile, backend, model) {
    if (!profileIsAgent(profile)) {
      return { backend, model };
    }
    const normalizedModel = String(model || "").trim() || null;
    const profileModel =
      profile.agent_model != null ? String(profile.agent_model).trim() || null : null;
    return {
      backend: profile.agent_backend || backend || "claude",
      model: profileModel ?? normalizedModel,
    };
  }

  function resolveCreateFnForSelectedProfile() {
    const profile = resolveSelectedProfile();
    if (!profile) return createPane;
    if (profileIsAgent(profile)) {
      return () =>
        createAgentPane(null, state.newAgentBackend, state.newAgentModel, profile);
    }
    return () => createPane(null, profile);
  }

  function getOrCreateChat(paneId) {
    let chat = state.chats.get(paneId);
    if (!chat) {
      chat = createAgentChat();
      state.chats.set(paneId, chat);
    }
    return chat;
  }

  function scheduleChatRender(paneId) {
    if (chatRenderFrames.has(paneId)) return;
    const frame = window.requestAnimationFrame(() => {
      chatRenderFrames.delete(paneId);
      if (state.panes.has(paneId)) notify();
    });
    chatRenderFrames.set(paneId, frame);
  }

  function disposeChat(paneId) {
    const frame = chatRenderFrames.get(paneId);
    if (frame) window.cancelAnimationFrame(frame);
    chatRenderFrames.delete(paneId);
    state.chatViews.delete(paneId);
    state.chatDrafts.delete(paneId);
    state.chats.delete(paneId);
  }

  function registerChatView(paneId, view) {
    if (view) state.chatViews.set(paneId, view);
    else state.chatViews.delete(paneId);
  }

  function setChatDraft(paneId, text) {
    state.chatDrafts.set(paneId, text);
    notify();
  }

  function isInvokeTimeout(error) {
    return typeof error?.message === "string" && error.message.endsWith(" timed out");
  }

  // The bridge supplies the authenticated holder. Pin each action to the
  // observed lease when the daemon exposes its generation.
  function agentTarget(paneId) {
    const generation = leaseFor(paneId)?.generation;
    return generation == null ? { paneId } : { paneId, generation };
  }

  function sendAgentMessage(paneId, rawText) {
    const text = String(rawText || "").trim();
    if (!paneId || !text || !paneIsAgent(paneId)) return;
    const chat = getOrCreateChat(paneId);
    state.chatDrafts.set(paneId, "");
    const messageId = crypto.randomUUID();
    // During a turn the daemon steers the prompt into it or queues it. It
    // joins the conversation when the daemon says so (its `user_message`
    // event); until then it shows in the queue list, not as a bubble.
    const wasBusy = chat.busy;
    if (!wasBusy) appendUserMessage(chat, text, messageId);
    notify();
    invokeWithTimeout(
      "send_agent_message",
      { ...agentTarget(paneId), text, messageId },
      SEND_AGENT_MESSAGE_TIMEOUT_MS,
    ).catch((error) => {
      if (!state.panes.has(paneId) || !paneIsAgent(paneId)) return;
      const live = getOrCreateChat(paneId);
      if (wasBusy) {
        // Nothing was shown for it: give the text back (a full queue, say).
        if (!isInvokeTimeout(error) && !state.chatDrafts.get(paneId)) {
          state.chatDrafts.set(paneId, text);
        }
      } else if (!isInvokeTimeout(error) && removeUserMessage(live, text, messageId)) {
        if (!state.chatDrafts.get(paneId)) state.chatDrafts.set(paneId, text);
        live.busy = false;
      }
      applyAgentEvent(live, {
        kind: "error",
        message: `send failed: ${formatError(error)}`,
      });
      notify();
    });
  }

  // Earlier pages are read-only. Never fold old approvals, exit events or
  // sequence numbers into the live chat. Retain just one historical page.
  async function loadEarlierMessages(paneId) {
    const chat = state.chats.get(paneId);
    const history = chat?.history;
    if (!history || history.loading || history.page?.hasMore === false) return;
    const before = history.page?.before ?? history.before;
    history.loading = true;
    history.error = false;
    notify();
    try {
      const args = before ? { paneId, beforeSeq: before } : { paneId };
      const result = await invokeWithTimeout("agent_history", args);
      if (state.chats.get(paneId)?.history !== history) return;
      const events = result?.events;
      if (!Array.isArray(events)) throw new Error("Invalid history");
      let last = 0;
      for (const event of events) {
        const seq = event?.seq;
        if (!Number.isSafeInteger(seq) || seq <= last || (before && seq >= before)) {
          throw new Error("Invalid history cursor");
        }
        last = seq;
      }
      if (result.has_more && !events.length) throw new Error("Empty continuation");
      const page = replayAgentEvents(createAgentChat(), events);
      history.page = {
        before: events[0]?.seq,
        hasMore: result.has_more === true,
        messages: page.messages,
      };
    } catch {
      history.error = true;
    } finally {
      history.loading = false;
      if (state.chats.get(paneId)?.history === history) notify();
    }
  }

  function showLiveChat(paneId) {
    const chat = state.chats.get(paneId);
    if (!chat?.history) return;
    // Invalidate a still-pending request, including for a reused pane ID.
    chat.history = { before: chat.history.before };
    notify();
  }

  /** Take one waiting prompt off a pane's queue. */
  function removeQueuedPrompt(paneId, id) {
    if (!paneId || !id || !paneIsAgent(paneId)) return;
    invokeWithTimeout("remove_queued_agent_message", { ...agentTarget(paneId), id }).catch((error) => {
      if (!state.panes.has(paneId) || !paneIsAgent(paneId)) return;
      applyAgentEvent(getOrCreateChat(paneId), {
        kind: "error",
        message: `could not remove the queued prompt: ${formatError(error)}`,
      });
      notify();
    });
  }

  function interruptAgent(paneId) {
    if (!paneId) return;
    invokeWithTimeout("interrupt_agent", agentTarget(paneId)).catch((error) => {
      if (!state.panes.has(paneId) || !paneIsAgent(paneId)) return;
      applyAgentEvent(getOrCreateChat(paneId), {
        kind: "error",
        message: `interrupt failed: ${formatError(error)}`,
      });
      notify();
    });
  }

  function sendAgentApproval(paneId, requestId, allow, message) {
    if (!paneId || !requestId) return;
    invokeWithTimeout("agent_approval", { ...agentTarget(paneId), requestId, allow, message })
      .then(() => {
        if (!state.panes.has(paneId) || !paneIsAgent(paneId)) return;
        clearAgentPermission(getOrCreateChat(paneId), requestId);
        notify();
      })
      .catch((error) => {
        if (!state.panes.has(paneId) || !paneIsAgent(paneId)) return;
        applyAgentEvent(getOrCreateChat(paneId), {
          kind: "error",
          message: `approval failed: ${formatError(error)}`,
        });
        notify();
      });
  }

  async function persistWorkspaceLayout() {
    if (!state.canManage) return;
    if (!bridgeInvoke || !state.layout) return;
    try {
      await invokeWithTimeout("update_workspace_layout", { layout: state.layout });
      if (layoutPersistFailures >= LAYOUT_PERSIST_FAILURE_NOTICE) setBootStatus("native");
      layoutPersistFailures = 0;
    } catch (error) {
      layoutPersistFailures += 1;
      console.warn("failed to persist layout", error);
      if (layoutPersistFailures >= LAYOUT_PERSIST_FAILURE_NOTICE) {
        setBootStatus("layout not saved — daemon unreachable");
      }
    }
  }

  async function loadAppearanceConfig() {
    if (!bridgeInvoke) return null;
    try {
      const config = await invokeWithTimeout("get_config");
      if (config) {
        state.appearance = { ...mergeAppearance(config), screenReader: state.appearance.screenReader === true };
        terminals.applyAppearance(state.appearance);
        loadProfilesFromConfig(config);
      }
      return config;
    } catch (error) {
      console.warn("failed to load config", error);
      return null;
    }
  }

  async function syncActivePane(paneId) {
    if (!state.canManage) return;
    if (!paneId || !bridgeInvoke) return;
    if (activeSync.inFlight) {
      activeSync.pending = paneId;
      return;
    }
    activeSync.inFlight = true;
    try {
      await invokeWithTimeout("set_active_pane", { paneId });
    } catch (error) {
      console.warn("failed to sync active pane", error);
    } finally {
      activeSync.inFlight = false;
      const next = activeSync.pending;
      activeSync.pending = null;
      if (next && next !== paneId) void syncActivePane(next);
    }
  }

  function applyWorkspaceSnapshot(snapshot, preRequestPaneIds, { initial }) {
    const snapshotPanes = Array.isArray(snapshot.panes) ? snapshot.panes : [];
    const snapshotIds = new Set(snapshotPanes.map((pane) => pane.id));
    const addedPaneIds = [];
    let changed = false;
    if (served) {
      const access = ["input", "manage"].includes(snapshot.served_access)
        ? snapshot.served_access : "read_only";
      changed = state.servedAccess !== access;
      state.servedAccess = access;
      if (changed) {
        for (const view of state.terminalViews.values()) {
          view.terminal.options.disableStdin = !state.canInput;
        }
      }
    }

    for (const pane of snapshotPanes) {
      const existing = state.panes.get(pane.id);
      if (!existing) {
        addedPaneIds.push(pane.id);
        changed = true;
      } else if (existing.title !== pane.title || existing.kind !== pane.kind) {
        changed = true;
        if (existing.kind !== pane.kind) {
          terminals.dispose(pane.id);
          disposeChat(pane.id);
        }
      }
      state.panes.set(pane.id, pane);
    }

    for (const [paneId, runtimeState] of Object.entries(snapshot.pane_states || {})) {
      if (!snapshotIds.has(paneId)) continue;
      if (state.paneStates.get(paneId) !== runtimeState) changed = true;
      state.paneStates.set(paneId, runtimeState);
    }

    const snapshotAgentStates = snapshot.agent_states || {};
    for (const paneId of snapshotIds) {
      const next = normalizeAgentState(snapshotAgentStates[paneId]);
      const existing = state.agentStates.get(paneId) ?? null;
      if (agentStateEquals(existing, next)) continue;
      if (next) state.agentStates.set(paneId, next);
      else state.agentStates.delete(paneId);
      changed = true;
    }

    const snapshotLeases = snapshot.leases || {};
    for (const paneId of snapshotIds) {
      const next = normalizeLeaseInfo(snapshotLeases[paneId]);
      const existing = state.leases.get(paneId) ?? null;
      if (leaseEquals(existing, next)) continue;
      if (next) state.leases.set(paneId, next);
      else state.leases.delete(paneId);
      changed = true;
    }

    const snapshotWarnings = snapshot.output_warnings || {};
    for (const paneId of snapshotIds) {
      const next = normalizeOutputWarning(snapshotWarnings[paneId]);
      const existing = state.outputWarnings.get(paneId) ?? null;
      if (outputWarningEquals(existing, next)) continue;
      if (next) state.outputWarnings.set(paneId, next);
      else state.outputWarnings.delete(paneId);
      changed = true;
    }

    const snapshotUsage = snapshot.agent_usage || {};
    for (const paneId of snapshotIds) {
      const next = normalizeUsage(snapshotUsage[paneId]);
      const existing = state.agentUsage.get(paneId) ?? null;
      if (usageEquals(existing, next)) continue;
      if (next) state.agentUsage.set(paneId, next);
      else state.agentUsage.delete(paneId);
      changed = true;
    }

    const snapshotQueues = snapshot.agent_queues || {};
    for (const paneId of snapshotIds) {
      const next = normalizeAgentQueue(snapshotQueues[paneId]);
      const dropped = dropQueuedBubbles(state.chats.get(paneId), next);
      if (!dropped && agentQueueEquals(state.agentQueues.get(paneId), next)) continue;
      if (next.length) state.agentQueues.set(paneId, next);
      else state.agentQueues.delete(paneId);
      changed = true;
    }

    const snapshotProjects = normalizeProjects(snapshot.projects);
    if (!projectsEqual(state.projects, snapshotProjects)) {
      state.projects = snapshotProjects;
      changed = true;
    }
    void syncProjectNotes({ force: !initial });

    const snapshotAgentSpecs = snapshot.agent_specs || {};
    for (const paneId of snapshotIds) {
      const pane = state.panes.get(paneId);
      const next =
        pane?.kind === "agent"
          ? snapshotAgentSpecs[paneId] || { backend: "claude" }
          : null;
      const existing = state.agentSpecs.get(paneId) ?? null;
      if (JSON.stringify(existing) === JSON.stringify(next)) continue;
      if (next) state.agentSpecs.set(paneId, next);
      else state.agentSpecs.delete(paneId);
      changed = true;
    }

    // Catch up both new and mounted chats. Legacy unsequenced events can
    // only be safely applied once, when a chat is first seeded.
    const snapshotAgentEvents = snapshot.agent_events || {};
    for (const paneId of snapshotIds) {
      if (state.panes.get(paneId)?.kind !== "agent") continue;
      const events = snapshotAgentEvents[paneId];
      const before = snapshot.agent_history_before?.[paneId];
      const mounted = state.chats.get(paneId);
      if (mounted) {
        if (reconcileAgentReplay(mounted, events, before)) changed = true;
      } else {
        const clipped = Number.isSafeInteger(before) && before >= 0;
        if (!clipped && (!Array.isArray(events) || events.length === 0)) continue;
        const chat = getOrCreateChat(paneId);
        replayAgentEvents(chat, events);
        if (clipped) chat.history ??= { before };
        changed = true;
      }
      if (snapshot.pane_states?.[paneId] === "ended") {
        const chat = state.chats.get(paneId);
        if (chat && clampAgentChatToPaneEnded(chat)) changed = true;
      }
    }

    for (const paneId of Array.from(state.panes.keys())) {
      if (!snapshotIds.has(paneId) && preRequestPaneIds.has(paneId)) {
        terminals.dispose(paneId);
        disposeChat(paneId);
        state.panes.delete(paneId);
        state.paneStates.delete(paneId);
        state.agentStates.delete(paneId);
        state.agentSpecs.delete(paneId);
        state.lastActivityMs.delete(paneId);
        // The same per-pane maps handlePaneClosed drops: a dead id must not
        // keep a badge, and a reused id must not inherit one (S10).
        state.leases.delete(paneId);
        state.outputWarnings.delete(paneId);
        state.agentUsage.delete(paneId);
        state.agentQueues.delete(paneId);
        changed = true;
      }
    }
    for (const paneId of Array.from(state.lastActivityMs.keys())) {
      if (!state.panes.has(paneId)) {
        state.lastActivityMs.delete(paneId);
        changed = true;
      }
    }
    for (const paneId of Array.from(state.terminalViews.keys())) {
      if (!state.panes.has(paneId)) terminals.dispose(paneId);
    }
    for (const paneId of Array.from(state.chats.keys())) {
      if (!state.panes.has(paneId)) disposeChat(paneId);
    }

    const mergedPanes = Array.from(state.panes.values());
    let nextActive = state.activePaneId;
    if (initial || !nextActive || !state.panes.has(nextActive)) {
      nextActive = snapshotIds.has(snapshot.active_pane_id)
        ? snapshot.active_pane_id
        : mergedPanes[0]?.id ?? null;
    }
    if (nextActive !== state.activePaneId) {
      state.activePaneId = nextActive;
      changed = true;
    }
    if (!initial && nextActive && nextActive !== snapshot.active_pane_id) {
      void syncActivePane(nextActive);
    }

    const nextCwd = snapshot.cwd || "workspace";
    if (nextCwd !== state.cwd) {
      state.cwd = nextCwd;
      changed = true;
    }

    if (!layoutMatchesPanes(state.layout, mergedPanes) || (initial && !state.booted)) {
      if (layoutMatchesPanes(snapshot.layout, mergedPanes)) {
        state.layout = snapshot.layout;
      } else if (!initial && isValidLayoutNode(state.layout)) {
        state.layout = reconcileLayout(
          state.layout,
          mergedPanes.map((pane) => pane.id),
          state.activePaneId,
        ).layout;
      } else {
        state.layout = defaultLayoutForPanes(mergedPanes, state.activePaneId);
      }
      changed = true;
    }

    return { changed, addedPaneIds };
  }

  async function ensurePaneTerminal(paneId) {
    if (!state.canManage) return;
    if (!paneId || !bridgeInvoke) return;
    try {
      await invokeWithTimeout("ensure_pane_terminal", { paneId });
      if (state.terminalEngineAvailable !== false) setBootStatus("native");
    } catch (error) {
      setBootStatus("terminal error");
      terminals.append(
        paneId,
        `[sgian] failed to start terminal: ${formatError(error)}\r\n`,
      );
    }
  }

  async function bootstrap() {
    setBootStatus(bridgeInvoke ? "native bridge found" : "browser preview");
    // xterm is required for shell rendering, but it is not required for the
    // native bridge, workspace snapshot, or agent chat. Keep booting when the
    // asset is unavailable so agent panes and diagnostics remain usable.
    const terminalAvailable = loadTerminal && landing === "overview" ? null : terminals.available();
    state.terminalEngineAvailable = terminalAvailable;
    if (terminalAvailable === false) setBootStatus("terminal engine unavailable");
    try {
      await wireBackendEvents();
    } catch (error) {
      terminals.append(
        state.activePaneId,
        `[sgian] terminal listener unavailable: ${formatError(error)}\n`,
      );
    }

    const preRequestPaneIds = new Set(state.panes.keys());
    const snapshot = await invokeWithTimeout(
      "bootstrap_workspace",
      {},
      BOOTSTRAP_TIMEOUT_MS,
    );
    applyWorkspaceSnapshot(snapshot, preRequestPaneIds, { initial: true });
    for (const pane of snapshot.panes || []) {
      if (pane.kind === "agent") continue;
      const text = bridgeInvoke
        ? snapshot.scrollback?.[pane.id] || ""
        : `$ ${pane.title} attached\r\n$ browser preview only\r\n`;
      terminals.setText(pane.id, text);
    }
    state.ready = "true";
    state.bootStatus = terminalAvailable !== false
      ? bridgeInvoke
        ? "native"
        : "browser"
      : "terminal engine unavailable";
    state.booted = true;
    await loadAppearanceConfig();
    void loadClientHolder();
    void refreshWorkspaceTargets();
    if (landing === "overview" && !state.overviewOpen) openOverview();
    notify();
    void persistWorkspaceLayout();
    for (const pane of snapshot.panes || []) {
      if (pane.kind !== "agent") void ensurePaneTerminal(pane.id);
    }
    startPeriodicResync();
    void maybeRunUiSmoke();
  }

  async function maybeRunUiSmoke() {
    if (!bridgeInvoke) return;
    let enabled = false;
    try {
      enabled = await invokeWithTimeout("ui_smoke_enabled", {});
    } catch {
      return;
    }
    if (enabled !== true) return;
    try {
      const paneCountBeforeSplit = state.panes.size;
      await splitActive("row");
      if (state.panes.size <= paneCountBeforeSplit) {
        throw new Error("UI smoke split did not create a pane");
      }
      openSettingsModal();
      await new Promise((resolve) => window.setTimeout(resolve, 50));
      closeSettingsModal();
      if (state.activePaneId && state.panes.get(state.activePaneId)?.kind !== "agent") {
        await writeToPane(state.activePaneId, "echo sgian-ui-smoke\n");
      }
      // Second bootstrap exercises the reattach path against a live daemon.
      await invokeWithTimeout("bootstrap_workspace", {}, BOOTSTRAP_TIMEOUT_MS);
      await invokeWithTimeout("complete_ui_smoke", { ok: true, error: null });
    } catch (error) {
      try {
        await invokeWithTimeout("complete_ui_smoke", {
          ok: false,
          error: formatError(error),
        });
      } catch {
        // Process may already be exiting.
      }
    }
  }

  function showBootError(error) {
    const paneId = state.activePaneId || "pane-1";
    if (!state.panes.has(paneId)) {
      const pane = {
        id: paneId,
        title: "term-1",
        kind: "shell",
        created_at_ms: Date.now(),
      };
      state.panes = new Map([[pane.id, pane]]);
      state.paneStates = new Map([[pane.id, "ended"]]);
      state.activePaneId = pane.id;
      state.layout = leaf(pane.id);
    }
    state.cwd = `workspace unavailable — ${formatError(error)}`;
    state.targetError = formatError(error);
    state.ready = "error";
    state.bootStatus = "error";
    terminals.append(
      paneId,
      `\r\n[sgian] failed to load workspace: ${formatError(error)}\r\n`,
    );
    notify();
    void refreshWorkspaceTargets();
  }

  let targetSwitchSeq = 0;

  async function refreshWorkspaceTargets() {
    try {
      const payload = await invokeWithTimeout("list_saved_machines", {});
      if (stopped) return;
      const normalized = normalizeWorkspaceTargets(payload);
      if (normalized.localWorkspace) {
        state.localWorkspace = normalized.localWorkspace;
      } else if (!state.localWorkspace && !state.activeMachine && state.cwd !== "starting workspace") {
        state.localWorkspace = state.cwd;
      }
      if (!state.switchingTarget) {
        state.activeMachine = normalized.activeMachine;
        state.activeDestinationId = normalized.activeDestinationId;
      }
      state.credentialFromEnv = normalized.credentialFromEnv;
      state.savedMachines = normalized.machines;
      notify();
    } catch {
      // Older bridges or custom test harnesses without list_saved_machines remain functional.
    }
  }

  function resetWorkspaceViewForSwitch() {
    if (reconcileTimer) window.clearTimeout(reconcileTimer);
    reconcileTimer = null;
    if (leaseToastTimer) window.clearTimeout(leaseToastTimer);
    leaseToastTimer = null;
    for (const frame of chatRenderFrames.values()) window.cancelAnimationFrame(frame);
    chatRenderFrames.clear();
    terminals.disposeAll();
    state.panes = new Map();
    state.paneStates = new Map();
    state.agentStates = new Map();
    state.leases = new Map();
    state.leaseToast = null;
    state.leaseDialog = null;
    state.outputWarnings = new Map();
    state.agentUsage = new Map();
    state.agentQueues = new Map();
    state.projects = new Map();
    state.notes = new Map();
    state.agentSpecs = new Map();
    state.profiles = [];
    state.selectedProfile = null;
    state.activePaneId = null;
    state.layout = null;
    state.terminalBuffers = new Map();
    state.terminalSizes = new Map();
    state.terminalResizeSyncs = new Map();
    state.terminalViews = new Map();
    state.chats = new Map();
    state.chatViews = new Map();
    state.chatDrafts = new Map();
    state.lastActivityMs = new Map();
    state.search = createSearchState();
    state.zoom = createZoomState();
    state.renamingPaneId = null;
  }

  async function applySwitchedSnapshot(snapshot, activeMachineName) {
    resetWorkspaceViewForSwitch();
    state.activeMachine = activeMachineName;
    state.switchingTarget = null;
    state.targetError = null;
    if (!activeMachineName && snapshot?.cwd) {
      state.localWorkspace = snapshot.cwd;
    }
    applyWorkspaceSnapshot(snapshot, new Set(), { initial: true });
    for (const pane of snapshot.panes || []) {
      if (pane.kind === "agent") continue;
      const text = bridgeInvoke
        ? snapshot.scrollback?.[pane.id] || ""
        : `$ ${pane.title} attached\r\n$ browser preview only\r\n`;
      terminals.setText(pane.id, text);
    }
    state.ready = "true";
    state.bootStatus = state.terminalEngineAvailable
      ? bridgeInvoke
        ? "native"
        : "browser"
      : "terminal engine unavailable";
    state.booted = true;
    notify();
    await loadAppearanceConfig();
    void loadClientHolder();
    void refreshWorkspaceTargets();
    void persistWorkspaceLayout();
    for (const pane of snapshot.panes || []) {
      if (pane.kind !== "agent") void ensurePaneTerminal(pane.id);
    }
    notify();
  }

  function applySwitchedError(error, activeMachineName) {
    resetWorkspaceViewForSwitch();
    const pane = {
      id: "pane-1",
      title: "term-1",
      kind: "shell",
      created_at_ms: Date.now(),
    };
    state.panes = new Map([[pane.id, pane]]);
    state.paneStates = new Map([[pane.id, "ended"]]);
    state.activePaneId = pane.id;
    state.layout = leaf(pane.id);
    state.activeMachine = activeMachineName;
    state.switchingTarget = null;
    const formatted = formatError(error);
    state.targetError = formatted;
    state.cwd = activeMachineName
      ? `${activeMachineName} unavailable — ${formatted}`
      : `workspace unavailable — ${formatted}`;
    state.ready = "error";
    state.bootStatus = "error";
    terminals.setText(pane.id, `[sgian] failed to attach workspace: ${formatted}\r\n`);
    notify();
    void refreshWorkspaceTargets();
  }

  async function connectMachine(name, destinationId) {
    const trimmed = String(name || "").trim();
    if (!trimmed || !destinationId) return false;
    targetSwitchSeq += 1;
    const seq = targetSwitchSeq;
    state.switchingTarget = trimmed;
    state.targetError = null;
    state.bootStatus = "connecting";
    notify();
    try {
      const snapshot = await invokeWithTimeout(
        "connect_machine",
        { name: trimmed, destinationId },
        CONNECT_MACHINE_TIMEOUT_MS,
      );
      if (stopped || seq !== targetSwitchSeq) return false;
      state.activeDestinationId = destinationId;
      await applySwitchedSnapshot(snapshot, trimmed);
      return true;
    } catch (error) {
      if (stopped || seq !== targetSwitchSeq) return false;
      state.activeDestinationId = destinationId;
      applySwitchedError(error, trimmed);
      return false;
    }
  }

  async function connectLocalWorkspace(workspace = null) {
    targetSwitchSeq += 1;
    const seq = targetSwitchSeq;
    state.switchingTarget = "local";
    state.targetError = null;
    state.bootStatus = "connecting";
    notify();
    try {
      const args = workspace ? { workspace: String(workspace) } : {};
      const snapshot = await invokeWithTimeout(
        "connect_local_workspace",
        args,
        BOOTSTRAP_TIMEOUT_MS,
      );
      if (stopped || seq !== targetSwitchSeq) return false;
      state.activeDestinationId = null;
      await applySwitchedSnapshot(snapshot, null);
      return true;
    } catch (error) {
      if (stopped || seq !== targetSwitchSeq) return false;
      state.activeDestinationId = null;
      applySwitchedError(error, null);
      return false;
    }
  }

  async function retryTarget() {
    if (state.activeMachine) {
      const selected = state.savedMachines.find((machine) => machine.name === state.activeMachine);
      return connectMachine(state.activeMachine, state.activeDestinationId ?? selected?.destination_id);
    }
    return connectLocalWorkspace();
  }

  async function saveMachineClientToken(name, destinationId, rawToken) {
    const trimmedName = String(name || "").trim();
    if (!trimmedName || !destinationId) return false;
    const trimmedToken = typeof rawToken === "string" ? rawToken.trim() : "";
    try {
      await invokeWithTimeout("set_machine_client_token", {
        name: trimmedName,
        destinationId,
        token: trimmedToken || null,
      });
      state.machineTokenStatus = trimmedToken
        ? `Saved credential for ${trimmedName}.`
        : `Cleared credential for ${trimmedName}.`;
      await refreshWorkspaceTargets();
      if (
        state.activeMachine === trimmedName &&
        (!state.activeDestinationId || state.activeDestinationId === destinationId) &&
        state.savedMachines.some((machine) => machine.destination_id === destinationId)
      ) {
        await connectMachine(trimmedName, destinationId);
      } else {
        notify();
      }
      return true;
    } catch (error) {
      state.machineTokenStatus = `Failed to update credential: ${formatError(error)}`;
      notify();
      void refreshWorkspaceTargets();
      return false;
    }
  }

  function startPeriodicResync() {
    if (resyncTimer || !bridgeInvoke) return;
    resyncTimer = window.setInterval(() => void resyncWorkspace(), RESYNC_INTERVAL_MS);
  }

  function stopPeriodicResync() {
    if (!resyncTimer) return;
    window.clearInterval(resyncTimer);
    resyncTimer = null;
  }

  async function resyncWorkspace() {
    if (resyncInFlight || pendingLocalCreates > 0) return;
    if (
      state.switchingTarget ||
      state.targetError ||
      state.settingsModalOpen ||
      state.paletteOpen ||
      (state.overviewOpen && !served) ||
      state.review.open ||
      state.dragging ||
      state.renamingPaneId
    ) {
      return;
    }
    resyncInFlight = true;
    try {
      const target = targetSwitchSeq;
      const preRequestPaneIds = new Set(state.panes.keys());
      const snapshot = await invokeWithTimeout(
        "bootstrap_workspace",
        {},
        BOOTSTRAP_TIMEOUT_MS,
      );
      // A late snapshot cannot contribute events to a different machine
      // even when both workspaces use the same pane IDs.
      if (stopped || target !== targetSwitchSeq) return;
      const { changed, addedPaneIds } = applyWorkspaceSnapshot(
        snapshot,
        preRequestPaneIds,
        { initial: false },
      );
      for (const paneId of addedPaneIds) {
        if (paneIsAgent(paneId)) continue;
        terminals.setText(paneId, snapshot.scrollback?.[paneId] || "");
        void ensurePaneTerminal(paneId);
      }
      if (changed) notify();
    } catch (error) {
      console.warn("workspace resync failed", error);
    } finally {
      resyncInFlight = false;
    }
  }

  function schedulePaneReconcile() {
    if (reconcileTimer) return;
    reconcileTimer = window.setTimeout(() => {
      reconcileTimer = null;
      reconcilePaneLayout();
    }, 120);
  }

  function reconcilePaneLayout() {
    if (pendingLocalCreates > 0 || state.renamingPaneId) {
      schedulePaneReconcile();
      return;
    }
    const result = reconcileLayout(state.layout, state.panes.keys(), state.activePaneId);
    if (!result.changed) return;
    state.layout = result.layout;
    if (result.newActiveId) {
      state.activePaneId = result.newActiveId;
      void syncActivePane(state.activePaneId);
    }
    notify();
    void persistWorkspaceLayout();
  }

  async function createPane(title, profile = null, cwd = null) {
    pendingLocalCreates += 1;
    try {
      const profileName =
        typeof profile === "string"
          ? profile
          : profile && typeof profile === "object"
            ? profile.name
            : null;
      const pane = await invokeWithTimeout("create_pane", {
        title,
        profile: profileName || null,
        ...(cwd ? { cwd } : {}),
      });
      state.panes.set(pane.id, pane);
      setPaneRuntimeState(state, pane.id, "live");
      void ensurePaneTerminal(pane.id);
      return pane;
    } finally {
      pendingLocalCreates -= 1;
    }
  }

  async function createAgentPane(
    title = null,
    backend = state.newAgentBackend,
    model = state.newAgentModel,
    profile = null,
    cwd = null,
  ) {
    pendingLocalCreates += 1;
    try {
      const resolvedProfile = profile ?? resolveSelectedProfile();
      const { backend: effectiveBackend, model: effectiveModel } = agentOptionsFromProfile(
        resolvedProfile,
        backend,
        model,
      );
      const normalizedModel = effectiveModel ? String(effectiveModel).trim() || null : null;
      const pane = await invokeWithTimeout("create_agent_pane", {
        title,
        backend: effectiveBackend,
        model: normalizedModel,
        ...(cwd ? { cwd } : {}),
      });
      state.panes.set(pane.id, pane);
      state.agentSpecs.set(pane.id, {
        backend: effectiveBackend || "claude",
        ...(normalizedModel ? { model: normalizedModel } : {}),
      });
      setPaneRuntimeState(state, pane.id, "live");
      return pane;
    } finally {
      pendingLocalCreates -= 1;
    }
  }

  async function splitActive(direction, createFn) {
    if (!state.activePaneId) return;
    try {
      const priorActive = state.activePaneId;
      const resolvedCreateFn = createFn ?? resolveCreateFnForSelectedProfile();
      const pane = await resolvedCreateFn();
      if (!layoutLeafIds(state.layout).includes(pane.id)) {
        state.layout = replaceLeaf(
          state.layout,
          priorActive,
          split(direction, leaf(priorActive), leaf(pane.id)),
        );
      }
      state.activePaneId = pane.id;
      if (isZoomed(state.zoom)) syncZoomWithActive(state.zoom, "");
      notify();
      void persistWorkspaceLayout();
    } catch (error) {
      setBootStatus("split failed");
      console.warn("failed to split pane", error);
    }
  }

  function newAgentPane() {
    const profile = resolveSelectedProfile();
    const createFn = profileIsAgent(profile)
      ? () => createAgentPane(null, state.newAgentBackend, state.newAgentModel, profile)
      : profile
        ? () => createPane(null, profile)
        : () => createAgentPane(null, state.newAgentBackend, state.newAgentModel, null);
    return splitActive("row", createFn);
  }

  function newPaneWithProfile(profileName) {
    const profile = resolveProfile(profileName);
    if (!profile) return;
    const createFn = profileIsAgent(profile)
      ? () => createAgentPane(null, state.newAgentBackend, state.newAgentModel, profile)
      : () => createPane(null, profile);
    return splitActive("row", createFn);
  }

  function setSelectedProfile(name) {
    const normalized = String(name || "").trim() || null;
    if (normalized && !resolveProfile(normalized)) return;
    state.selectedProfile = normalized;
    notify();
  }

  function setNewAgentBackend(backend) {
    if (!["claude", "droid", "codex", "gemini", "antigravity"].includes(backend)) return;
    state.newAgentBackend = backend;
    notify();
  }

  function setNewAgentModel(model) {
    state.newAgentModel = String(model ?? "");
    notify();
  }

  async function closePane(paneId) {
    if (!paneId || !state.panes.has(paneId) || state.panes.size <= 1) return;
    try {
      await invokeWithTimeout("close_pane", { paneId });
    } catch (error) {
      setBootStatus("close failed");
      console.warn("failed to close pane", error);
      return;
    }
    handleZoomedPaneClosed(state.zoom, paneId);
    terminals.dispose(paneId);
    disposeChat(paneId);
    state.panes.delete(paneId);
    state.paneStates.delete(paneId);
    state.agentStates.delete(paneId);
    state.leases.delete(paneId);
    state.outputWarnings.delete(paneId);
    state.agentUsage.delete(paneId);
    state.agentQueues.delete(paneId);
    state.agentSpecs.delete(paneId);
    state.lastActivityMs.delete(paneId);
    state.layout = pruneLeaf(state.layout, paneId);
    if (state.activePaneId === paneId) {
      state.activePaneId = firstPaneId(state.layout);
      void syncActivePane(state.activePaneId);
    }
    notify();
    void persistWorkspaceLayout();
  }

  async function closeActive() {
    if (!state.activePaneId || state.panes.size <= 1) return;
    await closePane(state.activePaneId);
  }

  async function restartPane(paneId) {
    if (!paneId || !state.panes.has(paneId)) return;
    try {
      await invokeWithTimeout("restart_pane_terminal", { paneId });
      setPaneRuntimeState(state, paneId, "live");
      terminals.setText(paneId, "");
      state.bootStatus =
        state.terminalEngineAvailable === false ? "terminal engine unavailable" : "native";
      notify();
      queueMicrotask(() => terminals.focus(paneId));
    } catch (error) {
      setBootStatus("terminal error");
      terminals.append(
        paneId,
        `\r\n[sgian] failed to restart terminal: ${formatError(error)}\r\n`,
      );
    }
  }

  function beginRename(paneId) {
    if (!state.panes.has(paneId)) return;
    state.renamingPaneId = paneId;
    notify();
  }

  function cancelRename() {
    if (!state.renamingPaneId) return;
    state.renamingPaneId = null;
    notify();
  }

  async function commitRename(paneId, rawTitle) {
    const pane = state.panes.get(paneId);
    if (!pane) return;
    const title = String(rawTitle || "").trim();
    state.renamingPaneId = null;
    if (title && title !== pane.title) {
      try {
        const updated = await invokeWithTimeout("rename_pane", { paneId, title });
        if (updated) state.panes.set(updated.id, updated);
      } catch (error) {
        state.bootStatus = "rename failed";
        console.warn("failed to rename pane", error);
      }
    }
    notify();
  }

  function touchLastActivity(paneId) {
    if (!paneId || !state.panes.has(paneId)) return;
    state.lastActivityMs.set(paneId, Date.now());
  }

  // ----- Keyboard lease (docs/design/keyboard-lease-and-ledger.md) -----

  async function loadClientHolder() {
    try {
      const holder = await invokeWithTimeout("client_holder", {});
      if (typeof holder === "string" && holder) {
        state.holder = holder;
        notify();
      }
    } catch {
      // The badge falls back to the raw holder label; nothing else depends on it.
    }
  }

  function leaseToastText(message) {
    if (message.includes("read-only credential")) {
      return "Read-only: this credential cannot type (no write scope).";
    }
    const held = /held by ([^\s(]+)/.exec(message);
    if (held) return `Read-only: keyboard held by ${held[1]}. Ctrl/Cmd+Shift+T to take it.`;
    if (message.includes("unheld")) {
      return "Read-only: take the keyboard (Ctrl/Cmd+Shift+T) to type.";
    }
    return message;
  }

  function showLeaseToast(paneId, message) {
    state.leaseToast = { paneId, message: leaseToastText(message) };
    notify();
    if (leaseToastTimer) window.clearTimeout(leaseToastTimer);
    leaseToastTimer = window.setTimeout(() => {
      leaseToastTimer = null;
      state.leaseToast = null;
      notify();
    }, LEASE_TOAST_MS);
  }

  function applyLeaseInfo(paneId, info) {
    const next = normalizeLeaseInfo(info);
    if (next) state.leases.set(paneId, next);
    else state.leases.delete(paneId);
  }

  function leaseFor(paneId) {
    return state.leases.get(paneId) ?? null;
  }

  /**
   * Take the active (or given) pane's keyboard. Unheld or already ours: the
   * daemon answers immediately. Held by someone else: the daemon refuses
   * without --force, and the refusal opens the take dialog asking for a why.
   */
  async function takeLease(paneId = state.activePaneId, { force = false, why = null } = {}) {
    if (!paneId || !state.panes.has(paneId)) return;
    try {
      const info = await invokeWithTimeout("take_lease", { paneId, force, why });
      applyLeaseInfo(paneId, info);
      state.leaseDialog = null;
      notify();
      focusActiveSurface();
    } catch (error) {
      const message = formatError(error);
      if (!force && message.includes("--force")) {
        state.leaseDialog = {
          mode: "take",
          paneId,
          heldBy: leaseFor(paneId)?.holder ?? null,
          error: null,
        };
        notify();
        return;
      }
      if (state.leaseDialog) {
        state.leaseDialog = { ...state.leaseDialog, error: message };
        notify();
      } else {
        showLeaseToast(paneId, message);
      }
    }
  }

  async function releaseLease(paneId, note) {
    if (!paneId) return;
    try {
      const info = await invokeWithTimeout("release_lease", { paneId, note });
      applyLeaseInfo(paneId, info);
      state.leaseDialog = null;
      notify();
      focusActiveSurface();
    } catch (error) {
      state.leaseDialog = {
        ...(state.leaseDialog || { mode: "release", paneId }),
        error: formatError(error),
      };
      notify();
    }
  }

  function openReleaseDialog(paneId = state.activePaneId) {
    if (!paneId || !state.panes.has(paneId)) return;
    state.leaseDialog = { mode: "release", paneId, error: null };
    notify();
  }

  function closeLeaseDialog() {
    if (!state.leaseDialog) return;
    state.leaseDialog = null;
    notify();
    focusActiveSurface();
  }

  function attentionPaneIds() {
    return Array.from(state.agentStates)
      .filter(
        ([paneId, info]) =>
          info?.attention === "needs_input" && state.panes.has(paneId),
      )
      .map(([paneId]) => paneId);
  }

  function focusNextAttentionPane() {
    const ids = attentionPaneIds();
    if (ids.length === 0) return;
    const currentIndex = ids.indexOf(state.activePaneId);
    const next = ids[(currentIndex + 1) % ids.length] ?? ids[0];
    focusPane(next);
  }

  function focusPane(id) {
    if (!state.panes.has(id) || state.activePaneId === id) return;
    state.activePaneId = id;
    if (isZoomed(state.zoom)) syncZoomWithActive(state.zoom, id);
    notify();
    void syncActivePane(id);
  }

  /**
   * Focus a pane and show only it. The overview's Focus does this on a
   * narrow screen (the served page on a phone), where a split layout is
   * unreadable; the zoom toggle in the toolbar leaves it again.
   */
  function focusPaneZoomed(id) {
    if (!state.panes.has(id)) return;
    focusPane(id);
    if (!isZoomed(state.zoom)) toggleZoom(state.zoom, id);
    notify();
  }

  function focusPaneByIndex(index) {
    const target = resolveFocusIndex(Array.from(state.panes.keys()), index);
    if (target) focusPane(target);
  }

  function focusDirectional(direction, paneRects) {
    const target = resolveDirectionalFocus(paneRects, state.activePaneId, direction);
    if (target) focusPane(target);
  }

  function toggleScreenReaderMode() {
    const enabled = state.appearance.screenReader !== true;
    state.appearance = { ...state.appearance, screenReader: enabled };
    writeScreenReaderPreference(enabled);
    terminals.applyAppearance(state.appearance);
    notify();
    return enabled;
  }

  function toggleZoomActive() {
    if (!state.activePaneId) return;
    toggleZoom(state.zoom, state.activePaneId);
    notify();
  }

  function swapActiveWithPartner() {
    if (!state.layout || !state.activePaneId) return;
    const partner = swapPartner(layoutLeafIds(state.layout), state.activePaneId);
    if (!partner) return;
    state.layout = swapLeaves(state.layout, state.activePaneId, partner);
    notify();
    void persistWorkspaceLayout();
  }

  function setSplitRatio(node, rawRatio, { persist = true } = {}) {
    node.ratio = clampRatio(rawRatio);
    notify();
    if (persist) void persistWorkspaceLayout();
  }

  function setDragging(dragging) {
    state.dragging = dragging;
    state.drag = dragging ? { active: true } : null;
  }

  async function writeToPane(paneId, data) {
    if (!state.canInput) return;
    if (!paneId || !data) return;
    if (paneIsEnded(state, paneId)) {
      setBootStatus("session ended");
      return;
    }
    try {
      await invokeWithTimeout("write_to_pane", { paneId, data });
    } catch (error) {
      const message = formatError(error);
      if (message.includes("session ended")) {
        setPaneRuntimeState(state, paneId, "ended");
        notify();
      }
      // A lease refusal is a per-keystroke event: a toast, never a line in
      // the terminal (docs/design/keyboard-lease-and-ledger.md §6 M2).
      if (message.includes("pane keyboard is") || message.includes("read-only credential")) {
        showLeaseToast(paneId, message);
        return;
      }
      terminals.append(
        paneId,
        `\r\n[sgian] failed to write to terminal: ${message}\r\n`,
      );
    }
  }

  function openPalette() {
    state.paletteFocusRestore = document.activeElement;
    state.paletteOpen = true;
    notify();
    void refreshWorkspaceTargets();
  }

  function closePalette() {
    const restore = state.paletteFocusRestore;
    state.paletteFocusRestore = null;
    state.paletteOpen = false;
    notify();
    if (restore?.isConnected) restore.focus();
    else queueMicrotask(focusActiveSurface);
  }

  function openOverview() {
    state.overviewFocusRestore = document.activeElement;
    state.overviewOpen = true;
    notify();
    void refreshWorkspaceTargets();
  }

  async function loadPendingTerminal() {
    if (loadingTerminal || state.terminalEngineAvailable !== null || !loadTerminal) return;
    loadingTerminal = true;
    try {
      await loadTerminal();
    } catch (error) {
      console.error("[sgian] failed to initialize xterm", error);
    }
    if (stopped) return;
    state.terminalEngineAvailable = terminals.available();
    if (!state.terminalEngineAvailable) setBootStatus("terminal engine unavailable");
    notify();
    // Avoid taking focus back if the visitor navigated while assets loaded.
    const focused = document.activeElement;
    if (focused === document.body || focused?.matches(".pane[data-active=true]")) {
      queueMicrotask(focusActiveSurface);
    }
  }

  function closeOverview(focusSelected = false) {
    const restore = state.overviewFocusRestore;
    state.overviewFocusRestore = null;
    state.overviewOpen = false;
    notify();
    void loadPendingTerminal();
    if (focusSelected !== true && restore?.isConnected && restore !== document.body) restore.focus();
    else queueMicrotask(focusActiveSurface);
  }

  function openSettingsModal() {
    // Capture focus before the state change mounts/targets the dialog. Keeping
    // this in the controller avoids effect ordering races on close.
    state.settingsFocusRestore = document.activeElement;
    state.settingsModalOpen = true;
    state.settingsDirty = false;
    state.settingsLoadFailed = false;
    state.settingsLoaded = false;
    state.settingsTouched = new Set();
    state.settingsErrors = {};
    state.settingsError = "";
    state.machineTokenStatus = "";
    // Do not expose values from the previous open while the fresh full config
    // request is in flight; otherwise a fast submit can pair stale form data
    // with stale passthrough fields.
    state.settingsValues = populateFormFromConfig(null);
    state.settingsPassthroughConfig = {};
    notify();
    void refreshWorkspaceTargets();
    void loadAppearanceConfig().then(loadSettingsConfig);
  }

  function closeSettingsModal() {
    const restore = state.settingsFocusRestore;
    state.settingsFocusRestore = null;
    state.settingsModalOpen = false;
    state.settingsDirty = false;
    state.settingsErrors = {};
    state.settingsError = "";
    notify();
    if (restore?.isConnected) restore.focus();
    else queueMicrotask(focusActiveSurface);
  }

  async function loadSettingsConfig() {
    if (!bridgeInvoke) {
      state.settingsValues = populateFormFromConfig(null);
      state.settingsLoaded = true;
      notify();
      return;
    }
    try {
      const config = await invokeWithTimeout("get_config");
      if (state.settingsModalOpen) {
        // Keep what the person typed while the request was in flight and
        // fill everything else from the daemon, so an early edit cannot
        // leave the untouched fields (or the passthrough keys) empty.
        const loaded = populateFormFromConfig(config);
        const kept = {};
        for (const key of state.settingsTouched) {
          if (key in state.settingsValues) kept[key] = state.settingsValues[key];
        }
        state.settingsLoadFailed = false;
        state.settingsLoaded = true;
        state.settingsPassthroughConfig = settingsPassthroughConfig(config);
        state.settingsValues = { ...loaded, ...kept };
        if (!state.settingsDirty) {
          state.settingsErrors = {};
          state.settingsError = "";
        }
        notify();
      }
    } catch (error) {
      console.warn("failed to load config for settings modal", error);
      if (state.settingsModalOpen) {
        state.settingsLoadFailed = true;
        state.settingsError =
          `failed to load current settings — saving disabled: ${formatError(error)}`;
        notify();
      }
    }
  }

  function updateSetting(key, value) {
    state.settingsDirty = true;
    state.settingsTouched.add(key);
    state.settingsValues = { ...state.settingsValues, [key]: value };
    if (state.settingsErrors[key]) {
      state.settingsErrors = { ...state.settingsErrors };
      delete state.settingsErrors[key];
    }
    notify();
  }

  async function saveSettings(values = state.settingsValues) {
    if (state.settingsLoadFailed || !state.settingsLoaded) return false;
    const { valid, errors } = validateSettingsForm(values);
    if (!valid) {
      state.settingsErrors = errors;
      state.settingsError = Object.values(errors).join("; ");
      notify();
      return false;
    }
    const config = {
      ...state.settingsPassthroughConfig,
      ...serializeSettingsForm(values),
    };
    try {
      await invokeWithTimeout("write_config", { config });
      closeSettingsModal();
      return true;
    } catch (error) {
      state.settingsError = `Save failed: ${formatError(error)}`;
      notify();
      return false;
    }
  }

  function openSearchBar() {
    openSearch(state.search);
    notify();
  }

  function closeSearchBar() {
    const addon = activeSearchAddon(state);
    try {
      addon?.clearDecorations();
    } catch (error) {
      console.warn("failed to clear search decorations", error);
    }
    closeSearch(state.search);
    notify();
  }

  function updateSearchQuery(query) {
    state.search.query = query;
    notify();
  }

  function searchNext(query = state.search.query) {
    state.search.query = query;
    return findNext(state, query);
  }

  function searchPrevious(query = state.search.query) {
    state.search.query = query;
    return findPrevious(state, query);
  }

  async function installUpdate() {
    try {
      await invokeWithTimeout("install_update", {}, 300_000);
    } catch (error) {
      console.warn("failed to install update", error);
      setBootStatus("update failed");
    }
  }

  function dismissUpdate() {
    state.updateVersion = null;
    notify();
  }

  function handleConfigChanged(config) {
    if (!config) return;
    state.appearance = { ...mergeAppearance(config), screenReader: state.appearance.screenReader === true };
    terminals.applyAppearance(state.appearance);
    loadProfilesFromConfig(config);
    if (state.settingsModalOpen && state.settingsDirty) return;
    if (state.settingsModalOpen) void loadSettingsConfig();
    notify();
  }

  // Shared context notes: fetched per project, re-read when the daemon says
  // a file changed. The listing is bounded by the daemon; failures leave the
  // previous listing in place and are not surfaced (the board is a glance).
  async function refreshProjectNotes(name) {
    if (!state.projects.has(name)) return;
    let listing;
    try {
      listing = await invokeWithTimeout("project_notes", { name }, 10000);
    } catch {
      return;
    }
    if (!state.projects.has(name)) return;
    const next = normalizeProjectNotes(listing);
    if (projectNotesEqual(state.notes.get(name), next)) return;
    state.notes.set(name, next);
    notify();
  }

  function syncProjectNotes({ force = false } = {}) {
    let changed = false;
    for (const name of [...state.notes.keys()]) {
      if (!state.projects.has(name)) {
        state.notes.delete(name);
        changed = true;
      }
    }
    for (const name of state.projects.keys()) {
      if (force || !state.notes.has(name)) void refreshProjectNotes(name);
    }
    if (changed) notify();
  }

  function eventCallbacks() {
    return {
      appendTerminalOutput: terminals.append,
      render: notify,
      projectsChanged: syncProjectNotes,
      refreshProjectNotes: (name) => void refreshProjectNotes(name),
      renderTabs: notify,
      renderStatus: notify,
      schedulePaneReconcile,
      disposeTerminalView: terminals.dispose,
      syncActivePane,
      persistWorkspaceLayout,
      scheduleChatRender,
      disposeChatView: disposeChat,
      updatePaneTitle: notify,
    };
  }

  async function wireBackendEvents() {
    if (!bridgeListen || state.backendEventsReady) return;
    const callbacks = eventCallbacks();
    async function listen(name, handler) {
      const unlisten = await bridgeListen(name, handler);
      if (typeof unlisten === "function") unlisteners.push(unlisten);
    }
    if (served) {
      await listen("stream-reconnected", () => {
        if (state.booted) void resyncWorkspace();
      });
    }
    await listen("pty-output", (event) => {
      const payload = event.payload || {};
      const paneId = payload.pane_id || payload.paneId;
      touchLastActivity(paneId);
      handlePtyOutput(state, payload, callbacks);
    });
    await listen("pane-ended", (event) => {
      handlePaneEnded(state, event.payload || {}, callbacks);
    });
    await listen("pane-created", (event) => {
      handlePaneCreated(state, event.payload || {}, callbacks);
    });
    await listen("pane-closed", (event) => {
      handleZoomedPaneClosed(state.zoom, event.payload?.pane_id);
      handlePaneClosed(state, event.payload || {}, callbacks);
    });
    await listen("pane-renamed", (event) => {
      handlePaneRenamed(state, event.payload || {}, callbacks);
    });
    await listen("agent-state", (event) => {
      handleAgentState(state, event.payload || {}, callbacks);
    });
    await listen("lease-state", (event) => {
      handleLeaseState(state, event.payload || {}, callbacks);
    });
    await listen("output-warning", (event) => {
      handleOutputWarning(state, event.payload || {}, callbacks);
    });
    await listen("projects-changed", (event) => {
      handleProjectsChanged(state, event.payload || {}, callbacks);
    });
    await listen("project-notes-changed", (event) => {
      handleProjectNotesChanged(state, event.payload || {}, callbacks);
    });
    await listen("agent-usage", (event) => {
      handleAgentUsage(state, event.payload || {}, callbacks);
    });
    await listen("agent-queue", (event) => {
      handleAgentQueue(state, event.payload || {}, callbacks);
    });
    await listen("agent-event", (event) => {
      const payload = event.payload || {};
      const paneId = payload.pane_id || payload.paneId;
      touchLastActivity(paneId);
      handleAgentEvent(state, payload, callbacks);
    });
    await listen("config-changed", (event) => handleConfigChanged(event.payload || {}));
    await listen("update-available", (event) => {
      const version = event.payload?.version;
      if (typeof version === "string" && version) {
        state.updateVersion = version;
        notify();
      }
    });
    state.backendEventsReady = true;
  }

  function collectPaneRects(root = document) {
    const rects = [];
    for (const pane of root.querySelectorAll(".pane[data-pane-id]")) {
      const rect = pane.getBoundingClientRect();
      if (rect.width === 0 || rect.height === 0) continue;
      rects.push({
        id: pane.dataset.paneId,
        rect: { left: rect.left, top: rect.top, right: rect.right, bottom: rect.bottom },
      });
    }
    return rects;
  }

  /** Open a pane started in `cwd` beside the active one; rejects on failure. */
  async function startPaneIn(cwd, kind, title) {
    let failure = null;
    await splitActive("row", async () => {
      try {
        return kind === "agent"
          ? await createAgentPane(title, state.newAgentBackend, state.newAgentModel, null, cwd)
          : await createPane(title, null, cwd);
      } catch (error) {
        failure = error;
        throw error;
      }
    });
    if (failure) throw failure;
  }

  /**
   * Put review comments in front of a pane's agent. A chat agent gets them
   * as a message, or in its draft while a turn is running; a terminal gets
   * them pasted at its prompt, unsent, for the person to read and submit.
   */
  function deliverToPane(paneId, text) {
    if (!state.panes.has(paneId)) throw new Error("That pane has closed.");
    if (paneIsAgent(paneId)) {
      if (getOrCreateChat(paneId).busy) {
        const draft = state.chatDrafts.get(paneId) || "";
        setChatDraft(paneId, draft ? `${draft}\n\n${text}` : text);
        return "drafted";
      }
      sendAgentMessage(paneId, text);
      return "sent";
    }
    const terminal = state.terminalViews.get(paneId)?.terminal;
    if (!terminal) throw new Error("That pane's terminal is not open here.");
    // Without bracketed paste, every line would reach the program as its
    // own Enter: a shell would run each one.
    if (!terminal.modes?.bracketedPasteMode) {
      throw new Error(
        "That pane is not at a prompt that takes a multi-line paste. Send to an agent pane instead.",
      );
    }
    terminal.paste(text);
    return "pasted";
  }

  const review = createReviewController({
    state,
    invoke: invokeWithTimeout,
    notify,
    startPaneIn,
    focusActiveSurface,
    deliver: deliverToPane,
    focusPane,
  });

  function handleGlobalKey(event) {
    if (state.paletteOpen || state.overviewOpen || state.review.open || state.leaseDialog) {
      // A review comment being written takes Escape to cancel itself.
      if (event.key === "Escape" && state.review.open && event.target?.closest?.(".review-comment-editor")) {
        return;
      }
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        if (state.paletteOpen) closePalette();
        else if (state.overviewOpen) closeOverview();
        else if (state.review.open) review.close();
        else closeLeaseDialog();
      }
      return;
    }
    if (state.settingsModalOpen) return;
    const active = document.activeElement;
    if (
      active &&
      ["INPUT", "TEXTAREA", "SELECT"].includes(active.tagName) &&
      !active.closest(".terminal")
    ) {
      if (!active.closest(".chat-composer") || !resolveKeyAction(event)) return;
    }
    const action = resolveKeyAction(event);
    if (!action) return;
    // Ctrl/Cmd+K is kill-line in most shells; only mod+Shift+P opens the palette
    // while a terminal (or its helper textarea) has focus.
    if (
      action.type === "command-palette" &&
      event.key.toLowerCase() === "k" &&
      !event.shiftKey &&
      active?.closest?.(".terminal")
    ) {
      return;
    }
    if (!state.canManage && ["split", "close", "rename", "new-agent"].includes(action.type)) return;
    if (!state.canInput && ["lease-take", "lease-release", "paste"].includes(action.type)) return;
    if (action.type === "copy" && !activeHasSelection(state)) return;
    event.preventDefault();
    event.stopPropagation();
    switch (action.type) {
      case "split":
        void splitActive(action.direction);
        break;
      case "close":
        void closeActive();
        break;
      case "rename":
        beginRename(state.activePaneId);
        break;
      case "lease-take":
        void takeLease(state.activePaneId);
        break;
      case "lease-release":
        openReleaseDialog(state.activePaneId);
        break;
      case "focus-index":
        focusPaneByIndex(action.index);
        break;
      case "focus-directional":
        focusDirectional(action.direction, collectPaneRects());
        break;
      case "search-open":
        openSearchBar();
        break;
      case "zoom-toggle":
        toggleZoomActive();
        break;
      case "swap":
        swapActiveWithPartner();
        break;
      case "new-agent":
        void newAgentPane();
        break;
      case "command-palette":
        openPalette();
        break;
      case "copy":
        void copySelection(state);
        break;
      case "paste":
        void pasteClipboard(state);
        break;
    }
  }

  function focusActiveSurface() {
    if (
      state.settingsModalOpen ||
      state.paletteOpen ||
      state.overviewOpen ||
      state.review.open ||
      state.renamingPaneId
    ) {
      return;
    }
    const chatView = state.chatViews.get(state.activePaneId);
    if (chatView?.root?.isConnected) {
      if (!chatView.root.contains(document.activeElement)) {
        const target = chatView.textarea && !chatView.textarea.disabled ? chatView.textarea : chatView.root;
        target.focus({ preventScroll: true });
      }
      return;
    }
    if (terminals.focus(state.activePaneId)) return;
    document
      .querySelector(`.pane[data-pane-id="${CSS.escape(state.activePaneId || "")}"]`)
      ?.focus({ preventScroll: true });
  }

  function handleGlobalError(error) {
    if (state.booted) {
      setBootStatus("error");
      console.error("[sgian] runtime error", error);
    } else {
      showBootError(error);
    }
  }

  function start() {
    if (started) return;
    started = true;
    stopped = false;
    void bootstrap().catch(showBootError);
  }

  function stop() {
    if (stopped) return;
    stopped = true;
    stopPeriodicResync();
    if (reconcileTimer) window.clearTimeout(reconcileTimer);
    reconcileTimer = null;
    if (leaseToastTimer) window.clearTimeout(leaseToastTimer);
    leaseToastTimer = null;
    for (const unlisten of unlisteners.splice(0)) unlisten();
    // A served page's EventSource is closed with the controller (S14).
    try {
      nativeClose?.();
    } catch {
      // A bridge that is already gone is fine.
    }
    for (const frame of chatRenderFrames.values()) window.cancelAnimationFrame(frame);
    chatRenderFrames.clear();
    terminals.disposeAll();
    subscribers.clear();
  }

  return {
    state,
    subscribe,
    getSnapshot,
    start,
    stop,
    notify,
    terminals,
    splitActive,
    newAgentPane,
    newPaneWithProfile,
    setSelectedProfile,
    setNewAgentBackend,
    setNewAgentModel,
    closeActive,
    closePane,
    restartPane,
    beginRename,
    cancelRename,
    commitRename,
    focusPane,
    focusPaneByIndex,
    focusDirectional,
    toggleZoomActive,
    swapActiveWithPartner,
    setSplitRatio,
    setDragging,
    sendAgentMessage,
    removeQueuedPrompt,
    loadEarlierMessages,
    showLiveChat,
    interruptAgent,
    sendAgentApproval,
    registerChatView,
    setChatDraft,
    openSettingsModal,
    closeSettingsModal,
    openPalette,
    closePalette,
    openOverview,
    focusPaneZoomed,
    closeOverview,
    review,
    focusNextAttentionPane,
    takeLease,
    toggleScreenReaderMode,
    releaseLease,
    openReleaseDialog,
    closeLeaseDialog,
    leaseFor,
    updateSetting,
    saveSettings,
    loadSettingsConfig,
    openSearchBar,
    closeSearchBar,
    updateSearchQuery,
    searchNext,
    searchPrevious,
    installUpdate,
    dismissUpdate,
    refreshWorkspaceTargets,
    connectMachine,
    connectLocalWorkspace,
    retryTarget,
    saveMachineClientToken,
    handleGlobalKey,
    focusActiveSurface,
    handleGlobalError,
    persistWorkspaceLayout,
    applyWorkspaceSnapshot,
    resyncWorkspace,
    startPeriodicResync,
    stopPeriodicResync,
    syncTerminalSize: terminals.syncSize,
    capBufferedOutput,
    paneRuntimeState: (paneId) => paneRuntimeState(state, paneId),
    isZoomed: () => isZoomed(state.zoom),
  };
}
