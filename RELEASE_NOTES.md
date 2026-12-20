# lnwjud release notes

Release history is maintained here for release authoring; the [README](README.md) contains installation and product documentation, while each [GitHub Release](https://github.com/engasnm111/lnwjud/releases) provides the public Highlights, Features, Fixes and downloads.

### What's new in v6.0.10

- **Portable normalized native MCP `tools/list` schemas ([#309](https://github.com/engasnm111/lnwjud/issues/309)).** Inline `$defs`/`$ref`, strip non-standard numeric `format`, `title`, `writeOnly`, `readOnly`, and `$schema`, collapse nullable optionals, replace boolean property schemas, and ensure every object schema includes `"properties": {}` so external connectors like ChatGPT parse and bind native-v6 tool schemas cleanly.

- **Exact `dom_cdp` and browser inspection schemas.** Require `workspaceId` and `action` for `dom_cdp`, while `dom_snapshot`, `inspect_web_app`, `browser_debug_context`, `console_context`, and `network_context` only accept page-inspection parameters without exposing `action` or `selector`.

- **Live MCP tool-list change signals and truthful schema diagnostics.** Advertise `capabilities.tools.listChanged`, emit `notifications/tools/list_changed` when tool preferences or optional groups change, and expose `schemaRevision`, `publishedCatalog`, `publishedSchema`, negotiated `transport`/`protocolVersion`, and explicit `connectorSchema` visibility metadata in `health`, `tool_schema_list`, and `tool_describe`. Clients upgrading from pre-v6 or v6.0.9 that still hold cached pre-v6 schemas should refresh or reconnect their connector and start a new chat.

### What's new in v6.0.9

- Run any of the six workflows in the app or copy instructions for an AI client connected through MCP. Copying leaves the workflow idle. Code review can request an additional review through Codex CLI with separate approval.

- Remove a project from the list while keeping its files, Git history and completed goals. The app checks for active work, takes a backup and asks before reconnecting a returning project to its history.

- Audit CSV and Excel data using multiple key columns. Template reports check the destination, preserve existing cells and formulas, and reopen the new workbook before reporting success.

- Browse MCP call history in Doctor without repeated calls across pages. Review the source and time of diagnostic checks, inspect job evidence and confirm which owned task to stop.

- Preview new files before staging them in Git. Read text, images, Word paragraphs, PDF text by page, Excel worksheets and PowerPoint slide text. Compare staged and unstaged edits separately.

- Restore deleted files from encrypted trash or undo an edit from a checkpoint. Recovery shows checkpoint sizes and keeps the two cleanup actions separate.

- Follow and stop an owned process from the main or detached Live Logs window. After a runtime restart, the viewer reads the new log stream.

- Retry individual dashboard checks and open the relevant settings from Doctor. The MCP status bars show whether the server is listening for requests.

- Recover a stopped Desktop worker after the profile becomes available. On Windows, simultaneous jobs retry lock acquisition without repeating a reservation.

### What's new in v6.0.8

- Track jobs and WSL exit codes in Live Logs → Processes. Stop a selected job and its child processes from the main window or the detached viewer. Pausing or clearing the log leaves jobs running.

- Save progress on goals in secondary active projects. When a client omits the project ID, goal updates use the owning project. File requests such as `read note.txt` rank `read_file` first. Use `fileOffset` in `changed_symbols` to scan later files.

- Compare screenshots without sending both images back to the host. Set `referenceOnly` when capturing each image and use the two IDs in the same session and project before they expire.

- Read batches with per-file errors using `read_many_files`, register a subproject without switching the active project, and recover deleted files from project checkpoints. Compare PDF pages, read local Office files, and query SQLite data in the active project.

- Inspect a managed browser tab by its exact ID and origin. Console and network samples return event counts without request bodies or headers. Use `web_fetch` for a bounded public HTTPS read.

- Discover configured local MCP servers and inspect their tools or resources in separate sessions. Desktop now preserves servers saved as a list as well as older name-keyed entries.

- On supported desktops, inspect controls with `accessibility`, manage windows with `window`, send input with `input_event`, capture images with `vision` and coordinate those actions with `computer_use`. Recheck numbered controls from `vision_annotated_capture` with `ui_target_action`. Windows OCR supports installed language packs.

- Preview a tool request with `dry_run` to check its input format and permission requirements without executing it. On macOS and Linux shell deadlines now apply while draining output from child processes.

- Explore indexed relative imports and reverse dependencies with `import_graph`, `dependency_graph` and `module_graph`. Follow a declaration through candidate importers with `trace_symbol`, rank files with `context_ranking` and inspect declarations with `symbol_context`. Use `discover_tests` and `test_context` to identify tests before running them.

- Inspect the visible registry with `health`, check the runtime platform with `system_info` and get an ordered list of available tools with `execution_plan`.

- **Native dependency security update:** Upgrade `serde_json` to 1.0.157 across the native runtime, desktop, desktop preview and Linux host to address RUSTSEC-2026-0649, RUSTSEC-2026-0650 and RUSTSEC-2026-0659. Existing permission and package-integrity checks remain in place.

- **Native MCP contract drift protection:** Bind every published native tool input schema to its typed runtime decoder, reject mismatched registrations before handler execution, and expose the current catalog fingerprint and version to help diagnose stale ChatGPT action schemas. Refresh or reconnect clients retaining pre-v6 schemas; no legacy shell argument translation or permission changes.

### What's new in v6.0.7

- **Native continuation and Engineering Harness.** Embed current continuation guidance in native MCP initialization, preserve exact task identity and require cleanup on opt-out. Start scheduled Engineering Goals and refresh changed native policy without replacing the Goal or discarding required checks. Preserve implementation validation in mixed documentation/release work; reject completed Goals with pending steps or blockers. Update current native guides and identify historical compatibility evidence.
- **ไทย** ปรับ skill ทำงานต่อเนื่องและ Engineering Harness ให้ตรงกับ native runtime: ใช้ Goal/ตัวตั้งเวลาเดิม ตรวจหลักฐานจริง ปิด schedule เมื่อเลิกใช้ และ refresh policy โดยรักษา required checks พร้อมแยกคู่มือเก่าจากวิธีใช้งานปัจจุบัน.

- **Reliable native profile shutdown.** Wait for outstanding profile-owner references to drain before reporting broker shutdown success. Preserve the real profile lock during shutdown and return an explicit error if an operation still holds it, rather than racing an immediate relaunch.
- **Remove Workspace Writer Lease.** Remove the four lease MCP tools and writer proof input, eliminate persistent lease admission and stale migrated writer records from the native runtime, and stop the TypeScript compatibility gateway from requiring workspace lease ownership. File permission, workspace boundaries, and checks for actual active operations remain independent.
- **Launch lnwjud after interactive Windows Setup.** The Finish page selects Run lnwjud by default, including machine-wide installs; silent updates retain their own relaunch path.
- **Fix Remote MCP OAuth approval and authenticated tunnel HTTP 403 ([#295](https://github.com/engasnm111/lnwjud/issues/295)).** Use a same-origin referrer policy and allow only the validated ChatGPT callback origin for the local form redirect; normalize only the verified active public Host after OAuth authentication. Preserve CSRF, Origin and DNS-rebinding checks. Style approval, error, tunnel sign-in and Watcher pairing pages; update Thai/English connection instructions for the current Plugins UI and legacy Apps.
- **ไทย** เพิ่มการเปิด lnwjud อัตโนมัติเมื่อกด Finish หลังติดตั้ง Windows และนำระบบ Workspace Writer Lease ออก ไม่ต้องขอหรือต่ออายุ lease และไม่ต้องส่ง writer proof เมื่อใช้ MCP; ข้อมูล lease ที่ค้างจากรุ่นเก่าไม่ขัดขวางการทำงานของ native runtime อีกต่อไป

### What's new in v6.0.6

- **Backup errors no longer block startup.** An unavailable backup listing leaves the dashboard and Settings usable, displays a retryable warning, and records only safe diagnostic metadata. Backup availability is no longer mistaken for an empty list.
- **Recover a missing profile pointer without replacing existing data.** Setup and Windows Portable reuse only an unambiguous, verified native generation. Running owners, incomplete migrations, pending update candidates and damaged databases are preserved with a contextual error instead of silently creating a new empty profile.
- **Windows installation scope and shortcuts.** Setup offers Current User and All Users selection, requests administrator permission for machine-wide changes, and enables Desktop and Start Menu shortcuts by default for new installations. Upgrades retain their scope, location and recorded shortcut preferences; failed activation restores the prior shortcut state.
- **ไทย** เปิดหน้าหลักต่อได้เมื่ออ่านรายการ Backup ไม่สำเร็จ พร้อมคำเตือนที่ลองใหม่ได้และไม่แสดงข้อมูลที่อ่านไม่ได้ว่าเป็นรายการว่าง กู้คืนตัวชี้โปรไฟล์ที่หายโดยรักษาฐานข้อมูลเดิมและไม่เลือกข้อมูลที่ย้ายค้างหรือกำลังใช้งาน พร้อมหน้าเลือก Current User / All Users และตัวเลือกสร้างทางลัดบน Desktop และ Start Menu ในตัวติดตั้ง Windows

### What's new in v6.0.5

- **Git status respects Windows directory junction ignores.** Ignored junctions no longer appear as untracked changes in the native Git status, and the MCP project snapshot no longer counts untracked entries as staged. Unignored entries and tracked changes remain visible.
- **Startup Doctor and error diagnostics.** The startup banner identifies the failed request, core checks reject duplicate or missing IDs, and a bounded local journal records diagnostic codes and the current screen rather than raw error messages that may contain sensitive details.
- **ไทย** แก้รายการ Git ที่แสดง Windows Junction ซึ่งถูก ignore และการนับ staged รวมไฟล์ untracked พร้อมปรับ Startup Doctor ให้ระบุคำขอที่ล้มเหลว ตรวจข้อกำหนดหลักอย่างถูกต้อง และเก็บ diagnostic journal แบบจำกัดขนาดโดยไม่เก็บข้อความข้อผิดพลาดดิบ

### What's new in v6.0.4

- **A staged-update preview can read the profile it is replacing.** The update-preview command allowlist now covers `runDoctor`, `getToolCatalog` and `GetLogSnapshot`, `pending_app_update_profile` is cleared as soon as promotion succeeds, a stale `--staged-app-profile` is dropped, and the renderer waits for the activation handshake before it starts runtime work, so an in-app update no longer previews against a profile that has already been replaced.
- **Profile copies and dependency installs survive Unix permissions and stale links.** `copy_generation()` keeps Unix file modes, skips dangling symlinks and lock files instead of failing the whole copy, copies browser profiles completely, and the PDF text provider selects its implementation by the correct platform string instead of reporting an unsupported platform.
- **Single-instance handoff and IPC broker shutdown.** Profile handover during shutdown completes before the new owner attaches, the broker stops gracefully and waits for its respawn, adapters time out instead of blocking the command channel, owner promotion picks the process that actually holds the lock, and a lock directory left behind by a previous run is reclaimed.
- **Tunnel stop and Remote MCP no longer hang the window.** A stop request interrupts the tunnel immediately through a `watch` channel, `drain_and_stop` treats an already-`Stopped` service as success, retries honor the configured limit, ngrok readiness is parsed from its stdout, `active_mcp_url()` ignores finished tasks, the remote MCP worker runs off-lock with a 24s readiness deadline, and a settings merge keeps existing `cloudflaredVersions`.
- **Windows installer, uninstall and autostart ordering.** NSIS uninstall now runs in the right order and prunes obsolete release slots, attempt receipts are discarded or retained for the correct case, `/allusers` is handled alongside `/D=`, the Portable fast path and drive-letter rebasing are applied, the Run key belongs to the executable that actually launched, and factory reset clears its pending-restore marker after the wipe.
- **Desktop refresh and Live Logs keep up with every change.** Overlapping refresh requests are serialized by `RefreshQueue` into one trailing pass instead of being dropped, Live Logs start a new epoch and tell the renderer to clear its buffer, log export is capped at 1,000 lines, MCP readiness no longer sticks at "Setup first", and titlebar dragging follows the platform.
- **ไทย** แก้บั๊กที่พบจากการตรวจทั้ง 4 ด้าน: หน้าต่างอัปเดตในแอปอ่าน Doctor/Tool Catalog/Live Logs จากโปรไฟล์ staging ได้แล้วพร้อมล้าง `pending_app_update_profile` เมื่อโปรโมตสำเร็จ, `copy_generation()` คงสิทธิ์ไฟล์บน Unix และข้าม symlink/lock ที่ค้าง, ตัวอ่าน PDF เลือก provider ตาม platform ที่ถูกต้อง, การปิดโปรแกรมไม่ชนกับ IPC broker และมี timeout แทนการค้าง, หยุด Tunnel ได้ทันทีและ `drain_and_stop` ถือว่า `Stopped` คือสำเร็จ พร้อมอ่านสถานะ ngrok จาก stdout และไม่รายงาน URL ของ task ที่จบไปแล้ว, ลำดับถอน/ติดตั้ง NSIS กับ Run key เปิดพร้อม Windows ถูกต้อง และหน้าจอ refresh/Live Logs ตามทันทุกการเปลี่ยนแปลงด้วย `RefreshQueue`, log epoch ใหม่ และ export จำกัด 1,000 บรรทัด

### What's new in v6.0.3

- **Single-instance activation across Windows reboots and relaunches.** Desktop launches now coordinate an authenticated per-profile single-instance lock (`desktop-instance.lock` / `desktop-instance-v1.json`) with Windows foreground activation handoff, so relaunching via Windows startup/Restart Apps, Tray mode, Portable shortcuts, or staged updates focuses the running Desktop window instead of failing with `CONFLICT: Could not attach to the owner of this profile`.
- **Unmasked startup diagnostics, cold-boot resilience, and Windows Run key hygiene.** Real profile/legacy-database conflicts now surface immediately instead of being masked by attach-fallback retries, cold-boot IPC/WebSocket/STDIO/tunnel startup deadlines are extended with WebSocket Ping keepalive and verified-owner conflict preservation, `start_minimized` reads SQLite read-only before locking, `RuntimeSession` auto-respawns closed workers when clicking Retry, and Windows `launchAtStartup` keeps its release-slot path synced, passes `--portable-root` in Portable mode, and cleans up on uninstall.
- **Improved boot recovery UX and tray safety.** Repeated boot errors are deduplicated, the frameless Windows boot/error screen now includes drag/minimize/maximize/close window controls, background log/activity polling defers until the dashboard loads, and closing a failed boot window exits cleanly instead of hiding to the tray.
- **ไทย** แก้บั๊กรีบูต/เปิดโปรแกรมซ้ำบน Windows ที่เคยขึ้น `เปิด lnwjud ไม่สำเร็จ / CONFLICT` ด้วย single-instance lock ต่อโปรไฟล์ (รองรับทั้งโหมดติดตั้งปกติ, Tray/Start minimized, Portable และ staged update) โดยเรียกและโฟกัสหน้าต่างเดิมขึ้นมาแทน, แสดง error จริงของฐานข้อมูลเดิมทันทีไม่ถูกปิดบัง, ขยาย timeout ช่วงเปิดเครื่อง/IPC/Tunnel พร้อม WebSocket keepalive, อ่าน `start_minimized` แบบ read-only, กู้คืน worker อัตโนมัติเมื่อกด `ลองใหม่`, อัปเดต registry เปิดพร้อม Windows และ Portable `--portable-root` ให้ถูกต้องพร้อมลบตอนถอนการติดตั้ง และปรับหน้าจอบูตบน Windows ให้ตัด error ซ้ำพร้อมมีปุ่มลาก/ย่อ/ขยาย/ปิดหน้าต่างและปิดโปรแกรมจริงเมื่อบูตไม่สำเร็จ

### What's new in v6.0.2

- **Isolated Windows Portable profiles with opt-in migration ([Issue #284](https://github.com/engasnm111/lnwjud/issues/284)).** Portable now keeps its database and state under `lnwjud-portable\profiles\` beside the executable by default so it stays separate from regular Setup installs. When existing `v5.x` or `v6.x Setup` profiles are detected, a first-launch prompt and a **Settings → General** import card stage a verified copy and backup without altering the source profile, and Setup startup with multiple legacy profiles offers a native profile chooser and native Windows error dialogs on startup failures.
- **v5.9.5–v5.9.7 / v6.0.x Windows Setup & Containment upgrade fixes.** Windows Setup now waits up to 15s silently for exiting `5.x` updater processes, matches `HKCU`/`HKLM` (64/32-bit) registrations against the exact `$INSTDIR` before falling back, keeps pinned SHA-256 cleanup entries for `v5.9.5`/`v5.9.6`/`v5.9.7`/`v6.0.0`, verifies `TokenElevationTypeFull` rather than administrator group membership on UAC split tokens, selects `"open"` vs `"runas"` from installation scope, and tolerates an uninitialized `lnwjud-containment` directory on first upgrade.
- **Linux AppImage permissions, cross-OS asset filtering, and 2-step updater confirmation.** Linux AppImage updates now allow private user-group `0775` umasks while blocking shared groups and world-writable modes, release checks match the current platform/edition asset (`Setup`, `Portable`, or `AppImage`) across OSes without letting Windows-only patch releases mask Unix checks, and the top-left version badge requires check -> explicit confirmation before installing while surfacing a one-click **GitHub Releases** fallback button if an in-app install fails, and first-run Guided Tunnel Setup `Start Tunnel` waits for startup settlement and fast-refreshes connecting status instead of falsely showing retry while connecting.
- **Complete 5-OS production builds & macOS bundle icons.** CI now builds, parity-verifies, and packages `win32-x64`, `darwin-arm64`, `darwin-x64`, `linux-x64`, and `linux-arm64` artifacts (with generated `AppIcon.icns`, macOS `Info.plist` usage descriptions, and optional signing/notarization support), and the [README](README.md) documents manual GitHub Releases upgrade steps for `v5.9.5`–`v6.0.1`.
- **ไทย** Windows Portable แยกโปรไฟล์ไว้ใน `lnwjud-portable\profiles\` ข้างไฟล์ EXE โดยอัตโนมัติ พร้อมหน้าต่างถามตอนเปิดครั้งแรกและในการ์ด **Settings → General** เพื่อนำเข้าสำเนาโปรไฟล์จาก `v5.x` หรือ `v6.x Setup` โดยไม่แก้ต้นฉบับ ([Issue #284](https://github.com/engasnm111/lnwjud/issues/284)) รวมถึงเพิ่มหน้าเลือกโปรไฟล์เมื่อพบหลายโปรไฟล์เดิมและหน้าต่างแจ้ง error บน Windows
- **ไทย** แก้บั๊กอัปเดตจาก `v5.9.5–v5.9.7` และ `v6.0.x`: Setup รอปิด process เดิมสูงสุด 15 วินาที, จับคู่ registry `HKCU`/`HKLM` ตามโฟลเดอร์ติดตั้งจริง, เก็บรายการแฮชของ `v5.9.5–v6.0.0`, ตรวจสิทธิ์ `TokenElevationTypeFull` และ scope การขอ UAC, ยอมรับการอัปเกรดเมื่อยังไม่เคยสร้าง store ของ containment service, ผ่อนผันสิทธิ์ `0775` แบบ user-group ส่วนตัวบน Linux AppImage, แยกขั้นตอนกดตรวจกับหน้าต่างยืนยันก่อนติดตั้ง พร้อมปุ่มเปิดหน้า GitHub Releases เมื่อติดตั้งในแอปไม่สำเร็จ และแก้ปุ่ม `Start Tunnel` ในคู่มือตั้งค่าครั้งแรกให้รอสถานะเชื่อมต่อพร้อมรีเฟรชอัตโนมัติแทนการขึ้นลองอีกครั้งทั้งที่กำลังเชื่อม พร้อมปล่อยแพ็กเกจ production ครบทั้ง 5 เป้าหมาย (Windows x64, macOS Apple Silicon/Intel พร้อมไอคอนใน `.app`, Linux x64/ARM64) และคู่มือดาวน์โหลดใน README

### What's new in v6.0.1

- **Windows updates now have a verified release chain.** The v6.0.1 release publishes `NATIVE-PROVENANCE-win32-x64.json`, `latest.yml`, and `portable.yml` alongside the Setup and Portable packages, so the Rust updater can verify the target asset size/SHA-256 and the previous release provenance before installing.
- **Portable update verified end to end.** A v6.0.0 Portable installation checked v6.0.1, downloaded and verified the package, replaced the launcher, restarted into the new slot, kept the existing profile, and reported up-to-date afterwards.
- **In-app What's New for the patch release.** The Desktop release-notes registry includes a v6.0.1 entry, so an updated installation shows the patch highlights instead of the empty state.
- **Clearer updater failures.** Provenance errors now identify the exact verification step that failed instead of only reporting that the published release provenance is invalid.
- **ไทย** รุ่น v6.0.1 เผยแพร่ข้อมูล provenance และ feed สำหรับ Windows พร้อมแพ็กเกจ Setup/Portable ทำให้ตัวอัปเดตตรวจขนาดและ SHA-256 ของไฟล์เป้าหมายกับ provenance ของรุ่นก่อนหน้าได้จริง และทดสอบอัปเดต Portable จาก v6.0.0 ไป v6.0.1 สำเร็จทั้งการดาวน์โหลด ตรวจไฟล์ สลับ launcher รีสตาร์ต และเก็บโปรไฟล์เดิม

### What's new in v6.0.0

These entries describe development changes. Windows fixtures verified installation and rollback. Publication requires the retained runtime and desktop contract checks, installed acceptance, and exact-commit CI artifacts. [Release gate](docs/development/RELEASE_PROCESS.md)

- **Original desktop on Rust.** Tauri embeds the existing React Agent Control Center. Desktop and the Rust MCP launcher use the same native profile.
- **Tunnel updates and recovery.** Auto mode downloads publisher-verified OpenAI and Cloudflare dependencies when needed. While lnwjud owns an active connection, the replacement waits for the user's restart confirmation. Manual mode keeps the user's chosen path. Desktop retries unavailable saved configurations and rechecks the public Remote MCP route during operation. ngrok keeps the last verified public origin for subsequent starts.
- **Separate profile for upgrades.** Windows fixtures staged projects, preferences, and Goal history from tagged 5.x migrations. Setup kept the original profile and restored its launchers and registration during rollback.
- **Desktop and Watcher share live runtime state.** Desktop can attach after a local MCP client opens the profile. Watcher reports the selected projects and can reuse the migrated Windows pairing.
- **Windows containment history.** The managed writer service moves verified, released attempts into checksummed history while retaining their owner and replay evidence. Setup also removes cached 5.x update downloads whose names and SHA-256 digests match official releases. [Issue #273](https://github.com/engasnm111/lnwjud/issues/273)
- **Updater progress and shutdown safety.** Windows Setup, Windows Portable, and user-owned Linux AppImage share the version-badge update flow. Desktop verifies the package digest before reporting a complete download and waits for its runtime to shut down. The update worker verifies renderer startup with a separate profile copy before selection. The installed production update and rollback checks are tracked in the release gate.
- **Workspace Writer release receipts.** Both MCP runtimes return the workspace ID, confirmation of release, and writer generation as structured data. [Issue #275](https://github.com/engasnm111/lnwjud/issues/275)
- **Windows reservation cleanup on disconnect.** The native runtime settles a timed-out reservation as soon as the containment service verifies that the owned process has terminated. [Issue #276](https://github.com/engasnm111/lnwjud/issues/276)
- **Existing hourly Goals can resume after migration.** A recurring wake checks for unresolved workspace work and keeps the existing task and cadence. Goals store progress and completion evidence. Checkpoints use the authenticated owner and current revision. Cleanup requires a receipt for the exact task.
- **ไทย** รุ่น Rust เปิด React Agent Control Center เดิมด้วย Tauri ตัวติดตั้งที่ใช้ทดสอบบน Windows สำรองโปรไฟล์ 5.x และใช้โปรไฟล์แยก พร้อมคืนทางลัดเดิมเมื่อย้อนกลับ การจัดการ Tunnel เก็บพาธ Manual และรอให้ผู้ใช้ยืนยันก่อนรีสตาร์ตการเชื่อมต่อที่กำลังใช้งาน
- **ไทย** Desktop เปิดต่อจาก MCP ที่ใช้โปรไฟล์เดียวกันได้ และ Watcher บน Windows ใช้การจับคู่ที่ย้ายจากรุ่นเดิมได้ เมื่อ Goal เดิมรับช่วงงานรายชั่วโมง ระบบตรวจสถานะงานที่ค้างและใช้ Scheduled Task เดิมต่อ การบันทึก Checkpoint ใช้บัญชีเจ้าของและ revision ปัจจุบัน
- **ไทย** บริการ Windows แยกประวัติงานที่ยืนยันว่าจบและปล่อยข้อจองแล้วออกจากรายการงานปัจจุบัน Setup ล้างเฉพาะไฟล์ดาวน์โหลดอัปเดต 5.x ที่ชื่อและ SHA-256 ตรงกับรุ่นทางการ [Issue #273](https://github.com/engasnm111/lnwjud/issues/273)
- **ไทย** Windows Setup, Windows Portable และ Linux AppImage ที่อยู่ในโฟลเดอร์ของผู้ใช้เริ่มอัปเดตจากเลขเวอร์ชัน ระบบตรวจ SHA-256 ก่อนแสดงว่าดาวน์โหลดเสร็จ และทดสอบการเปิดรุ่นใหม่ด้วยสำเนาโปรไฟล์ก่อนเลือกใช้งาน Desktop ลองเชื่อม Tunnel ที่ตั้งค่าไว้เมื่อเครือข่ายกลับมา และใช้โดเมน ngrok ที่ตรวจยืนยันแล้วในการเชื่อมต่อครั้งถัดไป
- **ไทย** MCP คืนผลการปล่อย Workspace Writer เป็นข้อมูลตาม schema และ runtime บน Windows เคลียร์ข้อจองหลังตัดการเชื่อมต่อเมื่อบริการ containment ยืนยันว่า process ที่หมดเวลาจบแล้ว [Issue #275](https://github.com/engasnm111/lnwjud/issues/275), [Issue #276](https://github.com/engasnm111/lnwjud/issues/276)

### What's new in v5.9.7

- **Windows writer reservations have protected evidence before publication.** If the service cannot authenticate the original attempt, the reservation stays held and the recovery response points to the supported procedure for continuing in an independent Windows environment. [Issue #270](https://github.com/engasnm111/lnwjud/issues/270), [recovery guide](docs/codebase/2026-11-11-windows-writer-recovery.md)
- **Runtime dependency updates check checkout ownership before building.** Generated build files can no longer cause the updater to reject its own checkout before opening a verified dependency PR.
- **ไทย** Windows ลงทะเบียน writer กับบริการ containment ก่อนบันทึก reservation หากยืนยันหลักฐานของงานเดิมไม่ได้ ระบบจะคง reservation ไว้และชี้ไปยังคู่มือย้ายงานไปยัง Windows ที่แยกจากเครื่องเดิม ส่วน workflow อัปเดต runtime dependencies ตรวจไฟล์ใน Git ก่อนเริ่ม build

### What's new in v5.9.6

- **Writer recovery gives the exact blocker and next action.** Windows writer lease acquisition distinguishes an active native attempt from a reservation that needs trusted termination evidence. The host reconciles independently verified reservations even when another still blocks acquisition. An authorized session can read the terminal receipt for a shell task tracked by its Durable Goal. [#265](https://github.com/engasnm111/lnwjud/issues/265)
- **Engineering worktrees use a single checkout identity.** Register a linked worktree at its root to align Git HEAD, the source manifest and shell working directory. The host rejects a parent-bound scope that enters a separate checkout and identifies the required registration. [#266](https://github.com/engasnm111/lnwjud/issues/266)
- **Engineering handoff preserves the checkout and review history.** An exact-goal handoff can verify writer quiescence and bind the transfer to current source. A successor must acquire an authorized lease and revalidate changed evidence. [#267](https://github.com/engasnm111/lnwjud/issues/267)
- **Current installers for Windows, macOS and Linux.** This release includes macOS DMG and ZIP plus Linux AppImage and DEB on x64 and arm64. Windows keeps its one-click flow. Linux AppImage uses separate download and install actions. Linux DEB and community macOS open the matching GitHub package for the platform installer.
- **ไทย:** ระบบกู้ writer reservation แสดงรายการที่บล็อกและหลักฐานที่ต้องใช้ ตรวจผลจบงานของ Durable Goal ข้าม session ที่ได้รับอนุญาตได้ และใช้ Git HEAD กับไดเรกทอรีของ worktree ที่ลงทะเบียนตรงกัน รุ่นนี้มีแพ็กเกจล่าสุดสำหรับ macOS และ Linux ทั้ง x64 และ arm64 โดยอัปเดตตามวิธีติดตั้งของแต่ละระบบ

### What's new in v5.9.5

- **Fixed: the update install screen waited forever.** The pre-install gate treated "no shared activity publisher is running" as "cannot verify activity", so on a normal desktop-only setup (an empty `lnwjud.mcp.activity.v2` lease set) it polled every 250 ms indefinitely and never started the installer. No lease is published unless a STDIO client is running, and a running client publishes before its first tool call, so an empty lease set now counts as idle and the install proceeds.
- **A dead end now reports itself.** When shared activity stays genuinely unverifiable (probe failure, invalid or stale-cleaning lease) for 30 seconds, the attempt ends with a message asking the user to close other programs connected to lnwjud and retry. The install is still refused in that case; it never assumes idle.
- **One manual step for v5.9.3 and v5.9.4:** the defect lives in the app that is already running, so anyone stuck on that screen must install v5.9.5 once from `lnwjud-Setup-5.9.5.exe` (or the Linux package) before the in-app updater works again. Windows x64 and Linux x64/arm64 are published; macOS stays deferred at v5.8.7 for Issue #216 containment acceptance.
- **ไทย:** lnwjud จะติดตั้งต่อเมื่อไม่มีงานอื่นค้างอยู่จริง และถ้าตรวจสอบไม่ได้ภายใน 30 วินาที จะแจ้งให้ปิดโปรแกรมอื่นที่เชื่อมต่อ lnwjud แล้วลองใหม่ แทนการค้างรอตลอดไป ผู้ใช้ v5.9.3 หรือ v5.9.4 ที่ติดค้างอยู่ต้องติดตั้ง v5.9.5 จากตัวติดตั้งหนึ่งครั้ง

### What's new in v5.9.4

- **Fixed: writer reservations stranded by a Windows restart.** A native-bound reservation recorded before the current OS boot can now be reconciled by the authenticated containment service even when the service had persisted its attempt as termination-unknown after its own restart. The service records an interrupted result with exit code 125 — never a successful exit — and only after verifying the exact owner, the original marker timestamp and the absent attempt-named Job. Active runs, import holds, conflicting identities and unprovable records stay blocked.
- **A findable recovery path.** `self_heal_plan` and `recovery_status` now report reservation counts by marker origin and name the supported `workspace_writer_lease_acquire` recovery call (after a full Windows restart) instead of offering only an index rebuild. These diagnostics still never reclaim a reservation on their own.
- **ไทย:** รุ่นนี้แก้ปัญหา writer reservation ค้างข้ามการรีสตาร์ท Windows บริการ containment ที่ยืนยันตัวตนแล้วจะปิดเฉพาะรายการที่พิสูจน์ได้ว่า Job เดิมจบไปแล้วเป็น interrupted/125 และคงรายการที่ยังทำงาน ติด import หรือพิสูจน์ไม่ได้ไว้ พร้อมให้ self_heal_plan และ recovery_status แนะนำขั้นตอนกู้คืนที่รองรับโดยตรง

### What's new in v5.9.3

- **Fixed: the app could not open after a fresh v5.9.2 install.** The stable launcher required an enrolled native update baseline before starting anything, so a normal all-users installation stopped at `UPDATE_LAUNCH_UNVERIFIED`. The launcher now verifies the installed `slots/A` manifest and image hash and starts that slot when the update service has no baseline to launch from. The native update transaction itself stays fail-closed.
- **One-click updates are the intended flow:** one press on the version control checks and downloads, one confirmation of the exact version, then wait for active work, stop the Tunnel, re-check SHA-256, silent install and relaunch. Unattended zero-click installation remains disabled.
- **ติดตั้งแล้วเปิดแอปได้ทันที:** v5.9.2 ที่ติดตั้งใหม่เปิดไม่ได้เพราะ launcher รอ update baseline ที่ enroll แล้ว v5.9.3 ตรวจ slot และ hash ของไฟล์ก่อนเปิด แล้วเปิดจาก slot ที่ตรวจผ่านแทน ทำให้ใช้งานได้ทันที โดยกลไกอัปเดตยังคง fail-closed

### What's new in v5.9.2

- **In-app update installation (Windows x64, Linux x64/arm64):** the top-left version control checks GitHub Releases, downloads the matching package, and asks for one confirmation of the exact version. lnwjud then waits for active work, stops the Tunnel, re-verifies the downloaded file against the SHA-256 recorded at download time, installs silently through the platform installer, and relaunches.
- **Zero-click stays off:** installation never starts without that confirmation, and `config/release-scope.json` records `installationMode: in-app` with `automaticUpdaterEnabled: false`. `scripts/verify-manual-release-scope.mjs` fails the release if any Desktop install path loses its packaged-only operator-confirmation gate.
- **Truthful update status:** a finished download reports that it is ready to install instead of an unsupported message, and the install is refused if the downloaded file changes before handoff.
- **macOS remains held:** no macOS binaries in v5.9.2. Issue #216 still needs native macOS containment acceptance; the source now carries a fail-closed native termination proof path, but it has not been exercised on macOS hardware.
- **Release pipeline:** Windows assets come from the exact-SHA CI build (`windows-release-<sha>`), with `latest.yml`/`portable.yml` published for the in-app updater. The protected signed-baseline pipeline stays staged for a future release once signing credentials are provisioned.

- **ติดตั้งอัปเดตจากในแอป (Windows x64, Linux x64/arm64):** ปุ่มมุมซ้ายบนตรวจ ดาวน์โหลด และขอให้ยืนยันเวอร์ชันหนึ่งครั้ง จากนั้นรอให้งานจบ หยุด Tunnel ตรวจ SHA-256 ของไฟล์ที่ดาวน์โหลดอีกครั้ง ติดตั้งแบบ Silent และเปิดแอปใหม่
- **ไม่มีการติดตั้งเองแบบ zero-click:** ต้องมีการยืนยันทุกครั้ง และ macOS ยังไม่มีการปล่อยไบน์นารีจนกว่า #216 จะผ่านการทดสอบบนเครื่องจริง

### What's new in v5.9.1

- Recovered Goals continue through a newly acquired lease for both reads and mutations. Current lease validation fences cancelled and stale requests.
- A local companion can pair through native workspace approval and consume signed committed Goal status events with durable replay, acknowledgement, credential rotation and revocation. See the [Goal Event API](docs/development/GOAL_EVENT_API.md).
- Goal ที่กู้คืนใช้ lease รุ่นใหม่ทำงานต่อได้ทั้งคำสั่งอ่านและแก้ไข พร้อมป้องกันสิทธิ์เก่าและงานที่ถูกยกเลิก
- Companion ในเครื่องรับ event สถานะ Goal หลังบันทึกจริงได้เมื่อผู้ใช้อนุญาตเฉพาะโปรเจกต์ พร้อมตรวจลายเซ็น รับซ้ำหลังเชื่อมต่อใหม่ และเพิกถอนสิทธิ์

- **Packaged Windows installer safety regression (7 November 2026; unreleased source):** The hosted Windows [development installer run #42384358846](https://github.com/engasnm111/lnwjud/actions/runs/42384358846) at source SHA `f7f5f33c2e7d8d9ab71106a485d2632bb8099c99` passed the real NSIS silent `/currentuser` negative test: installation without authority for the protected service is refused before application extraction or unintended registration. The matching [Draft PR CI #42384163561](https://github.com/engasnm111/lnwjud/actions/runs/42384163561) and [push CI #42384159991](https://github.com/engasnm111/lnwjud/actions/runs/42384159991) also succeeded. This proves only the guarded refusal path, **not** a successful silent update, relaunch, Tunnel restoration or rollback; release trust and native transaction remain unconfigured.

- **Hourly continuation early-wake repair:** A recurring Scheduled Continuation claimed before its first due time now returns a non-mutating `not_due` result. It preserves the exact hourly native task instead of incorrectly requesting a forbidden same-task retime and reporting `CONFLICT`. Focused regression coverage verifies no task update, successor or lease theft; installed recurring-wake acceptance remains separate.

- **Native signed package preflight:** First-install and successor-update verification both authenticate ECDSA-v2 metadata and pin exact Windows NSIS installer, provenance and attestation bundle bytes. Successor checks also enforce accepted baseline receipt, signed predecessor identity, recovery-contract compatibility and anti-replay sequence. This is read-only verification, not installed native permission, Sigstore verification or tested automatic rollback.
- **Fail-closed update handoff:** Invalid local or shared activity snapshots never count as idle, and temporary activity-probe failures resume polling instead of silently stranding the requested install. The native transaction startup verifier now rejects mismatched app-slot/data-generation pairs, including rollback pairings. These are preparatory safety fixes; the production installer remains disabled pending native authority, signed trust and installed E2E acceptance.
- **Unsigned update candidate (development only):** The protected Windows package build produces a source-bound, unsigned baseline manifest or a new update manifest bound to a cryptographically authenticated previous release with pinned package bytes, monotonic release sequence and matching recovery contracts. Both paths stage attested installer/provenance separately. Seven protected CI jobs must pass before source-run preflight accepts that build as observed. Candidate generation does **not** sign packages, enroll a native install or enable automatic updates. Native transaction, secure signer/verifier, installed restart/health and rollback acceptance remain blocking. This is not a published release.

- **Version badge checks GitHub releases:** The top-left version button performs a read-only release check even when the protected native installer is not enrolled. A request made while the updater starts is queued until initialization completes; unsupported installation is reported instead of silently doing nothing.
- **One explicit confirmation for authorized updates:** The guarded update intent can proceed through download and a single exact-version native confirmation before requesting automatic installation. Automatic installation remains disabled on this build because native package authentication and rollback are not yet certified.
- **Single update control:** The top-left version badge checks releases, starts a guarded download when an authenticated update is available, then requests one exact-version confirmation before installation. The duplicate Settings → General update test action has been removed. Unverified native installation stays unavailable. Version-specific changes live in What's New and GitHub Releases, not in README files.
- **Native update safety:** Package acquisition and execution are still blocked without verified native capabilities; application-data rollback, independent health verification, and automatic relaunch remain subject to installed end-to-end acceptance.
- **Writer lease recovery:** Proven-idle same-client leases can be recovered only after an explicitly confirmed recovery request and 60-second stale grace, with generation fencing; ordinary acquisitions cannot seize an active lease, and live/unknown owners remain protected.
- **Fail-closed process search:** If the host cannot verify that a timed-out search subprocess and its descendants terminated, search reports an explicit non-recoverable error rather than presenting partial output as a successful result. macOS now retries transient malformed process-table snapshots and live groups whose newly spawned root identity is not yet observable before any identity-verified signal, but the underlying Windows stop/side-effect race and macOS process containment still require target-native acceptance.
- **Windows Tunnel Lock startup resilience:** The named-mutex helper now permits up to 30 seconds of bounded PowerShell startup headroom instead of 10 seconds on heavily loaded Windows runners, while the underlying mutex `WaitOne` contention limit remains 5 seconds. A delayed-READY regression verifies that no lock is published before the helper is ready; exact-SHA hosted CI acceptance is still required.
- **Windows CI fixture cleanup:** The Durable Shell test fixture now permits up to 30 seconds for bounded native-child directory cleanup instead of failing its Vitest afterEach hook at the same 10-second limit as Windows' own 50 × 200 ms retry window. Cleanup errors remain failures; this does not weaken writer admission or containment checks.
- **Known release blockers (31 October 2026):** Windows process-termination integration previously failed three side-effect-marker cases under load; subsequent 34/34 local tests passed, but the intermittent race is not yet proven resolved. Native updater remains bootstrap-only without production release trust or signed app/data rollback; local v5.9.1 installers are unsigned development artifacts, not a public zero-click release.

### What's new in v5.9.0

**Current v5.9.0 release scope (29 October 2026; not published yet):** This release candidate is **manual-install only** for **Windows x64 and Linux x64/arm64**. Settings → General offers an allowlisted official GitHub Releases link to download updates manually; the title-bar version control is unchanged. Unattended installation is disabled even if a native authority becomes available. Signed update/rollback validation is deferred to a future release. **No macOS v5.9.0 binaries will be published** until Issue #216's native containment is accepted; macOS users should remain on the last supported published version. Earlier full-platform/zero-click hold notes below document the previous scope, not this manual-release scope. See [release scope](config/release-scope.json).

**ขอบเขต v5.9.0 ณ 29 ต.ค. 2026 (ยังไม่เผยแพร่):** เตรียมออกแบบ **ติดตั้งด้วยตนเอง** สำหรับ **Windows x64 และ Linux x64/arm64** โดยมีปุ่ม Settings → General เปิดหน้า GitHub Releases ทางการ ส่วนปุ่มเลขเวอร์ชันมุมซ้ายบนคงเดิม รุ่นนี้ไม่ติดตั้งแบบ Silent/Zero-click แม้มี Native Authority; การทดสอบ Signed Update/Rollback จริงถูกเลื่อนไปรุ่นถัดไป **ยังไม่เผยแพร่ macOS v5.9.0** เนื่องจาก Issue #216 ยังไม่ผ่าน Native Containment Acceptance และต้องไม่อ้างว่าแก้แล้ว ข้อความบันทึกสถานะเก่าด้านล่างเป็นประวัติขอบเขต Release เดิม

**Verification update, 29 October 2026 (source candidate; not published):** Exact-source commit [`df0f1edf`](https://github.com/engasnm111/lnwjud/commit/df0f1edf79b9f8d49c22331a076bcaa0ededeaff) passed both [push CI](https://github.com/engasnm111/lnwjud/actions/runs/40882677336) and [Draft PR #218 CI](https://github.com/engasnm111/lnwjud/actions/runs/40882687632), including Windows/macOS/Linux native contracts and desktop test shards. Windows local canonical verification passed (including 932 desktop tests, 40 acceptance tests and 18 Electron E2E tests); the user-installed Windows test candidate also recovered the 10 earlier `NATIVE_SERVICE_RPC_FAILED` cases (97 passing process tests, 3 skipped). These results establish source/test readiness, **not** the release-only signed updater acceptance. Production update trust roots and signer credentials are not configured, the Windows native update worker reports `TRANSACTION_BOOTSTRAP_ONLY` (no install effects), real signed silent installation, restart/health and application/data rollback have not passed, and native macOS owner-loss-safe containment in #216 remains incomplete. **v5.9.0 remains blocked for publication; v5.8.7 remains the latest published release.**

**ผลตรวจสอบ 29 ต.ค. 2026 (Source Candidate ยังไม่เผยแพร่):** Commit `df0f1edf` ผ่าน CI ทั้ง Push และ Draft PR #218 บน Windows, macOS และ Linux และชุดทดสอบ Windows Local ผ่าน รวมถึง Desktop 932, Acceptance 40 และ Electron E2E 18 กรณี ตัวติดตั้งทดสอบ Windows ที่ลงใหม่ยังทำให้ 10 กรณี `NATIVE_SERVICE_RPC_FAILED` เดิมกลับมาผ่าน (Process Tests ผ่าน 97 ข้าม 3) แต่ยัง **ไม่ใช่** หลักฐานการอัปเดตอัตโนมัติแบบ Signed End-to-End: ยังไม่มี Production Trust Roots หรือ Signing Credentials, Native Updater ยังไม่ติดตั้งจริง, ยังไม่ผ่านการเปิดแอปใหม่/ตรวจสุขภาพ/ย้อนกลับ App และ Data และ Issue #216 บน macOS ยังมีข้อจำกัด จึงยัง **ห้ามเผยแพร่ v5.9.0** ตาม Release Gate เดิม

- **Tunnel Start safeguard (v5.9.0 candidate):** Start stays disabled until the persistent alias is confirmed stopped, preventing a duplicate runtime when saved Tunnel identity is stale. Stop remains available through the verified owner-identity recovery path. This does not change the remote Tunnel.
- **ป้องกันการ Start Tunnel ซ้ำ (candidate v5.9.0):** ปุ่ม Start จะปิดไว้จนกว่าจะยืนยันได้ว่า persistent alias หยุดแล้ว เพื่อป้องกัน runtime ซ้ำเมื่อ Tunnel ID ที่บันทึกไว้เก่า ปุ่ม Stop ยังใช้เส้นทางกู้คืนที่ตรวจ owner และ process identity ได้ และไม่เปลี่ยน Tunnel ระยะไกล

**Historical development preview, 26 October 2026 (superseded scope):** v5.9.0 is not released. Issues #213–#217 and #219 are not collectively accepted: #216 still lacks native macOS containment, and final-source installer/service and cross-platform acceptance remain open. The intended post-implementation update flow asks once for the exact target version, then waits for active work, stops the enrolled Tunnel, installs without further installer clicks, and relaunches the app. **Automatic updates are unavailable in this source build:** the native authority, enrolled package trust, independent health check, and verified application/data rollback are not complete. The updater stays fail-closed until signed end-to-end success and rollback receipts prove that flow. Unit tests, metadata verification, and CI alone do not meet the release gate. See the [current acceptance ledger](docs/codebase/2026-10-20-v5.9.0-issues-213-217-acceptance.md).

**สถานะพัฒนา 26 ต.ค. 2026:** ยังไม่เผยแพร่ v5.9.0 และยังไม่ยืนยันว่าครบทุก Issue; #216 ยังขาด native containment บน macOS ส่วน installer และบริการจากโค้ดสุดท้ายยังต้องทดสอบจริง รูปแบบ updater ที่ต้องการหลังพัฒนาครบและผ่าน signed acceptance คือให้ยืนยันเลขเวอร์ชันเป้าหมายครั้งเดียว จากนั้นรอให้งานจบ หยุด Tunnel ที่ตรวจสอบ owner ได้ ติดตั้งโดยไม่ต้องกด installer เพิ่ม แล้วเปิดแอปใหม่เอง แต่ auto updater ใน source build นี้ยังปิดอยู่แบบ fail-closed เพราะ native authority, การลงทะเบียนแพ็กเกจที่เชื่อถือได้, การตรวจสุขภาพ และการคืน app/data รุ่นเดิมยังไม่ครบ ต้องทดสอบ signed update และ rollback จริงให้ผ่านก่อน จึงจะเปิด auto updater หรือปล่อย release ได้

- **Stale Tunnel alias recovery (v5.9.0 candidate):** When saved settings contain an old Tunnel ID, in-app Stop remains available if the aggregate status says stopped but the persistent alias may still be active. On Windows, explicit Stop and confirmed Factory Reset use the live alias ID only after the pinned native helper verifies the app owner, alias ID/PID, and process identity under the client state lock. The updater handoff remains unavailable until the native transaction authority passes signed acceptance. Automatic reconciliation remains strict. A mismatch without a verified native recovery route fails closed. Start/Doctor Stop still cancels Doctor and waits for its child to exit. Factory Reset retires only the local alias after confirming that it is stopped and its process is gone; it does not change the remote Tunnel. Stopped aliases with historical PIDs keep strict identity checks. Focused source regressions cover these paths; installed signed update and cross-platform acceptance remain pending.
- **กู้ Stop/Reset เมื่อ Tunnel ID เก่าค้าง (candidate v5.9.0):** เมื่อ ID ที่บันทึกไว้เก่า ปุ่ม Stop ยังใช้ได้แม้สถานะรวมแสดงว่าหยุดแล้วแต่ persistent alias อาจยังทำงานอยู่ บน Windows การกด Stop และ Factory Reset ใช้ ID ปัจจุบันของ alias ได้ต่อเมื่อ native helper ที่ pin ไว้ตรวจ owner ของแอป, alias ID/PID และ process identity ภายใต้ state lock ของ client แล้วเท่านั้น updater handoff ยังใช้ไม่ได้จนกว่า native transaction authority จะผ่าน signed acceptance การ reconcile อัตโนมัติยังปฏิเสธเมื่อ ID ไม่ตรง และหากไม่มีเส้นทางกู้คืน native ที่ตรวจสอบได้ ระบบจะหยุดแบบ fail-closed ระหว่าง Start/Doctor ปุ่ม Stop ยังกดได้เพื่อยกเลิกและรอ process ลูกจบ Factory Reset ลบเฉพาะ alias ในเครื่องหลังยืนยันว่าหยุดและไม่มี process เหลือ โดยไม่เปลี่ยน Tunnel ระยะไกล ส่วน alias ที่หยุดแล้วแต่มี PID เก่ายังตรวจ identity แบบเข้ม ชุดทดสอบเฉพาะทางตรวจพฤติกรรมใน source; installed signed updater E2E และ acceptance ข้าม OS ยังไม่ผ่าน
- **Windows native pipe permissions:** Authenticated clients receive specific duplex data rights without server-instance creation rights. Restricted-token regression checks cover denied competing instances and legitimate authenticated data exchange. Installed service and signed release acceptance remain separate checks.
- **สิทธิ์ Named Pipe บน Windows:** ไคลเอนต์รับส่งข้อมูลได้โดยไม่มีสิทธิ์สร้าง server instance แข่งขัน ทดสอบด้วย restricted token ทั้งการปฏิเสธ instance ปลอมและการสื่อสารที่ถูกต้อง ส่วนบริการที่ติดตั้งจริงและ signed release ยังต้องตรวจแยก

- **Writer lease recovery (unreleased v5.9.0):** Foreground and scheduled workers can recover an abandoned same-client writer lease after verified inactivity and a 60-second stale grace. Generation fencing rejects prior proofs, while live or unknown calls block takeover. A command refused before execution now closes its Goal heartbeat. Writer lease renewal and release forward the exact proof to the control handler without putting credentials in activity or audit records. The 17 focused registry tests and independent review pass. Fresh installed-runtime and hosted exact-SHA acceptance remain pending.
- **กู้คืนสิทธิ์ Writer Lease (v5.9.0 ยังไม่เผยแพร่):** งานปกติและงานตามกำหนดการกู้สิทธิ์ที่ถูกทิ้งได้หลังยืนยันว่าไม่มีงานค้างและผ่านช่วงตรวจสอบ 60 วินาที พร้อมเปลี่ยน generation เพื่อปฏิเสธสิทธิ์เก่า คำสั่งที่ถูกปฏิเสธก่อนเริ่มจะหยุด heartbeat ของ Goal และการต่ออายุหรือปล่อย Writer Lease ส่งหลักฐานสิทธิ์ถึงตัวควบคุมครบ โดยไม่บันทึกข้อมูลลับใน activity หรือ audit ชุดทดสอบ registry 17 กรณีและการตรวจอิสระผ่านแล้ว ส่วนตัวติดตั้งล่าสุดและ CI จาก source เดียวกันยังต้องตรวจ
- **macOS fail-closed safety mitigation (unreleased v5.9.0 candidate):** A missing POSIX process group is no longer accepted as proof that `setsid`/double-fork descendants stopped. Until real OS-enforced, owner-loss-safe containment passes macOS arm64 acceptance, new macOS durable shell and managed process-writer launches return an explicit conflict *before spawning*, and existing ambiguous reservations are retained. This temporarily disables these macOS operations; it does **not** close Issue #216 or make v5.9.0 releasable.
- **การป้องกัน macOS แบบปฏิเสธเมื่อพิสูจน์ไม่ได้ (ยังไม่เผยแพร่):** ไม่ยอมรับ Process Group ที่ว่างว่า Process ลูกทุกตัวสิ้นสุดแล้ว; คำสั่ง Shell แบบ Durable และการเขียนผ่าน Managed Process บน macOS จะถูกปฏิเสธก่อนเปิด Process จนกว่าจะมี OS Containment และทดสอบจริงบน macOS arm64 ผ่าน โดยเก็บ Reservation เก่าที่ยังพิสูจน์ไม่ได้ไว้ ฟังก์ชันกลุ่มนี้จึงยังใช้งานไม่ได้ชั่วคราว และ Issue #216 **ยังไม่ปิด**.
- **Verification scope:** Earlier complete Windows verification and installer results cover their dated candidates. The installed candidate passed native service and Restricted-policy checks plus real Tunnel Stop/Start; it predates the final adapter recovery guards and updater work. Current-source hosted CI and a fresh installer require separate acceptance. v5.8.7 remains the published version.
- **Ponytail 5.3.2 (latest stable, 2026-10-21):** Six upstream-pinned document-only coding skills (`ponytail`, `ponytail-review`, `ponytail-audit`, `ponytail-debt`, `ponytail-gain`, `ponytail-help`) are bundled with their MIT licenses and per-skill provenance. The pinned tag is `16352ac229eb08a9598dcae48fe9f2b342567d86`; the eight newer commits on upstream `main` do not modify these six skill files and are not a newer stable release. lnwjud preserves native Goal/Workspace/Global policy and requires exact bundled activation; no upstream hooks, telemetry or plugin binaries are installed. Runtime and packaged acceptance are still pending; see [Ponytail integration](docs/PONYTAIL.md).
- **Windows native-service validation (2026-10-22; full issue acceptance still blocked):** The October 21 `PIPE_LAUNCH_SESSION_CHANGE_FAILED`, empty-output shell and `process_start` failures are historical regression evidence. Direct SHA-256 checks now match the installed application (`bc1ad17daa4189ab7eee60f07e84e1aad3b6bfe0d871333d204168aa760b0ed9`), native helper (`b35992d94ccd8fdeabab6de29abbf0d37e0a5b5997ccb8a0bd18dfb6d6e403a8`) and Pin (`2bce3428ad0e69b4fd28ff7c827ee45296f4ac7d5b520a7cc17ecb7da0d39e5c`) to the candidate package. Protected SCM service is Running; native authority/service 19/19 and PowerShell Restricted authority 7/7 complete with exit 0. Full local Windows release verification also completes with exit 0. The dirty unsigned local candidate is not a signed hosted release; remaining service lifecycle/clone acceptance, independent security review, macOS #216 owner-loss safety and protected exact-SHA CI are still required.
- **Managed task lifetime (#213):** Windows uses the protected native service for process containment and authenticated attempt observations. Installer and service-store ACL checks permit ordinary read/execute access and refuse untrusted mutation grants, correcting the early local installer's exit125. Unknown termination retains its writer reservation. POSIX observation covers the launched process group and inherited pipes; it does not prove that arbitrary escaped sessions have stopped.
- **Repository import publication (#213):** Verify private stage and destination identities before create-only publication. Service migration and installed Windows acceptance remain in progress; do not infer acceptance from older helper-only test results.
- **Engineering Gates (#214):** Derive applicability and readiness from trusted project facts, delivery scope and evidence. Local-only and Worker projects retain the checks that apply to their outputs; desktop release requirements remain enforced.
- **WSL workspace paths (#215):** Support `\\wsl.localhost\Ubuntu\...` and `\\wsl$\Ubuntu\...` with an explicitly selected matching distribution, canonical preview/run cwd, alias-aware project scope and case-sensitive Linux path components. Reject generic network shares and traversal.
- **Writer reservations and capacity (#216):** Await verified POSIX process-group completion and successful reservation release before reporting terminal success. Startup reclaims typed synchronous in-process mutation reservations only after the recorded owner process is proven gone; blocker diagnostics use hashed references without task/client/workspace IDs. Durable shell jobs have their own 16-job budget; other managed writers keep their separate budget and the same global repository-import exclusion. Task lists include aggregate admission diagnostics even when no shell tasks are visible. Legacy unknown and opaque process reservations stay protected and require independent termination evidence for recovery.
- **Native tooling wording (#217):** `native tools` and `native read tools` alone no longer imply native application work or three-platform evidence. Real native components, explicit OS targets and project platform policies retain their gates. Evidence verification rules are unchanged.
- **File-publication contract (#219; documentation only):** [Versioned write_file capability matrix](docs/architecture/FILE_PUBLICATION_CONTRACT_V5_9_0.md) distinguishes atomic create-only final-path publication from temporary-file entries, missing file/parent `fsync`, unavailable ordered native inode receipts and unknown outcome after transport loss. macOS exFAT-specific durability is not attested; ordinary process execution is not an approved native publisher receipt API.
- **สัญญาการเขียนไฟล์ (#219; เอกสารเท่านั้น):** `write_file` แบบ `create_new` ไม่เขียนทับไฟล์ปลายทาง แต่สร้างไฟล์ชั่วคราวก่อนเผยแพร่ผ่าน hard link ไม่ได้รับประกันว่าเกิดไฟล์จริงเพียงไฟล์เดียว ไม่มี `fsync` ทั้งไฟล์และโฟลเดอร์ ไม่มี receipt ของ inode/descriptor และหากการเชื่อมต่อขาดหลังเริ่มเขียนต้องถือว่าผลลัพธ์ยังไม่ทราบแน่ชัด ดูตารางความสามารถตามลิงก์ข้างต้น
- **Updater (unavailable in this source build):** Automatic update installation is unavailable while the native authority, enrolled package trust, independent post-relaunch health check, and application/data rollback with Tunnel restoration lack signed end-to-end acceptance. The intended flow is one confirmation of the exact target version, then wait for active work, safely stop the enrolled Tunnel, install without further installer clicks, and relaunch the app. This flow is not yet available; unit tests, metadata checks, and CI do not satisfy the installed success-and-injected-rollback release gate.
- **ระบบอัปเดต (ยังใช้ไม่ได้ใน source build นี้):** ยังไม่มี auto updater ที่ติดตั้งอัปเดตได้จริง เพราะ native authority, trust ของแพ็กเกจที่ลงทะเบียน, การตรวจสุขภาพหลังเปิดแอปใหม่ และ rollback ของแอป/ข้อมูลพร้อมคืน Tunnel ยังไม่มี signed end-to-end acceptance รูปแบบที่ต้องการหลังทำครบคือยืนยันเลขเวอร์ชันเป้าหมายครั้งเดียว แล้วรอให้งานเดิมจบ หยุด Tunnel ที่ยืนยัน owner ได้ ติดตั้งโดยไม่ต้องกด installer เพิ่ม และเปิดแอปใหม่เอง ขณะนี้ flow นี้ยังใช้ไม่ได้; unit test, metadata check และ CI ยังใช้แทนการทดสอบติดตั้งจริงและ rollback ที่จำลองความล้มเหลวไม่ได้
- **Dashboard startup:** Accept unresolved gate applicability across the preload bridge, preventing `Invalid IPC response` while preserving unresolved evidence.
- **Tunnel Stop:** Preserve large existing Desktop history while retiring a verified stopped stale alias. The shared history is outside the official client removal footprint, so its size no longer blocks Stop. Configuration, secret and health-file checks remain enforced.
- **หยุด Tunnel:** แก้ Stop ล้มเหลวด้วย `unsafe or oversized local artifact` เมื่อประวัติเดิมมีขนาดใหญ่ โดยเก็บประวัติไว้ครบและคงการตรวจไฟล์ตั้งค่า ข้อมูลลับ และ health ตามเดิม
- **ภาษาไทย:** มีตัวแก้และหลักฐานแยกตาม #213–217 และสัญญาเอกสาร #219 แต่ยังไม่ถือว่าทั้งชุดผ่านรับมอบ โดยเฉพาะ #216 บน macOS และการทดสอบบริการ/installer จากโค้ดสุดท้าย รายการที่ยังพิสูจน์การจบงานไม่ได้จะไม่ถูกลบทิ้งอัตโนมัติ
- **ขอบเขตหลักฐาน:** ผล Windows verification และ installer ก่อนหน้านี้เป็นของ candidate ตามวันที่ ไม่ใช่โค้ดล่าสุดทั้งหมด ตัวที่ติดตั้งผ่าน native/Restricted และ Stop/Start จริง แต่สร้างก่อน final recovery guards และงาน updater จึงยังต้องสร้างและทดสอบ installer สุดท้าย พร้อม CI ของ SHA เดียวกัน

<details>
<summary>Historical v5.9.0 candidate evidence recorded on 22 October 2026</summary>

The following original observations cover their dated candidates only. References to the installed or new build are relative to that observation, not the current source. Current acceptance is stated above.

> - **Development status (2026-10-22):** Combined local Windows Setup/Portable and the full, unskipped Windows release verification pass (including Electron E2E 18/18, packaging 89/89, and release-gate 34/34). The installed Desktop executable, protected-service helper, native Pin, and manifest match the newly packaged binaries by SHA-256; the service is running, 19 native authority/service regressions pass, and 7 real authority tests pass under PowerShell `ExecutionPolicy Restricted`. This is an unsigned local build from a dirty checkout, **not a published release**. macOS #216 escaped-session safety, remaining service lifecycle/migration acceptance, independent review and protected exact-SHA hosted Windows/macOS/Linux CI still block v5.9.0. v5.8.7 remains published.
>
> - **สถานะการทดสอบ (22 ต.ค. 2026):** Windows Release Verification แบบไม่ข้ามขั้นตอนผ่านทั้งหมด รวม E2E 18/18, Packaging 89/89 และ Release Gate 34/34; ตรวจ SHA-256 ของตัวแอปที่ติดตั้ง, Native Helper, Pin และ Manifest แล้วตรงกับ Build ใหม่ บริการทำงานอยู่ และ Native Tests ผ่าน 19 รายการ (รวมทดสอบซ้ำ 7 รายการภายใต้ PowerShell Restricted) แต่ยังเป็น Build ในเครื่องจาก Source ที่ยังไม่ Commit และไม่ได้ลงลายเซ็น ต้องแก้ความปลอดภัย macOS #216, ตรวจบริการที่เหลือ, Independent Review และ CI ที่อ้างอิง Commit SHA จริงก่อนปล่อย v5.9.0
>
</details>

### What's new in v5.8.7

- **Published release:** v5.8.7 is officially published with Windows Setup/Portable, macOS (arm64/x64) and Linux (arm64/x64) installers, SHA256 checksums, a release manifest and five platform provenance records. Protected PR #210 merged as `1a0453ed0ef1de4cdf9ce1ba9edee8da0de8426b`; exact-main CI passed all 18 jobs, and Release workflow #38965349765 completed successfully.
- **Tunnel Reset All Settings / persistent alias:** Factory reset reconciles only the verified stopped local `lnwjud` runtime alias through the official tunnel-client command, preserving unrelated tunnels and rejecting running, foreign or unverifiable ownership. Targeted desktop regressions passed; a separate real-notebook post-install smoke test is still recommended.
- **External MCP direct invocation:** Content-only child providers no longer require an invented outer structured-result schema. Direct calls to Playwright, Context7 and codebase-memory-mcp were successfully verified on the v5.8.7 development runtime.
- **Issue #208 — guarded Git import:** Dedicated `git_clone_safe` supports policy-approved, workspace-scoped HTTPS import pinned to an exact commit with native Windows create-only staging, NTFS identity checks, non-replace publication and fail-closed unknown-state recovery. Existing generic Git command restrictions and host authorization remain in force.
- **Native Git stage integrity:** Verify trusted Git HEAD, reject tracked/untracked modifications and concealed index changes (`assume-unchanged` / `skip-worktree`) before publication. The Windows regression suite passed 5/5 after reproducing the original flaw.
- **Issue #209 — write safety:** Strict create-only protection is enforced even under the Full permission profile. Workspace writer leases, global managed-writer admission, `workspace_path_preflight`, and process-lifetime fencing passed targeted and exact-main hosted validation. Explicit recovery of an abandoned same-client writer lease is allowed only when idle ownership is proven; unknown or live work remains blocked.
- **Security boundary:** Safety claims cover untrusted caller input and writers mediated by the lnwjud Gateway. No guarantee is made against arbitrary same-Windows-user/administrator native processes operating outside the gateway; those processes are outside the tested contract.
- **Process startup safety:** Failed pre-spawn process admission releases the reservation; a successfully spawned process retains it until verified zero-active native termination. The 35 process regressions and package typecheck passed.
- **Scheduled Task truthfulness:** Disabled Native ChatGPT continuation was not silently recreated. No recurring native task has been claimed active for this release goal.
- **ภาษาไทย:** เผยแพร่ v5.8.7 อย่างเป็นทางการแล้ว ตรวจ CI ที่ Merge SHA ตรงครบ 18 Jobs พร้อม Manifest, SHA256 และ Provenance ครบทุกแพลตฟอร์ม แก้ Git Import, Strict Create-Only, Writer Lease, Tunnel Reset และ Direct MCP; รับประกันความปลอดภัยในขอบเขต Writer ที่ผ่าน lnwjud Gateway เท่านั้น ไม่ครอบคลุมโปรเซสภายนอกที่ใช้สิทธิ์ Windows User เดียวกัน

### What's new in v5.8.6

- **Engineering Gate checkpoint compatibility (Issue #198):** Publish `checkpoint_goal_engineering` as a second public MCP name with the same strict input schema and authenticated Goal handler as `checkpoint_goal`. Preserve lease/revision comparison, authorization, host-receipt verification, and required-gate enforcement. Alias availability follows the canonical tool, so a user-disabled `checkpoint_goal` cannot be called through the alias.
- **Local wire contract:** The in-memory MCP SDK `tools/list` response contains both names with matching schemas; a direct alias call forwards Engineering Gate updates and review findings to the same Goal service. Existing HTTP inventory-change tests verify notification and refresh behavior.
- **Issue #194:** The read-only audit classification and active Goal reconciliation fixes remain in v5.8.5. This release adds no bypass for required Gates.
- **Connector verification:** After the v5.8.6 update, a fresh connector session advertised both checkpoint tools with the Engineering fields. Direct calls to both names and `get_goal` readback confirmed persistence. Connector display names are chosen by each user.
- **ภาษาไทย:** หลังอัปเดตเป็น v5.8.6 ตรวจใน connector session ใหม่แล้วพบเครื่องมือ checkpoint ทั้งสองชื่อพร้อมฟิลด์ Engineering และเรียกโดยตรงพร้อมอ่านข้อมูลที่บันทึกผ่าน `get_goal` ได้ ชื่อที่แสดงของ connector ขึ้นอยู่กับการตั้งค่าของผู้ใช้แต่ละคน

### What's new in v5.8.5

- **Engineering Harness audit routing (Issue #194):** Classify read-only source audits and reviews of existing deployments or release history as local review work. Detect affirmative delivery actions independently from nearby prohibitions, so explicit requests such as “do not deploy, but publish a release” retain release scope and gates.
- **Existing Goal metadata recovery:** Reconcile an active Engineering Goal from the lease-acquired snapshot when task classification, gate contracts, or requested source scope change, even if the policy digest stays the same. Preserve compatible findings, tracked tasks and gate evidence; mark scope-dependent checks stale when they were completed against a different source scope.
- **Modern MCP HTTP tool inventory:** Keep an endpoint-lifetime availability listener and publish `notifications/tools/list_changed` to subscribed modern clients. Verify that the next `tools/list` reflects the current host state and that listener cleanup follows endpoint shutdown.
- **`checkpoint_goal` schema evidence (Issue #198):** The local SDK `tools/list` response includes the optional strict `engineeringGateUpdates` and `engineeringReviewFindings` fields. `tool_describe` now reports a SHA-256 digest of the schema from the active ToolRegistry and clearly marks the remote connector schema as unavailable. The reported Cloudflare connector transformation/cache remains unverified and is not claimed as fixed by this release.
- **Local verification:** `@lnwjud/application` passed 315 tests across 42 files. `@lnwjud/mcp-server` passed 1,403 tests across 86 files with 3 skipped. Exact-SHA hosted CI, native release packaging, post-publication updater acceptance and the external Cloudflare connector remain separate release gates.
- **ภาษาไทย:** แก้การจัดประเภท Full Audit และการตรวจย้อนหลังไม่ให้กลายเป็น delivery โดยไม่มีคำสั่ง, reconcile Goal เดิมจาก acquired snapshot ภายใต้ lease โดยรักษาหลักฐานที่ยังใช้ได้และ stale เฉพาะ gate ที่เปลี่ยน, และแจ้ง tools/list change ให้ modern MCP client; `tool_describe` แสดง SHA-256 ของ schema จาก ToolRegistry และระบุชัดว่าอ่าน schema ของ connector ภายนอกไม่ได้ จึงยังไม่ยืนยันการแปลง schema ของ Cloudflare

### What's new in v5.8.4

- **Durable MCP Shell ownership (Issue #193):** Correct owner propagation across modern HTTP request replacement and legacy MCP reconnection, including provider/store replacement and retained terminal stdout/stderr/exit receipts. Exact client, session and workspace boundaries still deny unauthorized reads and cancellation.
- **Agent Swarm non-interactive stdin and results:** Close stdin only for Codex CLI executions that receive prompts via argv, keep stdout/stderr piped, and detach running-agent result polling from the start request while preserving explicit swarm cancellation. Local real-process three-agent integration and regression checks pass. Remote Codex model execution remains account/model/quota-dependent and was unavailable during this candidate verification.
- **Checked recipes and Goal authorization:** Keep preview side-effect-free, dispatch explicit recipe steps through the normal ToolRegistry permissions and current Goal leases, and retain per-step completed, failed, skipped or unavailable receipts.
- **Workspace indexing, context and recovery:** Serialize index snapshot updates and return explicit partial/stale/provider error observations. Recovery and handoff keep durable Goal/task evidence when supplemental providers fail.
- **Tool Catalog, native media and Office:** Synchronize the 285 declared built-in tools (273 advertised by default), preserve explicit dependencies and readiness rather than claiming every tool works on every host, improve native ownership, scoped output and terminal-artifact handling subject to platform/provider support.
- **Verification scope:** Windows unit, HTTP lifecycle, Electron/Playwright, build, packaging-contract and release-gate tests ran successfully before publication. Actual platform-specific binaries, independent review, hosted Codex account availability and exact-SHA CI remain separate release acceptance requirements.
- **ภาษาไทย:** แก้ Shell อ่านผลหลังเชื่อมต่อใหม่ตามสิทธิ์, แก้ Agent Swarm ค้างรอ stdin, ตรวจ Workflow/Goal Lease ตามขั้นตอนจริง และทำให้ Tool/Doctor รายงานสถานะ Provider อย่างตรงไปตรงมา

### What's new in v5.8.3

- **Ponytail ULTRA scope clarity (Issue #190):** When the bundled skill was loaded with `goalId`, code edits without `goalLease` report the missing context and give actionable alternatives; unbound edits do not inherit goal-scoped authorization. Regression coverage includes the safe impossible-match `edit_file` probe and sequential `tool_batch`.
- **Doctor history, Results, and Resources:** Present MCP history, Goal Results, and Resource data in readable tables with complete JSON copy actions. Use Gregorian DD/MM/YYYY dates, Asia/Bangkok (UTC+07:00), and a 24-hour clock. Copy ISO evidence timestamps with the Bangkok offset while preserving the instant.
- **Resource diagnostics and cancellation:** Show all tracked Goal tasks, including tasks without CPU or RAM samples. Keep unavailable measurements unknown instead of zero. Show cancellation only for verified, owned, running blocking jobs and require native authorization.
- **Guided Workflows:** Derive Sheet and column choices from the selected workspace-bound XLSX or CSV file, Git branches, and package version. Write explicit mapping generation to a new JSON file and append reports below existing template rows. Keep manual fields and unsupported files visible in Advanced mode.
- **Code Review workflow:** Default `baseRef` to `HEAD` and explain Git branch and commit comparison choices.
- **Release reliability:** Honor version-specific development-preview README highlights when generating release notes so a verified build is not blocked by its preview heading.
- **ภาษาไทย:** ทุกหน้าจอแสดงปี ค.ศ. เขตเวลา Asia/Bangkok และเวลา 24 ชั่วโมง รวมทั้ง JSON ที่คัดลอกเป็น timestamp +07:00; ฐานเปรียบเทียบรีวิวโค้ดมีคำอธิบายและค่าเริ่มต้น HEAD

### What's new in v5.8.2

- **macOS update lifecycle:** Keep the Desktop runtime and IPC available while Squirrel.Mac validates a downloaded update. Only shut down for the native updater's accepted quit.
- **Legacy macOS signing compatibility:** An ad-hoc-signed installation cannot satisfy another version's CDHash-bound designated requirement. Do not attempt an unsafe auto-update. Display Thai/English manual-upgrade instructions; future in-place auto-updates require a stable Developer ID Application signature. See [macOS manual migration guide](docs/INSTALL_MACOS.md).
- **Linux AppImage failure recovery:** Stage a hard-linked backup before electron-updater's unlink-and-move installation. On failure, attempt to restore the original executable; unsupported/DEB install formats still do not self-update.
- **Verification:** Targeted updater regression tests for signature eligibility, rollback after native unlink failure, and localized guidance. Native macOS/Linux release packaging and exact-SHA CI remain independent publication gates.

### What's new in v5.8.1

- **Work Log and shared dropdown overlay:** remove the page-padding scroll reservation and automatic scroll-into-view on dropdown opening. Popup menus stay below the trigger and scroll internally without compressing data tables behind them.
- **What’s New version grouping:** show all installed-or-earlier patch notes within 5.8.x, newest first; switch to 5.9.x at v5.9.0, and group 6.x.x under the same major when v6 arrives. Keep notes scrollable and local.
- **Live Logs Tunnel:** hide Workspace and Session selectors and scoped-clear actions that do not filter Tunnel output. Text search, pause, clear Tab, and export remain; MCP activity and Processes keep their scoped filters.

### What's new in v5.8.0

This release is a substantial functional expansion over **v5.7.4**, whose main fixes were bounded high-risk approval/native-alert dialogs. The features below are based on the `v5.7.4..v5.8.0` changeset, not on plans alone.

- **Six bilingual, review-first task templates:** Project Check, Code Review, Release Readiness, Connection Check, Data Audit and Template Report. Inputs are validated and drafts can be copied to a connected AI; previewing does not schedule or start a Goal.
- **Persistent MCP call observability:** SQLite-backed call correlation, bounded keyset paging, tool/Goal filters and server p50/p95 where samples exist. Unmeasured Tunnel spans and transport identity remain unknown, never fabricated. Goal dropdowns omit Goals without attributable calls.
- **Task Results backed by evidence:** checkpoints, actual completed plan steps, recorded engineering checks, mutation receipts, file hashes and artifact verification. Results dropdowns omit Goals without meaningful evidence; completion does not by itself certify correctness.
- **Safe Goal mutations:** checkpoint restoration and owned-task cancellation require workspace, identity, revision/hash and explicit confirmation checks. A shared service or unknown PID is not treated as owned.
- **Resource sampling:** Windows process working-set memory and lifetime-average CPU for verified owned children, with PID/start-time checks. Desktop main-process metrics are labeled separately and not counted as Goal usage; unavailable values remain unavailable, Goal filters hide unmeasured entries, and tab-scoped refresh is bounded.
- **Context Economy totals:** recorded context bytes and ledger hits are exposed from the running MCP HTTP transport without being presented as per-Goal or per-workspace totals.
- **CSV/XLSX auditing and reports:** typed data analysis, cell comparison and new template-based reports with readback, preserving sources by default. Native advanced Office actions remain provider/host-specific.
- **Git explorer improvements:** recursive untracked-file visibility, searchable/collapsible directory tree, working tree/index/HEAD navigation, familiar Prompt-style text, and safe text/image previews with bounded binary-file metadata.
- **Cross-screen Desktop UI:** consolidate shared fields/buttons/filters, improve Settings select consistency, and anchor searchable dropdowns exclusively **below** their fields (outer scroll room plus bounded internal scroll). Restore preferred font sizing and refine Tools/Doctor spacing, empty results and loading feedback.
- **Command Prism Agent status and Workflow cards:** replace the generic circle with a faceted prism using real states: gold for ready, blue for working, red for stopped/offline, and a reserved neutral gray state with no fabricated lifecycle; add restrained workflow card icons.
- **Modal close glyphs:** override the shared action font-size cascade with a more specific selector so What's New and Tool Detail close symbols render at 25px with 44px targets; apply the same close sizing to guided Tunnel setup.
- **Work Log:** start with all workspaces and improve filtering/search feedback.
- **Persistent Secure MCP Tunnel startup:** avoid repeated connection attempts while the same managed runtime is still starting; use a bounded 45-second real elapsed-time readiness grace before recovery while retaining owner checks and backoff. Connection speed still depends on the tunnel service/network.
- **Bundled `tunnel-client` 0.0.16:** native target preparation and package verification with pinned dependency evidence.
- **Runtime dependency automation:** one managed update PR and conditional branch cleanup instead of duplicate automated updates.
- **Release safety:** behavior-based regression tests for workflow/IPC/Git/resource/tunnel paths and target-native CI across Windows/macOS/Linux. Preserve SHA-256/provenance and signer-state evidence; Windows community builds remain unsigned without a certificate.

**ภาษาไทย — สรุปความต่างจาก v5.7.4:** v5.8.0 เพิ่ม Workflow 6 แบบ, Doctor ที่กรอง Goal จากหลักฐานจริง, ประวัติ MCP/ผลลัพธ์ตาม Goal, RAM และ CPU ของโปรเซสที่ตรวจสอบเจ้าของได้, Context Economy ระดับ Transport, งาน CSV/XLSX, Git tree/preview, ปรับ UI และปุ่มปิด Modal, Work Log, ป้องกัน Tunnel reconnect ก่อนพร้อม, อัปเดต tunnel-client 0.0.16 และระบบตรวจ Release/Dependency PR ตามหลักฐานจริง ค่าไม่มีข้อมูลยังคงเป็น unknown ไม่ใช่ 0

### What's new in v5.7.4

- **High-risk approval details stay on screen across Windows, macOS, and Linux:** the complete command appears in a bounded lnwjud window with its own scrollable detail area. Cancel is focused by default, and closing the window or pressing Escape cancels the request.
- **Other native alerts resist oversized error text:** variable Update, Tunnel, and shutdown error messages are bounded before they reach native dialogs.

### What's new in v5.7.3

- **Engineering Harness verifies real release evidence:** package gates can consume fresh durable-shell artifacts, cross-platform gates bind to the exact commit, and Windows records Authenticode state. Configured production signing must be Valid, while community releases without a certificate may remain unsigned after SHA-256 and provenance checks.
- **Durable Goal continuity is more reliable:** Ponytail ULTRA preserves loaded skill activation across transport-session rotation, and `finish_goal` reports unfinished plan, acceptance, gate, or blocker conditions instead of false stale-CAS conflicts when the revision is unchanged.
- **Serena and external MCP child processes are safer:** a rejected tool call no longer forces a healthy process to respawn, and replacement waits until the previous process is verified stopped, reducing duplicate processes and resource leaks.
- **Linux AppImage startup is more resilient:** the app can start when keyring/secure storage is temporarily unavailable while encrypted secret/checkpoint operations remain fail-closed; the static AppImage runtime also avoids a FUSE2 dependency.
- **Work Log and Live Logs report severity truthfully:** RESULT event type is separated from INFO/WARN/ERROR severity, recoverable states no longer look like hard errors, filters are clearer, and Workspace/Session badges can copy full canonical IDs.
- **Secure MCP Tunnel, Portable, and Recovery are safer:** fresh installs no longer auto-enable persistent reconnect, Recovery adds a 3-day option, bundled `tunnel-client` selection works after clearing a custom override, and stale runtime ownership is cleared only after lnwjud proves no external Tunnel is running.
- **Managed-browser/native foreground coordination is hardened:** `activate_tab`, browser-scoped file upload with Active Project checks, cross-project foreground serialization, and optional postcondition evidence keep native input aligned with the intended tab and target state.

### What's new in v5.7.2

- **Git image diff previews:** the Git page can show before/after images at the real `HEAD → Index` and `Index → Working Tree` scopes, including added/deleted images. Preview payloads are bounded to 4 MB per side, with Fit/Actual Size controls and a clear fallback when Chromium cannot decode a particular image format.
- **Engineering Harness settings persist correctly:** the preload bridge now preserves Harness settings, workspace overrides, and diagnostics, so an enabled Harness no longer appears Off after restarting the app while the saved value is still enabled.
- **Engineering tools are discoverable and Goal-aware:** Engineering Harness primitives are exposed through the tool catalog and bind to the active Goal/lease correctly.
- **Safer rich-text typing:** CDP typing uses native `Input.insertText` for ProseMirror/contenteditable targets and verifies that the DOM actually changed instead of reporting a silent no-op as success.
- **Durable Goal progress stays fresh for Watcher:** lnwjud now instructs every connected worker to checkpoint immediately at step/task/blocker/commit/push/CI/package milestones and at least every 10 minutes during sustained work without a natural milestone, while stale superseded Goals should be reconciled instead of remaining active.
- **Secure MCP Tunnel avoids false Windows Error state:** a temporary PowerShell failure while inventorying local tunnel-client processes/listeners is retried as a transient runtime check instead of permanently flipping an otherwise healthy Tunnel to Error; duplicate/unverifiable process identity checks remain fail-closed.

### What's new in v5.7.1

- **Engineering Harness checkpoint fix:** `checkpoint_goal` now forwards gate updates and review findings to the Goal service. Accepted updates persist in the durable Goal instead of silently leaving the gate state unchanged.

### What's new in v5.7.0

- **Opt in to Engineering Harness:** enable it in Settings and select a preset for coding work. It defaults Off, supports project overrides, and respects existing permissions.
- **Resume substantive work:** Harness reuses durable Goals for plans, intent revisions, checkpoints, acceptance checks, and evidence. Requirement changes stale affected gates while preserving proven work.
- **Guard first-party mutations:** with Harness active, guarded changes require the current engineering task. Scope, permission, recovery, and `goalLease` checks remain in force.
- **Trust the gate status:** pending, failed, stale, or unknown evidence never passes. Local output cannot prove exact-SHA hosted CI or target-native packaging.
- **Keep authorized continuation productive:** workers address actionable failures during the same run. Checkpoints preserve resume context, while live task ownership stays separate from run idempotency.

### What's new in v5.6.6

- **Watcher Goal status is truthful:** an open Durable Goal no longer makes the runtime or orchestrator look busy without an observable in-flight operation. Completed plan steps, acceptance criteria, blockers, and tracked blocking tasks determine whether the Goal is ready for explicit `finish_goal` finalization. No Goal is silently closed just because its checklist reached 100%.
- **Richer read-only Watcher Protocol v1:** active Goal snapshots include completion readiness, phase, bounded objective, acceptance checks, task count, and timestamps. Watcher can show outstanding acceptance checks and detect a quiet open Goal without mistaking a lease heartbeat for progress.
- **Configured plugin names:** Watcher snapshots now include the user-configured MCP server names known to LNWJUD, with connection and lifecycle state. Launch commands, configuration paths, and secrets are never sent. Plugin names from unrelated hosts remain unavailable unless those hosts expose them to LNWJUD.

### What's new in v5.6.5

- **Agent Swarm visibility updates without restarting lnwjud:** enabling or disabling Codex delegation now updates the live MCP tool list. The per-tool `agent_swarm_run` switch still applies, and turning Codex delegation off immediately hides Codex and Agent Swarm tools. Active Desktop HTTP/Tunnel sessions receive the change; local STDIO detects Settings changes written by the Desktop process.
- **Actual invocation verified:** the regression exercises a connected MCP client's `tools/list` and a read-only `agent_swarm_run` list call, not just lnwjud's internal schema registry. The tool remains permission-gated for starting or cancelling a swarm.
- **Simpler setup and recovery:** Settings names both required switches and shows `agent_swarm_run` in its preview. If ChatGPT holds an older app-tool snapshot, refresh or rescan the connected app's tools after saving.
- **Additional fixes since v5.6.4:** Desktop Agent Stop status survives a refresh (#140), and concurrent startup publishes a checkpoint encryption key only after its write finishes (#141).

### What's new in v5.6.4

- **Existing Secure Tunnels recover after restart:** lnwjud updates its local MCP destination when the port changes. On Windows, it checks for an older client using the same lnwjud profile and Tunnel ID and closes it only when its identity can be verified. An unverified client is left alone and shown as an error; restarting Windows is the simple recovery path.
- **ChatGPT setup uses the same Tunnel ID:** choose Tunnel and No authentication for lnwjud's Runtime API key setup. Store the Runtime API key in lnwjud; do not enter it as an OAuth client ID or secret. Refresh an existing connection after updating lnwjud. Secure Tunnel supports private/developer-mode testing, while public plugin submission requires a public HTTPS MCP endpoint.
- **Desktop improvements:** Start/Stop buttons stay disabled while a Tunnel starts, Live Logs preserve event times, and the Git changed-files list grows into available window space.
- **Faster release checks:** CI runs the Windows workspace suite beside the remaining release gate and starts main's target-native package builds beside the test matrix. The aggregate Windows check and exact-SHA release gate still require every result to pass.

Follow the [Thai connection and recovery steps](docs/USAGE_TH.md#5-เชื่อม-lnwjud-เข้ากับ-chatgpt) if ChatGPT still reports a connection error. Remote MCP through ngrok + OAuth is a separate connection method.

### What's new in v5.6.3

v5.6.3 fixes Secure Tunnel no-auth discovery, makes Windows Codex detection resilient to stale PATH state, upgrades the bundled official OpenAI tunnel runtime to v0.0.15, and hardens Recovery storage retention and cleanup.

- **Secure Tunnel discovery contract:** protected-resource metadata candidates now return the empty 404 expected by OpenAI `tunnel-client`'s `sample_mcp_remote_no_auth` profile instead of a `text/plain Not found` body that was parsed as malformed JSON.
- **Verified tunnel-client v0.0.15:** target-native artifacts are pinned by SHA-256 and verified against Sigstore provenance during runtime preparation. The repository dependency workflow keeps checking upstream versions daily; installed clients change bundled tunnel runtime through a normal lnwjud release/update.
- **Codex install fallback on Windows:** discovery checks `%LOCALAPPDATA%\\Programs\\OpenAI\\Codex\\bin` after PATH so the Desktop Requirements view does not falsely report Codex missing when the process inherited a stale environment.
- **Recovery retention includes rotated DB backups:** database snapshots in `retention-archive` now follow the same configured recovery lifetime (30 days by default) instead of accumulating indefinitely.
- **Strict delete-all controls:** Recovery Settings can clear Recovery Trash, checkpoints, or database backups independently after confirmation. Each backend deletes only validated lnwjud-owned recovery artifacts or database rows and preserves unrelated files in those storage roots.
- **CI duplication removed:** process/extensions suites are no longer rerun in each Desktop shard because the same suites remain in the Windows/macOS/Linux native platform contract matrix.

### What's new in v5.6.2

v5.6.2 fixes four reliability issues across the MCP context pipeline, scheduled continuation, and Secure Tunnel UI.

- **Context Economy persists across Modern HTTP requests:** request-scoped MCP server recreation now reuses a transport-scoped Context Economy runtime, so `context_economy_stats` keeps its ledger and repeated context retrievals can produce ledger hits.
- **Binary context stays metadata-only:** `.DS_Store` is ignored by default, and Base64/binary file reads are detected from the file-reader encoding before text-context assembly, preventing long binary payloads from leaking into `workspace_context`.
- **Secure Tunnel transition lock:** Settings now receives the App-level tunnel busy state and disables Start/Stop controls while tunnel start or stop is in flight, preventing repeated-click overlap.
- **Host-safe scheduled claim binding:** Native watchdog wakes can pass their expected `goalId` and `workspaceId` with `claim_scheduled_continuation`; lnwjud validates both identities before liveness or lease mutation while legacy continuation-only callers remain compatible.

### What's new in v5.6.1

v5.6.1 tightens the Watcher integration and fixes the Settings and Git scrolling behavior reported in the Desktop UI.

- **Multi-project / multi-goal Watcher state:** one Protocol v1 snapshot now includes every Active Project, up to 50 active Durable Goals per project, per-project active-operation counts, and per-project sanitized Git state. The existing top-level `goal` and `git` fields remain the selected/primary-project compatibility view for older Watcher clients.
- **More truthful Watcher agent state:** `@lnwjud` is reported independently per active project, and delegated runtime work is tagged with its workspace. LNWJUD also marks observable in-flight tool work as running even when no Durable Goal is active; this still does not claim access to ChatGPT reasoning between tool calls.
- **Last activity age:** Watcher shows the last observed runtime activity time plus a live relative age such as “3 minutes ago” or “2 hours ago”, separate from the transport's last-sync timestamp.
- **Richer Git snapshot:** Watcher receives branch, commit, clean/dirty state, changed-file count, latest commit subject, and latest commit time for every Active Project, while the selected project remains available through the legacy top-level Git view.
- **Pairing page UI:** `http://127.0.0.1:17891/api/v1/pair` renders a local-only copy-friendly Session token page in browsers, while `?format=json` and non-HTML clients preserve the JSON contract. Watcher Web/PWA v0.3.0+ can remember that token for 60 days; packaged Watcher apps keep it in app-local device storage across restarts.
- **Git X/Y scrolling fixed at the ownership boundary:** the Git page no longer nests its content inside a second panel that clips the changed-file list and diff. The page can scroll naturally, the changed-file list owns its bounded scroll area, and Split/Unified Diff panes own real horizontal and vertical scrolling for long files.
- **Settings X/Y scrolling:** Desktop main content owns both horizontal and vertical overflow, nested settings cards no longer clip long content, and the Remote MCP/Secure Tunnel details surface is visually joined instead of behaving like competing nested cards.

### What's new in v5.6.0

v5.6.0 adds the read-only runtime side of **[LNWJUD Watcher](https://github.com/engasnm111/lnwjud-watcher)** and hardens two everyday Desktop workflows: long Git diffs and recurring durable-goal recovery. Users who want the companion Web/PWA, Android or iOS client should start with the Watcher repository for installation, pairing and remote-access setup.

- **Watcher Protocol v1:** authenticated read-only snapshots expose runtime health, the current Durable Goal, milestone states, observable agents/activity and a sanitized Git baseline to the separate Watcher Web/PWA, Android and iOS client.
- **Authenticated realtime readiness:** the Watcher WebSocket is not treated as connected until the runtime validates the token and sends a `ready` acknowledgement. Live activity also triggers a deduplicated authoritative snapshot resync so Goal, Agent and Git state stay current.
- **Pairing and secret boundary:** pairing stays on a separate loopback-only port; production Desktop protects the dedicated Watcher bearer token with purpose-bound secret storage. Watcher exposes no shell, file mutation or MCP command surface.
- **Desktop auto-start:** Watcher API startup/shutdown follows the Desktop runtime lifecycle and remains independent from the MCP gateway and remote-access provider.
- **Git diff X/Y scrolling:** changed-file lists and Split/Unified Diff views use native horizontal and vertical scrolling so long source lines stay readable without squeezing the table.
- **Recurring continuation stale recovery:** an interval `runKey` is idempotency history, not liveness proof. Same-interval retries re-check current worker/blocking-task liveness and may recover a safely stale worker after the bounded grace period while true concurrent duplicates remain fenced.
- **Operator docs:** [LNWJUD Watcher API](docs/WATCHER.md) documents pairing, remote exposure, security boundaries and troubleshooting.

### What's new in v5.5.3

v5.5.3 fixes the recurring Native ChatGPT Scheduled Task connector-binding path so a scheduled wake can reliably resolve the same connected lnwjud connector before claiming durable work.

- **Exact connector identity is carried into new recurring tasks:** when the current chat exposes an `@connector` mention, callers can pass it through `prepare_scheduled_continuation.connectorMention` and the generated task prompt is prefixed with that exact identity.
- **No connector name is assumed:** validation is generic and Unicode-aware rather than tied to `@connector` or any other installation-specific name.
- **Prompt injection surface stays bounded:** connector identities must remain a single validated mention token; whitespace/newline injection is rejected.
- **Claim-before-mutation remains mandatory:** scheduled wakes still call `claim_scheduled_continuation` before user-visible prose or workspace mutation, and transport resolution failure does not terminalize the durable goal.
- **Cadence/lease semantics are unchanged:** one hourly recurring host task is still reused, with the normal 600-second worker lease and existing stale-worker recovery rules.
- **Pre-v5.5.3 host tasks keep their stored prompt:** existing Native Scheduled Tasks are not silently rewritten and must be explicitly recreated or updated to receive the new binding.

### What's new in v5.5.2

v5.5.2 fixes continuation-token lifetime at the modern Streamable HTTP transport boundary, including OpenAI Secure MCP Tunnel, without retaining request-scoped MCP server instances.

- **Cross-request continuation works:** `read_file_page_continue`, `workspace_context_continue`, and `workspace_full_scan_continue` can consume the token returned by the immediately preceding request.
- **Transport-scoped, session-keyed state:** only the small bounded continuation stores outlive a request. Raw UUID tokens remain externally opaque; internal lookup is scoped to the MCP session identity.
- **Bounded one-shot semantics remain:** the existing 10-minute TTL, bounded store capacity, and one-shot `take` behavior are unchanged.
- **Per-request teardown remains authoritative:** the modern HTTP path still destroys each request-scoped `McpServer`/`ToolRegistry`, so the earlier listener retention/RAM-growth lifecycle bug is not reintroduced.
- **Real transport regression:** the integration suite proves token creation in one modern HTTP request and continuation in the next for file paging, ranked workspace context, and full workspace scan, plus wrong-session non-consumption.

### What's new in v5.5.1

v5.5.1 is a Windows startup compatibility patch that removes the packaged Electron main process's dependency on a platform-native ZIP binding.

- **Windows 10 startup compatibility:** runtime ZIP extraction now uses pure-JavaScript `unzipper`, removing the native ZIP `.node` binding that could fail at process startup.
- **Cross-platform ZIP behavior stays guarded:** runtime-tool and tunnel-client ZIP extraction use the same implementation, while pre-extraction validation still rejects traversal, absolute paths, symlinks/special files, encrypted entries, oversized expansion, and duplicate/colliding names.
- **Scheduled wake bundle freshness:** all desktop packaging entrypoints rebuild the recursive `@lnwjud/desktop...` workspace dependency graph before Electron packaging, so `packages/application/dist` cannot silently lag source. The packaged recurring-acquisition branch keeps `currentWakeMayReturn: false` and continues work in the same wake.
- **Persistent Tunnel Runtime replacement is fail-safe:** credential-only reconnects preserve the live managed alias until health/readiness/control-plane checks confirm recovery. A running runtime attached to a different Tunnel ID is not automatically retired because the official tunnel client has no proven ready-before-retire overlap primitive; explicit Stop then Start is required and strict zero downtime is not claimed.
- **Durable mutation ownership is unambiguous:** multiple simultaneous live scheduled-continuation owners in one workspace now fail closed with an actionable conflict instead of selecting one by row ordering.
- **What's New viewport centering:** the portal-backed dialog overlay centers both axes while preserving bounded viewport height, internal scrolling, focus trap, initial focus, Escape close, ARIA semantics, and focus restoration.

### What's new in v5.5.0

v5.5.0 combines the Office Suite, in-app What's New, scheduled-continuation reliability work, connection-resilience improvements, additive Remote MCP transports, and tunnel startup continuity for previously connected users.

- **Semantic Office Suite:** Word, Excel, PowerPoint, Outlook, Calendar, Contacts and Tasks route through one provider-aware runtime. Windows COM readiness is action-level, optional/local/cloud providers fail closed when no verified implementation exists, Graph remains unavailable until real OAuth/provider acceptance exists, and legacy Office aliases remain supported.
- **Office mutation/recovery:** Active Project, dry-run, mutation classification, pre-image recovery and dangerous-action confirmation stay in force. Macro execution stays disabled/unsupported; sending mail or invitations remains confirmation-gated.
- **Real Windows Office acceptance:** `scripts/verify-office-provider.ps1` creates only synthetic `.local-artifacts`, logs every action, enforces bounded per-action timeouts, verifies Word/Excel/PowerPoint create-edit-export workflows, and checks for new orphan Word/Excel/PowerPoint processes. Outlook proceeds into bounded no-send folder/message/draft checks only when its COM status probe proves ready; otherwise the harness records degraded Outlook readiness and skips mailbox mutation. See [Office Suite v5.5.0](docs/OFFICE_SUITE.md).
- **What's New:** a separate `?` beside the version opens exact-version bundled Thai/English notes with keyboard/focus accessibility, while the existing version/update button keeps its original update behavior. See [What's New maintenance](docs/development/WHATS_NEW.md).
- **Scheduled continuation:** wake prompts bind to the connected lnwjud connector, claim before prose/mutation, recover eligible stale workers in the same recurring firing, and do not create/retime replacement recurring tasks on ordinary wakes. Managed-task liveness reads are bounded and fail closed to `unknown`, preventing a non-responsive task provider from hanging `claim_scheduled_continuation` indefinitely or permitting unsafe lease takeover.
- **Long-running connector resilience:** MCP tool calls emit best-effort progress keepalives after 8 seconds and every 8 seconds while still running, reducing idle periods through the connector path without pretending to control browser/network response-stream failures outside lnwjud.
- **Reconnect-result recovery:** after a ChatGPT page/client interruption or missing assistant summary, `session_handoff` reads the active goal or latest terminal Durable Goal and bounded recent durable-task status/output tails. Terminal work is reported from persisted receipts instead of being relaunched merely to recreate the missing summary; task observation remains workspace/session scoped.
- **Search/edit recovery:** `search_text` defaults to ripgrep fixed-string matching, with regex semantics available only through explicit `regex: true`; malformed explicit regex/glob input returns a recoverable structured error. `edit_file` remains exact-only and never fuzzy-edits automatically, but conflict responses now identify multiple/stale/not-found cases, detect CRLF/LF or whitespace drift, include bounded nearby context when available, and suggest re-read/retry.
- **Remote MCP transports:** ngrok remains the default/backward-compatible mode. Cloudflare and Custom URL use an externally managed public HTTPS reverse proxy to a stable protected loopback gateway; Local MCP starts without ngrok/public OAuth. OpenAI Secure MCP Tunnel, OAuth/API-key tunnel flows and Persistent Tunnel Runtime remain separate and supported.
- **Tunnel startup continuity:** a previously configured and started Secure MCP Tunnel starts automatically when lnwjud opens while Persistent Tunnel Runtime remains enabled. First-time setup stays manual, and an explicit Stop remains stopped across app restarts until Start Tunnel is pressed again.
- **DCR/ngrok reliability:** pending Dynamic Client Registration is persisted before registration success so restart-before-authorize does not become `invalid_client`; schema v3 preserves existing trusted clients/refresh grants, and stale ngrok cleanup is limited to processes proven lnwjud-owned.

### What's new in v5.4.3

- **Remote MCP public OAuth boundary hardened:** unauthenticated dynamic registrations and transient OAuth state are bounded, expired state is pruned, and first-use ChatGPT-compatible OAuth clients require an explicit local approval instead of treating redirect-URI shape as identity.
- **Release supply chain is immutable:** privileged third-party GitHub Actions used for release publication and cosign setup are pinned to full commit SHAs, with a repository hygiene regression preventing mutable third-party action tags from returning.
- **PDF archive extraction is containment-safe:** the vulnerable production `extract-zip@2.0.1` path is removed. Archive validation rejects path traversal, absolute paths, symlink/special-file entries, encrypted entries, and duplicate/colliding names before extraction; `pnpm audit --prod` is clean.
- **Multi-file mutations are all-or-rollback:** `apply_patch` and checkpoint restore automatically restore earlier writes when a later write or cancellation fails, and report explicit rollback failure details instead of silently leaving a mixed tree.
- **Workspace writes revalidate at publication time:** guarded writes detect symlink/junction/path swaps between initial validation and the final atomic rename, strengthening the workspace boundary against TOCTOU races.
- **Dashboard idle work is reduced:** the full dashboard snapshot no longer rebuilds every 2 seconds. A 30-second reconciliation fallback is combined with focus/visibility wakeups and immediate refresh after explicit user actions.
- **Durable checkpoints now carry reconstruction-grade resume state:** milestone checkpoints can atomically persist changed files, exact command outcomes, decisions, failed attempts, pending validation, resume prerequisites, state facts, and artifacts. `session_handoff` prefers this checkpoint resume context before Git diff or legacy trackers and surfaces acceptance/checkpoint evidence plus tracked task IDs so a new worker can continue without guessing.
- **Roadmap drafts stay out of product commits:** `docs/roadmap/` is ignored for new draft plans; historical tracked roadmap documents remain historical Git content.

### Historical: What's new in v5.4.2

- **Remote MCP follows and recovers the live Local MCP endpoint:** the Remote MCP gateway no longer captures one Local MCP URL when it starts. Every authorized `/mcp` request ensures the Desktop listener is available and then proxies to its current URL, so automatic-port restart/rebind or transient listener loss continues through the existing public OAuth/ngrok endpoint. If the local listener cannot be started, the gateway returns `503 local_mcp_unavailable`.
- **Remote MCP automatic recovery is single-flight:** unexpected owned ngrok exits schedule automatic reconnect with 2-second exponential backoff capped at 30 seconds. Explicit Stop, Desktop close, and OAuth trust reset cancel pending retries. Manual start, startup auto-start, and reconnect callbacks share one in-flight start operation, preventing overlapping gateway/ngrok creation.
- **ChatGPT-side developer-MCP failures are separated from local permissions:** the Settings connection card now documents the host boundary for “conversation does not support developer MCPs” and empty plugin/tool states when Remote MCP itself is online, avoiding a false conclusion that Windows denied local file access.
- **File-target search and ripgrep error classification:** `search_text` can target one file while keeping ripgrep's cwd at its parent directory. Access-denied/EACCES/EPERM failures are recoverable `PERMISSION_DENIED`; recognized regex/glob syntax errors remain non-recoverable `INVALID_INPUT`; unrecognized process failures remain recoverable `INTERNAL_ERROR`.
- **Persistent redacted internal diagnostics:** unexpected application exceptions still return the generic external `Operation failed` error, but the sanitized diagnostic event is now also flattened/redacted into persistent activity/audit detail so operators can diagnose faults without exposing bearer tokens or other credential text.
- **Persistent tunnel setup/runtime intent hardening:** first-run profile creation no longer gets blocked by a previously started persistent tunnel runtime, and profile configuration preserves the saved `running` / `stopped` desired state rather than implicitly starting a runtime the user had stopped.
- **Durable shell PID reuse and ownership races fixed:** reconciliation uses captured process start identity to distinguish a reused PID, waits a bounded interval for worker-owned terminal metadata, and reports unresolved probe uncertainty without overwriting an already-completing durable result. Strict process-tree identity verification remains in force for cancellation/kill operations.
- **Windows test contention hardening:** `@lnwjud/application` now runs Vitest files with file-level parallelism disabled, matching the existing policy for other filesystem/process/SQLite-heavy packages while preserving existing timeout values.
- **Issue #114 / Windows PowerShell 5.1 native-input compatibility:** `type_text` and `paste_text` enumerate `ToCharArray()` explicitly, and hotkey modifier release uses `[array]::Reverse` with `finally` cleanup rather than the PowerShell-7-only `Select-Object -Reverse` switch.
- **Release accounting:** v5.4.2 packages the post-v5.4.1 hardening above and closes Issue #114. Issue #104 remains associated with v5.4.1.

### Historical: What's new in v5.4.1

- **Issue #104 — Windows MCP localhost, reverse-proxy Host handling, and silent update path:** the loopback HTTP server was hardened for Windows localhost/IPv6 behavior; external hostnames can be explicitly allowed for reverse-proxy/tunnel scenarios instead of depending on manual Host rewriting; and the Windows installer/updater path was hardened against the silent `old-uninstaller.exe` stall reported against v5.3.1.
- **Automatic MCP port selection:** the default local MCP port is now automatic so end users are not asked to understand or manually choose a port during normal setup. lnwjud selects a free port to avoid collisions and preserves an advanced/manual fixed-port override for integrations that require one.
- **Managed browser lifecycle:** browser/CDP support is lazy-started on first use instead of launching Chrome as part of ordinary Desktop startup. Runtime readiness/Doctor state follows that lazy model, so an unused browser dependency does not block unrelated tools while navigation remains available when requested.
- **Shared browser-start cancellation isolation:** concurrent `ensureStarted` callers retain single-flight launch behavior, but each caller owns only its own wait cancellation; aborting one request no longer tears down the shared launch needed by another active request.
- **Global install/update activity coordinator:** app updates, ngrok install/update, and PDF Provider installation feed a shared install-activity coordinator with preparing/downloading/verifying/installing/finalizing phases. Desktop renders a blocking progress modal while these operations are active, preventing conflicting clicks and making long install steps visibly distinct from an application hang.
- **Application/storage seam cleanup:** automation and Agent Swarm services were moved onto domain-owned repository contracts so application code no longer imports concrete storage adapters. Packaging coverage now guards this dependency direction.
- **Release/CI dependency correctness:** Desktop CI builds the actual CLI dependency closure used by the packaged runtime, strengthening release verification against stale prebuilt workspace output.
- **Transient native package download hardening:** `package-native.mjs` retries `electron-builder` up to three attempts only when recent output matches a bounded set of transient network failures (connection reset, timeout, DNS/socket/network interruption). Deterministic packaging/configuration errors still fail on the first attempt. This directly hardens the GitHub release-asset download path that failed Linux x64 main CI during v5.4.1 release preparation.
- **Windows release-test contention fix:** the `@lnwjud/mcp-server` Vitest files are executed with file-level parallelism disabled in the package test command. The default per-test timeout remains 5 seconds; no timeout was relaxed. The two filesystem-heavy tests that timed out under Windows runner contention complete in tens/hundreds of milliseconds when the files are not competing for I/O.
- **Current-chat lnwjud routing:** MCP server instructions now state that supported coding/repository/filesystem/shell/build/test/Git/CI/browser/local-computer work should continue through the exposed lnwjud tools in the current conversation. The contract is capability-based and connector-name agnostic; a regression explicitly prevents hardcoding the local instance name `lnwjud_o`.
- **Published verification evidence:** local validation passed syntax, targeted packaging regression, lint, typecheck, the full 67-file/1050-test `mcp-server` suite, and the 23-test release gate without increasing test timeouts. PR #108 then passed push CI, required Windows authoritative release verification, and GitHub Advanced Security. Final main CI `35584627254` succeeded on commit `e8d26d45953dd13a77559ab0303ad7b7ee022653`, including macOS x64/arm64, Linux x64/arm64 native package verification and macOS 26 compatibility. Release workflow `35586799494` downloaded those exact successful-CI artifacts, re-verified every provenance bundle, aggregated update feeds/manifests, generated release notes, and published v5.4.1 successfully.
- **Issue closure accounting:** v5.4.1 closes [Issue #104](https://github.com/engasnm111/lnwjud/issues/104). Issues #100, #98, and #94 belong to earlier published release lines and are intentionally not re-counted as v5.4.1 closures.

### What's new in v5.4.0

- Native Goal automation is now durable across restart: automation plans, runs, attempts, milestone verification evidence, scheduled wake hints, and exact shell-dispatch recovery are persisted and bound to the owning Goal/workspace/lease.
- Issue #100 is fixed by replacing historical durable-shell launch scans with indexed active-task state plus bounded history reads, preventing latency from growing with months of completed background-task history.
- Automation terminal handling is crash-safe at the Goal boundary: finalize can reconcile `completing` after the root Goal has committed, cancellation linearizes root cancellation before local terminal state, and both paths have direct fault-injection coverage.
- `automation_finalize` is treated as a destructive/opaque mutation because it can stop Goal-owned in-flight requests/tasks. Paused automations no longer receive an `advance` wake hint, and Windows verbatim-argument mode is included in immutable automation dispatch identity and runtime validation.
- The release pipeline publishes only verified target-native artifacts from the exact successful main CI commit: Windows x64 Setup/Portable, macOS arm64/x64 DMG+ZIP, and Linux arm64/x64 AppImage+DEB, together with update feeds, per-target provenance, `RELEASE_MANIFEST.json`, and SHA-256 evidence.
- The Settings Factory Reset action spacing/layout cleanup is included in the published desktop package.

### Historical: What's new in v5.3.1

- Browser CDP navigation now has a dedicated `Page.navigate` decoder instead of passing the method through the `Runtime.evaluate` value reader. Successful requests return a structured acknowledgement containing the requested/complete state plus frame/loader/download fields when present; protocol errors, `errorText`, malformed responses, protected-tab authorization, and raw-error sanitization remain guarded. This resolves Issue #98 where navigation could succeed in Chrome but fail MCP output validation because `structuredContent` was missing.
- Desktop log/session history persists across application restart and is presented with human-readable timestamps. Work Log and Live Log share scope formatting, workspace filters show project name + real path, and clearing a session/workspace/all history also removes any historical entries already loaded in renderer state.
- Factory Reset is staged across restart, clears lnwjud databases/settings/keys/backups/cache/recovery state, and returns to the first-run setup flow without deleting user project directories. Tunnel cleanup now removes only lnwjud-owned artifacts from the shared tunnel-client directory and preserves unrelated profiles/files.
- The first-run and Settings connection UX now calls out ChatGPT Plugin Developer mode and provides direct entry points for ChatGPT Plugins, tunnel creation/settings, Runtime API keys, and ngrok setup. OAuth-connected states avoid redundant API-key guidance.
- Text inputs no longer lose focus after each character during dashboard refresh. Startup LogHub replay drains the bounded historical tail in one synchronization pass rather than advancing only 64 KiB every 500 ms, avoiding multi-second catch-up delays after restart.
- Activity-session summaries are loaded from persistent audit history once and then updated incrementally as new MCP activity arrives, removing the unbounded `GROUP BY` audit scan from the 2-second dashboard refresh loop.
- Shared skill routing centralizes intent-based skill selection/preflight so Serena and other skills follow one runtime path. The release also retains the v5.3.0 MCP lifecycle/RAM-leak and crash-diagnostic hardening.
- GitHub Actions checkout/setup-node runtimes were moved to their Node 24-capable major versions. The optional Dev Windows Installer workflow is now `workflow_dispatch` only; ordinary `dev` pushes never build or upload installer artifacts unless a maintainer manually dispatches that workflow.

### Historical: What's new in v5.3.0

- Issue #94's catastrophic RAM growth is fixed at the causal lifecycle boundary: every successful modern HTTP request now closes its per-request `McpServer`, and `toolAvailabilityService` subscriptions are released from both product-level and underlying protocol close paths so completed requests cannot retain `ToolRegistry`, schemas, and closures.
- Context/file pagination continuations now have bounded retention and expiry as secondary memory hardening; the direct regression repeatedly serves modern requests and requires tool-availability listener creation/closure to remain balanced.
- Desktop crash/session diagnostics persist a bounded heartbeat state across restart. A recent unclean previous session is classified only when stronger current local-tool/tunnel failure evidence is absent, so an old crash does not dominate unrelated later incidents. Local-only Crashpad metadata uses bounded dump retention and reports main/renderer/GPU/utility process memory evidence without exporting raw heap dumps. A local bounded runtime history samples once per minute and retains at most 360 samples (about six hours), including main RSS/V8 heap/external/ArrayBuffer memory, total and per-Electron-process-type working/private bytes and CPU, system free/total RAM, event-loop utilization, active Node resource-type counts, retained LogHub line/byte/dedupe counters, MCP call/error/in-flight telemetry, and the live `toolAvailabilityService` listener count.
- The Desktop source target uses Electron `45.0.0-alpha.7` for v5.3.0 so the packaged Windows runtime carries `electron_wer.dll` alongside local-only Crashpad/session diagnostics. Crash reports remain local and bounded with uploads disabled. The async clipboard integration remains covered by the Desktop typecheck/build on this runtime.

### Historical: What's new in v5.2.1

- Git status uses normal untracked reporting, so an untracked directory is represented once instead of expanding every descendant. Dashboard summaries use Git numstat only and defer bounded untracked-file reads until the user opens that file's diff.
- Backup-manifest and portable-scheduler discovery process filesystem-derived lists without unbounded concurrent reads.
- Git and automatic context discovery ignore `artifacts/` alongside existing build/cache directories, while explicit reads remain available.
- The v5.2.1 runtime contract contained **253 total MCP tool definitions**, with **241 advertised by default** and **all 253 advertised when Codex Delegation plus Agent Swarm is enabled**.

### Historical: What's new in v5.2.0

- Remote MCP no longer converts an ngrok URL observed at runtime into persistent launch configuration. A reserved Static/Custom Domain is now explicit configuration, schema-v1 learned origins migrate without pinning, and `--url` is omitted when no domain was deliberately configured.
- Incident capture now carries a bounded, sanitized tail of persisted desktop crash/lifecycle history across restarts.
- The External MCP idle sweeper no longer wedges when its first pass runs before the session deadline; a deterministic regression now proves the next pass closes the idle session, strengthening the reported main-process CPU/idle cleanup path.

### Release details

The v5.2.0 runtime contract contained **253 total MCP tool definitions**,
with **241 advertised by default** and **all 253 advertised when Codex Delegation
plus Agent Swarm is enabled**. The 12 Codex-backed delegation front doors are opt-in;
the default surface still exposes every other current first-party definition. The earlier v4/v5 tool-count snapshots remain
historical compatibility baselines rather than the current release contract.

### Historical: What's new in v5.1.1

- The MCP idle sweeper now skips a settled connection queue during close and waits only when a call is actually in flight, preventing intermittent Serena/External MCP processes from surviving their idle deadline while preserving bounded shutdown grace for active calls.

### Historical: What's new in v5.1.0

- Completed process history is capped at 32 terminal records, each completed output buffer keeps only its newest 256 KiB, and stale service/Desktop ownership entries are removed after the underlying process disappears.
- Live Logs strip terminal ANSI/VT control sequences at shared log and audit-detail boundaries before rendering, copy, or export. Every main-process source now has both an 8 KiB per-line ceiling and an 8 MiB retained-byte budget, while each renderer window has a 24 MiB serialized-payload budget.
- External MCP lifecycle is in-flight aware and reconciles settings immediately: pending connects are aborted during shutdown, POSIX stdio runs under an owned `setsid` process group, Windows uses verified `taskkill /T /F`, stale sessions are disconnected on config changes, and `mcp_list`/Doctor surface `termination_unverified` when the tree cannot be proven gone. A ten-cycle production stdio soak is included; target-native package gates remain the evidence boundary for an every-architecture claim.

### Historical: What's new in v5.0.2

- Codex Delegation OFF now makes all Codex-backed entry points system-ineligible: the six `codex_*` tools, `agent_swarm_run`, `delegate`, `delegate_status`, `delegate_cancel`, `delegate_result`, and `parallel_delegate`.
- Per-tool availability overrides cannot re-enable those tools while Codex Delegation is OFF, and Desktop readiness uses the same shared classifier as the MCP registry.
- The v5.0.2 registry remains 253 total definitions, advertises 241 by default, and advertises all 253 when Codex Delegation plus Agent Swarm is enabled.

### Historical: What's new in v5.0.1

- Tunnel incident exports move to schema v2 and preserve sanitized process-exit, restart, OAuth-refresh, transport/network, client-version, and tunnel-log evidence for real disconnect diagnosis.
- Persistent tunnel supervision records restart attempts/outcomes and last known process identity; native-managed runtimes report unavailable exit metadata explicitly instead of inventing it.
- Windows tunnel-client version inspection falls back to `--version` when executable file metadata is unavailable.
- UI/log copy and incident evidence share the Asia/Bangkok 24-hour timestamp contract, while incident JSON carries explicit timezone and offset-aware timestamps.

### Historical: What's new in v5.0.0

- Durable Goal state now exposes a user-facing plan projection, explicit acceptance criteria/evidence, and completion gates.
- `userIntentRevision` makes newer accepted user steering authoritative and retires stale non-terminal generated delivery work.
- Durable delivery receipts model reserved, attempted, ambiguous-dispatch, confirmed, completed, cancelled, and retired states without blind retry.
- Context Capsules persist bounded immutable compact/resume summaries including objective, steering, completed/remaining work, decisions, validation, changed files, artifacts, blockers, and next action; they never store private chain-of-thought.
- `session_handoff` prioritizes Durable Goal + latest Context Capsule, then Git/workspace state, with the old phase tracker only as optional fallback.
- ChatGPT continuation remains host-native: lnwjud never uses browser/DOM clicking, typing, scraping, or automatic new-chat creation as the compact/resume transport.
- Bounded iteration has explicit limits and stale-intent fencing, while context pressure is reported as an estimate unless the provider exposes exact usage.
- Settings multiline fields preserve draft newlines, and `LSP Commands — LANGUAGE=COMMAND` accepts incomplete draft text such as `typescript=` until validation/save.
- The v5 release registry has 253 definitions, 241 advertised by default, and all 253 with Codex delegation plus Agent Swarm enabled.

### Historical: What's new in v4.70.1

- Work Log and Live Logs progressively render bounded batches while scrolling, and Recovery Trash/checkpoint/backup lists use the same pattern to avoid mounting large histories at once.
- Desktop startup begins a fresh visible log session while preserving SQLite audit history and existing file-backed log history; old tunnel/MCP file bytes are no longer replayed into the new UI session.
- Work Log and Live Log exports default to `.log` with optional `.txt`, structured headers, numbered records, localized readable fields, spacing, and retained technical metadata/full target detail.
- Persistent Tunnel Runtime is grouped inside the Tunnel settings block so Remote MCP & Tunnel presents OAuth and Tunnel as the two top-level connection methods.

### Historical: What's new in v4.70.0

- Full ECC provider integration inventories and selectively loads pinned ECC agents, skills, command shims, layered rules, hooks, workflows, MCP templates, instincts, and resources while lnwjud remains the permission/security/durable-goal authority.
- ECC Memory Vault support exposes create-only unreviewed `ecc.memory.v1` save/search/read/doctor operations with bounded lexical retrieval, completeness checks, explicit user-scope opt-in, and no automatic policy promotion.
- AgentShield is bundled at the pinned runtime version and exposed through a bounded JSON-only security scan that cannot auto-fix, widen network scope, or execute imported ECC hooks/workflows.
- Native Windows/macOS/Linux packages materialize ECC and AgentShield into verified app resources with third-party notices, license evidence, and SHA-256 provenance instead of relying on ambient global installations.
- The v4.70.0 MCP contract contained 242 total tool definitions, 235 advertised by default, and all 242 with Codex delegation plus Agent Swarm enabled.

### Historical: What's new in v4.62.2

- Doctor treats Secure MCP Tunnel as not applicable when OAuth-protected Remote MCP is the active remote transport, so unused tunnel runtime/auth/health checks no longer appear as errors.
- Community macOS packages use dedicated ad-hoc Electron entitlements: hardened runtime remains enabled while `disable-library-validation` is scoped to Electron main/helper process signatures. Developer ID mode retains normal Library Validation and one Team ID.
- CI keeps macOS 15 as the package-build floor and reuses the exact produced DMG/ZIP bytes on `macos-26` (arm64) and `macos-26-intel` (x64) for provenance, signing-policy, LaunchServices, and packaged-app smoke verification.
- Ponytail FULL recognizes the canonical bundled `skills_read` response as activation evidence when it carries the active workspace/goal scope, eliminating the repeated load-then-block loop shown in Work Log.
- The previously uncommitted cross-platform capture/computer-use delta is carried forward: native window/display capture, DPI-aware coordinate mapping, Electron capture fallback, and MCP image delivery are included rather than left as a dirty local-only change.

### Historical: What's new in v4.62.1

- Preserves real External MCP child-tool errors through the SDK boundary by issuing raw `tools/call` requests instead of SDK `callTool` output validation; `isError: true` results reach lnwjud unchanged while successful structured output and the MCP result envelope remain validated, including a regression for the exact Issue #53 failure path.
- Delivers native Vision screenshots as first-class MCP image content while removing duplicate Base64 blobs from the parallel text/structured metadata representation.
- Validates Windows Vision PNG bytes before returning them, includes byte-length/SHA-256 integrity metadata, and fails closed in the MCP result mapper on malformed/truncated/dimension- or checksum-mismatched image payloads.
- Keeps Work Log and Live Logs search stable while live dashboard polling continues by freezing workspace metadata together with the row/line snapshot; background refreshes no longer retrigger full-detail search or alternate the UI between results, loading, and empty states.
- Preserves External MCP child `CallToolResult` image/text blocks through `mcp_call` so screenshot-producing Serena/custom MCP tools reach the calling model as actual image content rather than flattened JSON.
- Makes Windows `vision:capture_window` resolve natural app-name selectors to a visible non-minimized HWND when an app exposes multiple helper windows, while returning explicit window-state errors instead of generic `Operation failed` failures.
- Keeps explicit Tunnel Stop intent authoritative over Auto Reconnect: a stopped runtime no longer flips to an unrelated duplicate-start error merely because an external liveness probe is temporarily unverifiable, while a later explicit Start still refuses to launch a possible duplicate.
- Keeps expected managed-runtime warm-up retries out of the red Home error surface: the UI remains in its normal starting state until the Tunnel is ready, while real terminal/operator errors still render as alerts.
- Removes legacy manual-code consent from the ChatGPT Business custom-app path without trusting a public callback URI by itself: exact supported `chatgpt.com` OAuth callbacks are completed through DCR + Authorization Code + PKCE plus a one-time browser handoff to an ephemeral `127.0.0.1` Desktop approval listener; unsupported or spoofed redirects fail closed with `403 access_denied`.
- Simplifies Home around one **ChatGPT Connection** surface: Remote MCP OAuth is the primary path, Secure MCP Tunnel is nested as an advanced option, disruptive Desktop Agent actions move into an overflow menu, the sidebar reports `Desktop Agent · <OS>`, and the redundant `MODE / WORK` card is removed.
- Protects the Remote MCP public HTTPS origin across Desktop restarts and upgrades by using ngrok's assigned development domain, remembering the first observed origin in encrypted Remote MCP state, and reusing it through ngrok `--url` on later starts instead of silently changing the ChatGPT endpoint. A purchased/custom domain is not required; custom domains remain optional. Re-saving the ngrok authtoken deliberately clears the remembered origin so an intentional account/domain change can be learned safely.
- Hardens Secure Tunnel for simultaneous chats by explicitly setting `MCP_MAX_CONCURRENT_REQUESTS=32` instead of tunnel-client's default 10 and by exercising three real MCP sessions with a 12-request concurrent burst on the shared Desktop listener. Multiple chats on one lnwjud host share the same Tunnel normally; independently targetable Mac/Windows hosts should use distinct Tunnel IDs/ChatGPT connections because HTTP replicas sharing one Tunnel ID receive queued work from whichever replica polls first.
- Changes Recovery Trash/checkpoint automatic cleanup so users who have **never configured retention** start at 30 days, while every existing saved choice—including `Never` (`0`)—remains unchanged.
- Added ad-hoc normalization and mixed-Team-ID rejection for macOS packaging. Issue #59 later showed that v4.62.1 still failed on macOS 26 because an ad-hoc Electron process had no shared Developer Team ID for Library Validation; v4.62.2 supersedes this behavior with scoped ad-hoc entitlements plus an exact-artifact macOS 26 gate.
- Adds mapper, External MCP bridge, MCP HTTP transport, and Windows native bridge regressions for image-content delivery and window targeting.

### Historical: What's new in v4.61.0

- Freezes Work Log and every Live Logs tab to a stable snapshot while search text is active so new events cannot insert themselves into or reorder the list during inspection. Clearing search resumes the newest live feed; Live Logs Pause/Follow uses the same freeze contract instead of only suppressing auto-scroll.
- Finalizes durable shell tasks from the direct command's terminal state with bounded stdio draining, preventing detached descendants with inherited pipes from leaving completed work reported as running.
- Fences External MCP shutdown against pending child connections so a child that finishes connecting after `McpSessionManager.close()` is closed rather than registered again.
- Makes Windows Event Log runtime-contract verification deterministic and translates supported Windows working directories for WSL execution.
- Hardens secret recovery, SQLite close ownership, tunnel terminal/restart deduplication, Doctor applicability, and bounded/path-guarded Git diff behavior.
- Expands the v4.56.2 External MCP, timestamp, and responsiveness fixes into a broader Windows/macOS/Linux hardening pass.
- Adds the native Ponytail coding policy with `OFF / LITE / FULL / ULTRA` modes (default OFF), `Current Goal > Workspace > Global` resolution, exact bundled-skill activation before code mutation, matcher-independent loading, session-only suppression, and fresh bundled review enforcement for FULL/ULTRA durable coding-goal completion. Full Bypass remains an authorization mode and does not bypass this correctness gate.
- Selects bundled runtime dependencies by exact platform/architecture tuple, updates the official OpenAI `tunnel-client` to `0.0.14`, keeps ripgrep at `15.2.0`, and updates the Windows Poppler package to `26.07.0-0`, with pinned verification and fail-closed packaging.
- Hardens macOS package verification around the real DMG install boundary, LaunchServices startup, nested code signing, Team-Identifier expectations for Developer ID builds, and ad-hoc development signing semantics.
- Makes ngrok detection/runtime handling cross-platform while exposing automatic installation only where lnwjud has a verified host installer path; unsupported installer actions are hidden instead of presented as working.
- Audits MCP discovery/config naming, recovery/checkpoint/backup paths, secure-storage boundaries, tunnel profile paths, executable resolution, browser/CDP paths, and tool/provider composition for target-platform semantics.
- Extends deterministic cross-platform release scenarios beyond the original 100-case baseline to a growing 350+ scenario suite, in addition to full workspace, packaging, release-gate, and native CI validation.

### Historical: What's new in v4.56.2

- Fixes External MCP protocol compatibility by auto-negotiating child-server protocol versions instead of requiring every external server to support MCP `2026-07-28`; legacy/2025-era servers such as Serena and modern `2026-07-28` servers are both covered by real stdio regression tests.
- Keeps lnwjud's own inbound/local MCP `2026-07-28` contract unchanged. A successful External MCP connection plus `tools/list` discovery is shown as ready at the transport/catalog layer, while child-server permission, profile, cancellation, and dry-run metadata remain undeclared/unverified; `mcp_call` remains an opaque dangerous boundary under the existing approval policy.
- Standardizes user-facing timestamps across Desktop UI, copied/exported Live Logs, Work Log details, Doctor, Recovery, Settings, and related surfaces using the selected Thai/English locale while preserving raw machine timestamps internally.
- Hardens Desktop responsiveness under heavy search/log traffic: ripgrep output capture is bounded and stops after enough results are collected, while renderer log events are de-duplicated, retained within fixed limits, and flushed in batches instead of copying the full log buffer for every event.
- Adds regression coverage for high-volume search termination, bounded log buffering, timestamp formatting, real legacy/modern External MCP stdio negotiation, and a real installed-Serena smoke check during release preparation.

### What's new in v4.56.1

- Fixes Windows startup after upgrading a profile with legacy DPAPI/SecureString secrets: the native migrator now reads the checksum filename actually shipped in the installer.
- Preserves integrity verification, existing encrypted data, and migration backups. Adds native-helper and real legacy-profile startup regression tests.
- Keeps macOS/Linux on the shared release version; Windows migration remains a no-op on those platforms.
- If v4.56.0 cannot open to update itself, install v4.56.1 manually over the existing installation. Do not delete the profile or secret files. A narrowly scoped v4.56.0 recovery script is available at `scripts/repair-windows-4.56.0-startup.ps1`.

### What's new in v4.56.0

#### Target-native macOS/Linux release foundation

- Adds target-native macOS and Linux Desktop packaging for arm64/x64 where the native host, runtime tools, Secure MCP Tunnel client, launcher, permissions, and release evidence are built and verified on the target operating system.
- Keeps Windows Setup and Portable packaging in the same release contract while moving secret persistence to Electron secure storage and isolating legacy Windows migration in a native helper.
- Publishes one exact-commit release set with per-target provenance and SHA-256 evidence, Linux architecture-specific updater feeds, and a merged macOS feed that selects the correct zip for Intel or Apple silicon.
- Reports Windows-only WSL, Registry, Sandbox, Outlook/COM, and PDF provider surfaces as unsupported on macOS/Linux instead of emulating them with an unsafe fallback.

#### Remote MCP OAuth / ChatGPT DCR compatibility hotfix

- Carries forward the v4.55.1 ChatGPT OAuth Dynamic Client Registration fix in the v4.56.0 release candidate.
- Accepts ChatGPT-style client metadata, including public clients and `client_secret_post`, and validates the generated client secret at the token endpoint.
- Returns explicit OAuth 4xx metadata/redirect errors for malformed or unsupported registration requests instead of an internal-server failure, with regression coverage for Authorization Code + PKCE.

### What's new in v4.55.0

#### Comprehensive runtime hardening

- Tool contracts now use strict per-tool input schemas, structured output schemas, modern annotations, and one authoritative registry projection across MCP registration, discovery, Doctor, schema inspection, and generated documentation.
- Modern MCP Tasks extension support (`io.modelcontextprotocol/tasks`) maps eligible long-running work to stable task lifecycle semantics while keeping legacy core Tasks isolated to negotiated legacy clients.
- Batch/delegate execution now uses bounded concurrency, deterministic per-item outcomes, cancellation propagation, and partial-failure isolation instead of allowing one sibling failure to collapse unrelated successful work.
- Cache/context-economy accounting, catalog/index invalidation, per-tool telemetry, and W3C trace context are unified so runtime metrics reflect actual work rather than disconnected counters.
- External MCP/plugin/skill trust boundaries now carry collision-safe provenance, launch/catalog fingerprints and drift evidence; declared external output schemas are preserved and structured output is rejected when it violates the advertised contract.
- Routing/index freshness, browser/native/document/database/sandbox capability contracts, Desktop Tools/Doctor readiness, and Windows/macOS/Linux provider boundaries now report support and setup state truthfully instead of implying unavailable native features exist everywhere.
- Durable continuation now has explicit regression coverage for the reported ghost-worker case: an empty process/task view with no live fenced call is trustworthy inactivity, stale recurring leases recover in the same hourly tick after the bounded grace, and lease generation rotation prevents the old worker from mutating later.
- Work Log and Live Logs keep canonical UTC instants while rendering in the host's actual local timezone; regression coverage verifies multiple timezones, DST transitions, and absolute ordering when local clock labels repeat.

### What's new in v4.54.0

#### Recoverable Native Scheduled Task cleanup

- Durable-goal completion now treats the Native ChatGPT Scheduled Task cleanup as a first-class obligation. When a live watchdog exists, lnwjud requests cleanup **before** `finish_goal`; `get_goal` can also recover the exact pending cleanup locator after a turn/host-surface interruption instead of losing access to the task that must be closed.
- Terminal/cancelled goals with unresolved watchdog cleanup enter a cleanup-only wake path. That wake cannot reacquire authority to resume workspace mutations, and the goal is not reported complete until the exact native task is proven non-runnable.
- Native host deletion is preferred; a host-confirmed disable/pause is accepted only when it proves the exact task is non-runnable. If the user manually deletes the exact Scheduled Task from ChatGPT, lnwjud can record explicit **user-attested manual deletion** with real user confirmation without pretending it was host-native evidence.

#### Per-tool enable/disable with live MCP propagation

- Every first-party tool now has a persisted user exposure preference (`default`, `enabled`, or `disabled`) that is independent from runtime readiness and permission policy. Disabled tools remain visible in the Desktop Tool Catalog for recovery, but disappear from `tools/list` and are denied for new execution, including direct registry calls, `tool_batch`, and tool discovery/ranking paths.
- Long-lived MCP servers keep canonical SDK registrations and toggle the existing `RegisteredTool` handles live. MCP clients that honor `notifications/tools/list_changed` can see the new list without rebuilding the server or restarting the Desktop/stdio runtime; cross-process stdio observes the same persisted state through bounded polling.
- The Tools page exposes Enabled/Disabled controls and filtering while keeping readiness separate, but **hard Settings/runtime prerequisites always win**. A tool can be “ready but user-disabled”; however a persisted per-tool `enabled` preference cannot make a dependency-gated or family-gated tool usable. For example, `codex_*` and `agent_swarm_run` remain effectively OFF while Codex Delegation is OFF, and the UI shows a disabled **Setup first / ตั้งค่าก่อน** switch instead of pretending the tool is active.
- ChatGPT app/action synchronization is a separate host concern. lnwjud only shows ChatGPT-specific refresh guidance when a relevant trusted remote connection is active, and it does **not** claim that a normal browser F5 refresh is sufficient for an approved/frozen action snapshot. Use the ChatGPT app/action refresh or tool-scan flow exposed for that workspace; if an approved app requires recreation/republishing, follow that host flow.

### What's new in v4.53.0

#### One recurring Native ChatGPT watchdog per durable goal

- Scheduled continuation now uses exactly one **hourly recurring Native ChatGPT Scheduled Task** (`occurrence=interval`, `intervalMinutes=60`) for each active durable goal. Ordinary hourly wakes reuse the same native task ID and never create a per-wake successor.
- The 600-second durable worker lease is independent of the one-hour recurrence cadence. A recurring `dueAt` is the first scheduled firing, not a mutation handoff deadline, so healthy fenced work is not cut off merely because the next hourly tick arrives.
- A recurring wake must call `claim_scheduled_continuation` first. `recurring_acquired` continues work with a fresh lease; a genuinely live/uncertain worker returns `worker_busy_noop` without workspace or host-task mutation; duplicate delivery is idempotent; `terminal_cleanup_required` performs cleanup only and never resumes goal work. If the lease is still valid but trustworthy liveness proves no real worker or blocking job remains and its heartbeat is beyond the bounded 60-second stale-recovery grace, the same hourly tick returns `recurring_acquired`/`orphan_recovered` immediately—no lease-expiry wait, no second hourly probe, and no replacement native task.
- Scheduled workers are **work-conserving**: a durable checkpoint is state persistence, not a turn boundary. After ordinary checkpoints the current worker keeps doing useful work; transient status/log/result or safety/polling failures are retried/re-resolved in the same turn, terminal background-task results are inspected promptly, and a safely reacquirable lease expiry does not become an intentional handoff. There is no fixed 22/25-minute runtime guarantee—the worker uses as much useful host turn as the platform provides.
- The same recurring native task stays live until acceptance is complete. `finish_goal` remains `pending_native_cleanup` until the exact task is proven non-runnable by a Native ChatGPT host delete or confirmed disable receipt. A recurring run is never `consumed` cleanup proof.
- v4.52.x one-time continuation rows remain backward compatible. A live historical one-time watchdog is reused until it becomes historical; lnwjud never runs a one-time and recurring native watchdog concurrently for the same goal. `expedite_scheduled_continuation`, one-time consumed receipts, and per-wake successor creation are legacy one-time compatibility paths only.
- Native scheduling remains host-owned. lnwjud never falls back to its local scheduler, Windows Task Scheduler, `schtasks.exe`, cron, shell timers, browser/DOM automation, or undocumented scheduling APIs.

### What's new in v4.52.4

#### Native Scheduled Task host-surface recovery

- A live v4.52.3 end-to-end probe proved that the durable continuation state machine can claim a fired watchdog correctly while the ChatGPT Native Scheduled Task host can independently return `Resource not found` when the next task is created. The same host error was reproduced from a normal chat turn after host-surface discovery, so it is not treated as a scheduled-wake-only lnwjud failure.
- When the native host explicitly reports a lookup/dispatch failure such as `Resource not found` that proves the operation was not dispatched, the client now **re-resolves the current Native Scheduled Task host surface once and retries the exact same native operation once**. The retry keeps the same provider, request identity, schedule, and continuation intent; it never invents or hard-codes an internal host operation name.
- Ambiguous create results that may already have succeeded are **not retried**. They remain `create_uncertain` and require exact host reconciliation, preventing duplicate one-time tasks.
- If the bounded re-resolved retry still fails, the reservation is recorded truthfully as `create_failed`. The durable goal remains active while real work is unfinished, and no Windows Task Scheduler, lnwjud scheduler, cron, shell timer, DOM/browser automation, external scheduler, or undocumented API is used as a fallback.

### What's new in v4.52.1

#### Durable goal lease / scheduled-continuation hotfix

- Fixes a rolling-goal ownership bug where **Full Bypass could skip the scheduled-goal mutation fence**, allowing an old worker to keep mutating files, Git, or processes after its lease had expired or a successor had taken over.
- Full Bypass still skips the intended application approval, confirmation, command-policy, and Active Project scope gates, but **durable-goal ownership is now always enforced when a live rolling scheduled-goal fence exists**. Ordinary unscheduled Full Bypass remains lease-free when no rolling fence exists.
- Missing, stale, expired, generation-mismatched, or past-handoff `goalLease` proof is rejected **before the tool handler performs a workspace mutation**, preventing stale workers from racing a newer continuation.
- Lease-invalid failures now surface as a recoverable coordination conflict with explicit guidance to read the latest goal and reacquire or claim the scheduled continuation before retrying, instead of the ambiguous `Goal lease is invalid or expired` permission error.
- Adds regression coverage for Full Bypass with and without a rolling fence, plus stale-lease rejection before mutation.
- Fixes scheduled-continuation host routing so the bundled skill no longer hard-codes a private/internal ChatGPT scheduling operation name. It now uses the native Scheduled Task operation actually exposed by the current ChatGPT host, records `create_failed` immediately for unavailable/rejected/not-found host creation, and never substitutes DOM automation or Windows Task Scheduler.

### What's new in v4.52.0

> Upgrading from v4.44.0 or v4.45.0? **v4.52.0 is the single release that contains all accumulated Remote MCP/OAuth work developed after v4.45.0.** The interim 4.50.0 and 4.51.0 numbers were internal development targets and were never published, so their OAuth architecture, Remote MCP/ngrok flow, connection-UX improvements, and persistence fixes are documented together below as one v4.52.0 release.

#### Remember OAuth trust and auto-start Remote MCP

- Remote MCP remembers an authorized ChatGPT client and valid refresh grant after the supported Desktop loopback handoff, so ordinary Start or app restart does not require another authorization.
- Persists trusted Dynamic Client Registration metadata plus valid OAuth refresh grants in the host-protected Remote MCP state. Access tokens remain memory-only; saved refresh grants are rotated normally and expired grants are discarded on load.
- Adds durable Remote MCP run intent. After a successful Start, reopening lnwjud automatically starts the protected Remote MCP runtime when the trusted OAuth connection and ngrok prerequisites still exist. An explicit **Stop** disables automatic start while preserving the trusted OAuth relationship.
- **Reconnect ChatGPT** intentionally clears the saved Remote MCP trust/refresh grants and is used only when the user wants to authorize ChatGPT again, change the connected account/client, or recover a broken OAuth relationship.
- Home and Settings show `CHATGPT LINKED`, `LINKED · AUTO`, and remembered-authorization state without exposing an obsolete manual-consent path. Exact supported ChatGPT callbacks use the one-time local Desktop handoff; unsupported redirects fail closed.
- Keeps the previously introduced connection hierarchy: **Remote MCP — ngrok + OAuth** is Recommended, **OpenAI Secure MCP Tunnel** remains Alternative/Advanced, and advanced users may still run both at the same time.

#### Remote MCP OAuth + clearer connection hierarchy

- Adds **Remote MCP via ngrok + OAuth** as the recommended easy ChatGPT connection path: lnwjud keeps its local Streamable HTTP MCP on loopback (a free loopback port is selected automatically by default), runs a separate OAuth-protected loopback gateway, and lets ngrok expose only that protected gateway as a public HTTPS `/mcp` URL.
- Adds one-click **official ngrok installation through Microsoft Store/WinGet** instead of redistributing `ngrok.exe`; lnwjud verifies readiness by actually running `ngrok version`, shows a distinct READY state/path, disables redundant reinstall when healthy, and exposes repair only when the runtime is missing or unusable. Users paste their ngrok authtoken once, lnwjud stores it with Windows DPAPI, injects it only through the child-process environment, starts/stops ngrok automatically, detects the public URL, and provides Copy MCP URL controls.
- Implements MCP OAuth discovery, Dynamic Client Registration, Authorization Code + PKCE S256, bearer-token protection, refresh tokens, and a one-time random Desktop handoff on an ephemeral `127.0.0.1` listener for exact supported ChatGPT callbacks. Discovering the public ngrok URL alone is not enough to authorize access; unsupported or spoofed redirects fail closed with `403 access_denied`.
- Renames the Settings navigation to **Remote MCP & Tunnel — OAuth, ngrok, API Key, Client**, shows Remote MCP state/public URL and remembered authorization state on Home, adds an optional Doctor check, and records Remote MCP lifecycle events in Live Logs without logging OAuth/ngrok secrets.
- Preserves **OpenAI Secure MCP Tunnel** as a separate connection mode. Its Runtime API key workflow remains supported; the earlier v4.50 Secure-Tunnel OAuth provisioning capability remains fail-closed and is explicitly separated in the UI from the working Remote MCP OAuth flow.
- Clarifies the Desktop connection hierarchy for end users: **Remote MCP — ngrok + OAuth** is marked Recommended, while **OpenAI Secure MCP Tunnel** is an Alternative/Advanced collapsible section. When Remote MCP OAuth is online, Secure Tunnel controls auto-collapse to reduce clutter but remain available, and advanced users may run both connection methods at the same time. The UI also shows the number of online remote connection methods and keeps long verified ngrok executable paths in a separate wrapping READY block so status text does not collide with the path on narrower windows.
- Makes the entire Desktop presentation follow the active Tunnel authentication mode instead of hardcoded Runtime API key copy: Home/Control Center, Settings, onboarding routing, Doctor navigation, embedded Live Logs, and the standalone log viewer now distinguish **OAuth authentication** from the underlying **Secure MCP Tunnel transport**.
- Adds a centralized auth-presentation model and propagates sanitized Tunnel auth metadata into log snapshots so detached log windows render the same OAuth/API-key state as the main window without receiving tokens or credential material.
- Keeps the legacy Tunnel ID + Runtime API key wizard as the primary flow only for legacy mode; OAuth mode stays on the OAuth connection surface, while legacy Runtime API key controls remain explicitly labeled as fallback/troubleshooting.
- Adds OAuth-specific runtime log evidence (`auth=oauth` / `auth=legacy_api_key`) and extends incident-report redaction for authorization codes, PKCE/code verifiers, and OAuth callback query secrets.
- Adds regression coverage for OAuth-vs-legacy presentation while preserving the existing fail-closed provisioning capability gate and legacy compatibility behavior.

#### Secure Tunnel OAuth-ready authentication architecture

- Adds a tunnel authentication abstraction so Persistent Tunnel identity, authentication method, and runtime credential are modeled independently while preserving the existing Tunnel ID + Runtime API key workflow for every current user.
- Keeps legacy Runtime API key authentication as the default for upgrades and fresh installs; no existing user is forced to sign in or migrate, and `lnwjud.runtime.secret` remains the backward-compatible DPAPI-protected fallback.
- Adds OAuth-ready PKCE/state/loopback session infrastructure, secure DPAPI refresh-session storage, memory-only runtime credential handling, sanitized IPC status, and transactional auth-mode switching/rollback without exposing tokens to the renderer, argv, logs, incident reports, or profile files.
- Adds optional **Sign in with OAuth**, **Switch back to Runtime API key**, and **Sign out OAuth** flows in Secure Tunnel settings, but exposes OAuth provisioning as unavailable unless the configured provider explicitly supports Secure MCP Tunnel runtime-credential provisioning.
- Fails closed on account/organization/Tunnel-ID mismatch and never substitutes ChatGPT/Codex browser sessions or unrelated access tokens for the official Secure MCP Tunnel Runtime API key contract.
- Preserves the same Persistent Tunnel ID across auth-mode changes and commits a migration only after the new runtime credential is usable and the persistent runtime has reconciled successfully; failed migrations roll back to the retained legacy credential.
- Updates startup, Doctor, Control Center, onboarding, preload/IPC contracts, continuity tests, and updater/reinstall semantics to use auth-neutral `authReady` / `runtimeCredentialAvailable` status while retaining `hasApiKey` compatibility for older integrations.

> **OAuth availability in v4.52.0:** Secure Tunnel OAuth provisioning is enabled only when the configured provider can supply a supported Secure MCP Tunnel runtime credential. The existing Runtime API key path remains supported and is the compatibility fallback; lnwjud does not reuse unrelated ChatGPT/Codex browser tokens.

#### v4.45.0 — Secure Tunnel, continuation, logs, and performance hardening

- Keeps the v4.45 runtime hardening and upgrades intact, including the bundled official OpenAI Secure MCP Tunnel client `v0.0.13` for Windows x64 with pinned release evidence.
- Preserves the complete official v0.0.13 target-native tunnel-client payload inside each platform package, including its executable, license/notice inventory, SPDX metadata, and Sigstore provenance; the selected client is never replaced by an unverified system binary.
- Verifies the real v0.0.13 managed-runtime CLI/status contract while retaining v0.0.12 parser compatibility for users who deliberately select an older manual override.
- Separates **Persistent Tunnel Identity** from runtime Run/Stop intent: an explicit **Stop Tunnel** is now durable across lnwjud restarts and automatic reconnect remains paused until the user explicitly starts the tunnel again.
- Makes a saved custom `tunnel-client.exe` override authoritative instead of silently falling back to the bundled binary when that path is missing, and records the executable that actually owns the active persistent runtime so Stop/recovery uses the correct client.
- Makes client switching transactional: lnwjud stops and verifies the old persistent runtime through its recorded owner before committing a new custom/bundled selection, preventing duplicate or orphan runtimes during client changes.
- Closes the rolling-continuation chain gap without fixed host polling: omitted preparation and successful wake claims derive a fresh successor from the current lease (normally 600 seconds -> about 10 minutes), while firing collisions retire the consumed one-time task and reserve a deterministic adaptive successor with roughly 4/8/16/25-minute backoff plus lease/liveness floors. Same-task expedite is reserved only for a future task that is still pending before it fires.
- Makes goal completion two-phase when a successor is still live or host state is uncertain: `finish_goal` first returns `status=active` with `completionState=pending_native_cleanup`, and only a matching native deletion/run receipt followed by a second `finish_goal` can produce terminal `completionState=completed`.
- Extends packaged-runtime trust evidence so `PROVENANCE.json` and `SHA256SUMS.txt` cover the target-native tunnel client, runtime tools, native helper, launcher, and accompanying release metadata rather than only the outer lnwjud executables.
- Repairs the version synchronization helper so current package, runtime, UI, architecture and release-document references move together to **v4.45.0** without rewriting historical release evidence.
- Reduces Desktop hitching and background process churn by replacing overlapping one-second full-dashboard refreshes with guarded refreshes plus TTL/single-flight caching for expensive Git, Codex, WSL, and capability probes; the detached Live Logs viewer no longer triggers redundant dashboard polling.
- Preserves complete Activity Logs diagnostics end to end: full workspace/session IDs, inputs, results, errors, metadata, copy/export detail, and lazy expandable payloads are retained without lossy `(+N)` summaries; **Show more** appears only when meaningful additional detail exists.
- Verifies the packaged Windows capability bridge against the exact staged bytes, SHA-256, byte count, provenance, and packaged-artifact evidence used by Setup and Portable builds.
- Completes the remaining first-party runtime adapters: delegation, telemetry, tool-schema registration, project profiles, benchmark/regression reporting, skill import, workbook/PDF comparison, and debugger-related capabilities now execute through real providers or report a truthful dependency/setup requirement instead of fake readiness.
- Hardens Tools/Doctor readiness semantics for Browser Debug Context, Live Logs, plugin/task controls, optional External MCP, and control-plane health so stopped runtimes report start-required, optional integrations stay informational when absent, and actionable setup/remediation is shown only when it is genuinely available.
- Improves verified recovery coverage for long-running goals by keeping successor scheduling fenced to the active goal state and current worker evidence.
