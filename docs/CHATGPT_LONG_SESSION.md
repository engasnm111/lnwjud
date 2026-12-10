# ChatGPT + lnwjud: Native continuation and Engineering Harness

> Contract: v6.0.7 source. The published version is shown in README. Older 4.x/5.x evidence remains historical.

## Choose the real connector

Use the exact lnwjud plugin or host binding authorized by the user. Check workspace, repository and existing Goal/process. Do not fall back to another machine. The native server embeds the [canonical skill](../.agents/skills/lnwjud-scheduled-continuation/SKILL.md) in MCP initialization; the host must still expose the actual tools and allow native scheduled tasks. This does not automatically install a ChatGPT skill or grant background execution.

## Durable Goal and hourly continuation

- Start or resume one Goal with `run_goal` (ordinary work) or `engineering_start_task` (Engineering). Use the original goalKey; do not create a new Goal for a previously established host-only driver. Set scheduledContinuation auto only with authorization; use off when opting out.
- Read get_goal and existing continuation state. Use prepare_scheduled_continuation with expectedRevision, checkpoint details and exact connector mention when supplied. Follow watchdogAction: create only if requested, reuse the existing native task, or reconcile ambiguous evidence. The host creates the real Native ChatGPT Scheduled Task. Record actual ID, first due time and execution-mode receipt; do not invent cloud confirmation.
- Each wake must first invoke the same connector and claim the existing continuation with continuationId, goalId and workspaceId. Continue only after recurring_acquired. For workspace_busy_noop, already_claimed or not_due, avoid duplicate work. For receipt_required reconcile actual receipts. For engineering_adoption_required inspect and explicitly adopt the existing imported policy if authorized/supported. For terminal_cleanup_required only reconcile cleanup; terminal_noop means no work.
- Use checkpoint_goal with exact revision and meaningful resumeContext (files, commands/results, decisions, pending checks, process/CI IDs). Use stepUpdates, blockers, evidence and trackedTasks truthfully. Checkpoint is not a reason to end a productive turn. On conflict, reread state.
- Use shell for bounded synchronous commands; use process_start for suitable managed background work, then observe its exact process ID. Keep one CI watcher for a run. Inspect actual exit and workflow conclusion before recording success. A native task wake is not a writer lease and cannot guarantee uninterrupted ChatGPT execution.

## Engineering Harness

Enable the Harness in Settings. engineering_prepare_task is read-only. engineering_start_task creates/resumes the original Goal and accepts scheduledContinuation auto/off. It uses scoped AGENTS.md, manifest/project policy, user settings and a policy digest. Prefer the smallest applicable validation; docs/typos do not require invented behavior tests, but mixed implementation/documentation and explicit release tasks retain required behavioral and delivery checks.

Read engineering_get_status for the current risk, plan, gate state and policy. engineering_inspect_diff records source inspection evidence. Use supported managed check providers and authorized review receipts where required. A plain command or agent assertion is not automatically a passed Engineering gate. Missing providers or evidence are blockers; never bypass branch protection or claim fake independent review.

If policyChanged is true, inspect current policy. On a native active Goal with policyRefreshRevision, explicitly invoke engineering_start_task with refreshPolicyRevision at that revision and original objective, goalKey, and scope. Refresh preserves the Goal and schedule, archives old policy evidence and requires revalidation under the new digest. It refuses changed scope/delivery, active conflicting work, or incompatible required checks. For imported legacy metadata use adoptLegacyRevision only when supported and authorized. Change schedule policy separately. Never create another Goal to evade a gate.

## Verified closure

Complete all plan steps, acceptance criteria and required Engineering gates; clear blockers and observe blocking work terminal. For an associated schedule, use cancel_scheduled_continuation, disable/delete the exact task using the actual host surface, and record the matching verified cleanup receipt with record_scheduled_continuation_receipt. Then finish_goal with current revision and terminal evidence; read get_goal to confirm. For an existing host-only task, verify the original terminal outcome and disable the same task without inventing Goal records.

If the user opts out while work continues, set scheduling off and reconcile the exact existing host task; an opted-out wake requests cleanup rather than claiming work. Never recreate or re-enable scheduling without authorization.

## การใช้งานภาษาไทย

ใช้ปลั๊กอิน lnwjud เครื่องเดิมทุกครั้ง ตรวจ workspace/Goal/process และทำต่อจาก checkpoint จริง ตั้ง Native ChatGPT Scheduled Task รายชั่วโมงเพียงตัวเดียวเมื่อผู้ใช้อนุญาต ไม่ใช้ lease หรือ workflow รุ่น 5.x กับ native runtime หากมีข้อจำกัดด้าน host, provider, สิทธิ์ หรือหลักฐาน ให้บอกตามจริง เมื่อทดสอบและส่งมอบครบแล้วจึงปิด task เดิมและ Goal

## Historical compatibility

The TypeScript/Electron catalog, old skill discovery, worker leases and one-time continuations are compatibility references. Use installed runtime schemas instead of substituting unavailable tools. Local fixtures do not prove real ChatGPT scheduling, a live OAuth account, or every third-party provider.
