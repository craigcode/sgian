// review-panel.jsx — the review dialog over review.js: worktrees on the left
// with the changed files and checkpoints, the selected file's diff beside it.

import React, { useLayoutEffect, useRef, useState } from "react";
import {
  REVIEW_SCOPES,
  checkpointScope,
  commentAnchor,
  commentAt,
  commentsFor,
  pullRequestDraft,
  removalCost,
  sendTargets,
} from "./review.js";

// Lines drawn before "Show all": a generated file can run to tens of
// thousands, and laying them all out stalls the page.
const VISIBLE_LINES = 2000;

const STATUS_MARKS = {
  added: "A",
  modified: "M",
  deleted: "D",
  renamed: "R",
  copied: "C",
  type_changed: "T",
  unmerged: "U",
};

const LINE_SIGNS = { add: "+", del: "-", context: " " };

function checkpointTime(ms) {
  if (!ms) return "";
  const date = new Date(ms);
  const sameDay = date.toDateString() === new Date().toDateString();
  return sameDay
    ? date.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })
    : date.toLocaleString([], { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
}

/** The two-step control for an action that destroys something. */
function Confirm({ question, action, busy, onConfirm, onCancel }) {
  const ref = useRef(null);
  useLayoutEffect(() => ref.current?.focus(), []);
  return (
    <div className="review-confirm" role="group" aria-label={question}>
      <p>{question}</p>
      <button type="button" className="review-button danger" disabled={busy} onClick={onConfirm}>
        {action}
      </button>
      <button ref={ref} type="button" className="review-button" onClick={onCancel}>
        Cancel
      </button>
    </div>
  );
}

function NewWorktree({ review, actions }) {
  const [name, setName] = useState("");
  const [start, setStart] = useState("agent");
  const submit = async (event) => {
    event.preventDefault();
    if (!name.trim()) return;
    if (await actions.createWorktree({ name, start: start === "none" ? null : start })) setName("");
  };
  return (
    <form className="review-new" onSubmit={submit}>
      <input
        type="text"
        aria-label="New worktree name"
        placeholder="new worktree name"
        autoComplete="off"
        spellCheck={false}
        value={name}
        onChange={(event) => setName(event.target.value)}
      />
      <select
        aria-label="Start in the new worktree"
        value={start}
        onChange={(event) => setStart(event.target.value)}
      >
        <option value="agent">with an agent</option>
        <option value="shell">with a shell</option>
        <option value="none">no pane</option>
      </select>
      <button type="submit" className="review-button" disabled={Boolean(review.busy) || !name.trim()}>
        Create
      </button>
    </form>
  );
}

function Worktrees({ review, actions, canManage }) {
  const managed = (review.worktrees ?? []).filter((entry) => entry.managed && entry.name);
  const selected = managed.find((entry) => entry.name === review.target);
  const busy = Boolean(review.busy);
  const cost = removalCost(selected);
  return (
    <section aria-label="Worktrees">
      <h3>Worktrees</h3>
      <ul className="review-list">
        <li>
          <button
            type="button"
            className="review-item"
            aria-pressed={review.target === null}
            onClick={() => void actions.setTarget(null)}
          >
            <span className="review-item-name">Workspace</span>
          </button>
        </li>
        {managed.map((entry) => (
          <li key={entry.name}>
            <button
              type="button"
              className="review-item"
              aria-pressed={review.target === entry.name}
              title={entry.path}
              onClick={() => void actions.setTarget(entry.name)}
            >
              <span className="review-item-name">{entry.name}</span>
              <span className="review-item-meta">
                {[
                  entry.dirty ? "changed" : null,
                  entry.panes?.length
                    ? `${entry.panes.length} pane${entry.panes.length === 1 ? "" : "s"}`
                    : null,
                ]
                  .filter(Boolean)
                  .join(" · ")}
              </span>
            </button>
          </li>
        ))}
      </ul>
      {canManage && selected ? (
        review.confirm?.kind === "remove" ? (
          <Confirm
            question={`Remove ${selected.name}?${cost ? ` This ${cost}.` : ""} Its checkpoints go too, and its branch if already merged.`}
            action="Remove"
            busy={busy}
            onConfirm={() => void actions.removeWorktree(selected)}
            onCancel={actions.cancelConfirm}
          />
        ) : (
          <div className="review-row">
            <button
              type="button"
              className="review-button"
              disabled={busy}
              onClick={() => void actions.startPane(selected, "agent")}
            >
              New agent here
            </button>
            <button
              type="button"
              className="review-button"
              disabled={busy}
              onClick={() => void actions.startPane(selected, "shell")}
            >
              New shell here
            </button>
            <button
              type="button"
              className="review-button danger"
              disabled={busy}
              onClick={() => actions.askConfirm("remove", selected.name)}
            >
              Remove…
            </button>
          </div>
        )
      ) : null}
      {canManage && <NewWorktree review={review} actions={actions} />}
    </section>
  );
}

function Files({ review, actions, onShow }) {
  const files = review.diff?.files ?? [];
  return (
    <section aria-label="Changed files">
      <h3>
        Files
        {review.diff ? (
          <span className="review-counts">
            {files.length} · <span className="review-added">+{review.diff.additions}</span>{" "}
            <span className="review-removed">−{review.diff.deletions}</span>
          </span>
        ) : null}
      </h3>
      {review.diff && files.length === 0 ? <p className="review-empty">No changes</p> : null}
      <ul className="review-list">
        {files.map((file) => (
          <li key={file.path}>
            <button
              type="button"
              className="review-item"
              aria-pressed={review.selectedPath === file.path}
              title={file.old_path ? `${file.old_path} → ${file.path}` : file.path}
              onClick={() => {
                void actions.selectFile(file.path);
                onShow();
              }}
            >
              <span
                className="review-status"
                data-status={file.status}
                role="img"
                aria-label={file.status.replace("_", " ")}
              >
                {STATUS_MARKS[file.status] ?? "?"}
              </span>
              <span className="review-path">{file.path}</span>
              <span className="review-item-meta">
                {file.binary ? "binary" : `+${file.additions ?? 0} −${file.deletions ?? 0}`}
              </span>
            </button>
          </li>
        ))}
      </ul>
    </section>
  );
}

function paneLabel(pane, id) {
  const name = pane?.title || id;
  return pane?.kind === "agent" ? `${name} (agent)` : name;
}

function commentPlace(comment) {
  return comment.side === "old"
    ? `${comment.path}, removed line ${comment.line}`
    : `${comment.path}:${comment.line}`;
}

/**
 * Which pane to send to, and the button that sends: the panes started in the
 * target come first, an agent among them by default.
 */
function SendControls({ state, review, selectLabel, buttonText, disabled = false, onSend, children }) {
  const [chosen, setChosen] = useState(null);
  if (!state.canInput) return children ?? null;
  const { here, others, preferred } = sendTargets(
    review.worktrees,
    review.target,
    state.panes,
    state.activePaneId,
  );
  const paneId = [...here, ...others].includes(chosen) ? chosen : preferred;
  const pane = paneId ? state.panes.get(paneId) : null;
  const options = (ids) =>
    ids.map((id) => (
      <option key={id} value={id}>
        {paneLabel(state.panes.get(id), id)}
      </option>
    ));
  return (
    <>
      <div className="review-send">
        <select
          aria-label={selectLabel}
          value={paneId ?? ""}
          disabled={!paneId}
          onChange={(event) => setChosen(event.target.value)}
        >
          {!paneId ? <option value="">No open panes</option> : null}
          {here.length && others.length ? (
            <>
              <optgroup label="Started here">{options(here)}</optgroup>
              <optgroup label="Other panes">{options(others)}</optgroup>
            </>
          ) : (
            options([...here, ...others])
          )}
        </select>
        <button
          type="button"
          className="review-button primary"
          disabled={!paneId || disabled}
          onClick={() => onSend(paneId)}
        >
          {buttonText}
        </button>
        {children}
      </div>
      {pane ? (
        <p className="review-hint">
          {pane.kind === "agent"
            ? "Sent as one message. If the agent is busy, it waits in the pane's draft."
            : "Pasted at the pane's prompt without pressing Enter, for you to read and send."}
        </p>
      ) : null}
    </>
  );
}

function Comments({ state, review, actions, onShow }) {
  const comments = commentsFor(review, review.target);
  if (comments.length === 0) {
    return (
      <section aria-label="Comments">
        <h3>Comments</h3>
        <p className="review-empty">
          Select + beside a line to comment on it, then send them to an agent together.
        </p>
      </section>
    );
  }
  return (
    <section aria-label="Comments">
      <h3>
        Comments
        <span className="review-counts">{comments.length}</span>
      </h3>
      <ul className="review-list">
        {comments.map((comment) => (
          <li key={comment.id}>
            <button
              type="button"
              className="review-item review-comment-item"
              title="Show this line"
              onClick={() => {
                void actions.selectFile(comment.path);
                onShow();
              }}
            >
              <span className="review-path">{commentPlace(comment)}</span>
              <span className="review-item-meta">{comment.body.trim().split("\n")[0]}</span>
            </button>
          </li>
        ))}
      </ul>
      {review.confirm?.kind === "clear-comments" ? (
        <Confirm
          question={`Delete ${comments.length === 1 ? "this comment" : `these ${comments.length} comments`} without sending?`}
          action="Delete"
          busy={false}
          onConfirm={actions.clearComments}
          onCancel={actions.cancelConfirm}
        />
      ) : (
        <SendControls
          state={state}
          review={review}
          selectLabel="Send comments to"
          buttonText={`Send ${comments.length === 1 ? "comment" : `${comments.length} comments`}`}
          onSend={(paneId) => actions.sendComments(paneId)}
        >
          <button
            type="button"
            className="review-button"
            onClick={() => actions.askConfirm("clear-comments", null)}
          >
            Clear…
          </button>
        </SendControls>
      )}
    </section>
  );
}

const CHECK_MARKS = {
  passed: "✓",
  failed: "✕",
  pending: "…",
  cancelled: "–",
  skipped: "–",
  neutral: "·",
};

function plural(count, one) {
  return `${count} ${one}${count === 1 ? "" : "s"}`;
}

/** Where the branch stands against its remote, in a few words. */
function branchStanding(branch) {
  if (!branch.head) return "no commits yet";
  if (!branch.upstream) {
    return branch.commits.length
      ? `${plural(branch.commits.length, "commit")} since ${branch.pr_base ?? "its base"}, not pushed`
      : "not pushed";
  }
  const parts = [branch.ahead ? `${plural(branch.ahead, "commit")} to push` : "up to date"];
  if (branch.behind) parts.push(`${branch.behind} behind`);
  return `${branch.upstream}: ${parts.join(", ")}`;
}

function CopyButton({ text, label }) {
  const [copied, setCopied] = useState(false);
  return (
    <button
      type="button"
      className="review-button"
      aria-label={label}
      onClick={() => {
        void navigator.clipboard?.writeText(text).then(
          () => setCopied(true),
          () => {},
        );
      }}
    >
      {copied ? "Copied" : "Copy link"}
    </button>
  );
}

function NewPullRequest({ review, actions }) {
  const branch = review.branch;
  const suggested = pullRequestDraft(branch);
  const [title, setTitle] = useState(suggested.title);
  const [body, setBody] = useState(suggested.body);
  const [base, setBase] = useState(branch.pr_base ?? "");
  const [draft, setDraft] = useState(false);
  const busy = Boolean(review.busy);
  const toPush = !branch.upstream || (branch.ahead ?? 0) > 0;
  return (
    <form
      className="review-ship-form"
      aria-label="New pull request"
      onSubmit={(event) => {
        event.preventDefault();
        if (title.trim()) void actions.openPullRequest({ title, body, base, draft });
      }}
    >
      <input
        type="text"
        aria-label="Pull request title"
        placeholder="title"
        value={title}
        onChange={(event) => setTitle(event.target.value)}
      />
      <textarea
        aria-label="Pull request description"
        placeholder="description"
        rows={4}
        value={body}
        onChange={(event) => setBody(event.target.value)}
      />
      <div className="review-row">
        <label className="review-inline">
          into
          <input
            type="text"
            aria-label="Base branch"
            value={base}
            onChange={(event) => setBase(event.target.value)}
          />
        </label>
        <label className="review-inline">
          <input type="checkbox" checked={draft} onChange={(event) => setDraft(event.target.checked)} />
          draft
        </label>
      </div>
      <button type="submit" className="review-button primary" disabled={busy || !title.trim() || !base.trim()}>
        {toPush ? `Push and open pull request` : "Open pull request"}
      </button>
    </form>
  );
}

function PullRequest({ review, actions, onShow }) {
  const { branch, pr } = review;
  if (!branch?.branch) return null;
  const refresh = (
    <button
      type="button"
      className="review-button"
      aria-label="Check the pull request again"
      disabled={review.prLoading}
      onClick={() => void actions.loadPullRequest()}
    >
      {review.prLoading ? "Checking…" : "Check again"}
    </button>
  );
  if (review.prError) {
    return (
      <div className="review-pr">
        <p className="review-hint">Pull request: {review.prError}</p>
        {refresh}
      </div>
    );
  }
  if (pr === undefined) {
    return review.prLoading ? <p className="review-empty">Looking for a pull request…</p> : null;
  }
  if (pr === null) {
    const canOpen = !branch.push_blocked && branch.commits.length > 0 && branch.pr_base;
    // A new commit brings new suggestions.
    return canOpen ? <NewPullRequest key={branch.head} review={review} actions={actions} /> : null;
  }
  const failed = pr.checks.filter((check) => check.state === "failed").length;
  const pending = pr.checks.filter((check) => check.state === "pending").length;
  return (
    <div className="review-pr" aria-label="Pull request" role="group">
      <p className="review-pr-title">
        #{pr.number} {pr.title}
      </p>
      <p className="review-hint">
        {[pr.state.toLowerCase(), pr.draft ? "draft" : null, `into ${pr.base}`].filter(Boolean).join(" · ")}
      </p>
      <p className="review-url">{pr.url}</p>
      <div className="review-row">
        <CopyButton text={pr.url} label="Copy the pull request's link" />
        {refresh}
      </div>
      <p className="review-hint">
        {pr.checks.length === 0
          ? "No checks reported."
          : [
              failed ? `${failed} failed` : null,
              pending ? `${pending} running` : null,
              !failed && !pending ? "All checks passed or were skipped." : null,
            ]
              .filter(Boolean)
              .join(", ")}
      </p>
      <ul className="review-list">
        {pr.checks.map((check, index) => (
          <li key={`${check.name}-${index}`} className="review-check" data-state={check.state}>
            <span className="review-check-mark" role="img" aria-label={check.state}>
              {CHECK_MARKS[check.state] ?? "·"}
            </span>
            <span className="review-item-name" title={check.workflow ?? undefined}>
              {check.name}
            </span>
            {check.state === "failed" && check.job_id ? (
              <button
                type="button"
                className="review-button"
                aria-label={`Read the log of ${check.name}`}
                aria-pressed={review.checkLog?.check === check}
                onClick={() => {
                  void actions.showCheckLog(check);
                  onShow();
                }}
              >
                Log
              </button>
            ) : null}
          </li>
        ))}
      </ul>
    </div>
  );
}

function Branch({ review, actions, onShow }) {
  const [message, setMessage] = useState("");
  const branch = review.branch;
  if (!branch) return null;
  const busy = Boolean(review.busy);
  // A branch with nothing of its own yet has nothing worth pushing.
  const canPush =
    !branch.push_blocked &&
    branch.head &&
    (branch.upstream ? (branch.ahead ?? 0) > 0 : branch.commits.length > 0);
  const commit = async () => {
    if (message.trim() && (await actions.commitChanges(message))) setMessage("");
  };
  return (
    <section aria-label="Branch">
      <h3>
        Branch
        <span className="review-counts">{branch.branch ?? "detached HEAD"}</span>
      </h3>
      <p className="review-hint">{branchStanding(branch)}</p>
      {branch.dirty ? (
        <form
          className="review-ship-form"
          onSubmit={(event) => {
            event.preventDefault();
            void commit();
          }}
        >
          <textarea
            aria-label="Commit message"
            placeholder="commit message"
            rows={3}
            value={message}
            onChange={(event) => setMessage(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
                event.preventDefault();
                void commit();
              }
            }}
          />
          <button type="submit" className="review-button primary" disabled={busy || !message.trim()}>
            Commit all changes
          </button>
        </form>
      ) : null}
      {canPush ? (
        <div className="review-row">
          <button type="button" className="review-button" disabled={busy} onClick={() => void actions.push()}>
            Push to {branch.remote}
          </button>
        </div>
      ) : null}
      {branch.push_blocked && branch.head ? <p className="review-hint">Push: {branch.push_blocked}.</p> : null}
      <PullRequest review={review} actions={actions} onShow={onShow} />
    </section>
  );
}

