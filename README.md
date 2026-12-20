<p align="center">
  <img src="assets/logo/logo-256x256.png" width="160" alt="lnwjud logo" />
</p>

<h1 align="center">lnwjud</h1>

<p align="center">
  <strong>Cross-platform local AI-agent runtime and MCP gateway</strong><br />
  <em>Rust runtime, Tauri desktop and 213 core MCP tools. Community builds for Windows, macOS and Linux, with target-specific release evidence published alongside the downloads.</em>
</p>

<p align="center">
  <em>อ่านที่เหลือใน Readme ได้เลยครับ ติดปัญหาทักมาได้ใน <a href="https://url.in.th/rEZiG"><strong>Line</strong></a> ได้ตลอดครับ / กำลังพัฒนาให้เรื่อยๆครับ ท่านที่ถามหาช่องสนับสนุนค่ากาแฟ แปะลิงก์ไว้ให้แล้วครับ ขอบคุณครับ — <a href="https://easydonate.app/abcz"><strong>Donate</strong></a></em>
</p>

<p align="center">
  <a href="https://github.com/engasnm111/lnwjud/releases/latest"><img alt="GitHub Release" src="https://img.shields.io/github/v/release/engasnm111/lnwjud" /></a>
  <a href="LICENSE"><img alt="License" src="https://img.shields.io/badge/license-MIT-blue.svg" /></a>
  <img alt="Platform" src="https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-0078D4" />
  <img alt="Node.js for source development" src="https://img.shields.io/badge/Node.js-24.x-339933" />
  <img alt="Native MCP development catalog" src="https://img.shields.io/badge/MCP-213%20core%20tools-6f42c1" />
</p>

<h2 align="center">Download lnwjud</h2>
<p align="center">Choose your platform and download the current v6.0.10 release directly.</p>

<table align="center">
  <tr>
    <td align="center" width="33%">
      <a href="https://github.com/engasnm111/lnwjud/releases/latest/download/lnwjud-Setup-6.0.10.exe">
        <img src="assets/download/download-windows.svg" width="300" alt="Download lnwjud for Windows" />
      </a><br />
      <sub><a href="https://github.com/engasnm111/lnwjud/releases/latest/download/lnwjud-Portable-6.0.10.exe">Portable x64</a></sub>
    </td>
    <td align="center" width="33%">
      <a href="https://github.com/engasnm111/lnwjud/releases/latest/download/lnwjud-6.0.10-arm64.dmg">
        <img src="assets/download/download-macos.svg" width="300" alt="Download lnwjud for macOS" />
      </a><br />
      <sub><a href="https://github.com/engasnm111/lnwjud/releases/latest/download/lnwjud-6.0.10-x64.dmg">Intel x64 DMG</a> · <a href="docs/INSTALL_MACOS.md">Install guide</a></sub>
    </td>
    <td align="center" width="33%">
      <a href="https://github.com/engasnm111/lnwjud/releases/latest/download/lnwjud-6.0.10-x64.deb">
        <img src="assets/download/download-linux.svg" width="300" alt="Download lnwjud for Linux" />
      </a><br />
      <sub><a href="https://github.com/engasnm111/lnwjud/releases/latest/download/lnwjud-6.0.10-x64.AppImage">x64 AppImage</a> · <a href="docs/INSTALL_LINUX.md">Other architectures</a></sub>
    </td>
  </tr>
</table>

<p align="center"><a href="https://github.com/engasnm111/lnwjud/releases/latest"><strong>View all release files →</strong></a></p>

---

## Current published version: v6.0.10

## Current source version: v6.0.10

In the native Desktop Git view, select a file to preview it before staging. For files with both staged and unstaged changes, switch between HEAD, the index and the working tree. Local previews show text, raster images, Word paragraphs (DOCX), PDF text by page, Excel worksheets (XLSX) and PowerPoint slide text (PPTX). The viewer reads saved values without running macros or recalculating formulas. Encrypted documents and scans without a text layer cannot be read as text. Preview sizes are bounded.

