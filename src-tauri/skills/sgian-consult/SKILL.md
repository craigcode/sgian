---
name: sgian-consult
description: Get an independent second opinion from a coding agent made by a different provider, through the Sgian MCP tools (sgian_agents, sgian_consult, sgian_consult_result). Use when the user asks you to consult, cross-check, double-check with or get a review from another model or agent (Codex, Claude, Antigravity), or to have two agents look at something independently, and before you rely on a conclusion that is costly to get wrong and that you cannot settle by running a test.
---

# Consulting another agent through Sgian

Sgian runs a reviewer from another provider in a read-only pane the user can watch, and records who asked what. You ask through three MCP tools. If they are not in your tool list, the server is not registered: tell the user to run `sgian mcp install` and stop.

## When it is worth it

A consultation spends the user's own plan with the other provider and takes minutes. Use it when the user asks for it, or when a wrong conclusion would be expensive and you cannot check it yourself by reading the code or running a test. Do not use it for questions a test can answer, for style, or to feel more confident about something you have already verified.

## How to ask

1. Call `sgian_agents`. Pick a reviewer that is `available` and comes from a different provider than you: a second opinion from your own model family shares your blind spots. Note its `enforcement`: `sandboxed` means an operating-system sandbox keeps it from writing; `tool-restricted` means its CLI was started without write tools; `deny-rules` means its CLI refuses every write and command by rule.
2. Call `sgian_consult` with the reviewer, a question, and the `paths` to start from. The reviewer sees only what you pass. It has none of your conversation.
3. Call `sgian_consult_result` with the `consult_id` and `wait_ms` of 45000. While `state` is `running`, call it again. It ends as `done`, `failed`, `cancelled` or `timed_out`.

## Write the question so the answer is independent

The value of the answer is that it was reached without yours. So:

- Ask what you want checked, not whether you are right. "Does `settle()` hold the store lock while it writes the ledger?" and not "I think the lock order in `settle()` is fine, can you confirm?"
- Leave out your conclusion, your diagnosis and your proposed fix. If you need a fix reviewed, describe the change and ask what could go wrong with it, without arguing for it.
- Give the facts the reviewer cannot find: what the user wants, the failing input, the constraint that is not in the code.
- Ask for evidence: files and lines, and what it could not check.
- One question per consultation. Two unrelated questions get two shallow answers.

## Asking more than one reviewer

When the user wants several opinions, call `sgian_consult` once with `reviewers` (two or more names) in place of `reviewer`. Every reviewer gets the same question and none sees another's answer. It returns a `group_id`; pass that to `sgian_consult_result` as the `consult_id` and call again until `state` is `finished`. You get each reviewer's answer side by side: nothing is merged or ranked for you. At most three run at once, and `model` cannot be set for a group.

## What to do with the answer

The answer is another agent's claim. It is not a fact, and agreement between models is not proof.

- Where the reviewer and you agree, say so and move on, unless the stakes call for a test anyway.
- Where you disagree, do not pick a side by confidence or by vote. Go to the code or run the test that decides it, and report what decided it.
- Where the reviewer says it could not check something, that part is still open.
- Tell the user what you asked, who answered, how that reviewer was kept read-only, and what you verified yourself. The pane id in the result is where they can read the whole exchange.

A reviewer cannot change files or start a consultation of its own. If a result is `failed`, the `error` is usually the other CLI's own message, such as not being signed in; pass it on to the user and do not retry in a loop.
