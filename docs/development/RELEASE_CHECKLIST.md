# lnwjud Release Checklist

The canonical release sequence is [RELEASE_PROCESS.md](RELEASE_PROCESS.md). This file keeps the historical checklist path stable for older links and separates operational release sequencing from per-version acceptance evidence.

Use these documents together:

- [RELEASE_PROCESS.md](RELEASE_PROCESS.md) — authoritative `dev -> PR -> main CI -> tag -> Release -> dev sync` sequence and failure handling.
- [../../.github/RELEASE_CHECKLIST.md](../../.github/RELEASE_CHECKLIST.md) — current-version automated and manual acceptance evidence.
- [PACKAGING_WINDOWS.md](PACKAGING_WINDOWS.md) — Windows packaging and clean-machine validation details.

For source and test verification on Windows, use the local release gate.

```powershell
powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -File .\scripts\verify-release.ps1 -SkipWindowsPackaging
```

The native Windows build verifies renderer and MCP parity before it writes the production installer. The isolated installer verifier covers clean install, upgrade, and rollback. Publication requires the user's installed confirmation and the exact artifacts from a successful `main` push of `ci.yml`. [Windows packaging](PACKAGING_WINDOWS.md)

Historical verification records in old planning/handoff documents are evidence only. They do not override the canonical release process above.
