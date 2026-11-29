# Recover held Windows writer reservations

Use this procedure with the matching all-users installation from [lnwjud Releases](https://github.com/engasnm111/lnwjud/releases/latest). The containment service reconciles reservations when it can authenticate the exact original attempt. The writer admission fence stays in place while that proof is unavailable.

## Check the installation and inspect the hold

1. Check the running version in the application. Install the matching official all-users Setup if the application and protected containment service are from different versions. Preserve the existing application data.
2. Check service availability in PowerShell.

   ```powershell
   Get-Service -Name LnwjudContainment | Select-Object Name, Status
   ```

   A `Running` status confirms availability only. The application also verifies the service process, protected image, LocalSystem identity, and its exact packaged helper digest. `SERVICE_ENDPOINT_NOT_INSTALLED` or `SERVICE_ENDPOINT_PACKAGE_MISMATCH` requires repairing the matching all-users installation. Per-user and Portable packages do not install this service from their writable directories.
3. From the owning MCP client, call these tools with the registered workspace ID.

   ```text
   task_list({"workspaceId":"<workspace-id>"})
   recovery_status({"workspaceId":"<workspace-id>"})
   self_heal_plan({"workspaceId":"<workspace-id>"})
   workspace_writer_lease_status({"workspaceId":"<workspace-id>"})
   ```

   Keep the aggregate reservation counts and symbolic failure codes. The shared index covers all workspaces. Zero visible tasks or process handles does not establish that a held reservation is terminal. These diagnostic calls do not reclaim reservations. When native-bound holds exist, `self_heal_plan.supportedRecovery` and `recovery_status.recommendedActions` name the supported reconciliation call and its preconditions; they never pre-claim that it will succeed.

## Reconcile an authenticated native attempt

Use the following acquisition only when you intend to take the workspace's exclusive writer lease. Stop or finish ordinary work through its supported owner controls first. An active or unknown writer must remain blocked.

1. Reconnect the owning client to the matching installed application. Request the lease through MCP.

   ```text
   workspace_writer_lease_acquire({
     "workspaceId":"<workspace-id>",
     "ttlSeconds":600,
     "recoverAbandoned":true,
     "userConfirmed":true
   })
   ```

   The exclusive-admission probe checks the exact task, reservation, attempt, generation, original owner, workspace, and request digest against the protected service ledger. It accepts a verified terminal result or a service-confirmed abort before dispatch. The index removes a marker only after its full record still matches the observed record.
2. Follow the returned `native_reason` if the acquisition is blocked.

   | Service reason | Operator action |
   | --- | --- |
   | `SERVICE_RECOVERY_NATIVE_EVIDENCE_MISSING` | Preserve the marker and original records. Ask support to authenticate any surviving original native evidence. Use the independent-environment procedure below if the evidence is unavailable. |
   | `SERVICE_RECOVERY_NEW_BOOT_REQUIRED` | Save work and perform one full Windows restart. For an existing `TerminationUnknown` record, the service must also verify that the exact attempt's Windows Job is absent. A successful reconciliation records an interrupted attempt with exit code 125. |
   | `SERVICE_OWNER_MISMATCH` or `ATTEMPT_ID_CONFLICT` | Retain the hold and have the host operator verify the original installation and owning Windows account. |
   | `SERVICE_RECOVERY_JOB_UNVERIFIED` or `SERVICE_RECOVERY_IMPORT_HOLD_UNVERIFIED` | Retain the hold and review the exact native Job or import publication evidence with the host operator. |
3. Keep the returned lease proof private and use it only in the owning client session. Release the acquired lease with `workspace_writer_lease_release`, supplying the returned `writerLease` fields. Do not publish or copy the lease token into a support report.
4. Read `task_list`, `recovery_status`, and `workspace_writer_lease_status` again. Compare the admission counts and the specific task outcome where that task is visible. A failed acquisition may still have reconciled independently verified terminal holds before encountering another blocker. Inspect the new state before another action.

This procedure does not relaunch interrupted commands. Review their outputs and side effects before deciding whether any new operation is needed. A lost `write_file` response has its own durable operation ID. Query `write_file_status` with that same ID before considering a retry.

## Retain legacy or unverifiable holds

For `legacy_unbound`, `v2_unbound`, unreadable records, or an attempt without independent terminal proof, stop the recovery attempt and keep the hold. Upgrading a v1 marker to v2 preserves its legacy status. A v2 format alone does not establish native ownership.

Send support only the application version, service availability, aggregate counts, reservation fingerprint, `marker_origin`, `owner_binding`, `terminal_proof`, `recovery_requirement`, and symbolic failure codes. Keep the original application index and protected ledger intact. Historical termination requires authenticated evidence that binds the exact attempt.

The post-reboot route requires both the protected native attempt record and the original application marker timestamp. The application stores that timestamp in its own index, so keep the original index intact. Treat the protected ledger and its refusal outcomes as authoritative.

## Continue in an independent Windows environment

If exact native evidence is unavailable, an authorized administrator and the workspace owner can approve a migration for future work. Historical execution remains unknown and the original reservation stays held.

1. Have the administrator provision a separate Windows host or VM with its own local disks, service, lnwjud data directory, and credentials. Verify that it has no writable shared folders, network mounts, linked Git objects or worktrees, or live remote resources reachable by the original writer. Use a separate destination for any deployment or external system that work may modify. Stop if the administrator cannot establish independence or the workspace owner cannot authorize the transfer.
2. Preserve the original workspace, including uncommitted and untracked files, and keep a consistent backup of its lnwjud data and native records for the owner. Use an administrator-approved snapshot or a verified read-only copy. Keep the existing goals, checkpoints, and audit history available as evidence. Review the snapshot for incomplete writes and local-only secrets before transferring files.
3. Install the official all-users Setup in the new environment. Clone or restore the project onto the new host's own disk. Transfer reviewed uncommitted and untracked changes as project files. Compare the commit, working-tree status, and relevant file hashes with the snapshot before registering the new workspace. Keep the original lnwjud database, reservations, lease tokens, and automation credentials out of the new runtime.
4. Register the independent workspace and acquire its writer lease through normal admission. With the workspace owner's approval, use the preserved checkpoint to reconstruct the remaining work in a new goal. Re-run the relevant tests and approvals on the new workspace and review side effects before retrying any interrupted operation.

For the diagnostic fields and migration limits, see [shared reservation diagnostics](2026-10-30-v5.9.1-writer-reservation-diagnostics.md). For the #260 post-reboot termination-unknown defect and its regression coverage, see [v5.9.4 post-reboot writer recovery](2026-11-20-v5.9.4-post-reboot-writer-recovery.md). For service enrollment and native identity checks, see [Windows containment service](../../native/windows-containment-helper/README.md).
