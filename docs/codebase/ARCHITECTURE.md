# lnwjud architecture

## Rust application in the current source

Tauri embeds the original React Agent Control Center. The typed desktop bridge sends requests to the Rust profile host. Desktop and direct STDIO share a local profile and broker. The host also controls local HTTP MCP, tunnel dependencies, and the relevant provider state. The release process tracks parity of the retained interfaces. [Native desktop](../../native/desktop) · [Rust runtime](../../native/runtime) · [Release process](../development/RELEASE_PROCESS.md)

Durable Goals store plans, progress, tracked tasks, checkpoint history, resume context, and terminal evidence. Goal records are scoped to the workspace and authenticated owner. Updates use revision compare-and-swap. Scheduled Continuation records delivery for the exact existing native task and interval. It also carries instructions for verified cleanup of that task. File, Git, shell, and process tools enforce their own workspace permissions and protect actual running writers.

Native profile schema 3 removes the retired Goal worker credential columns in a transaction. The migration preserves Goal, checkpoint, schedule, and run-history rows and leaves the source 5.x profile and its backup intact. A pending historical write still requires verified reconciliation before the workspace accepts a conflicting write.

## TypeScript architecture audit

Original audit: 2026-09-19. These sections describe the retained TypeScript architecture.

## Architectural model

lnwjud is a local AI-agent runtime and MCP gateway using explicit composition roots and service interfaces rather than a global DI container.

```mermaid
flowchart LR
  Client[MCP / Desktop / CLI client] --> Registry[ToolRegistry]
  Registry --> App[Application services]
  Registry --> Cap[Capability runtime]
  Registry --> Ext[Extensions / External MCP]
  App --> Store[SQLite repositories]
  App --> Proc[Process / Git / Filesystem / Search]
  Ext --> Child[External MCP child sessions]
  Desktop[Electron main] --> Runtime[createDesktopRuntime]
  Runtime --> Registry
  Runtime --> App
  Runtime --> Ext
  Runtime --> Tunnel[Tunnel / Remote MCP / OAuth]
```

The workspace package dependency graph was scanned during this audit and contained no package cycles.

## Request/tool execution path

A normal first-party tool invocation flows through `ToolRegistry.invoke` in `packages/mcp-server/src/tool-registry.ts`:
1. resolve whether the tool is exposed/available,
2. normalize/route active workspace scope,
3. validate schema,
4. apply permission/mutation policy and host approval,
5. execute the service adapter,
6. record bounded activity and the result.

This central registry is the correct place for cross-cutting invocation policy. New cross-cutting policy should not be reimplemented separately in every tool.

## Desktop composition

`createDesktopRuntime` in `apps/desktop/src/main/desktop-services.ts` is the 5.x Desktop composition root. It owns these services.
- persistent database/repositories,
- workspace/search/project services,
- file/process/Git/capability services,
- backup/recovery,
- durable goals and scheduled continuation,
- external MCP + skill catalog,
- MCP HTTP lifecycle,
- tunnel/remote MCP/OAuth,
- Doctor/readiness/remediation definitions,
- tool availability and activity tracking,
- a large public service facade.

This is correct as a composition boundary, but the function has accumulated policy and operational logic that can be extracted without changing dependency direction.

## Durable goals

Durable goal state is persisted in SQLite and updated through authenticated ownership and revision compare-and-swap. `run_goal`, checkpoint/plan/acceptance tools and finish/cancel operations are public MCP projections over that state.

This audit added an automatic skill preflight to `run_goal`: the goal objective is the only generic orchestration seam that still has enough user intent to rank a relevant skill before later work begins. Low-level file/shell tools do not have the original user request and should not independently guess a skill.

The preflight:
- uses ranked natural-language matching,
- honors explicit skill naming,
- auto-loads only sufficiently relevant non-external skills,
- bounds loaded content to 48 KiB,
- leaves low-confidence requests unmodified.

External-trust skills are not auto-injected unless explicitly named by the user.

## Engineering Harness

Engineering Harness is an opt-in projection over existing lnwjud authorities rather than a second orchestration engine.

- `EngineeringPreparationService` performs bounded project assessment and resolves effective global/workspace/project policy. Default-off work returns before expensive project assessment on the Desktop dashboard.
- `engineering_start_task` creates/resumes the existing durable Goal and stores optional schema-versioned `EngineeringGoalMetadata` on the same goal row. The same Goal stores the task’s gate evidence and user intent.
- Goal metadata records task kind, risk tier, delivery boundary, policy digest, gates and review findings. User steering advances `userIntentRevision`; only explicitly affected gates are marked `stale` and lose obsolete evidence.
- `checkpoint_goal` remains the mutation seam for gate/review evidence. Host-observed command evidence must correspond to a passed command in the same reconstruction-grade checkpoint context; mechanical gates cannot be satisfied by user/model attestation alone.
- `finish_goal(completed)` uses the existing repository completion gate and rejects unresolved required Engineering gates or blocking review findings.
- `ToolRegistry` applies Engineering admission **after** normal routing/mutation classification and **in addition to** the configured permission, Active Project, Recovery, and Full Bypass rules. The `engineeringTask` envelope binds goal ID, policy digest, goal revision, user-intent revision and (when present) MCP session, and is stripped before the target handler executes.
- Mechanically guarded v5.7.0 routes are first-party development mutations: guarded file writes/patches/renames, Git, shell/WSL/process/project commands, verification, Codex/Agent Swarm, worktree/self-heal and durable task creation. External `mcp_call`, general Office/web/native-UI routes remain advisory for Engineering policy and keep their existing security controls.
- Desktop status is read-only and uses the host workspace-goal projection so MCP-owned goals are visible without changing mutation ownership. Settings can preview project-profile content but never write it automatically.

Engineering Harness does not create a Scheduled Task. Scheduling remains a separate durable-continuation decision and explicit opt-out remains authoritative.

## External MCP architecture

`packages/extensions/src/mcp-session-manager.ts` owns external MCP child-session lifecycle, catalog refresh, call serialization, timeout/abort and idle cleanup.

Confirmed bug fixed in this audit:
- a failed close was retained in `closeFailures`;
- after a healthy replacement connection, `lifecycle()` still returned `termination_unverified`;
- callers could therefore see `connected: true` and an unhealthy lifecycle simultaneously.

The corrected precedence is: an active managed session is `connected`; a historical close failure is `termination_unverified` only when there is no active replacement.

A stale child-tool name now returns actionable recovery guidance to refresh the live catalog using `mcp_describe`, which is important when an external MCP server changes tool names between versions.

## Skill discovery and routing

The skill catalog itself was healthy. Workspace `.agents/skills`, bundled roots and user/global roots were discoverable.

The failure was in the old `skill_match` behavior: a complete natural-language request was passed down as one contiguous substring query. Long prompts therefore commonly returned no matches even when a highly relevant skill existed.

The new routing helper tokenizes and scores name/description/id/source matches, handles simple plural normalization, respects the requested limit and keeps explicit user selection above automatic ranking.

## State and ownership risks

The main architecture risk is concentration of stateful policy in a few very large, frequently changed modules rather than package cycles.

Priority extraction candidates:
- Desktop startup/composition vs Doctor/readiness vs tunnel/auth state.
- MCP upgrade-runtime facades grouped by capability domain.
- Durable-goal repository schema/serialization/migration vs workflow-specific query/update operations.
- Electron `main.ts` IPC/bootstrap/update/crash-diagnostics concerns.
- Renderer `App.tsx` page routing/dashboard refresh/application coordination.

Any extraction should preserve current public contracts first; no large rewrite is justified by this audit.
