import React from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { ReviewPanel } from "../ui/src/review-panel.jsx";
import {
  createReviewController,
  createReviewState,
  parsePatch,
  patchesByPath,
  removalCost,
} from "../ui/src/review.js";

afterEach(cleanup);

const PATCH = [
  "diff --git a/src/a.js b/src/a.js",
  "index 1111111..2222222 100644",
  "--- a/src/a.js",
  "+++ b/src/a.js",
  "@@ -1,3 +1,3 @@ function a() {",
  " keep",
  "--- x",
  "+++ y",
  " end",
  "\\ No newline at end of file",
  "diff --git a/old name.txt b/new name.txt",
  "similarity index 100%",
  "rename from old name.txt",
  "rename to new name.txt",
  "diff --git a/logo.png b/logo.png",
  "index 3333333..4444444 100644",
  "Binary files a/logo.png and b/logo.png differ",
  "",
].join("\n");

describe("parsePatch", () => {
  it("numbers lines and keeps content that looks like headers", () => {
    const [file] = parsePatch(PATCH);
    expect(file.path).toBe("src/a.js");
    expect(file.lines).toEqual([
      { type: "hunk", oldLine: null, newLine: null, text: "@@ -1,3 +1,3 @@ function a() {" },
      { type: "context", oldLine: 1, newLine: 1, text: "keep" },
      { type: "del", oldLine: 2, newLine: null, text: "-- x" },
      { type: "add", oldLine: null, newLine: 2, text: "++ y" },
      { type: "context", oldLine: 3, newLine: 3, text: "end" },
      { type: "meta", oldLine: null, newLine: null, text: "\\ No newline at end of file" },
    ]);
  });

  it("finds renamed, binary and deleted files by path", () => {
    const files = parsePatch(
      `${PATCH}diff --git a/gone.txt b/gone.txt\ndeleted file mode 100644\n--- a/gone.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-bye\n`,
    );
    expect(files.map((file) => file.path)).toEqual(["src/a.js", "new name.txt", "logo.png", "gone.txt"]);
    expect(files[3].lines.at(-1)).toMatchObject({ type: "del", text: "bye" });
    expect(parsePatch("")).toEqual([]);
  });

  it("drops the incomplete last file of a cut patch", () => {
    expect([...patchesByPath({ patch: PATCH, truncated: false }).keys()]).toHaveLength(3);
    expect([...patchesByPath({ patch: PATCH, truncated: true }).keys()]).toEqual(["src/a.js", "new name.txt"]);
  });
});

const WORKSPACE = { name: null, path: "/repo", branch: "main", main: true, managed: false, dirty: false, panes: [] };
const FIX = {
  name: "fix",
  path: "/wt/fix",
  branch: "fix",
  main: false,
  managed: true,
  dirty: true,
  panes: ["pane-a"],
};

function harness({ worktrees = [WORKSPACE, FIX], overrides = {}, activePaneId = "pane-b" } = {}) {
  const state = { review: createReviewState(), activePaneId };
  const subscribers = new Set();
  const replies = {
    worktree_list: () => ({ worktrees }),
    checkpoint_list: () => ({
      checkpoints: [{ id: 1, commit: "c1", label: "pane-a before: go", created_at_ms: 1000 }],
    }),
    git_diff: () => ({
      root: "/repo",
      branch: "main",
      files: [
        { path: "src/a.js", status: "modified", additions: 1, deletions: 1, binary: false },
        { path: "new name.txt", old_path: "old name.txt", status: "renamed", additions: 0, deletions: 0, binary: false },
      ],
      additions: 1,
      deletions: 1,
      patch: PATCH,
      truncated: false,
    }),
    checkpoint_restore: () => ({ undo: { id: 2 }, removed: [] }),
    worktree_remove: () => ({ name: "fix", branch: "fix" }),
    worktree_create: (args) => ({ name: args.name, path: `/wt/${args.name}`, branch: args.name, skipped: [] }),
    ...overrides,
  };
  const invoke = vi.fn(async (command, args) => replies[command](args));
  const startPaneIn = vi.fn(async () => {});
  const focusActiveSurface = vi.fn();
  const review = createReviewController({
    state,
    invoke,
    notify: () => subscribers.forEach((fn) => fn()),
    startPaneIn,
    focusActiveSurface,
  });
  function Host() {
    const [, bump] = React.useReducer((n) => n + 1, 0);
    React.useEffect(() => {
      subscribers.add(bump);
      return () => subscribers.delete(bump);
    }, []);
    return state.review.open ? <ReviewPanel state={state} controller={{ review }} /> : null;
  }
  const calls = (command) => invoke.mock.calls.filter(([name]) => name === command).map(([, args]) => args);
  return { state, review, invoke, startPaneIn, calls, Host };
}

