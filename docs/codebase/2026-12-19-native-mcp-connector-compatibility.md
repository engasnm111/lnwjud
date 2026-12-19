# Native MCP connector compatibility contract

Status: v6.0.9 source repair; hosted CI and live ChatGPT connector acceptance are pending.

## Compatibility adapters

- `dom_cdp`: omit `workspaceId` only to use the authenticated connection's already-bound workspace; legacy `status` maps to read-only tab listing. Unsupported actions and step batches remain rejected.
- `process_logs`: accepts both `maxLines` and legacy `tailLines`; conflicting values fail closed.
- `health`: accepts legacy `operation`, `tool`, and `request_id` fields. The native result remains a registry-wide diagnostic.
- `mcp_health`: defaults to the authenticated workspace. An omitted server is selected only when exactly one enabled, unique, executable stdio server is eligible; zero or multiple candidates fail closed.

## Publication and cache boundary

The native MCP server can calculate the exact schema digest it publishes in `tools/list`, but it cannot inspect a remote ChatGPT action snapshot or client-side cache. Diagnostics report that snapshot as `not_observable`. A server-side release cannot force a third-party client to replace a cached declaration; the compatibility adapters keep supported legacy call shapes usable without relaxing authorization or workspace scope.

## Regression coverage

Rust unit tests cover the published schemas and legacy decoders for all four affected tools. CI's `rust-regressions` job runs `cargo test --locked --lib` on Windows, macOS, and Linux. A release is not complete until hosted CI and fresh ChatGPT connector acceptance both pass.