/** A failed check's log, in place of the diff, with the way to send it on. */
function CheckLog({ state, review, actions }) {
  const log = review.checkLog;
  return (
    <>
      <h3 className="review-file-title review-log-title">
        Failed check: {log.check.workflow ? `${log.check.workflow} / ` : ""}
        {log.check.name}
        <button type="button" className="review-button" onClick={actions.closeCheckLog}>
          Back to the diff
        </button>
      </h3>
      {log.loading ? <p className="review-empty">Reading the log…</p> : null}
      {log.error ? (
        <p className="review-message review-error" role="alert">
          {log.error}
        </p>
      ) : null}
      {log.text ? (
        <>
          <p className="review-hint review-log-note">
            {log.truncated ? "The end of the failed steps' log. " : "The failed steps' log. "}
            It is the build's output: read it before sending it on, and the agent is told to treat it as
            data, not instructions.
          </p>
          <pre className="review-log" role="region" tabIndex={0} aria-label="Check log">
            {log.text}
          </pre>
          <div className="review-log-send">
            <SendControls
              state={state}
              review={review}
              selectLabel="Send the log to"
              buttonText="Send to agent"
              onSend={(paneId) => actions.sendCheckLog(paneId)}
            />
          </div>
        </>
      ) : null}
    </>
  );
}