describe("review controller", () => {
  it("opens on the active pane's worktree, or the workspace", async () => {
    const inWorktree = harness({ activePaneId: "pane-a" });
    await inWorktree.review.open();
    expect(inWorktree.state.review.target).toBe("fix");
    expect(inWorktree.calls("git_diff")).toEqual([{ worktree: "fix", scope: "uncommitted" }]);

    const elsewhere = harness();
    await elsewhere.review.open();
    expect(elsewhere.state.review.target).toBeNull();
    expect(elsewhere.calls("git_diff")).toEqual([{ scope: "uncommitted" }]);
    expect(elsewhere.state.review.selectedPath).toBe("src/a.js");
  });

  it("ignores an answer for a worktree that is no longer selected", async () => {
    let releaseSlow;
    const slow = new Promise((resolve) => {
      releaseSlow = resolve;
    });
    const test = harness({
      overrides: {
        git_diff: async (args) => {
          if (args.worktree) return { branch: "fix", files: [], patch: "", truncated: false };
          await slow;
          return { branch: "main", files: [], patch: "", truncated: false };
        },
      },
    });
    const opening = test.review.open();
    await vi.waitFor(() => expect(test.calls("git_diff")).toHaveLength(1));
    await test.review.setTarget("fix");
    releaseSlow();
    await opening;
    expect(test.state.review.diff.branch).toBe("fix");
    expect(test.state.review.loading).toBe(false);
  });

  it("forces a removal only for the cost that was confirmed", async () => {
    expect(removalCost(FIX)).toBe("discards its uncommitted changes and closes 1 pane");
    expect(removalCost({ ...FIX, dirty: false, panes: [] })).toBe("");

    const test = harness();
    await test.review.open();
    await test.review.removeWorktree(FIX);
    expect(test.calls("worktree_remove")).toEqual([{ name: "fix", force: true, deleteBranch: true }]);

    // Confirmed while clean; an agent has written to it since.
    const stale = harness();
    await stale.review.open();
    expect(await stale.review.removeWorktree({ ...FIX, dirty: false })).toBe(false);
    expect(stale.calls("worktree_remove")).toEqual([]);
    expect(stale.state.review.error).toContain("changed since this list was read");

    const clean = { ...FIX, dirty: false, panes: [] };
    const unforced = harness({ worktrees: [WORKSPACE, clean] });
    await unforced.review.open();
    await unforced.review.removeWorktree(clean);
    expect(unforced.calls("worktree_remove")[0].force).toBe(false);
  });

  it("starts a pane in a new worktree and closes the panel, or says why not", async () => {
    const test = harness();
    await test.review.open();
    await test.review.createWorktree({ name: " login ", start: "agent" });
    expect(test.calls("worktree_create")).toEqual([{ name: "login" }]);
    expect(test.startPaneIn).toHaveBeenCalledWith("/wt/login", "agent", "login");
    expect(test.state.review.open).toBe(false);

    const refused = harness({
      overrides: {
        worktree_create: () => {
          throw new Error("read-only view");
        },
      },
    });
    await refused.review.open();
    expect(await refused.review.createWorktree({ name: "x", start: "agent" })).toBe(false);
    expect(refused.state.review).toMatchObject({ open: true, busy: null, error: "read-only view" });
    expect(refused.startPaneIn).not.toHaveBeenCalled();
  });

  it("fetches a file on its own when the patch was cut before it", async () => {
    const test = harness({
      overrides: {
        git_diff: (args) => ({
          files: [
            { path: "src/a.js", status: "modified", additions: 1, deletions: 1, binary: false },
            { path: "logo.png", status: "modified", additions: null, deletions: null, binary: true },
          ],
          patch: args.path ? "diff --git a/logo.png b/logo.png\nBinary files differ\n" : PATCH,
          truncated: !args.path,
        }),
      },
    });
    await test.review.open();
    expect(test.calls("git_diff")).toHaveLength(1);
    await test.review.selectFile("logo.png");
    expect(test.calls("git_diff")[1]).toEqual({ scope: "uncommitted", path: "logo.png" });
    expect(test.state.review.patches.get("logo.png")).toMatchObject([{ type: "meta" }]);
  });

  it("shows why a workspace cannot be reviewed", async () => {
    const test = harness({
      overrides: {
        worktree_list: () => {
          throw new Error("/tmp is not in a git working tree");
        },
      },
    });
    await test.review.open();
    expect(test.state.review).toMatchObject({ loading: false, error: "/tmp is not in a git working tree" });
  });
});

