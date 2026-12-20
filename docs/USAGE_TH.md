# คู่มือใช้งาน lnwjud v6.0.10 (ภาษาไทย)

lnwjud คือ cross-platform local AI-agent runtime / MCP gateway สำหรับให้ ChatGPT, Codex และ MCP client อื่นทำงานกับเครื่องของคุณ เช่น อ่าน/ค้น/แก้ไฟล์, Git, รันโปรเซส และเครื่องมือพัฒนาอื่น ๆ โดยงานจริงยังทำบนเครื่องของคุณ ความสามารถ Windows-only เช่น WSL, Registry และ Windows Sandbox จะไม่แสดงเป็นพร้อมใช้งานบน macOS/Linux

คู่มือนี้อัปเดตตาม source `v6.0.10` ขั้นตอนติดตั้งและใช้งานด้านล่างใช้กับรุ่นปัจจุบัน โดย public release `v6.0.10` คือรุ่นที่เผยแพร่แล้วบน [GitHub Releases](https://github.com/engasnm111/lnwjud/releases/tag/v6.0.10)

## เวิร์กโฟลว์และประวัติโปรเจกต์ในรุ่นพัฒนา

1. เลือกโปรเจกต์ที่เปิดใช้งาน แล้วไปที่ **เวิร์กโฟลว์** เลือกตรวจโปรเจกต์ รีวิวโค้ด ตรวจความพร้อมรีลีส ตรวจการเชื่อมต่อ ตรวจข้อมูล หรือสร้างรายงาน ตรวจข้อมูลและสิทธิ์ในตัวอย่างแผนก่อนเริ่ม
2. **รันในแอป** ใช้ระบบบนเครื่อง การตรวจโปรเจกต์อ่านผลที่ตรงกับโค้ดปัจจุบันโดยไม่รันสคริปต์เพิ่ม การทดสอบ STDIO ภายในยังไม่ยืนยันว่าไคลเอนต์ภายนอกเชื่อมอยู่ หากสร้างรายงาน ให้ตรวจชื่อไฟล์ปลายทาง แอปจะสร้างไฟล์ใหม่แล้วเปิดกลับเพื่อตรวจผล
3. การรีวิวด้วย Codex CLI เป็นตัวเลือกเพิ่มเติมเมื่อเปิดใช้เครื่องมือ Codex ตรวจคำขออนุมัติแยกก่อนส่ง โค้ดและบริบทในโปรเจกต์อาจถูกส่งไปยังผู้ให้บริการที่บัญชีของคุณใช้และอาจมีค่าใช้จ่าย หากปฏิเสธ ยังดูผลตรวจในเครื่องได้
4. **คัดลอกคำสั่งให้ AI** จะคัดลอกข้อความเท่านั้น นำไปวางในไคลเอนต์ MCP ที่เชื่อถือได้ ให้ตรวจสิทธิ์และเตรียมแบบร่างใหม่ การเรียก `workflow_start` สร้าง Goal จากนั้นไคลเอนต์จึงดำเนินงานแต่ละขั้นและตรวจผล
5. เปิด **Doctor** เพื่อดูผลตรวจ ประวัติ MCP หลักฐานงาน และทรัพยากร ตรวจเจ้าของงานก่อนยืนยันการหยุด ติดตามโปรเซสต่อได้ใน **Live Logs** ทั้งหน้าหลักและหน้าต่างแยก

หากต้องการถอดทะเบียน ให้จบหรือหยุดงานค้างก่อน จากนั้นนำรายการออกในหน้า **โปรเจกต์** ไฟล์ โฟลเดอร์ Git และประวัติงานยังอยู่ เมื่อเพิ่มโฟลเดอร์เดิมกลับ ให้ตรวจและยืนยันก่อนเชื่อมประวัติ

## การติดตั้งและข้อมูลเดิม

รุ่น Rust ใช้ Tauri เปิดหน้า React Agent Control Center เดิม การทดสอบแบบแยกข้อมูลบน Windows ครอบคลุมการติดตั้งใหม่และการอัปเกรดโปรไฟล์ 5.x ทั้งแบบ flat และ slots โปรแกรมทำงานบนโปรไฟล์ใหม่พร้อมสำรองข้อมูลที่ตรวจ SHA-256 แล้ว เมื่อย้อนกลับ ระบบคืนทางลัดและตัวเปิด MCP เดิมพร้อมเก็บโปรไฟล์ทั้งสองไว้ [การทดสอบตัวติดตั้ง Windows](development/PACKAGING_WINDOWS.md)

โหมด **Auto** ของรุ่น Rust ตรวจสอบและดาวน์โหลด OpenAI หรือ Cloudflare tunnel dependency ที่ขาดให้ตรงสถาปัตยกรรม โหมด **Manual** เก็บพาธที่ผู้ใช้ตั้งไว้ หากเตรียมไฟล์อัปเดตแล้วและ Tunnel กำลังทำงาน โปรแกรมจะรอให้ผู้ใช้ยืนยันก่อนรีสตาร์ต Tunnel การเผยแพร่รุ่น Rust ยังต้องผ่านการทดสอบความสามารถ Desktop และ MCP ที่คงไว้ รวมถึงการติดตั้งทดสอบจากผู้ใช้ [ขั้นตอนเผยแพร่](development/RELEASE_PROCESS.md)

แพ็กเกจที่เผยแพร่แล้วมี runtime สำหรับ Desktop และตัวเปิด MCP ในตัว ผู้ใช้จึงเปิดแอปได้โดยไม่ต้องติดตั้ง Node.js แยกหรือดาวน์โหลด `tunnel-client` เอง ให้ยึดเวอร์ชันและหลักฐานของไฟล์บนหน้า Release ที่ดาวน์โหลดจริง

คู่มือติดตั้งแพ็กเกจที่เผยแพร่แล้ว

- [ติดตั้งบน macOS 13+](INSTALL_MACOS.md) (arm64/x64)
- [ติดตั้งบน Linux](INSTALL_LINUX.md) (Ubuntu 24.04 LTS x64 และ arm64)

ทั้งสามระบบใช้ core MCP/Workspace ชุดเดียวกันและเลือก provider ตาม host ตอน
เริ่มโปรแกรม ส่วน WSL, Registry, Windows Sandbox, Windows PDF installer และ
Outlook/COM ยังคงเป็น Windows-only และจะรายงาน `unsupported_platform` บนระบบอื่น
อย่างชัดเจน

---

## 1. สิ่งที่ต้องมี

สำหรับผู้ใช้ทั่วไป ให้เลือก package ให้ตรงกับ host:

- Windows 10/11 x64
- macOS 13+ arm64/x64
- Linux x64 หรือ arm64 บน Ubuntu 24.04 LTS

สำหรับ v4.11.0 ตัวโปรแกรมแยก compatibility profile ตามระบบ: Windows 10 x64 ใช้ software rendering เป็นค่าเริ่มต้นเพื่อลดปัญหาหน้าจอ Electron/Chromium ค้าง, วาดไม่ครบ หรือบาง control กดไม่ได้บน GPU/driver รุ่นเก่า ส่วน Windows 11 x64 ยังใช้ hardware acceleration ตามปกติ

งานภายในโปรแกรมที่ต้องเรียก PowerShell ใช้ `powershell.exe` ที่มากับ Windows ไม่บังคับให้ติดตั้ง PowerShell 7 และ child process ภายในถูกเปิดแบบซ่อนหน้าต่าง console. ใน v5.4.2 native input bridge รองรับ Windows PowerShell 5.1 โดยตรงทั้งการพิมพ์ข้อความหลายตัวอักษรและการปล่อย modifier ของ hotkey แบบย้อนลำดับพร้อม `finally` cleanup (Issue #114). ระบบยังจำกัด durable background task พร้อมกันไว้ 16 งาน และ managed process พร้อมกันไว้ 24 งาน เพื่อกันกรณีหลายแชทสั่งงานพร้อมกันจนเกิด `conhost.exe` จำนวนมาก/CPU เต็ม
- public release ล่าสุด `lnwjud-Setup-6.0.10.exe` หรือ `lnwjud-Portable-6.0.10.exe`
- OpenAI Platform tunnel ที่ผูกกับ ChatGPT workspace ที่จะใช้
- Credential ตามโหมดที่เลือก: **OAuth** เมื่อ provider รองรับ Tunnel provisioning หรือ **Runtime API key** ที่มีสิทธิ์ **Tunnels Read + Use** สำหรับโหมดเดิม/สำรอง
- อินเทอร์เน็ตขาออก HTTPS สำหรับ Secure MCP Tunnel

ไม่ต้องมี:

- Node.js แยกบนเครื่อง
- pnpm / Corepack สำหรับการใช้งานปกติ
- การโหลด ZIP `tunnel-client` เอง
- การพิมพ์ `tunnel-client init` ใน PowerShell เอง

Windows release ปัจจุบันเป็น **x64 เท่านั้น** ไม่รองรับ Windows 32-bit และไม่ได้ทำ target สำหรับ Windows 7/8/8.1. macOS มี package arm64/x64 และ Linux มีแพ็กเกจ x64 และ arm64 ให้เลือกตามสถาปัตยกรรม

Node.js, pnpm และ Git จำเป็นเฉพาะกรณีพัฒนา/build จาก source ตามหัวข้อท้ายเอกสาร

## 2. เลือกแบบติดตั้งหรือ Portable

### แบบแนะนำ: Installer

1. ดาวน์โหลด public release ล่าสุด `lnwjud-Setup-6.0.10.exe` จาก GitHub Releases
2. ติดตั้งตามปกติ
3. เปิด **lnwjud Agent Control Center**
4. เพิ่ม Project/Workspace ที่ต้องการใช้งาน
5. ถ้าทำงานพร้อมกันหลายแชท/หลายโปรเจกต์ ให้ตั้ง Active Projects ได้มากกว่า 1 โปรเจกต์ และเลือก Primary Project สำหรับงานที่ต้องมีค่า default

### แบบไม่ต้องติดตั้ง: Portable EXE

1. ดาวน์โหลด public release ล่าสุด `lnwjud-Portable-6.0.10.exe`
2. วางไว้ในโฟลเดอร์ที่ต้องการแล้วเปิดไฟล์ได้ทันที ไม่ต้องรัน installer
3. เพิ่ม Project/Workspace และตั้ง Tunnel เหมือนเวอร์ชันติดตั้ง

Portable ของ lnwjud ตั้งแต่ **v6.0.2** หมายถึง **ตัวโปรแกรมเปิดได้โดยไม่ต้องติดตั้ง และแยกโปรไฟล์ไว้ในโฟลเดอร์ `lnwjud-portable\profiles\` ข้างไฟล์ EXE เป็นค่าเริ่มต้น** เพื่อไม่ให้ข้อมูลปะปนกับรุ่นที่ติดตั้งผ่าน Setup บนเครื่องเดียวกัน หากพบโปรไฟล์เดิมจาก `v5.x` หรือ `v6.x Setup` โปรแกรมจะถามในหน้าต่างแรก (และเปิดให้กดย้อนหลังได้ใน **Settings → General**) เพื่อคัดลอกโปรไฟล์แบบตรวจสอบความถูกต้องพร้อม backup โดยไม่แก้ไขโปรไฟล์ต้นฉบับเดิม

ทั้ง Installer และ Portable รวม `tunnel-client` target-native ไว้ใน package โดย lnwjud จะเลือก path ภายใน package เองเมื่อช่อง Tunnel Client Override ว่าง

### เปิดครั้งแรกและยังไม่มี Project

หน้า Doctor จะแจ้งเตือนว่า “ยังไม่มี Project” แต่ไม่ล็อกหน้าแอป: เปิด **Projects** หรือกด **Add Project** จาก Doctor แล้วเพิ่ม path ได้ทันที. ถ้าเพิ่มไม่สำเร็จ ข้อความ path จะยังอยู่เพื่อแก้และลองใหม่. ถ้า Dashboard/Workspace bootstrap บางส่วนล้ม โปรแกรมจะแสดง error พร้อม **Retry** แทนการค้างที่ Loading. Doctor ตรวจ identity ของ MCP ที่ port ตั้งค่าไว้ จึงแยกได้ว่า listener นั้นเป็น lnwjud หรือโปรแกรมอื่น.

### ตรวจและติดตั้งอัปเดตตามชนิดแพ็กเกจ

- Windows Setup, Windows Portable และ Linux AppImage ที่ผู้ใช้วางไว้ในโฟลเดอร์ของตัวเอง: กดเลขเวอร์ชันมุมซ้ายบนครั้งแรกเพื่อตรวจรุ่นใหม่ เมื่อพบเวอร์ชันใหม่ให้กดปุ่มอีกครั้งและยืนยันในหน้าต่างถามก่อนดาวน์โหลด ตรวจ SHA-256 และขนาดกับ GitHub Release ทางการ จากนั้นรอให้งานที่กำลังทำอยู่เสร็จ ปิด Desktop, MCP/Tunnel และ STDIO ของโปรไฟล์เดียวกัน ติดตั้งหรือสลับรุ่น และเปิดแอปกลับขึ้นมาให้อัตโนมัติ (หากติดตั้งในแอปไม่สำเร็จ จะมีแถบแจ้งเตือนพร้อมปุ่มเปิดหน้า GitHub Releases ให้ดาวน์โหลดเอง)
- การตรวจอัปเดตตามกำหนดเวลาไม่เริ่มติดตั้งเอง ต้องมีการกดและยืนยันจากผู้ใช้ก่อน หากงานจริงยังไม่หยุดภายในเวลาที่กำหนด หรือพบ Runtime อื่นที่ไม่สามารถยืนยันว่า idle ได้ จะไม่บังคับฆ่า process หรือเปลี่ยนไฟล์ติดตั้ง
- Windows อาจแสดง UAC เพื่ออนุญาตให้ติดตั้งในโฟลเดอร์ระบบ เช่น Program Files ตามสิทธิ์ระบบปฏิบัติการ ไม่ใช่หน้าต่างยืนยันของ lnwjud
- macOS, `.deb`/package ที่ระบบจัดการ และการรันแบบโปรไฟล์ทดสอบจะเปิดหน้าดาวน์โหลด GitHub แทนการติดตั้งในแอป

| รุ่นที่ใช้งานอยู่ | วิธีอัปเกรดเป็น v6.0.2+ | ผลต่อโปรไฟล์และข้อมูล |
| --- | --- | --- |
| `v5.9.5` – `v5.9.7` (ทุก OS) | แนะนำให้ดาวน์โหลดตัวติดตั้ง `v6.0.2+` จาก [GitHub Releases](https://github.com/engasnm111/lnwjud/releases/latest) มาติดตั้งเองหากตัวอัปเดต 5.x ค้างหรือไม่มีแพ็กเกจของ OS นั้น | ข้อมูลจากรุ่น 5.x เดิมยังอยู่ครบ ระบบสร้างสำเนาพร้อม backup สำหรับย้อนกลับ |
| `v6.0.0` / `v6.0.1` (macOS & Linux) | ดาวน์โหลด `v6.0.2` จาก [GitHub Releases](https://github.com/engasnm111/lnwjud/releases/latest) (`v6.0.1` มีเฉพาะไฟล์ Windows) | ใช้โปรไฟล์เดิมต่อได้ทันที และ Linux AppImage ตั้งแต่ v6.0.2 รองรับสิทธิ์ `0775` แบบ user-group ส่วนตัว |
| `v6.0.0` / `v6.0.1` (Windows Setup / Portable) | อัปเดตจากในแอป (ต้องกดตรวจและยืนยันก่อนติดตั้ง) หรือดาวน์โหลดทับเองจาก GitHub Releases | โปรไฟล์ Windows Portable แยกอยู่ใน `lnwjud-portable\profiles\` และเลือกนำเข้าจากโปรไฟล์เดิมได้โดยไม่กระทบต้นฉบับ |

## 3A. Remote MCP ผ่าน ngrok + OAuth (ค่าเริ่มต้น/รองรับผู้ใช้เดิม)

ใน v4.52.0 วิธีที่ง่ายที่สุดสำหรับ ChatGPT เว็บคือ **Remote MCP — ngrok + OAuth** ซึ่งแยกจาก OpenAI Secure MCP Tunnel เดิมอย่างชัดเจน. งาน Remote MCP/OAuth ที่พัฒนาระหว่างเลขเวอร์ชันภายใน 4.50/4.51 (ซึ่งไม่เคยเผยแพร่เป็น Release) ถูกรวมส่งมอบใน v4.52.0 ชุดเดียว. Local MCP ของ lnwjud ยังคง bind เฉพาะ loopback เช่น `http://127.0.0.1:18765/mcp`; lnwjud จะสร้าง OAuth-protected loopback gateway อีกชั้น แล้วให้ ngrok เปิดเฉพาะ gateway นั้นออกเป็น HTTPS public URL ที่ลงท้าย `/mcp`.

ขั้นตอนใช้งานปกติ:

1. เปิด **Settings → Remote MCP & Tunnel**
2. ดูสถานะ ngrok ก่อน: ถ้าขึ้น **READY / ✓ ngrok พร้อมใช้งาน** แปลว่า lnwjud ตรวจ binary ด้วย `ngrok version` แล้ว ไม่ต้องติดตั้งซ้ำ. ถ้ายังเป็น **NOT READY** หน้า Settings จะแสดงวิธีติดตั้งที่รองรับตาม host เท่านั้น: Windows ใช้ช่องทาง Microsoft Store/WinGet, macOS สามารถใช้ Homebrew เมื่อ Homebrew พร้อม, ส่วน Linux หรือ host ที่ lnwjud ไม่มีวิธีติดตั้งอัตโนมัติที่พิสูจน์แล้วจะซ่อนปุ่ม auto-install และเปิดลิงก์ดาวน์โหลด ngrok ทางการแทน. lnwjud ไม่เอา binary ของ OS/architecture อื่นมาติดตั้งข้ามระบบและไม่แอบใช้ `sudo`/แก้ package repository ให้เอง
3. เปิดหน้า ngrok Authtoken จากปุ่มใน lnwjud แล้ววาง token ครั้งเดียว; lnwjud เก็บ token ผ่าน secure storage ของ host (Windows DPAPI / macOS Keychain / system keyring ที่รองรับบน Linux) และส่งให้ process ผ่าน `NGROK_AUTHTOKEN` เท่านั้น ไม่ใส่ใน command line หรือ config plaintext. ถ้า secure storage ของ host ใช้งานไม่ได้ ระบบจะ fail closed แทนการลดระดับไปเก็บ plaintext
4. กด **Start Remote MCP**
5. เมื่อสถานะเป็น RUNNING ให้กด **Copy MCP URL**. เปิด **ChatGPT บนเว็บ → Plugins → + → Add custom MCP server** ตั้งชื่อปลั๊กอิน แล้ววาง Server URL แบบ HTTPS ที่ลงท้าย `/mcp`. เลือก **OAuth** และ **Dynamic Client Registration (DCR)** เมื่อมีตัวเลือกขั้นสูง (ไม่ต้องกรอก OAuth client ID/secret เองและไม่เลือก CIMD). ยืนยันคำเตือน กด **Create as a plugin** แล้ว **Install**. Workspace ที่ยังใช้ Apps แบบเดิมให้ผู้มีสิทธิ์ Create/Scan Tools/Publish และสมาชิกกด Connect ตามเมนูเดิม
6. เมื่อ ChatGPT ขออนุมัติ OAuth ให้ใช้เบราว์เซอร์บนเครื่องเดียวกับ lnwjud ที่เปิด Remote MCP อยู่ ตรวจชื่อ client, callback และ Remote MCP บนหน้า `127.0.0.1` แล้วกด **Approve connection** ก่อนหมดอายุ ระบบจะ redirect กลับ ChatGPT ไม่ต้องกรอกรหัส. การขอ authorization code ใหม่ต้องยืนยัน แต่ refresh grant ที่ยังใช้ได้ต่ออายุโดยไม่ต้องกดอีก
7. หากเจอ HTTP 403 หรือ request หมดอายุ ให้ตรวจ Remote MCP ยัง RUNNING แล้วเริ่มเชื่อมใหม่จาก ChatGPT บนเครื่องเดิม ไม่ต้องเปิด approval port ออก Internet หรือปิดการป้องกันของเบราว์เซอร์. หากยังไม่สำเร็จ ให้ดู Live Logs และแจ้ง error โดยปิดบังข้อมูลลับ
8. เมื่อ Install และ Connect สำเร็จ เลือก `@lnwjud` ในแชทที่รองรับ แล้วลองเรียก `workspace_list` แบบอ่านอย่างเดียว; หลังอัปเดต tools ให้ Refresh connection จากหน้ารายละเอียด Plugins

[คู่มือสร้าง custom MCP plugin ปัจจุบันของ OpenAI](https://developers.openai.com/api/docs/guides/custom-mcp-server) · [วิธีสร้าง Custom App สำหรับหน้าจอเดิม](https://help.openai.com/en/articles/12584461-connecting-custom-mcp-servers-in-chatgpt)

ตั้งแต่ v4.62.0 **ไม่ต้องซื้อหรือจดโดเมนเองเพื่อให้ Public MCP URL คงที่**: บัญชี ngrok มี development domain ที่ระบบกำหนดให้ และเมื่อ lnwjud เปิด Remote MCP สำเร็จครั้งแรก lnwjud จะจำ HTTPS origin นั้นไว้ใน encrypted Remote MCP state. ครั้งถัดไป/หลังอัปเดต lnwjud จะส่ง origin เดิมกลับให้ ngrok ผ่าน `--url` และจะหยุดพร้อมแจ้งเตือนแทนการเปลี่ยน URL ของ ChatGPT แบบเงียบ ๆ หาก ngrok ไม่สามารถใช้ URL เดิมได้. Custom domain ยังเป็นทางเลือกเสริม ไม่ใช่ข้อบังคับ. ถ้าตั้งใจเปลี่ยนบัญชี ngrok หรือโดเมน ให้บันทึก ngrok Authtoken ใหม่หนึ่งครั้งเพื่อ reset URL ที่จำไว้ แล้ว Start Remote MCP เพื่อเรียนรู้ URL ใหม่

Remote MCP gateway รองรับ OAuth discovery, Dynamic Client Registration, Authorization Code + PKCE S256, access token และ refresh token. คำขอ `/mcp` ที่ไม่มี bearer token ที่ถูกต้องจะถูกปฏิเสธ และ Authorization header จากอินเทอร์เน็ตจะไม่ถูกส่งต่อเข้า local MCP โดยตรง.

### 3A.1 LNWJUD Watcher — ดูสถานะแบบ read-only จาก Web/มือถือ

ตั้งแต่ **v5.6.0** Desktop จะเปิด Watcher API แบบอ่านอย่างเดียวให้อัตโนมัติ แยกจาก MCP command surface และใน **v5.6.1** snapshot เดียวรองรับทุก Active Project พร้อม active Durable Goal หลายงานต่อโปรเจกต์, active operations, Agent/activity และ Git แยก workspace โดย Watcher ไม่มีสิทธิ์สั่ง shell, แก้ไฟล์ หรือเรียก MCP mutation.

บนเครื่อง LNWJUD เปิด pairing URL:

```text
http://127.0.0.1:17891/api/v1/pair
```

นำ `endpoint` และ Watcher `token` ไปกรอกใน Watcher. ถ้าจะดูจากมือถือ/เครื่องอื่น ให้ expose เฉพาะ Watcher API port **17890** ผ่าน HTTPS provider เช่น zrok, Cloudflare, Tailscale หรือ ngrok; **ห้าม expose pairing port 17891**. รายละเอียดเต็มอยู่ที่ [WATCHER.md](WATCHER.md).

Realtime จะถือว่าเชื่อมต่อสำเร็จหลัง runtime ยืนยัน token ด้วย `ready` เท่านั้น และ Watcher จะ re-sync authoritative snapshot เมื่อมี live activity/reconnect; หาก WebSocket ใช้งานไม่ได้ client จะ fallback เป็น snapshot refresh ทุก 5 วินาทีขณะหน้าจอเปิดอยู่.

## 3B. Remote MCP ผ่าน Cloudflare

โหมด **Cloudflare** เป็นตัวเลือกเพิ่มใน v5.5.0 และไม่เปลี่ยนผู้ใช้เดิมจาก ngrok อัตโนมัติ. ใช้เมื่อคุณมี Cloudflare Tunnel/reverse proxy ของตัวเองอยู่แล้ว:

1. เลือก Transport = **Cloudflare** ใน Settings.
2. lnwjud จะเปิด OAuth-protected gateway บน loopback แบบ stable และแสดง **Local gateway target** ให้คัดลอก.
3. ตั้ง Cloudflare Tunnel/reverse proxy ของคุณให้ forward มาที่ gateway target ที่ lnwjud แสดง — ไม่ใช่ raw Local MCP URL.
4. ใส่ public HTTPS origin ของคุณ เช่น `https://mcp.example.com` แล้วบันทึก.
5. กด Start Remote MCP; lnwjud จะตรวจว่ public origin วิ่งกลับมาถึง gateway จริงก่อนรายงาน RUNNING.

lnwjud **ไม่ได้สร้าง Cloudflare Tunnel ให้เอง** ในโหมดนี้ และจะไม่ติดตั้ง/รัน ngrok. การจัดการ Cloudflare token/domain/tunnel เป็นของผู้ใช้หรือระบบภายนอก.

### 3C. Remote MCP ผ่าน Custom URL

โหมด **Custom URL** ใช้กับ reverse proxy HTTPS ที่คุณจัดการเอง เช่น proxy/gateway ขององค์กร. พฤติกรรมเหมือน Cloudflare ในส่วน security boundary: lnwjud เปิด stable protected loopback gateway, ไม่ต้องใช้ ngrok authtoken และจะ verify public HTTPS origin ก่อนขึ้น RUNNING. Proxy ต้องชี้มาที่ gateway target ที่ Settings แสดง ไม่ใช่ raw Local MCP listener.

### 3D. Local MCP โดยไม่ใช้ ngrok

โหมด **Local MCP** เปิดเฉพาะ listener บน loopback สำหรับ MCP client ในเครื่อง/เครือข่ายที่เข้าถึง loopback ผ่านกลไกของตัวเอง. โหมดนี้:

- ไม่ติดตั้งหรือรัน ngrok;
- ไม่มี public gateway/public MCP URL;
- ไม่ต้องมี ngrok token หรือ public OAuth;
- แสดง Local MCP URL ชัดเจน;
- ไม่แสดงปุ่ม Reconnect ChatGPT หรือขั้นตอนสร้าง ChatGPT Plugin ที่ไม่เกี่ยวข้อง.

Local MCP เป็นตัวเลือกเพิ่ม ไม่ได้แทน OpenAI Secure MCP Tunnel หรือ Remote MCP OAuth สำหรับ ChatGPT ระยะไกล.

### 3E. เลือกวิธียืนยันตัวตนของ OpenAI Secure MCP Tunnel

หน้า **Settings → Secure Tunnel Authentication** แสดงวิธีที่กำลังใช้อยู่เป็น `OAUTH` หรือ `API KEY` และทุกหน้าหลัก/Logs/Doctor จะอิงค่านี้เหมือนกัน. เมื่ออยู่โหมด OAuth หน้าหลักจะแสดง OAuth account/status และไม่พาเข้า wizard สำหรับวาง Runtime API key; ฟอร์ม Runtime API key ยังอยู่เฉพาะส่วน Advanced ในฐานะ legacy fallback/troubleshooting. Transport ยังคงเป็น **OpenAI Secure MCP Tunnel** ไม่ว่า auth mode จะเป็นแบบใด.

OAuth จะเปิดให้กด Sign in เฉพาะเมื่อ provider ที่ติดตั้งรองรับ Secure MCP Tunnel provisioning จริง; ถ้า capability ยัง unavailable โปรแกรมจะ fail closed และไม่เอา ChatGPT/Codex browser token มาใช้แทน runtime credential.

### โหมดเดิม / Legacy: สร้าง OpenAI Tunnel และ Runtime API key

1. เปิด OpenAI Platform → Tunnels
2. สร้างหรือเลือก Tunnel ที่ต้องการใช้กับ lnwjud
3. ผูก Tunnel กับ organization / ChatGPT workspace ที่ต้องการ
4. จด `tunnel_id`
5. สร้าง Runtime API key ที่มีสิทธิ์ **Tunnels Read + Use**
6. เก็บ key ไว้เป็นความลับ ห้ามใส่ Git, issue, README หรือไฟล์ที่แชร์

สิทธิ์ **Tunnels Read + Manage** ต้องใช้เฉพาะบัญชีที่สร้าง/แก้ Tunnel บน Platform ไม่ใช่สิทธิ์ขั้นต่ำของ runtime key

## 4. ตั้งค่า Secure MCP Tunnel ใน lnwjud

เปิด **Settings → Secure Tunnel Authentication**. ถ้าโหมดเป็น OAuth ให้ใช้การ์ด **การเชื่อมต่อด้วย OAuth** เป็นหน้าหลัก: ตรวจ account/session, Sign in เมื่อ capability พร้อม และ Start/Stop จากการ์ด OAuth หรือหน้า Home. ส่วน `Runtime API key` จะถูกระบุชัดว่าเป็น **Legacy fallback** เท่านั้น.

ถ้าใช้โหมด API KEY ให้ทำตามนี้:

1. ใส่ Runtime API key แล้วกด **Save key**
2. ช่อง **tunnel-client (รวมมากับโปรแกรมแล้ว)** ให้ปล่อยว่างไว้
   - lnwjud จะใช้ official OpenAI `tunnel-client v0.0.16` ที่ bundle ตาม OS/architecture target อัตโนมัติ และจะ fail closed ถ้า packaged runtime ไม่ตรง target หรือหลักฐานตรวจสอบไม่ผ่าน
   - ปุ่ม Browse / Save override ใช้เฉพาะกรณี troubleshoot หรือต้องการทดสอบ client อื่น
   - เมื่อบันทึก custom override แล้ว path นั้นเป็นตัวเลือกหลัก ถ้าไฟล์หาย lnwjud จะแจ้ง error และ **จะไม่ fallback ไป bundled เองแบบเงียบ ๆ**
   - ถ้าเคยตั้ง override แล้วอยากกลับไปใช้ตัวที่มากับโปรแกรม ให้ล้างช่องแล้วกด **ใช้ตัวที่มากับโปรแกรม / Use bundled** โดยชัดเจน
3. ใส่ **OpenAI Tunnel ID**
4. กด **Configure Tunnel**
5. lnwjud จะสร้าง/ซ่อม profile ของตัวเองและชี้ Tunnel ไปยัง Desktop loopback MCP เช่น `http://127.0.0.1:<port>/mcp`
6. ถ้ายังไม่เชื่อม ให้กด **Reconnect Tunnel เดิม** ใน Settings หรือ **Start Tunnel** จากหน้า Home

`Persistent Tunnel Identity` มีหน้าที่จำ Tunnel ID เดิม และ **ไม่ใช่คำสั่งให้ runtime ต้องเปิดตลอดเวลา**. lnwjud เก็บ desired Run/Stop state แยกจาก identity: เมื่อผู้ใช้กด **Stop Tunnel** จะบันทึกสถานะ `stopped`, ปิด reconnect supervisor/timer, หยุด runtime และตรวจยืนยันการหยุดผ่าน `tunnel-client.exe` ที่เป็น owner จริง. หากสถานะรวมแสดงว่าหยุดแล้ว แต่ persistent alias ยัง active หรือยังไม่ยืนยันว่าหยุด ปุ่ม Stop ยังคงใช้ได้. เมื่อ ID ในตั้งค่าเก่า บน Windows การกด Stop, การส่งต่องานติดตั้งอัปเดตหลังผู้ใช้ยืนยัน และ Factory Reset หลังยืนยัน อาจใช้ Tunnel ID ปัจจุบันของ alias ได้เมื่อ native helper ที่ pin ไว้ตรวจ owner ของแอป, alias ID/PID และ process identity ภายใต้ state lock ของ client แล้วเท่านั้น. การ reconcile อัตโนมัติยังปฏิเสธเมื่อ ID ไม่ตรง; บนแพลตฟอร์มที่ไม่มีเส้นทาง native นี้ ระบบหยุดแบบ fail-closed. ระหว่าง Start ค้างที่ Doctor ผู้ใช้ยังกด **Stop Tunnel** ได้ ระบบยกเลิก Doctor และรอ process จบก่อน controller ตรวจ owner และหยุด runtime. สถานะ Stop นี้คงอยู่แม้ปิด/เปิด lnwjud ใหม่ และ Automatic reconnect จะไม่เปิด tunnel กลับเองจนกว่าผู้ใช้จะกด **Start Tunnel** อีกครั้ง. ถ้าโปรแกรมปิดผิดปกติระหว่าง Stop แล้ว runtime เดิมยังรอดอยู่ การเปิดครั้งถัดไปจะ reconcile desired `stopped` และพยายามหยุด owner เดิมต่อแทนการเปิด client ใหม่ซ้อน.

เมื่อเปิดโปรแกรม หาก Tunnel เคยตั้งค่าและ Start ไว้แล้ว และ **Persistent Tunnel Runtime** ยังเปิดอยู่ lnwjud จะเริ่ม Tunnel ให้อัตโนมัติ; ผู้ใช้ใหม่ยังต้องตั้งค่าและกด Start ครั้งแรกเอง และหากผู้ใช้กด Stop โปรแกรมจะจำสถานะหยุดข้ามการเปิดโปรแกรมจนกว่าจะกด Start Tunnel อีกครั้ง.

ถ้าเปลี่ยน **Runtime API key**, **Tunnel ID** หรือ tunnel-client override ขณะที่ Persistent Tunnel Runtime เดิมทำงานอยู่ lnwjud จะรักษา ownership ให้ชัดเจน. สำหรับการเปลี่ยน tunnel-client โปรแกรมจะ validate path ใหม่ก่อน จากนั้นหยุดและยืนยัน runtime เดิมผ่าน executable owner ที่บันทึกไว้ **ก่อน** commit custom/bundled selection ใหม่; ถ้าหยุด owner เดิมไม่ได้ จะไม่ start client ตัวใหม่ซ้อน. สำหรับการเปลี่ยนเฉพาะ credentials การ Start แบบ manual จะ reconnect alias `lnwjud` เดิมและถือว่าสำเร็จเมื่อ Health/Ready/control-plane poll ผ่าน. แต่ถ้า Tunnel ID เปลี่ยนขณะที่ runtime เดิมยังรันอยู่ lnwjud จะไม่หยุด runtime เดิมอัตโนมัติเพื่อสลับทันที เพราะ official tunnel-client ยังไม่มี primitive ที่พิสูจน์ ready-before-retire overlap; ให้ผู้ใช้กด Stop Tunnel เดิมก่อนแล้วจึง Start Tunnel ID ใหม่. Auto reconnect จะไม่เปลี่ยนไปใช้ Tunnel ID อื่นเอง และการบันทึก key/path/profile จะไม่ override desired `stopped` ของผู้ใช้.

**หลายแชท / หลายเครื่อง:** lnwjud หนึ่ง instance + Secure Tunnel `lnwjud` หนึ่งตัวถูกออกแบบให้ใช้ร่วมกันได้หลาย ChatGPT chats/หลาย workspace พร้อมกัน จึง **ไม่ต้องและไม่ควรสร้าง profile/tunnel แยกต่อแชท**. Desktop HTTP MCP แยก concurrent MCP sessions อยู่แล้ว และตั้งแต่ v4.62.0 lnwjud จะกำหนด `MCP_MAX_CONCURRENT_REQUESTS=32` ให้ bundled tunnel-client โดยตรง พร้อม TTL 168 ชั่วโมง เพื่อให้มี headroom เมื่อหลายแชท fan-out tool calls พร้อมกัน. แต่ถ้ารัน lnwjud หลายเครื่อง เช่น Mac + Windows และต้องการให้แชทหนึ่งไป Mac อีกแชทหนึ่งไป Windows แบบแน่นอน ให้ใช้ **Tunnel ID + ChatGPT Tunnel connection แยกต่อเครื่อง**. tunnel-client รองรับ HTTP replicas ที่แชร์ Tunnel ID ได้ในเชิง transport แต่ queued work จะถูกส่งไปยัง replica ที่ poll ได้ก่อน จึงไม่ได้ผูกแชทกับเครื่องใดเครื่องหนึ่ง. Remote MCP ผ่าน ngrok + OAuth ยังเป็นวิธี Recommended และมี transport hop น้อยกว่า จึงอาจตอบสนองเร็ว/นิ่งกว่าภายใต้ burst สูงได้.

ไม่ต้องรันคำสั่ง `init`, `doctor` หรือ `run` เองในการใช้งานปกติ

Runtime key ถูกเก็บด้วย secure storage ของระบบและ profile จะอ้าง key ผ่าน `env:CONTROL_PLANE_API_KEY` แทนการเขียน key จริงลง YAML Windows legacy envelope จะ migrate ผ่าน native helper ครั้งเดียว

## 5. เชื่อม lnwjud เข้ากับ ChatGPT

1. เปิด **ChatGPT บนเว็บ → Plugins → + → Add custom MCP server**
2. ตั้งชื่อปลั๊กอิน เช่น `lnwjud` และเลือก Connection แบบ **Tunnel**
3. เลือก Tunnel ที่สร้างไว้ หรือใส่ `tunnel_id` ตามที่ฟอร์มรองรับ
4. หากใช้ Runtime API key สำหรับ Tunnel ใน lnwjud ให้เลือก **No authentication** ในฟอร์ม ChatGPT; Runtime API key ใช้ยืนยันระหว่าง tunnel-client กับ OpenAI ไม่ใช่ OAuth client secret
5. ยืนยันคำเตือน กด **Create as a plugin** แล้ว **Install**. ถ้า workspace ยังใช้เมนู Apps แบบเดิม ให้เปิด Developer mode เฉพาะเมื่อจำเป็นตามสิทธิ์ของ workspace และทำขั้นตอนสร้าง/เผยแพร่เดิม
6. เปิดแชทที่รองรับ เลือก `@lnwjud` และเรียก `workspace_list` แบบอ่านอย่างเดียว. หลังอัปเดต tools ให้ Refresh connection ที่หน้ารายละเอียด Plugins

หน้า admin ของ tunnel-client ใช้ `http://127.0.0.1:<พอร์ตปัจจุบัน>/ui` ซึ่งพอร์ตเปลี่ยนได้ทุกครั้งที่ runtime เริ่มใหม่ ดู URL ของ runtime ที่กำลังรันจาก **Settings → Persistent Tunnel Runtime → Tunnel admin UI** หรือบรรทัด `WEB UI` ล่าสุดใน Tunnel Live Logs; อย่าใช้ `/ui` บนพอร์ต Local MCP (`/mcp`) หรือ URL จาก log รอบเก่า

### สำหรับคนที่เคยเปิด Tunnel ไว้ก่อนอัปเดต

1. ติดตั้ง lnwjud v5.6.4 แล้วเปิดโปรแกรมตามปกติ **ใช้ Tunnel ID เดิมได้เลย** ไม่ต้องสร้าง Tunnel ใหม่ หากเปิด Persistent Tunnel Runtime ไว้ โปรแกรมจะเริ่มเชื่อมต่อให้อัตโนมัติ
2. ดูสถานะที่ **Settings → เชื่อมต่อ ChatGPT → Persistent Tunnel Runtime** ให้ขึ้นว่า Tunnel กำลังทำงาน หากยังไม่ทำงาน ให้กด **Start Tunnel** ครั้งเดียวและรอจนปุ่มกลับมาใช้งานได้
3. ใน ChatGPT ถ้ามีแอป MCP เดิมอยู่ ให้กด **Refresh** ที่แอปนั้น หากยังไม่มี ให้สร้างแอป MCP โดยเลือก **Tunnel → Tunnel ID เดิม → ไม่มีการยืนยันตัวตน → สร้าง** ไม่ต้องกรอกช่อง OAuth แม้เคยเห็นข้อความ `Unauthorized - Access token is missing`
4. ถ้า lnwjud แจ้งว่าไม่สามารถตรวจสอบ Tunnel ตัวเก่าได้อย่างปลอดภัย ให้ **รีสตาร์ต Windows** แล้วเปิด lnwjud ใหม่ จากนั้นลองข้อ 2–3 อีกครั้ง โปรแกรมจะไม่ปิด process ที่ยืนยันไม่ได้เอง บน macOS/Linux หากสงสัยว่ามี runtime เก่าค้าง ให้รีสตาร์ตเครื่องก่อนลองใหม่เช่นกัน
5. หากยังไม่เชื่อม ให้เปิด **Live Logs → Tunnel** และดูข้อความผิดพลาดล่าสุด เมื่อติดต่อผู้ดูแล ให้ส่งเฉพาะข้อความผิดพลาดโดยปิดบัง Runtime API key และข้อมูลส่วนตัว

กรณีที่พบจริงคือมี `tunnel-client` สองตัวใช้ Tunnel ID เดียวกัน ตัวเก่าชี้ไปยัง MCP พอร์ตที่ปิดแล้ว ทำให้บางคำขอจาก ChatGPT ล้มเหลวเป็น `424 Failed Dependency` และอาจเห็น `Unauthorized - Access token is missing` ในหน้าสร้างแอป การเปลี่ยนไปเลือก OAuth ไม่แก้พอร์ตเก่าที่ค้างอยู่ lnwjud v5.6.4 บน Windows จะหยุดเฉพาะตัวเก่าที่ตรวจยืนยันว่าเป็นของโปรแกรมและใช้ Tunnel ID เดียวกัน

ถ้าเพิ่งอัปเดต lnwjud หรือ tool schema เปลี่ยน:

1. กด **Refresh connector** ใน ChatGPT ก่อน
2. ถ้ายังเห็น schema/tool เก่า ค่อยเปิดแชทใหม่

การ refresh connector สำคัญเมื่ออัปเดต build เพราะ ChatGPT อาจ cache tool schema จาก connection เดิมไว้

## 6. ทดสอบหลังเชื่อมต่อ

เริ่มจาก read-only ก่อน เช่น:

```text
Use lnwjud to list registered workspaces, report Git status for the active project, and summarize the top-level project tree. Do not modify anything.
```

ถ้าผ่าน แปลว่าเส้นทางนี้ทำงานครบ:

```text
ChatGPT → OpenAI Secure MCP Tunnel → bundled tunnel-client → lnwjud Desktop HTTP MCP → local tools
```

จากนั้นจึงลองงานเขียนไฟล์หรือ execute

## 7. Work Log / บันทึกการทำงาน

หน้า **บันทึกการทำงาน / Work Log** แสดง TASK / RESULT / ERROR พร้อม Workspace และ Session เพื่อแยกงานหลายแชท/หลายโปรเจกต์

ใน Native Runtime รุ่น 6.0.0 รายการใหม่ของ shell, project runner, Git และ managed process เก็บรายละเอียดที่เกี่ยวข้อง เช่น คำสั่ง, executable, arguments, working directory, exit code, timeout, stdout/stderr หรือ process log แบบจำกัดขนาด กดดูเพิ่มเพื่ออ่านหลายบรรทัด ค้นหา คัดลอก หรือส่งออกข้อมูลที่บันทึกไว้ได้ การแก้ไฟล์จะแสดงพาธ จำนวน bytes/บรรทัด และตัวอย่างข้อความก่อน–หลังแบบจำกัดขนาดเมื่อไม่พบลักษณะข้อมูลอ่อนไหว ไม่เก็บเนื้อหาไฟล์ที่เขียนทั้งหมด

คำสั่งและผลลัพธ์ที่ตรวจพบลักษณะ credential จะถูกละไว้ทั้งฟิลด์ การตรวจนี้เป็น best-effort ไม่สามารถรับประกันว่าจะตรวจพบความลับทุกรูปแบบ ข้อมูลละเอียดถูกเก็บใน local audit database และอาจอยู่ในไฟล์ export/backup ที่ผู้ใช้สร้าง ควรตรวจข้อมูลก่อนแชร์ ไม่ควรใส่ความลับลงในคำสั่งหรือ output โดยตรง ประวัติที่เคยเก็บเพียงจำนวน bytes ไม่สามารถกู้ข้อความเดิมย้อนหลังจาก Work Log ได้

ตั้งแต่ v4.61.0 เมื่อเริ่มพิมพ์ค้นหา Work Log ระบบจะตรึงรายการเป็น snapshot ณ ตอนเริ่มค้นหา ข้อความใหม่ที่เข้ามาจะไม่แทรกหรือดันผลลัพธ์ให้กระโดดระหว่างค้นหา; เมื่อล้างคำค้นจึงกลับไปแสดง feed ล่าสุดทันที. Live Logs ทุกแท็บใช้พฤติกรรมเดียวกัน และปุ่ม **Pause** จะตรึง feed จริง ๆ; **Follow** จะกลับไปรับรายการใหม่เมื่อไม่มีคำค้นค้างอยู่. ตั้งแต่ v4.62.0 snapshot จะตรึงข้อมูล Workspace ที่ใช้กรอง/แสดงผลไปพร้อมกันด้วย จึงไม่เกิดการโหลด full-detail search ซ้ำทุกครั้งที่ dashboard refresh ขณะกำลังค้นหา

ใน v4.11.0:

- tool call ใหม่ควรแสดง target/operation จริง แทนการเห็นแค่ `SUCCESS`
- `shell`, `git`, `process_start`, `project_*` และ process follow-up จะแสดง executable/arguments ที่รู้จริง
- file tools จะแสดง path หรือ source → destination
- capability tools จะแสดง action/operation และ target ที่ปลอดภัยต่อการ log
- secret/token/password/API key จะถูก redact จาก activity summary
- TASK ของ `project_*` จะอัปเดตเป็น resolved command จริงเมื่อ gateway resolve command แล้ว
- follow-up เช่น `process_status` จะจำ command ต้นทางของ process handle

ประวัติเก่าที่บันทึกมาตั้งแต่ build ก่อนมี target detail ไม่สามารถย้อนสร้าง command ที่ไม่เคยถูกเก็บได้ จึงจะแสดง `details unavailable (legacy log)` แทนการทำให้เข้าใจผิดว่า `SUCCESS` คือรายละเอียดคำสั่ง

## 8. Durable Goal Continuation / ทำงานต่อจากจุดเดิม

อ้างอิง native v6.0.7 source ไม่ใช่ compatibility runtime 5.x

1. เรียกปลั๊กอิน lnwjud เครื่องที่ผู้ใช้ระบุ ตรวจ workspace และ Goal เดิม
2. ใช้ `run_goal` กับ goalKey เดิม หรือ `engineering_start_task` สำหรับ Engineering Goal ระบุ scheduledContinuation auto เฉพาะเมื่อได้รับอนุญาต
3. อ่าน get_goal และ get_scheduled_continuation เรียก prepare_scheduled_continuation แล้วทำตามผล create/reuse/reconcile เก็บ ID และ receipt ที่ host คืนจริง
4. ใช้ Native ChatGPT Scheduled Task รายชั่วโมงเพียงตัวเดียว ทุก wake เรียก claim_scheduled_continuation ด้วย ID เดิมก่อนเปลี่ยน workspace
5. ใช้ checkpoint_goal พร้อม revision ปัจจุบัน, stepUpdates, blockers, evidence, trackedTasks และ resumeContext ที่ทำงานต่อได้ ตรวจ process/CI เดิม ไม่เริ่มซ้ำ
6. เมื่อผลลัพธ์และหลักฐานครบ ให้ cancel_scheduled_continuation ปิด task เดิมผ่าน host ตรวจ receipt จริง บันทึกด้วย record_scheduled_continuation_receipt แล้ว finish_goal และตรวจ get_goal ว่า terminal

ไม่มี Workspace Writer Lease ใน native v6.0.7 แต่ยังตรวจ owner, workspace, สิทธิ์ และงานที่กำลังรันจริง ไม่จำลองผลและไม่ใช้ scheduler อื่นแทนโดยพลการ

## 8A. Engineering Harness — Senior coding workflow

- เปิด Settings → Engineering Harness เลือก preset ตามความเสี่ยง (ปิดเป็นค่าเริ่มต้น)
- engineering_prepare_task ตรวจ manifest, AGENTS.md และ scoped policy แบบ read-only; engineering_start_task สร้างหรือ resume Goal เดิม
- engineering_get_status ตรวจ revision, policy, required gates และผลจริง; engineering_inspect_diff เก็บหลักฐาน source
- เมื่อ policy เปลี่ยน ใช้ refreshPolicyRevision กับ objective/scope เดิม ไม่สร้าง Goal ใหม่หรือทิ้ง required gate เดิม
- งานแก้ behavior ที่พ่วง README ยังคงมี behavioral gates; typo/docs ล้วนไม่เพิ่ม regression test โดยไม่มีเหตุผล; release/deploy ต้องมีหลักฐาน exact SHA และ artifacts
- ตั้ง schedule จาก Engineering Goal ได้ด้วย scheduledContinuation; การ refresh/adopt policy ทำแยกจากการเปลี่ยน schedule
- หาก review/check ไม่มีหลักฐานหรือ provider ใช้ไม่ได้ ให้คง gate ค้าง ไม่กรอกผลผ่านเอง

อ่าน [คู่มือ native](CHATGPT_LONG_SESSION.md) และ [skill](../.agents/skills/lnwjud-scheduled-continuation/SKILL.md)

## 9. Active Projects และหลายแชทพร้อมกัน

v4.11.0 รองรับ Active Projects หลายรายการพร้อมกัน

- แต่ละ MCP session มี session identity แยกกัน
- process/task handle ถูกแยกตาม owner/session
- file / Git / process / shell / database / Office / native-path tools ต้องทำงานได้กับ **ทุก workspace ที่อยู่ใน Active Projects set** ไม่ใช่เฉพาะ Primary Project
- ถ้า request มี absolute `path`, `cwd`, database `target` หรือ path field ที่ชี้ไปยัง Active Project ตัวอื่น runtime จะ route `workspaceId` ไปยังสมาชิกที่ครอบ path นั้นโดยอัตโนมัติ; เมื่อ Full Bypass ปิด path ที่ไม่อยู่ใน Active set ยังถูก guard ตามเดิม
- Primary Project เป็นเพียงค่า default เมื่อ client ไม่ได้ระบุ project/path ชัดเจน ไม่ใช่ขอบเขตสิทธิ์เพียงรายการเดียว
- Work Log และ Live Logs สามารถกรอง Workspace / Session ได้

อย่าเลือกทั้งไดรฟ์เป็น Active Project เพียงเพื่อความสะดวก ถ้างานจริงอยู่ใน project folder ที่เจาะจง

lnwjud จะไม่สแกนหรือลงทะเบียน filesystem root อัตโนมัติแล้ว รวมถึง mount/network path ที่ไม่ได้เลือกเอง ให้เพิ่มเฉพาะโฟลเดอร์โปรเจกต์ที่ต้องใช้ผ่านหน้า Projects หรือระบุ `--workspace` สำหรับ STDIO. รายการ legacy ที่ระบบเคยสร้างเองจะถูก archive แบบกู้กลับได้ โดยไม่ลบโฟลเดอร์หรือ project registration จริง

## 10. Permission และการลบไฟล์

Profile หลัก:

- `safe` — อ่านได้ แต่ write/execute หลายอย่างต้องอนุมัติ
- `balanced` — ใช้งานพัฒนาปกติได้สะดวกขึ้น
- `full` — สำหรับเครื่อง/โปรเจกต์ที่เชื่อถือได้
- `custom` — host-defined policy

การเลือก `full` อย่างเดียวไม่เปิด Full Bypass. ในหน้า **Settings → โหมดเต็มสิทธิ์ (Unrestricted)** มี toggle แยก 2 ตัว:

- **Desktop Full Bypass** — ใช้กับ Desktop HTTP MCP และ Secure Tunnel
- **STDIO Full Bypass** — ใช้กับ direct local STDIO เท่านั้น

ทั้งคู่เริ่มต้นเป็น OFF และเปิดได้เฉพาะเมื่อ profile ของ transport นั้นเป็น Full. เมื่อ OFF งานทั่วไปของ Full Access ไม่ถาม แต่ tool ที่กำหนดว่าต้องยืนยันเสมอ, deletion/data loss, destructive command, protected path, Active Project/Strict Roots ยังคงใช้ policy/approval ปกติ.

เมื่อ ON lnwjud จะไม่ถามอีกและข้าม application-level confirmation, native host approval, profile/command policy, always-confirm tools, Active Project/allowed roots/protected path. Absolute path หรือ cwd นอกโปรเจกต์ส่งต่อได้โดยไม่ถาม แต่ relative traversal ยังเป็น input ผิด. Work Log/Audit จะแสดง `FULL BYPASS ON` / `authorizationMode: full_bypass` โดยไม่ปลอมว่าผู้เรียกส่ง `userConfirmed: true`.

Full Bypass ไม่ได้ทำให้ Windows ACL/UAC, antivirus, file lock, schema/input validation, file/process existence, process ownership, runtime ที่หาย, API credential, remote service หรือ child MCP policy หายไป. การแก้/ลบนอก workspace อาจถาวรเพราะไม่มี Recovery Trash/checkpoint.

เมื่อ Full Bypass ปิด `delete_file` เป็น deletion primitive ที่ออกแบบให้ทำงานร่วมกับ Recovery Trash เมื่อ target รองรับการกู้คืน ส่วนคำสั่ง arbitrary shell/script ถือเป็น opaque execution และไม่ควรสมมติว่าสามารถกู้ผ่าน Recovery Trash ได้ทุกกรณี

## 11. Recovery Center

เปิด **Settings → Recovery Center**

มีข้อมูลหลัก:

- Recovery Trash จากไฟล์ที่ลบผ่าน supported flow
- backup ก่อน binary replacement ที่รองรับ
- encrypted checkpoints

ตารางหน้า Recovery แสดงรายการล่าสุดในพื้นที่คงที่พร้อม scrollbar ส่วน retention ผู้ใช้เลือกเอง โดย **ผู้ใช้ที่ยังไม่เคยตั้งค่า retention จะเริ่มต้นที่ 30 วัน**; ถ้าเคยตั้งค่าไว้แล้ว โปรแกรมจะคงค่าของผู้ใช้เดิมไว้:

- `0` วัน = ไม่ลบอัตโนมัติ เก็บจนกว่าจะจัดการเอง
- มากกว่า `0` = ลบข้อมูล recovery ที่เก่ากว่าจำนวนวันที่ตั้งไว้

เมื่อเปลี่ยนจากไม่ลบอัตโนมัติไปเป็น retention ที่สั้นลง โปรแกรมจะเตือนก่อน เพราะข้อมูลเก่าอาจถูก cleanup ทันที

## 12. Live Logs

Live Logs ใช้ดูสถานะ realtime ของ:

- Tunnel/runtime lifecycle
- MCP activity
- managed processes/tasks

ถ้างาน fail ให้ดู Live Logs และหน้า Doctor ก่อน ไม่จำเป็นต้องเปิด PowerShell เพื่อรัน tunnel-client เอง

External MCP/Serena จะถูกปิดเมื่อ idle ตามค่าที่ตั้งไว้ โดยไม่ตัด call ที่กำลังทำงานอยู่. เมื่อปิดโปรแกรม, เปลี่ยน command, ปิดใช้งาน หรือลบ server ระบบจะ abort การเชื่อมต่อที่รออยู่และปิด process tree ที่ lnwjud เป็นเจ้าของ (process group บน macOS/Linux และ `taskkill /T /F` บน Windows). ถ้าตรวจไม่ได้จริงจะแสดง `termination_unverified` ใน `mcp_list` และ Doctor แทนการรายงานว่าสำเร็จ.

การสร้างไฟล์ภาพ/ไฟล์ไบนารีจาก ChatGPT แล้วส่งเข้าโฟลเดอร์โดยตรงไม่ใช่ความสามารถอัตโนมัติของ MCP bridge: ใช้เครื่องมือสร้างภาพของ ChatGPT แล้วดาวน์โหลดไฟล์ จากนั้นให้ lnwjud `copy_file` ไปยังโฟลเดอร์ที่อนุญาต หรือใช้ `write_file` เฉพาะข้อความ UTF-8. lnwjud ไม่รับ file-id จากหน้า ChatGPT เพื่อเขียนลงดิสก์เองโดยไม่มีการสั่ง copy ที่ชัดเจน. **หมายเหตุ Issue #219:** `write_file` แบบ `mode: "create_new"` ป้องกันการเขียนทับไฟล์ปลายทาง แต่ยังใช้ไฟล์ชั่วคราวก่อนทำ hard link ไม่รับประกัน `fsync`, file/parent directory durability, ordered native inode/descriptor receipt หรือทราบผลแน่นอนเมื่อการเชื่อมต่อขาดหลังเริ่มเขียน; ข้อจำกัดบน macOS exFAT ยังไม่มีหลักฐานรับรอง อ่าน [สัญญาความสามารถ v5.9.0](architecture/FILE_PUBLICATION_CONTRACT_V5_9_0.md).

## 13. Doctor / Troubleshooting

อาการที่พบบ่อย:

| อาการ | ตรวจสอบ |
|---|---|
| ไม่พบ `agent_swarm_run` ใน ChatGPT | ใน lnwjud ไปที่ **ตั้งค่า → เครื่องมือ** เปิด **Codex delegation** และบันทึก จากนั้นไปหน้า **เครื่องมือ** เปิด `agent_swarm_run` การเปลี่ยนแปลงมีผลกับ MCP/Tunnel ที่เปิดอยู่ทันที หาก ChatGPT ยังแสดงรายการเก่า ให้รีเฟรชหรือสแกนเครื่องมือของแอปที่เชื่อมต่อใน ChatGPT แล้วลองใหม่ |
| ChatGPT ยังเห็น tool/schema เก่า | Refresh connector ก่อน ถ้ายังเก่าค่อยเปิดแชทใหม่ |
| Tunnel ไม่เชื่อม | ตรวจ Runtime API key, Tunnel ID, association และกด Reconnect Tunnel เดิม |
| tunnel-client override เสีย | ล้างช่อง override แล้วกด Use bundled |
| Work Log ของรายการเก่ามี `details unavailable (legacy log)` | เป็นข้อมูลเก่าที่ไม่เคยเก็บ target จริง ไม่ใช่ error ของ tool call ใหม่ |
| งาน execute ไม่ผ่าน | ตรวจ Active Projects และ Permission profile |
| process ยังทำงาน | ใช้ process/task status/logs แทนการ tight-poll หรือเปิดคำสั่งซ้ำ |
| มีหน้าต่าง CMD/PowerShell เด้งตอนโปรแกรมทำงาน | ไม่ควรเกิดใน internal launch ปกติ; เก็บเวลา/operation ที่ทำแล้วดู Live Logs เพื่อหา regression |
| เห็น `Console Window Host (conhost.exe)` ใน Task Manager | Windows อาจสร้าง conhost แบบซ่อนสำหรับ console-subsystem child เช่น PowerShell ได้ เป็นเรื่องปกติถ้าอายุสั้น/CPU ต่ำ; ถ้า CPU สูงต่อเนื่องให้เก็บ PID/เวลาแล้วตรวจ process parent |
| Office tool ใช้ไม่ได้ | ตรวจว่า Microsoft Office ติดตั้งและไฟล์ไม่ถูก lock |
| `screen_record` ใช้ไม่ได้ | ตรวจ ffmpeg บน PATH |

หน้า Doctor ของ v4.11.0 ตรวจ Persistent Tunnel identity/runtime, readiness, health, polling, local MCP binding และ tunnel-ID mismatch ได้ด้วย

**หมายเหตุ Agent Swarm:** ต้องเปิดทั้งสวิตช์ Codex delegation และเครื่องมือ `agent_swarm_run` การเปิด Full Bypass หรือการอนุญาต EXECUTE อย่างเดียวไม่ทำให้เครื่องมือที่ปิดไว้ปรากฏขึ้น การดูรายการ/สถานะเป็นการอ่านข้อมูล ส่วนการเริ่มหรือยกเลิก Agent Swarm ยังต้องผ่านการอนุมัติจากเครื่องที่รัน lnwjud

## 13A. ฟีเจอร์ใน source v5.8.0 — Workflows, Doctor และ CSV/XLSX

- **เวิร์กโฟลว์ 6 แบบ:** เลือกโครงการ, รีวิวโค้ด, ตรวจความพร้อม Release, ตรวจการเชื่อมต่อ, ตรวจข้อมูล และสร้างรายงานต้นแบบได้ทั้งภาษาไทย/อังกฤษ ระบบตรวจช่องที่จำเป็นก่อนเตรียมงานและแสดงตำแหน่งที่ต้องแก้ โดย **เตรียมร่างไม่เท่ากับเริ่ม Goal** และไม่สร้าง Scheduled Task อัตโนมัติ
- **Doctor:** แท็บ Checks/Calls/Results/Resources แสดงข้อมูลที่ระบบวัดหรือพบจริง เช่น Goal และเครื่องมือที่เลือกได้จากรายการ ไม่ต้องจด ID; เลือกทั้งหมดเป็นค่าเริ่มต้น บางข้อมูลอาจแสดง `unknown`/`unavailable` เมื่อระบบยังไม่มีหลักฐาน ห้ามตีความเป็นศูนย์หรือสถานะปกติ
- **ผลลัพธ์/Recovery:** ดูหลักฐานตาม Goal และ preview การเปลี่ยนแปลงที่มีขอบเขต ก่อนเรียก restore ต้องตรวจ Project, Goal revision, สิทธิ์และ hash ตามจริง ไม่ใช่คำสั่ง Undo ที่ปลอดภัยโดยอัตโนมัติ
- **CSV/XLSX:** เลือกไฟล์ผ่าน Browse ของระบบเพื่อตรวจโครงสร้าง/ข้อมูล เปรียบเทียบเซลล์ และสร้างรายงาน; ไฟล์ต้นฉบับไม่ถูกเขียนทับเป็นค่าเริ่มต้น ความสามารถ native Office ขึ้นกับ OS, โปรแกรมและ provider ที่ติดตั้ง; ถ้าไม่พร้อมจะแสดง `needs_setup`/`unsupported` ตามจริง
- **การค้นหาและหน้าจอ:** dropdown/Settings ใช้รูปแบบเดียวกัน, Git เปิดโฟลเดอร์ที่มีการเปลี่ยนแปลงและยังพับได้, Work Log เริ่มที่ทุกโปรเจกต์, การค้นหาจะแสดงสถานะกำลังโหลดเมื่อจำเป็น
- **การตรวจสอบก่อนเผยแพร่:** ต้องผ่าน release gates ของ commit บน `main` สำหรับ Windows/macOS/Linux, package provenance และ SHA256 พร้อมเปิดไฟล์ติดตั้งทดลองใน host ที่รองรับ; ผล unit tests บนเครื่องหนึ่งไม่ใช่หลักฐานว่า native provider อีกระบบใช้ได้

คู่มือนี้แยก **source v5.8.0** ออกจาก **public release ล่าสุด** ในหัวเอกสารจนกว่า GitHub จะเผยแพร่ artifact ของ v5.8.0 จริง

---

## 14. Local STDIO สำหรับ Codex/IDE

Secure Tunnel สำหรับ ChatGPT web ใช้ **Desktop HTTP MCP** และ bundled tunnel-client

ส่วน Codex CLI หรือ MCP host ที่อยู่บนเครื่องเดียวกันใช้ packaged STDIO launcher ได้โดยตรง:

```text
lnwjud-mcp-stdio.cmd --workspace E:\projects\my-app
```

ครั้งแรกต้องระบุ `--workspace` (หรือเพิ่มโปรเจกต์ไว้ก่อน) ระบบจะไม่เดา drive เริ่มต้นจาก `C:`/home/current directory

สำหรับรุ่นเผยแพร่ 6.0.0 launcher ใช้ `lnwjud-runtime.exe --mcp-stdio` โดยตรง; รุ่น 5.9.7 เก่าใช้ Electron host ทั้งสองแบบไม่ต้องลง Node.js system-wide สำหรับการใช้งาน MCP ที่ติดตั้งแล้ว

## 15. Build Rust จาก source

ทำตามขั้นตอนใน [คู่มือ build Rust Desktop](../FULL_README.md#build-the-rust-desktop-from-source) เพื่อเปิดแอปด้วยโปรไฟล์แยกสำหรับทดสอบ จากนั้นใช้ [คู่มือแพ็กเกจ Windows](development/PACKAGING_WINDOWS.md) เพื่อตรวจตัวติดตั้งและการย้อนกลับ รุ่นที่เผยแพร่แล้วมีขั้นตอน build จาก tag ของตัวเอง [Build the published 5.x reference](../FULL_README.md#build-the-published-5x-reference)
