// review.js — state and logic for the review panel: the workspace's git
// worktrees, the changes in one of them, and its checkpoints
// (docs/design/worktrees-diff-checkpoints.md). Rendering is review-panel.jsx.

const REVIEW_TIMEOUT_MS = 60_000;

export const REVIEW_SCOPES = [
  { value: "uncommitted", label: "Uncommitted changes" },
  { value: "staged", label: "Staged" },
  { value: "unstaged", label: "Unstaged" },
  { value: "branch", label: "Whole branch, since its base" },
];

const CHECKPOINT_SCOPE = "checkpoint:";

/** The scope value meaning "everything since checkpoint `id`". */
export function checkpointScope(id) {
  return `${CHECKPOINT_SCOPE}${id}`;
}

export function createReviewState() {
  return {
    open: false,
    focusRestore: null,
    // null until the first listing lands.
    worktrees: null,
    // A managed worktree's name, or null for the workspace's own checkout.
    target: null,
    scope: "uncommitted",
    diff: null,
    // Parsed patch per file path.
    patches: new Map(),
    selectedPath: null,
    checkpoints: [],
    loading: false,
    // The action in flight ("create", "remove", ...); one runs at a time.
    busy: null,
    error: "",
    notice: "",
    // A destructive action waiting for its second click:
    // { kind: "remove" | "restore", id }.
    confirm: null,
  };
}

/**
 * Split a git patch into one entry per file. Hunk line counts decide what is
 * content: a removed line reading "-- x" prints as "--- x", which would
 * otherwise pass for a header.
 *
 * @returns {Array<{ path: string|null, lines: Array<{ type: "hunk"|"add"|"del"|"context"|"meta", oldLine: number|null, newLine: number|null, text: string }> }>}
 */
export function parsePatch(patch) {
  const files = [];
  let file = null;
  let oldLine = 0;
  let newLine = 0;
  let oldLeft = 0;
  let newLeft = 0;
  const lines = String(patch || "").split("\n");
  if (lines.at(-1) === "") lines.pop();
  for (const line of lines) {
    if (file && (oldLeft > 0 || newLeft > 0)) {
      const text = line.slice(1);
      if (line.startsWith("+")) {
        file.lines.push({ type: "add", oldLine: null, newLine, text });
        newLine += 1;
        newLeft -= 1;
        continue;
      }
      if (line.startsWith("-")) {
        file.lines.push({ type: "del", oldLine, newLine: null, text });
        oldLine += 1;
        oldLeft -= 1;
        continue;
      }
      if (!line.startsWith("\\")) {
        file.lines.push({ type: "context", oldLine, newLine, text });
        oldLine += 1;
        newLine += 1;
        oldLeft -= 1;
        newLeft -= 1;
        continue;
      }
    }
    if (line.startsWith("diff --")) {
      file = { path: null, lines: [] };
      files.push(file);
      const same = /^diff --git a\/(.+) b\/\1$/.exec(line);
      if (same) file.path = same[1];
      continue;
    }
    if (!file) continue;
    const hunk = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/.exec(line);
    if (hunk) {
      oldLine = Number(hunk[1]);
      oldLeft = hunk[2] === undefined ? 1 : Number(hunk[2]);
      newLine = Number(hunk[3]);
      newLeft = hunk[4] === undefined ? 1 : Number(hunk[4]);
      file.lines.push({ type: "hunk", oldLine: null, newLine: null, text: line });
    } else if (line.startsWith("+++ b/")) {
      // git ends a name containing spaces with a tab here.
      file.path = line.slice(6).replace(/\t$/, "");
    } else if (line.startsWith("rename to ")) {
      file.path = line.slice(10);
    } else if (
      line.startsWith("\\") ||
      /^(old mode|new mode|similarity index|rename from|Binary files|new file mode|deleted file mode)/.test(line)
    ) {
      file.lines.push({ type: "meta", oldLine: null, newLine: null, text: line });
    }
  }
  return files;
}

/** The changed paths' patches, keyed by path. */
export function patchesByPath(diff) {
  const parsed = parsePatch(diff?.patch);
  // The last file of a patch cut at its size limit is incomplete; leave it
  // out so selecting it fetches it on its own.
  if (diff?.truncated) parsed.pop();
  return new Map(parsed.filter((file) => file.path).map((file) => [file.path, file.lines]));
}