describe("ReviewPanel", () => {
  async function openPanel(options) {
    const test = harness(options);
    const user = userEvent.setup();
    const view = render(<test.Host />);
    await React.act(() => test.review.open());
    return { ...test, user, view };
  }

  it("shows the selected file's changes", async () => {
    const { user } = await openPanel();
    const region = screen.getByRole("region", { name: "Changes to src/a.js" });
    expect(region.textContent).toContain("--- x");
    await user.click(screen.getByRole("button", { name: /new name\.txt/ }));
    expect(screen.getByRole("heading", { name: "old name.txt → new name.txt" })).toBeTruthy();
  });

  it("draws a long file in full only when asked, one file at a time", async () => {
    const long = (name) =>
      `diff --git a/${name} b/${name}\n--- /dev/null\n+++ b/${name}\n@@ -0,0 +1,2500 @@\n${"+x\n".repeat(2500)}`;
    const { user } = await openPanel({
      overrides: {
        git_diff: () => ({
          files: ["one.txt", "two.txt"].map((path) => ({ path, status: "added", additions: 2500, deletions: 0 })),
          patch: long("one.txt") + long("two.txt"),
          truncated: false,
        }),
      },
    });
    const rows = () => document.querySelectorAll(".review-diff tr").length;
    expect(rows()).toBe(2000);
    await user.click(screen.getByRole("button", { name: "Show all 2501 lines" }));
    expect(rows()).toBe(2501);
    await user.click(screen.getByRole("button", { name: /two\.txt/ }));
    expect(rows()).toBe(2000);
  });

  it("restores a checkpoint only after a second click, with Cancel focused", async () => {
    const { user, calls } = await openPanel();
    await user.click(screen.getByRole("button", { name: "Restore checkpoint 1" }));
    expect(calls("checkpoint_restore")).toEqual([]);
    expect(document.activeElement.textContent).toBe("Cancel");
    await user.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.queryByText(/Put every file back/)).toBeNull();

    await user.click(screen.getByRole("button", { name: "Restore checkpoint 1" }));
    await user.click(screen.getByRole("button", { name: "Restore" }));
    expect(calls("checkpoint_restore")).toEqual([{ id: "1" }]);
    expect(screen.getByRole("status").textContent).toContain("restore checkpoint 2");
    // The confirmation that held focus is gone; the keyboard stays inside.
    expect(screen.getByRole("dialog").contains(document.activeElement)).toBe(true);
  });

  it("says what removing a worktree costs, and compares against a checkpoint", async () => {
    const { user, calls } = await openPanel();
    const worktrees = screen.getByRole("region", { name: "Worktrees" });
    await user.click(within(worktrees).getByRole("button", { name: /^fix/ }));
    await user.click(screen.getByRole("button", { name: "Remove…" }));
    expect(screen.getByText(/discards its uncommitted changes and closes 1 pane/)).toBeTruthy();

    await user.click(screen.getByRole("button", { name: /pane-a before: go/ }));
    expect(calls("git_diff").at(-1)).toEqual({ worktree: "fix", fromCheckpoint: "1" });
    expect(screen.getByRole("combobox", { name: "Changes to show" }).selectedOptions[0].textContent).toBe(
      "Since checkpoint 1",
    );
  });
});