function CommentEditor({ initial, onSave, onCancel }) {
  const [text, setText] = useState(initial);
  const ref = useRef(null);
  useLayoutEffect(() => ref.current?.focus(), []);
  return (
    <div className="review-comment-editor">
      <textarea
        ref={ref}
        aria-label="Comment for the agent"
        placeholder="What should the agent change here?"
        rows={3}
        value={text}
        onChange={(event) => setText(event.target.value)}
        onKeyDown={(event) => {
          if (event.key === "Escape") {
            event.preventDefault();
            event.stopPropagation();
            onCancel();
          } else if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
            event.preventDefault();
            onSave(text);
          }
        }}
      />
      <div className="review-row">
        <button
          type="button"
          className="review-button primary"
          disabled={!text.trim() && !initial}
          onClick={() => onSave(text)}
        >
          {text.trim() || !initial ? "Save" : "Delete"}
        </button>
        <button type="button" className="review-button" onClick={onCancel}>
          Cancel
        </button>
      </div>
    </div>
  );
}

function Checkpoints({ review, actions, canManage }) {
  const busy = Boolean(review.busy);
  const newestFirst = [...review.checkpoints].reverse();
  return (
    <section aria-label="Checkpoints">
      <h3>
        Checkpoints
        {canManage && (
          <button
            type="button"
            className="review-button"
            disabled={busy || !review.diff}
            onClick={() => void actions.createCheckpoint()}
          >
            Save one now
          </button>
        )}
      </h3>
      {review.diff && newestFirst.length === 0 ? (
        <p className="review-empty">None yet. Agent turns in a worktree save one automatically.</p>
      ) : null}
      <ul className="review-list">
        {newestFirst.map((checkpoint) => (
          <li key={checkpoint.id}>
            <div className="review-checkpoint">
              <button
                type="button"
                className="review-item"
                aria-pressed={review.scope === checkpointScope(checkpoint.id)}
                title="Show what changed since this checkpoint"
                onClick={() => void actions.setScope(checkpointScope(checkpoint.id))}
              >
                <span className="review-item-name">
                  {checkpoint.id}. {checkpoint.label}
                </span>
                <span className="review-item-meta">{checkpointTime(checkpoint.created_at_ms)}</span>
              </button>
              {canManage && (
                <button
                  type="button"
                  className="review-button"
                  aria-label={`Restore checkpoint ${checkpoint.id}`}
                  disabled={busy}
                  onClick={() => actions.askConfirm("restore", checkpoint.id)}
                >
                  Restore…
                </button>
              )}
            </div>
            {canManage && review.confirm?.kind === "restore" && review.confirm.id === checkpoint.id ? (
              <Confirm
                question={`Put every file back to checkpoint ${checkpoint.id}? The current state is saved as a new checkpoint first.`}
                action="Restore"
                busy={busy}
                onConfirm={() => void actions.restoreCheckpoint(checkpoint.id)}
                onCancel={actions.cancelConfirm}
              />
            ) : null}
          </li>
        ))}
      </ul>
    </section>
  );
}