/** What removing a worktree would destroy, in words; "" when nothing. */
export function removalCost(worktree) {
  const costs = [];
  if (worktree?.dirty) costs.push("discards its uncommitted changes");
  const panes = worktree?.panes?.length ?? 0;
  if (panes > 0) costs.push(`closes ${panes} pane${panes === 1 ? "" : "s"}`);
  return costs.join(" and ");
}

function messageOf(error) {
  return error instanceof Error ? error.message : String(error || "unknown error");
}

/**
 * @param {object} deps
 * @param {object} deps.state The app state; this owns `state.review`.
 * @param {(command: string, args: object, timeoutMs: number) => Promise<any>} deps.invoke
 * @param {() => void} deps.notify
 * @param {(cwd: string, kind: "shell"|"agent", title: string) => Promise<void>} deps.startPaneIn
 * @param {() => void} deps.focusActiveSurface
 */
export function createReviewController({ state, invoke, notify, startPaneIn, focusActiveSurface }) {
  const review = state.review;
  // Bumped whenever what is being looked at changes, so an answer for the
  // previous worktree or scope cannot land on the current one.
  let generation = 0;

  const call = (command, args = {}) => invoke(command, args, REVIEW_TIMEOUT_MS);
  const targetArgs = () => (review.target ? { worktree: review.target } : {});

  function diffArgs() {
    return review.scope.startsWith(CHECKPOINT_SCOPE)
      ? { ...targetArgs(), fromCheckpoint: review.scope.slice(CHECKPOINT_SCOPE.length) }
      : { ...targetArgs(), scope: review.scope };
  }

  async function loadWorktrees() {
    const listed = await call("worktree_list");
    review.worktrees = Array.isArray(listed?.worktrees) ? listed.worktrees : [];
    if (review.target && !review.worktrees.some((entry) => entry.managed && entry.name === review.target)) {
      review.target = null;
      review.scope = "uncommitted";
    }
  }

  async function loadChanges(current) {
    const [listed, diff] = await Promise.all([
      call("checkpoint_list", targetArgs()),
      call("git_diff", diffArgs()),
    ]);
    if (current !== generation) return;
    review.checkpoints = Array.isArray(listed?.checkpoints) ? listed.checkpoints : [];
    review.diff = diff;
    review.patches = patchesByPath(diff);
    const files = diff?.files ?? [];
    if (!files.some((file) => file.path === review.selectedPath)) {
      review.selectedPath = files[0]?.path ?? null;
    }
    if (review.selectedPath) void loadPatch(review.selectedPath);
  }

  /** Reload the listing and the changes; `keepMessage` leaves an action's result showing. */
  async function refresh({ keepMessage = false, chooseTarget = false } = {}) {
    generation += 1;
    const current = generation;
    review.loading = true;
    review.confirm = null;
    if (!keepMessage) {
      review.error = "";
      review.notice = "";
    }
    notify();
    try {
      await loadWorktrees();
      if (current !== generation) return;
      if (chooseTarget) {
        // Start where the active pane is working.
        const own = review.worktrees.find(
          (entry) => entry.managed && entry.panes?.includes(state.activePaneId),
        );
        review.target = own?.name ?? null;
      }
      await loadChanges(current);
    } catch (error) {
      if (current !== generation) return;
      review.error = messageOf(error);
      review.diff = null;
      review.patches = new Map();
      review.checkpoints = [];
    } finally {
      if (current === generation) {
        review.loading = false;
        notify();
      }
    }
  }

  /** Fetch one file's patch when the combined patch was cut before it. */
  async function loadPatch(path) {
    if (!review.diff?.truncated || review.patches.has(path)) return;
    const current = generation;
    try {
      const diff = await call("git_diff", { ...diffArgs(), path });
      if (current !== generation) return;
      const lines = parsePatch(diff?.patch).flatMap((file) => file.lines);
      if (diff?.truncated) {
        lines.push({
          type: "meta",
          oldLine: null,
          newLine: null,
          text: "The rest of this file's changes are too large to show.",
        });
      }
      review.patches.set(path, lines);
    } catch (error) {
      if (current !== generation) return;
      review.error = messageOf(error);
    }
    notify();
  }

  function open() {
    if (review.open) return Promise.resolve();
    review.focusRestore = document.activeElement;
    review.open = true;
    review.scope = "uncommitted";
    review.selectedPath = null;
    review.worktrees = null;
    review.diff = null;
    review.checkpoints = [];
    return refresh({ chooseTarget: true });
  }

  function close() {
    generation += 1;
    const restore = review.focusRestore;
    review.focusRestore = null;
    review.open = false;
    review.confirm = null;
    review.loading = false;
    notify();
    if (restore?.isConnected) restore.focus();
    else queueMicrotask(focusActiveSurface);
  }

  function setTarget(name) {
    if (review.busy || review.target === name) return Promise.resolve();
    review.target = name;
    // Checkpoint numbers belong to one worktree.
    if (review.scope.startsWith(CHECKPOINT_SCOPE)) review.scope = "uncommitted";
    review.diff = null;
    review.checkpoints = [];
    review.selectedPath = null;
    return refresh();
  }

  function setScope(scope) {
    if (review.scope === scope) return Promise.resolve();
    review.scope = scope;
    review.diff = null;
    return refresh();
  }

  function selectFile(path) {
    review.selectedPath = path;
    notify();
    return loadPatch(path);
  }

  function askConfirm(kind, id) {
    review.confirm = { kind, id };
    notify();
  }

  function cancelConfirm() {
    review.confirm = null;
    notify();
  }

  /** Run one action, then reload. Resolves true when it succeeded. */
  async function act(name, action) {
    if (review.busy) return false;
    review.busy = name;
    review.confirm = null;
    review.error = "";
    review.notice = "";
    notify();
    let succeeded = false;
    try {
      review.notice = (await action()) || "";
      succeeded = true;
    } catch (error) {
      review.error = messageOf(error);
    }
    review.busy = null;
    if (review.open) await refresh({ keepMessage: true });
    else notify();
    return succeeded;
  }

  /** Create a worktree, and with `start` open a pane in it and close the panel. */
  function createWorktree({ name, base = "", start = null }) {
    return act("create", async () => {
      const created = await call("worktree_create", {
        name: name.trim(),
        ...(base.trim() ? { base: base.trim() } : {}),
      });
      review.target = created.name;
      review.scope = "uncommitted";
      if (start) {
        await startPaneIn(created.path, start, created.name);
        close();
        return "";
      }
      const skipped = created.skipped?.length ?? 0;
      return (
        `Created ${created.name} on branch ${created.branch}.` +
        (skipped ? ` ${skipped} file${skipped === 1 ? "" : "s"} in .worktreeinclude could not be copied.` : "")
      );
    });
  }

  function startPane(worktree, kind) {
    return act("start", async () => {
      await startPaneIn(worktree.path, kind, worktree.name);
      close();
      return "";
    });
  }

  function removeWorktree(worktree) {
    return act("remove", async () => {
      // `force` covers closing panes and discarding changes alike, and an
      // agent may have been working since the list was read. Only go ahead
      // with what the confirmation named.
      const cost = removalCost(worktree);
      const listed = await call("worktree_list");
      const now = listed?.worktrees?.find((entry) => entry.managed && entry.name === worktree.name);
      if (now && removalCost(now) !== cost) {
        throw new Error(
          `${worktree.name} changed since this list was read, so it was not removed. Check it and try again.`,
        );
      }
      const removed = await call("worktree_remove", {
        name: worktree.name,
        force: cost !== "",
        deleteBranch: true,
      });
      return (
        `Removed ${worktree.name}.` +
        (removed?.branch_kept ? ` Its branch ${removed.branch} was kept: ${removed.branch_kept}` : "")
      );
    });
  }

  function createCheckpoint() {
    return act("checkpoint", async () => {
      const created = await call("checkpoint_create", { ...targetArgs(), label: "from the review panel" });
      return created?.unchanged
        ? `Nothing has changed since checkpoint ${created.id}.`
        : `Saved checkpoint ${created.id}.`;
    });
  }

  function restoreCheckpoint(id) {
    return act("restore", async () => {
      const restored = await call("checkpoint_restore", { ...targetArgs(), id: String(id) });
      review.scope = "uncommitted";
      return `Restored checkpoint ${id}. To undo this, restore checkpoint ${restored.undo.id}.`;
    });
  }

  return {
    open,
    close,
    refresh,
    setTarget,
    setScope,
    selectFile,
    askConfirm,
    cancelConfirm,
    createWorktree,
    startPane,
    removeWorktree,
    createCheckpoint,
    restoreCheckpoint,
  };
}