All six Desktop workflows offer local execution and a separate action to copy instructions for an MCP client. Review the inputs and output path before starting. The app keeps local findings separate from optional Codex CLI analysis. [Workflow and project guide](FULL_README.md#desktop-workflows-and-project-history) · [คู่มือภาษาไทย](docs/USAGE_TH.md)

The source includes a Rust runtime and a Tauri desktop that embeds the original React Agent Control Center. The native runtime advertises **213 core MCP tools** across platforms. A fresh Windows x64 profile also exposes 20 desktop and platform-specific tools, for 233 in total. Enabling all optional groups expands the Windows catalog to 285. Use `tools/list` to check a specific profile. The TypeScript compatibility inventory has 285 total tool definitions, of which 273 are advertised by default, with all 285 when Codex delegation plus Agent Swarm is enabled. These compatibility counts do not describe the native v6 runtime. The published v5.9.7 Electron build advertised 299 definitions. Isolated Windows fixtures launched the desktop after clean installation and upgrades using the flat and slotted 5.x layouts. Migration keeps the original profile and stages a separate working profile with a verified backup. The Windows installer restores the previous registration, shortcuts, and MCP launcher on rollback. [Windows packaging and acceptance](docs/development/PACKAGING_WINDOWS.md)

The Rust runtime provisions verified OpenAI and Cloudflare tunnel dependencies in **Auto** mode. **Manual** mode keeps the selected path. A staged dependency update waits for confirmation before restarting an active, owned tunnel. [Local tunnel continuity](docs/development/OPENAI_TUNNEL_LOCAL_CONTINUITY.md)

Durable Goals in the Rust runtime record plans, tasks, checkpoints, resume context, and completion evidence. Workspace operations use the existing authentication, permissions, and resource-specific safeguards. Goal updates use the authenticated owner and the current revision. [Architecture](docs/codebase/ARCHITECTURE.md#rust-application-in-the-current-source)

The Windows application updater requires a clean runtime shutdown and an authenticated acknowledgment from an attached profile owner before handing control to Setup. A refused Tunnel stop or lost shutdown receipt cancels the handoff. Production updater acceptance against a newer native release remains pending.

Production packaging requires verified coverage of the retained desktop and MCP behavior. Publication also requires the user's installed acceptance test. The installation and connection instructions below describe the published release. [Release process](docs/development/RELEASE_PROCESS.md) · [Local Goal Event API](docs/development/GOAL_EVENT_API.md)

## Install

### Manual-download upgrades & Portable migration

| Current version / edition | How to upgrade to v6.0.2+ | Data & profile behavior |
| --- | --- | --- |
| `v5.9.5` – `v5.9.7` (Windows Setup / macOS / Linux) | Download the matching installer/package manually from [GitHub Releases](https://github.com/engasnm111/lnwjud/releases/latest) if the older 5.x updater stalls or lacks your OS asset | Setup and Unix installs preserve your existing workspaces, settings, and Goals via a staged copy and rollback backup |
| `v6.0.0` / `v6.0.1` (macOS & Linux) | Download `v6.0.2` directly from [GitHub Releases](https://github.com/engasnm111/lnwjud/releases/latest) (`v6.0.1` published Windows assets only) | Existing native profiles stay intact; user-owned Linux AppImage `v6.0.2+` also supports private `0775` group permissions for future in-app updates |
| `v6.0.0` / `v6.0.1` (Windows Setup & Portable) | Click the top-left version badge once to check, then click again and confirm to install (`v6.0.2+`), or download manually from [GitHub Releases](https://github.com/engasnm111/lnwjud/releases/latest) if in-app update fails | Starting in `v6.0.2`, failed in-app updates show a direct **GitHub Releases** fallback button and keep the prior install intact |
| Windows Portable (`Issue #284`) | Download `lnwjud-Portable-<version>.exe` from [GitHub Releases](https://github.com/engasnm111/lnwjud/releases/latest) | Starts with an isolated profile under `lnwjud-portable\profiles\` beside the EXE; prompts on first launch and in **Settings → General** to import a verified copy from an existing `v5.x` or `v6.x Setup` profile without altering the source |

### Windows 10 / 11

1. Open [GitHub Releases](https://github.com/engasnm111/lnwjud/releases/latest).
2. Download `lnwjud-Setup-<version>.exe` for the normal installer, or `lnwjud-Portable-<version>.exe` if you prefer a portable executable.
3. Launch lnwjud, add the project/workspace you want to use, then configure the MCP connection method you need.

Community Windows artifacts may be unsigned when production code-signing credentials are not configured. Release verification still checks the declared signing mode, SHA-256 manifests, runtime provenance, and packaged-app smoke evidence; verify the release assets if Windows shows an unknown-publisher warning.

Windows-only features such as WSL, Registry, Windows Sandbox, Windows OCR and Outlook/COM remain available only where the Windows provider is supported.

### macOS 13+

Download the artifact that matches the Mac architecture. Use `arm64` for Apple silicon or `x64` for Intel.

See [Install lnwjud on macOS](docs/INSTALL_MACOS.md) for DMG/ZIP installation, permissions, MCP launcher paths, Gatekeeper/signing expectations, and troubleshooting.

### Linux

Choose the release artifact that matches your architecture and package type. Ubuntu 24.04 LTS has separate x64 and arm64 packages.

See [Install lnwjud on Linux](docs/INSTALL_LINUX.md) for AppImage/DEB installation, Wayland/X11 behavior, secure storage, MCP, and platform limits.

### Local data vs workspace metadata

The native Desktop keeps application profiles outside project source directories. Its default profile root is:

| Platform | Default native profile root |
| --- | --- |
| Windows Setup | `%APPDATA%\lnwjud-native` — the operating system's Roaming AppData folder |
| macOS | `~/Library/Application Support/lnwjud-native` |
| Linux | `$XDG_DATA_HOME/lnwjud-native`, or `~/.local/share/lnwjud-native` when XDG data home is unset |
| Windows Portable | `lnwjud-portable\profiles\` beside the portable executable |

Within that root, `active-profile.json` selects a `profile-*` generation whose `data` directory contains the native database and application state. Older `lnwjud` or `@lnwjud` directories may still contain legacy profiles or migration sources; they are separate from the current native profile.

Custom native Desktop launches accept an absolute `--data-root` for a managed profile root or `--data-path` for a data directory. `LNWJUD_DATA_PATH` is read by the standalone runtime and legacy-profile discovery; it does not replace the Desktop's `--data-root` option. See [startup and installation recovery](docs/troubleshooting/STARTUP_AND_INSTALLATION.md) before resetting application state.

A workspace may contain `.lnwjud/project-profile.json` for project-scoped Engineering Harness settings. This repository ignores `.lnwjud/` local metadata.

### Engineering Harness (opt-in)

Engineering Harness is **off by default**. Enable it in Settings → Engineering Harness and choose Standard, Senior, Strict or Custom. Workspace and project policy can override or strengthen the default.

The native v6 runtime prepares a scoped risk-based plan with `engineering_prepare_task`, then starts or resumes the same Goal with `engineering_start_task`. Mixed code/documentation requests keep behavioral validation; pure mechanical work does not require invented regression tests. Explicit release/deploy work adds delivery evidence gates. Use `engineering_get_status` for current revisions, gates and blockers. When policy inputs change, review the effective policy and refresh the same Goal using its exact `policyRefreshRevision`; prior required checks remain required and previous evidence is archived. The Harness does not grant permission to publish or bypass any gate.

See the [native continuation and Engineering guide](docs/CHATGPT_LONG_SESSION.md) and [Thai guide](docs/USAGE_TH.md).

## What can lnwjud do?

In the current source, run `health` and page through `tool_schema_list` to see what your connected host actually offers. Desktop tools depend on the OS and available helpers. You can enable Browser, Office, Codex, ECC and WSL separately in Settings. Refresh the client after changing availability.

- Inspect a window with `accessibility`, `window`, `vision` or `computer_use`. Check the selected window again before sending `input_event`.
- Use `read_many_files` when individual errors should appear beside successful reads. Use `read_files` for a smaller batch that stops at the first error.
- With Browser enabled, use `dom_cdp` with `list_tabs` and pass the exact tab ID and origin for read-only diagnostics. The console and network summaries count events during a one-second sample.
- Configure a local stdio MCP server in Desktop with an absolute executable path. Inspect its tools with `mcp_describe`. A call starts a separate session with the configured server. Its tools run with the server's own permissions. Review the executable and arguments before approving.

The table below describes the retained TypeScript compatibility reference. The published native runtime advertises **76 core MCP tools** and has separate target-native release checks.

The TypeScript compatibility source in this checkout contains **285 tool definitions**. Its default advertised set is 273; all 285 are available when Codex delegation plus Agent Swarm is enabled. The published v5.9.7 Electron build advertised 299 definitions.

| Area | Examples |
| --- | --- |
| Workspace & files | read/search/edit files, paging, full scans, project indexing, recovery trash |
| Git | status, diff, history, blame, guarded Git mutations |
| Processes | shell, managed processes, durable background tasks, Goal-owned native automation, logs, cancellation |
| MCP | local HTTP/stdio MCP, External MCP discovery/describe/call, live tool availability |
| Development | test, lint, typecheck, build, affected-test context, Codex integration |
| Browser | managed Chrome/CDP, DOM inspection, Set-of-Marks, screenshots |
| Recovery | backups, checkpoints, restore, crash/session recovery, durable-goal state |
| Observability | Work Log, Live Logs, Doctor, incident reports, trace/audit metadata |
| Native capabilities | UI/input/media/Office/scheduler providers when the current OS supports them |
| Windows-specific | WSL, Registry, Windows Sandbox, Windows Event Log/OCR, Outlook/COM |

For the complete generated catalog, see [MCP Tool Catalog](docs/mcp/MCP_TOOL_CATALOG.md). For the broader capability explanation, see [lnwjud capabilities](docs/LNWJUD_CAPABILITIES.md).

## Platform compatibility

The published release selects capability providers for the detected operating system.

| Feature | Windows | macOS | Linux |
| --- | --- | --- | --- |
| Core MCP / files / Git / processes | ✅ | ✅ | ✅ |
| External MCP | ✅ | ✅ | ✅ |
| OpenAI Secure MCP Tunnel client | target-native | target-native | target-native |
| Remote MCP with ngrok | ✅ | ✅ | ✅ |
| Managed browser / CDP | dependency-gated | dependency-gated | dependency-gated |
| Native PDF text provider | dependency-gated | dependency-gated | dependency-gated |
| Automatic Poppler install | Windows x64 | hidden | hidden |
| WSL / Registry / Windows Sandbox | ✅ | unsupported | unsupported |
| Outlook COM | ✅ | unsupported | unsupported |

The authoritative matrix is [Native platform support contract](docs/architecture/PLATFORM_SUPPORT.md).

## MCP connection choices

- **Local MCP:** use the packaged stdio launcher or Desktop loopback MCP endpoint directly. The Local transport starts the local listener without ngrok, a public URL, or Remote MCP OAuth.
- **Remote MCP via ngrok + OAuth:** remains the default/backward-compatible Remote MCP transport. lnwjud owns the protected loopback OAuth gateway and ngrok child runtime.
- **Remote MCP via Cloudflare:** opt-in for a Cloudflare Tunnel/reverse proxy that you manage. lnwjud provides a stable local OAuth-gateway target and verifies the configured public HTTPS origin; it does not claim to create or manage the Cloudflare tunnel.
- **Remote MCP via Custom URL:** opt-in for another externally managed HTTPS reverse proxy. No ngrok token/install is required; the public origin must route to the stable local protected gateway.
- **OpenAI Secure MCP Tunnel:** separate outbound-only OpenAI tunnel path using the verified target-native bundled `tunnel-client`. One lnwjud tunnel endpoint is intended to serve multiple simultaneous ChatGPT chats/workspaces; do not create one tunnel/profile per chat. v4.62.0 explicitly gives the tunnel transport 32 active MCP-request slots so normal multi-chat tool fan-out does not hit tunnel-client's lower default ceiling. If several physical lnwjud hosts (for example Mac + Windows) must be independently selectable, give each host a distinct Tunnel ID/ChatGPT connection: HTTP replicas sharing one Tunnel ID are work-sharing replicas, so a request goes to whichever replica polls it first rather than to a chat-selected host.
- **External MCP servers:** lnwjud can discover supported Cursor/Claude Desktop/custom MCP definitions and keep child MCP servers separate from the first-party catalog.

Connect from ChatGPT web using **Plugins → + → Add custom MCP server**. Choose Server URL + OAuth/DCR for Remote MCP, or Tunnel + No authentication for the Secure MCP Tunnel Runtime API key setup. Create and install the plugin, approve the local OAuth page on the same computer when prompted, and select `@lnwjud` in a supported chat. Legacy Apps workspaces may still use their existing custom-app setup. See the [official OpenAI setup guide](https://developers.openai.com/api/docs/guides/custom-mcp-server), [Thai usage guide](docs/USAGE_TH.md), and [full expanded README](FULL_README.md).

## Durable goals + scheduled continuation / Goal แบบทำงานต่อเนื่อง

The native source embeds the [lnwjud-scheduled-continuation skill](.agents/skills/lnwjud-scheduled-continuation/SKILL.md) in MCP initialization instructions. Use the current connection's advertised tools. File edits and development processes work without Writer Lease.

One authorized task = one stable Goal + at most one Native ChatGPT hourly scheduled task. Start/resume with `run_goal` or `engineering_start_task` and the original goal key. Set `scheduledContinuation: "auto"` only when authorized. Read the latest Goal, prepare the continuation, create/reuse/reconcile the actual host task, and record its real receipt. On each scheduled wake use the exact connector and claim the same continuation before mutations. Workspace Writer Lease is removed; actual active work and permission checks remain.

Checkpoint meaningful milestones and continue until the requested outcome is proven. Confirm all steps, acceptance, required checks and blocking processes. Disable the exact host task, record verified cleanup, then finish the Goal and verify terminal state. For an explicitly existing host-only task, keep its original checkpoint and process identity instead of creating a duplicate Goal.

**ภาษาไทย:** เรียกปลั๊กอิน lnwjud เครื่องที่ผู้ใช้ระบุจริง ใช้ goalKey/continuation/task เดิม บันทึก checkpoint ที่ทำงานต่อได้ ตรวจ process และ CI จากหลักฐานจริง ไม่สร้างตัวตั้งเวลาซ้ำ ไม่ข้าม gate และปิดตัวตั้งเวลาเดิมเมื่อเสร็จครบเท่านั้น ดู [ขั้นตอนปัจจุบัน](docs/CHATGPT_LONG_SESSION.md)

## Documentation

- [Full expanded README / historical detail](FULL_README.md)
- [คู่มือใช้งานภาษาไทย](docs/USAGE_TH.md)
- [macOS installation](docs/INSTALL_MACOS.md)
- [Linux installation](docs/INSTALL_LINUX.md)
- [Platform support matrix](docs/architecture/PLATFORM_SUPPORT.md)
- [Complete capabilities](docs/LNWJUD_CAPABILITIES.md)
- [MCP Tool Catalog](docs/mcp/MCP_TOOL_CATALOG.md)
- [Tool contract](docs/architecture/TOOL_CONTRACT.md)
- [Release process](docs/development/RELEASE_PROCESS.md)
- [Security](SECURITY.md)
- [Contributing](CONTRIBUTING.md)

## Security boundary

lnwjud is intentionally powerful because it operates on the local machine. Tool availability does **not** bypass Active Project scope, permission policy, mutation approval, recovery, host OS permissions, or platform capability gates. Unknown/unsupported platforms and missing native providers should fail closed rather than silently substituting a different OS implementation.

## Community

ติดปัญหา อยากแชร์วิธีใช้ หรือเจอบัค สามารถเข้ากลุ่มพูดคุยได้ที่ [Line](https://url.in.th/rEZiG).

## License

[MIT](LICENSE)