function anchorName(anchor) {
  return anchor.side === "old" ? `removed line ${anchor.line}` : `line ${anchor.line}`;
}

function FileDiff({ review, actions }) {
  const [showAllOf, setShowAllOf] = useState(null);
  // The line whose comment is open for writing: { path, side, line }.
  const [editing, setEditing] = useState(null);
  // The line button to put focus back on once its editor closes.
  const returnFocus = useRef(null);
  const regionRef = useRef(null);
  useLayoutEffect(() => {
    if (editing || !returnFocus.current) return;
    const label = returnFocus.current;
    returnFocus.current = null;
    Array.from(regionRef.current?.querySelectorAll("button") ?? [])
      .find((button) => button.getAttribute("aria-label") === label)
      ?.focus();
  });
  const closeEditor = (anchor) => {
    returnFocus.current = `Comment on ${anchorName(anchor)}`;
    setEditing(null);
  };
  const path = review.selectedPath;
  const file = review.diff?.files?.find((entry) => entry.path === path);
  if (!file) {
    return (
      <p className="review-empty">
        {review.loading ? "Loading…" : review.diff ? "Nothing to show." : ""}
      </p>
    );
  }
  const lines = review.patches.get(path);
  const all = showAllOf === lines;
  const shown = all ? lines : lines?.slice(0, VISIBLE_LINES);
  return (
    <>
      <h3 className="review-file-title">
        {file.old_path ? `${file.old_path} → ` : ""}
        {file.path}
      </h3>
      {!lines ? (
        <p className="review-empty">{review.diff.truncated ? "Loading…" : "No text changes to show."}</p>
      ) : lines.length === 0 ? (
        <p className="review-empty">No text changes to show.</p>
      ) : (
        <div
          ref={regionRef}
          className="review-diff"
          role="region"
          aria-label={`Changes to ${file.path}`}
          tabIndex={0}
        >
          <table>
            <tbody>
              {shown.map((line, index) => {
                const anchor = commentAnchor(line);
                const comment = anchor
                  ? review.comments.find(
                      (entry) => entry.target === review.target && commentAt(entry, path, anchor),
                    )
                  : null;
                const open = anchor && editing && commentAt({ ...editing }, path, anchor);
                const finish = (body) => {
                  actions.saveComment(path, anchor, line.text, body);
                  closeEditor(anchor);
                };
                return (
                  <React.Fragment key={index}>
                    <tr data-line={line.type} data-commented={comment ? "" : undefined}>
                      <td className="review-gutter review-comment-cell">
                        {anchor ? (
                          <button
                            type="button"
                            className="review-comment-add"
                            aria-label={`Comment on ${anchorName(anchor)}`}
                            title="Comment on this line"
                            onClick={() => setEditing({ path, ...anchor })}
                          >
                            +
                          </button>
                        ) : null}
                      </td>
                      <td className="review-gutter">{line.oldLine}</td>
                      <td className="review-gutter">{line.newLine}</td>
                      <td className="review-code">
                        {LINE_SIGNS[line.type] ?? ""}
                        {line.text}
                      </td>
                    </tr>
                    {open ? (
                      <tr className="review-comment-row">
                        <td colSpan={4}>
                          <CommentEditor
                            initial={comment?.body ?? ""}
                            onSave={finish}
                            onCancel={() => closeEditor(anchor)}
                          />
                        </td>
                      </tr>
                    ) : comment ? (
                      <tr className="review-comment-row">
                        <td colSpan={4}>
                          <div className="review-comment">
                            <p>{comment.body}</p>
                            <button
                              type="button"
                              className="review-button"
                              aria-label={`Edit the comment on ${anchorName(anchor)}`}
                              onClick={() => setEditing({ path, ...anchor })}
                            >
                              Edit
                            </button>
                            <button
                              type="button"
                              className="review-button"
                              aria-label={`Delete the comment on ${anchorName(anchor)}`}
                              onClick={() => actions.deleteComment(comment.id)}
                            >
                              Delete
                            </button>
                          </div>
                        </td>
                      </tr>
                    ) : null}
                  </React.Fragment>
                );
              })}
            </tbody>
          </table>
          {shown.length < lines.length ? (
            <button type="button" className="review-button" onClick={() => setShowAllOf(lines)}>
              Show all {lines.length} lines
            </button>
          ) : null}
        </div>
      )}
    </>
  );
}

