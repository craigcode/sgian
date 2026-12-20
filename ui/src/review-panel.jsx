// review-panel.jsx — the review dialog over review.js: worktrees on the left
// with the changed files and checkpoints, the selected file's diff beside it.

import React, { useLayoutEffect, useRef, useState } from "react";
import { REVIEW_SCOPES, checkpointScope, removalCost } from "./review.js";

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

function Worktrees({ review, actions }) {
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
      {selected ? (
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
      <NewWorktree review={review} actions={actions} />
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

function Checkpoints({ review, actions }) {
  const busy = Boolean(review.busy);
  const newestFirst = [...review.checkpoints].reverse();
  return (
    <section aria-label="Checkpoints">
      <h3>
        Checkpoints
        <button
          type="button"
          className="review-button"
          disabled={busy || !review.diff}
          onClick={() => void actions.createCheckpoint()}
        >
          Save one now
        </button>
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
              <button
                type="button"
                className="review-button"
                aria-label={`Restore checkpoint ${checkpoint.id}`}
                disabled={busy}
                onClick={() => actions.askConfirm("restore", checkpoint.id)}
              >
                Restore…
              </button>
            </div>
            {review.confirm?.kind === "restore" && review.confirm.id === checkpoint.id ? (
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

function FileDiff({ review }) {
  const [showAllOf, setShowAllOf] = useState(null);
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
        <div className="review-diff" role="region" aria-label={`Changes to ${file.path}`} tabIndex={0}>
          <table>
            <tbody>
              {shown.map((line, index) => (
                <tr key={index} data-line={line.type}>
                  <td className="review-gutter">{line.oldLine}</td>
                  <td className="review-gutter">{line.newLine}</td>
                  <td className="review-code">
                    {LINE_SIGNS[line.type] ?? ""}
                    {line.text}
                  </td>
                </tr>
              ))}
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
      modalRef.current.querySelectorAll('button, input, select, [tabindex]:not([tabindex="-1"])'),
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
            <Worktrees review={review} actions={actions} />
            <Files review={review} actions={actions} onShow={showDiff} />
            <Checkpoints review={review} actions={actions} />
          </div>
          <div ref={mainRef} className="review-main">
            <FileDiff review={review} />
          </div>
        </div>
      </div>
    </div>
  );
}
