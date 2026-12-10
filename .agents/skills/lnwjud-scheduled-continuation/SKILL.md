---
name: lnwjud-scheduled-continuation
description: Continue authorized development or release work across ChatGPT turns with the connected lnwjud native MCP runtime, a stable Goal or explicitly existing host-only checkpoint, one hourly Native ChatGPT Scheduled Task, exact process and CI evidence, safe resume, and verified completion/cleanup. Use for long-running tasks only when the user authorizes scheduling; never reopen a disabled task without new authorization.
---

# lnwjud scheduled continuation

## 1. Bind the real connector and work identity

- Use the exact lnwjud plugin mention supplied by the user or host (including its app ID when supplied), not a guessed alias or another machine. Call its native tools to verify the workspace ID and root. A tool catalog or a chat summary is not proof of connection.
- In an existing scheduled wake with a recorded continuation, the first lnwjud call is `claim_scheduled_continuation` with the stored `continuationId`, `goalId`, and `workspaceId`. The claim observes an hourly delivery; it is not a lease, writer proof, or permission grant.
- Read the actual advertised schema. Native v6 has a smaller tool catalog than legacy Electron/TypeScript. Do not assume legacy skills, engineering, task, or lease tools exist. Native v6.0.7 removes Workspace Writer Lease; ordinary authenticated permissions, scope, active-operation and process ownership checks remain.
- Reuse the existing Goal key, continuation, host task ID, and running process. If the user explicitly selected an existing host-only release driver/checkpoint without a Goal, resume that checkpoint using the same authorized host task; do not invent a Goal or claim a nonexistent continuation.

## 2. Prepare once, only with authorization

For a new ordinary durable task, call `run_goal` with a stable `goalKey`, objective, plan and acceptance criteria as appropriate. Set `scheduledContinuation: "auto"` only when the user authorizes scheduling. For a native Engineering task, call `engineering_prepare_task` read-only, then `engineering_start_task` with the same workspace, stable key, original objective and optional scope. Native v6.0.7 accepts the same optional `scheduledContinuation` setting on Engineering start/resume; omit it to preserve existing policy.

Read `get_goal` and `get_scheduled_continuation` before creating anything. Use the current Goal revision and call `prepare_scheduled_continuation` with the phase, summary, next action, relevant steps, blockers, tracked tasks and reconstruction-grade `resumeContext`. Supply the exact host `connectorMention` if available. Follow its returned `watchdogAction`:

- `create`: use the returned schedule request on the actual Native ChatGPT Scheduled Task surface. Keep the same chat and hourly cadence, include the connector mention in the prompt, and verify that the host task is attached to the intended connector. Record the actual task ID, exact reserved due time, continuation version and execution mode with `record_scheduled_continuation_receipt` (`outcome: "created"`, `runsOn: "cloud"` only if verified, otherwise `"unverified"`). Do not create a second task if the host response may already have succeeded.
- `reuse`: keep the exact existing task and schedule. Continue current work.
- `reconcile`: look up the existing native task and its receipt before creating, updating or yielding. Record `create_failed` only when failure is confirmed without a task; otherwise `create_uncertain`. A transport failure is not a completed Goal.

Never substitute Windows Task Scheduler, cron, browser automation, a local timer, another scheduler, or an invented host receipt. If scheduling is unavailable, continue in the current turn and report the real limitation.

## 3. Handle each wake

| Claim outcome | Required action |
| --- | --- |
| `recurring_acquired` | Read `get_goal`, latest checkpoint and actual process/CI state. Continue the authorized work immediately. |
| `workspace_busy_noop` | Observe existing work read-only if useful; do not start a conflicting job, claim a second task, retime or mutate the workspace. Preserve the same hourly task. |
| `already_claimed`, `not_due` | No duplicate work or retiming. |
| `receipt_required` | Reconcile the exact task receipt using the actual host; never fabricate a task ID or execution mode. |
| `engineering_adoption_required` | Inspect the existing imported Engineering Goal. If supported and authorized, adopt with `engineering_start_task` and exact `adoptLegacyRevision`, preserving objective, scope and required gates. Then re-read state and retry the claim if still due. Otherwise record the actual blocker; do not create a replacement Goal. |
| `terminal_cleanup_required` | Cleanup only: disable/delete the exact task on the host and record a matching receipt. Never resume terminal or opted-out work. |
| `terminal_noop` | Verify terminal/cancelled state; do not execute or create a schedule. |

On host-only wakes, call the exact connector and read the authorized checkpoint and managed-process status first. If a driver is live, observe read-only; if terminal, inspect its real result, remote refs and latest milestone, then resume only the missing work.

## 4. Make progress, conserve resources

- Use `search_text`, bounded `read_files` / `read_file`, and `git_diff` instead of re-reading the repository. Run the smallest relevant checks. Check existing coverage before adding a regression test; cosmetic edits do not justify new behavior tests.
- Record actual process IDs. Inspect `process_list`, `process_status`, `process_logs`; never start the same build or watcher twice. Do not invent process exit evidence or tight-poll.
- For release/CI, pin run ID, exact SHA, event, branch and attempt. Observe the one existing `gh run watch <RUN_ID> -i 20 --exit-status` process or its terminal result. On failure, inspect exact job logs; fix the genuine defect and validate, rerun only evidenced infrastructure failures, never bypass protection or release an unverified SHA.
- Engineering Harness: use the latest `engineering_get_status`, not a stale binding. If `policyRefreshRevision` is present, review the changed effective policy and refresh the same active Goal with `engineering_start_task(refreshPolicyRevision: <exact revision>)`; preserve scope and delivery, revalidate required gates, and change scheduling separately. Reuse unchanged evidence only when the runtime still accepts it. Missing providers or review evidence are real blockers, not a reason to invent a pass.
- Checkpoint each meaningful milestone and before a necessary handoff. Include changed files, commands/results, exact SHAs/run IDs, tasks and roles, decisions, failed attempts, pending checks, prerequisites, next action and artifacts. Use current `expectedRevision` and `expectedUserIntentRevision` where provided; re-read on conflict. Keep the current turn working until no safe useful step remains; a checkpoint is not a reason to stop.

## 5. Close only on verified completion

Verify plan steps, acceptance criteria, required Engineering gates, real blocking jobs and the user's delivery objective. For releases also verify protected PR/main CI, public tag, manifest, checksums, artifact inventory and post-publication documentation. Do not report success from a queued/running check.

For a recorded continuation, call `cancel_scheduled_continuation` with its exact ID and current version. Disable or delete the exact Native ChatGPT task via the real host; verify non-runnable state. Record `record_scheduled_continuation_receipt` with the current continuation version, actual task ID, `outcome: "cancelled"` and one truthful matching native cleanup receipt (or explicitly confirmed manual deletion). A disable receipt uses provider `chatgpt_scheduled_task`, operation `disable`, state `disabled`, exact task ID and RFC 3339 observation time. Make the exact recurring native task non-runnable and require host-confirmed delete or disable evidence. A recurring run receipt is **not** cleanup proof. Do not declare success if host cleanup is uncertain.

Then call `finish_goal` with current revisions, status completed and final evidence; verify `get_goal` is terminal. For explicitly host-only work, verify the checkpoint's terminal evidence and disable the same task on the host, with no fabricated Goal cleanup. If the user opts out early, disable the existing task, record cleanup where applicable, and continue manually when authorized. Never re-enable it without new permission.

Report the final verified outcome once, including unresolved limitations; no routine status-only messages from recurring wakes.