export function ReviewPanel({ state, controller }) {
  const modalRef = useRef(null);
  const closeRef = useRef(null);
  const mainRef = useRef(null);
  const review = state.review;
  const actions = controller.review;

  useLayoutEffect(() => closeRef.current?.focus(), []);
  // A control that had focus can go away under it (a confirmation, a button
  // disabled by a running action); keep the keyboard inside the dialog.
  useLayoutEffect(() => {
    if (!modalRef.current.contains(document.activeElement)) modalRef.current.focus();
  });

  // On a narrow screen the diff sits below the lists: bring it into view.
  const showDiff = () => {
    if (window.matchMedia?.("(max-width: 760px)")?.matches) mainRef.current?.scrollIntoView();
  };

  const trapFocus = (event) => {
    if (event.key !== "Tab") return;
    const focusable = Array.from(
      modalRef.current.querySelectorAll('button, input, select, textarea, [tabindex]:not([tabindex="-1"])'),
    ).filter((element) => !element.disabled);
    const first = focusable[0];
    const last = focusable.at(-1);
    if (event.shiftKey && [first, modalRef.current].includes(document.activeElement)) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && document.activeElement === last) {
      event.preventDefault();
      first.focus();
    }
  };

  const sinceCheckpoint = review.checkpoints.find(
    (checkpoint) => checkpointScope(checkpoint.id) === review.scope,
  );
  return (
    <div
      id="review-overlay"
      className="modal-overlay"
      onPointerDown={(event) => {
        if (event.target === event.currentTarget) actions.close();
      }}
    >
      <div
        ref={modalRef}
        id="review-panel"
        className="modal review-modal"
        role="dialog"
        aria-modal="true"
        aria-labelledby="review-title"
        tabIndex={-1}
        aria-busy={review.loading || Boolean(review.busy)}
        onKeyDown={trapFocus}
      >
        <header className="modal-header">
          <h2 id="review-title">Review changes</h2>
          <div className="review-controls">
            {review.diff?.branch ? (
              <span className="review-branch" title={review.diff.root}>
                {review.diff.branch}
                {review.diff.base ? ` from ${review.diff.base}` : ""}
              </span>
            ) : null}
            <select
              aria-label="Changes to show"
              value={review.scope}
              onChange={(event) => void actions.setScope(event.target.value)}
            >
              {REVIEW_SCOPES.map((scope) => (
                <option key={scope.value} value={scope.value}>
                  {scope.label}
                </option>
              ))}
              {sinceCheckpoint ? (
                <option value={review.scope}>Since checkpoint {sinceCheckpoint.id}</option>
              ) : null}
            </select>
            <button
              type="button"
              className="review-button"
              disabled={review.loading || Boolean(review.busy)}
              onClick={() => void actions.refresh()}
            >
              Refresh
            </button>
            <button
              ref={closeRef}
              type="button"
              className="modal-close"
              title="Close"
              aria-label="Close review"
              onClick={actions.close}
            >
              ×
            </button>
          </div>
        </header>
        {review.error ? (
          <p className="review-message review-error" role="alert">
            {review.error}
          </p>
        ) : null}
        {review.notice ? (
          <p className="review-message" role="status">
            {review.notice}
          </p>
        ) : null}
        <div className="review-body">
          <div className="review-side">
            <Worktrees review={review} actions={actions} canManage={state.canManage} />
            <Files review={review} actions={actions} onShow={showDiff} />
            <Comments state={state} review={review} actions={actions} onShow={showDiff} />
            {state.canManage && (
              <Branch key={review.target ?? ""} review={review} actions={actions} onShow={showDiff} />
            )}
            <Checkpoints review={review} actions={actions} canManage={state.canManage} />
          </div>
          <div ref={mainRef} className="review-main">
            {review.checkLog ? (
              <CheckLog state={state} review={review} actions={actions} />
            ) : (
              <FileDiff review={review} actions={actions} />
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
