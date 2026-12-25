# Hulk-Smash — Verified Target Analysis and Minimal Rust Architecture

This is a static-analysis record and clean-room architecture specification, not implementation code.
It is based only on `E:\Smash\Nexus-Setup-3.0.13.exe` and bytes embedded in that file. Neither the
target nor its extracted payloads were executed. **Hulk-Smash** is a native Windows x64 Rust
reimplementation of the observed installer/helper workflow, using its own names, locations, and
service contract.

---

## 1. Verified facts about the target

### 1.1 Outer executable

`Nexus-Setup-3.0.13.exe` is a small MinGW-w64 **installer/deployment bootstrapper** for
`LDBypass for Windows`. It is not a standalone application, maths/registry utility, .NET assembly,
or Python/Tk program. Its real payloads are embedded resources.

| Property | Verified value |
|---|---|
| File size / SHA-256 | 196,371,968 bytes / `36f6ed4658bfe4b75e66539da0f136b2c58c5bb67d323a5ec2694b56c7c58e32` |
| Format | PE32+, x64 (`0x8664`), native, no CLR/.NET metadata |
| Toolchain | MinGW-w64, `GCC: (GNU) 16.2.0` |
| Subsystem / entry / image base | Windows GUI (2), RVA `0x1420`, `0x140000000` |
| Version metadata | Company `LDBypass`; FileDescription `LDBypass for Windows Setup`; ProductName `LDBypass for Windows`; File/ProductVersion `3.0.13.0` |
| Embedded manifest XML | `assemblyIdentity` `LDBypass.Setup` version `3.0.7.0`; PerMonitorV2; Windows 10/11 `supportedOS` |
| Size distribution | 10 sections; `.text` is only `0x2a70` virtual bytes; `.rsrc` is about 99.95% of the file |

**Version strings disagree in the target itself:**

| Location | Value |
|---|---|
| Outer PE FileVersion / ProductVersion | `3.0.13.0` |
| Outer build-label literal | `3.0.13-win` |
| Outer manifest `assemblyIdentity` | `LDBypass.Setup` `3.0.7.0` |
| Add/Remove `DisplayVersion` written by setup | `3.0.11` |
| Embedded helper FileVersion / ProductVersion | `3.0.13.0` |

Relevant outer imports confirm the bootstrapper role:

- `KERNEL32`: resource loading (`FindResourceW`, `LoadResource`, `LockResource`,
  `SizeofResource`), file/directory operations, `GetTempPathW`, `TerminateProcess`,
  `CreateToolhelp32Snapshot` / process enumeration, and process waiting.
- `ADVAPI32`: only registry creation/write/delete/value deletion and key closing.
- `SHELL32` / `SHLWAPI`: `SHGetFolderPathW`, `ShellExecuteExW`, `ShellExecuteW`,
  `PathFileExistsW`, `PathRemoveFileSpecW`.
- `ole32`: `CoInitializeEx`, `CoCreateInstance`, `CoUninitialize` for shell-link creation.
- `USER32`: only `FindWindowW`, `PostMessageW`, `MessageBoxW`.
- No WinHTTP/Winsock, no CLR, no GUI toolkit imports.

The 624-byte manifest is stored under a **named** resource type `RT_MANIFEST` with id `24`, rather
than the conventional numeric `RT_MANIFEST` type `24` / id `1`. No other outer resources exist
besides those listed below.

### 1.2 Embedded `.rsrc` payloads

| Resource | Id | Size (bytes) | RVA | Verified content |
|---|---:|---:|---:|---|
| Named `RT_MANIFEST` | 24 | 624 | `0x20160` | XML manifest described above |
| `RCDATA` | 101 | 6,209,024 | `0x203d0` | `LockDownBrowserHelper.exe` helper |
| `RCDATA` | 102 | 165,968 | `0x60c1d0` | `WebView2Loader.dll` |
| `RCDATA` | 103 | 189,889,024 | `0x634a20` | Respondus LockDown Browser MSI |
| `VERSION` | 1 | 552 | `0xbb4c420` | Outer version information |

Payload SHA-256 values:

- RCDATA 101: `fd08f66b0427672778e70e4361c5a769793967b5ffbc516b0c7c2a251ec2a1e9`
- RCDATA 102: `462b36fd1be6ca9f7563466a89e57c41ef4a4def3e0a84fa885d203aea4a3aaf`
- RCDATA 103: `ce93cc4145fa87945a45c5a54ca90f7e2263987785aa12569f2503458a70f9d0`

**RCDATA 101 — native helper.** PE32+ x64 Windows GUI executable, MinGW-w64, no CLR. Its version
metadata is Company `LDBypass`, Description/ProductName `LockDown Browser Helper`, InternalName
`LockDownBrowserHelper`, OriginalFilename `LockDownBrowserHelper.exe`, File/ProductVersion
`3.0.13.0`. Its only resources are named `RT_MANIFEST` id `24` (12 bytes, ASCII `app.manifest`)
and version information; the HTML and JavaScript are string literals, not resources.

Static imports and strings show these capabilities:

- **Lifecycle/control:** single-instance mutex `Local\ldhush.single`, window class `LDHushWnd`,
  helper message `LDHushMsg`, tray icon/menu, and hotkeys. Embedded instructions and menu/status
  strings include `Show / Hide (Ctrl+Alt+L)`, `Ctrl+Shift+B`, quit on `Ctrl+Alt+Q`, hide on Esc,
  sign-in/account-check/checkout/add-time/reset/diagnostics/quit actions.
- **Overlay and input routing:** global hook and hotkey APIs, clipboard, `GetAsyncKeyState`,
  `SendInput`, `ToUnicode`, window enumeration/geometry/z-order, display-affinity and GDI capture
  checks. Status literals include `Account check unavailable`, `Access paused`, `No active time`,
  `Sign-in pending`, `Checkout unavailable`, `LDBypass update required`, `LDBypass is ready`;
  diagnostic events cover overlay, z-order, capture visibility, and hook state.
- **WebView2 assistant:** dynamically locates/loads `WebView2Loader.dll`; reports missing loader
  or Microsoft Edge WebView2 Runtime and offers the official Microsoft download page; embeds a
  local readiness/typing-check page, `https://chatgpt.com/`, and JavaScript bridge helpers for
  setting/sending/reading text, focusing controls, and scrolling.
- **Local identity/state and crypto:** device fingerprint inputs from `MachineGuid`, CPU
  `ProcessorNameString`, BIOS `BaseBoardProduct` / `SystemProductName`, and volume serial (observed
  format `v2;guid=...;cpu=...;board=...;prod=...;vol=%08x`); SHA-256 / ECDSA P-256 via CNG;
  DPAPI imports for protected local data; files `device.key`, `credentials.dat`,
  `telemetry.ndjson`, `telemetry.sending.ndjson`, `events.log`-style logging (`nevents.log`
  literal), and atomic temp name pattern `%ls.%lu.tmp`.
- **LockDown Browser discovery:** checks App Paths, WOW6432Node, Uninstall keys, `Respondus` /
  `LockDown` registry data, Start Menu `.lnk` files, file-version APIs, and Program Files paths.
- **Update/telemetry events:** event names include `license_*`, `auth_*`, `device_mismatch`,
  `update_check`, `update_available`, `update_forced`, `update_download`, `overlay_show`,
  `overlay_hide`, `zorder_*`, `capture_*`, `hook_*`, `input_ok`, `exam_start`, `exam_end`,
  `app_launch`, `app_quit`.

**RCDATA 102 — WebView2Loader.dll.** Native x64 DLL, Microsoft WebView2 Loader version
`1.0.2903.40`, imports only `KERNEL32.dll`, and exports `CompareBrowserVersions`,
`CreateCoreWebView2Environment`, `CreateCoreWebView2EnvironmentWithOptions`,
`GetAvailableCoreWebView2BrowserVersionString`, and
`GetAvailableCoreWebView2BrowserVersionStringWithOptions`.

**RCDATA 103 — Respondus LockDown Browser MSI.** Genuine third-party OLE compound-file MSI
(189,889,024 bytes, 44 tables): ProductName `Respondus LockDown Browser`, ProductVersion
`2.16.02`, Manufacturer `Respondus`, UpgradeCode `{8F8905B9-6315-4859-9E19-06BA9DC701C2}`,
ProductCode `{F0200F56-C004-4A13-9C11-59AA360156B7}`, feature `LDBCoreFiles`, shortcuts, `rldb`
URL-protocol registration, and driver custom actions such as `InstallDriverPS`, `StartDriver`, and
`UninstallDriver`. It carries the Respondus/CEF binaries (`LockDownBrowser.exe`, `libcef.dll`,
`LockDownUpdater.exe`, Chromium assets). It is an opaque third-party installer payload, not
LDBypass code, and the outer bootstrapper uses it only when LockDown Browser is not found.

### 1.3 Observed helper API surface

The helper's HTTP strings include host `ldbypass.com`, scheme `https://`, method `POST`,
`Content-Type: application/json`, and User-Agent `LDBypassX-Nexus/1.0`. Observed routes and
adjacent JSON/field literals:

| Route | Adjacent observed fields / literals |
|---|---|
| `/api/update/manifest?platform=windows&version=%hs` | version query; force/optional update strings (`force=1`, `force=0`) |
| `/api/app/challenge` | `app_token`, `purpose`; nearby `challenge_id`, `nonce` |
| `/api/device-sessions/start` | `device_id`, `public_key`, `app_version`, `platform`; nearby `session_id`, `poll_token`, `browser_url` |
| `/api/device-sessions/poll` | `session_id`, `poll_token`; consumed/expired session strings |
| `/api/app/validate-session` | `app_token`, `challenge_id`, `signature`, `device_id`, `app_version`, `text_checksum`, `product_id`, `platform` |
| `/api/app/checkout-link` | `app_token`, `challenge_id`, `signature`, `device_id`, `account_id` |
| `/api/telemetry` | telemetry upload |

Observed account/session result strings include `Sign in required`, `Waiting for sign-in`,
`Network error`, `Payment required`, `This build was revoked`, `This account is bound to another
device`, `Invalid response`, `Invalid signature`, `Sign-in expired`, and
`Account files are unavailable`. The exact request/response ordering and server semantics are not
fully recoverable from static strings; only the route/field surface and status vocabulary are
verified.

### 1.4 Verified outer control flow

**Arguments.** Quiet mode is enabled when the command line contains `/quiet`, `/qn`, or `--quiet`;
`--uninstall` selects uninstall mode (with quiet mode applying to its dialogs when also present).
Dialogs are suppressed in quiet mode. The elevated MSI call always uses `/qn`.

**Install/update path.**

1. Resolve `LOCALAPPDATA`; create `%LOCALAPPDATA%\LDBypassX` and `...\LDBypassX\app`, tolerating
   existing directories. Failure produces `Could not create the install folder.` or
   `LOCALAPPDATA is not available.` unless quiet.
2. Stop a running helper: call `PostMessageW(hwnd, 0x8001, 2, 0)` on window `LDHushWnd`, wait 400 ms,
   enumerate processes named `LockDownBrowserHelper.exe`, open them, call `TerminateProcess`, and
   wait up to 3 s.
3. Write RCDATA 101 to `...\app\LockDownBrowserHelper.exe` and RCDATA 102 to
   `...\app\WebView2Loader.dll`, retrying file creation up to 10 times at 200 ms intervals.
   Failure shows `Could not write LDBypass files. Close LDBypass from the system tray and retry.`
4. Create or replace desktop and per-user Start Menu shortcuts named
   `LDBypass for Windows.lnk` through COM shell links. Register
   `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\LDBypassHelper` with the helper path.
   Create `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\LDBypassHelper` with
   `DisplayName` `LDBypass for Windows`, `DisplayVersion` `3.0.11`, and `UninstallString`
   `"<helper path>" --uninstall`.
5. Check only the two fixed paths
   `C:\Program Files\Respondus\LockDown Browser\LockDownBrowser.exe` and
   `C:\Program Files (x86)\Respondus\LockDown Browser\LockDownBrowser.exe`. If neither exists, write
   RCDATA 103 to `%TEMP%\ldb_setup.msi`; unless quiet, display
   `LockDown Browser is not installed yet. Installing it now (Windows will ask for administrator approval).`;
   launch elevated `msiexec.exe` through `ShellExecuteExW` with verb `runas` and arguments
   `/i "<temp msi>" /qn /norestart`; wait up to 10 minutes; query and close the process; delete the
   temp MSI. No exit-code branch is visible before it continues.
6. Launch the helper with `ShellExecuteW("open", helper, working dir = app)`.
7. Show the success information box unless quiet.

**Uninstall path.**

1. Stop the helper using the same signal/terminate routine.
2. Delete the Run value `LDBypassHelper`; delete desktop and per-user Start Menu
   `LDBypass for Windows.lnk`; delete the hard-coded all-users Start Menu copy at
   `C:\ProgramData\Microsoft\Windows\Start Menu\Programs\LDBypass for Windows.lnk`.
3. Delete files directly under `...\LDBypassX\app`; attempt to remove `app` and `LDBypassX`; delete
   the helper's Uninstall registry key.
4. Show `LDBypass has been uninstalled.` or `Could not uninstall LDBypass.` unless quiet.

The target uninstall does not remove the installed Respondus LockDown Browser, does not delete
non-empty data outside `app`, and leaves the temp MSI only if cleanup fails. The observed helper
payload contains no `--uninstall` literal, so that UninstallString entry point is not visibly
implemented there; Hulk-Smash's helper implements `--uninstall` through the shared uninstall
routine.

### 1.5 Corrections and unresolved details

- The MinGW-w64 CRT `_matherr()` messages (`DOMAIN`, `SIGN`, `OVERFLOW`, `PLOSS`, `TLOSS`,
  `UNDERFLOW`) are compiler runtime data, not application features.
- The `Dw=<char>` fragments are CRT/printf internals, not a command-line flag grammar. The verified
  switches are `/quiet`, `/qn`, `--quiet`, and `--uninstall`.
- The previous Python package, cross-platform registry stubs, duplicate version module, and
  maths-engine model are discarded. The observed bootstrapper and helper contain no Python/.NET
  runtime or cross-platform code.
- Not statically established: the exact account/checkout state-transition order and server response
  semantics, the exact update download/apply behavior, and the purpose of residual literals
  `---selftest`, `--report`, `NX_TEST_SELFTEST`, and a `payload\nexus_payload.dll` fragment. No
  Hulk-Smash module is built around those unresolved details.

---

## 2. Hulk-Smash clean-room architecture

### 2.1 Constraints and conventions

- **Target platform:** Windows 10/11 x64 only. No Linux, macOS, console, or compatibility stubs.
- **Language/runtime:** one native Rust package producing two Windows GUI executables,
  `hulk-setup.exe` and `hulk-helper.exe`. No Python, .NET, embedded interpreter, async runtime,
  TLS stack, or GUI toolkit.
- **Execution model:** setup runs at the user's normal token and elevates only the MSI step.
  Blocking network/update/telemetry work uses standard-library worker threads; the UI/message loop
  and WebView2 stay on the UI thread.
- **Namespace:** Hulk-Smash never uses LDBypass, Respondus, or Microsoft branding, target install
  paths, registry names, mutex/window classes, or domains. Observed HTTP route/field names are
  retained only as the API contract for Hulk-Smash's own service.

| Concept | Hulk-Smash name |
|---|---|
| Product / display name | `Hulk-Smash` |
| Cargo package | `hulk-smash` |
| Executables | `hulk-setup.exe`, `hulk-helper.exe` |
| Install root / binary directory / data directory | `%LOCALAPPDATA%\HulkSmash` / `...\app` / `...\data` |
| Single-instance mutex | `Local\HulkSmash.single` |
| Window class / helper control message | `HulkSmashWnd` / `HulkSmashMsg` |
| Startup value | `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\HulkSmashHelper` |
| Uninstall key | `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\HulkSmash` |
| Shortcuts | Desktop and user Start Menu `Hulk-Smash.lnk` |
| Resource IDs | 101 helper, 102 WebView2 loader, 103 LockDown Browser MSI |
| Quiet/uninstall switches | `/quiet`, `/qn`, `--quiet` (setup); `--uninstall` (setup and helper, via shared routine) |

- **Versioning:** `CARGO_PKG_VERSION` is the only version source. `build.rs` passes it to the
  Windows version resource; the helper uses it for the update manifest query and API
  `app_version`. No duplicate version file or copied target version strings.
- **Backend ownership:** Hulk-Smash uses its own configurable HTTPS service base URL and own
  WebView2 assistant URL. Routes and field names are modeled as Hulk-Smash's API contract; the
  target domain and User-Agent are not reused. HTTPS uses normal OS certificate validation.
- **Third-party assets:** `WebView2Loader.dll`, the Respondus MSI, and the WebView2 Runtime are
  opaque external components. Release inputs are kept in a git-ignored payload directory and are
  included only where law/licence permits. If the LDB MSI asset is absent, setup reports an
  actionable error and never attempts to download a third-party installer.
- **Scope boundary:** Hulk-Smash is an overlay assistant/account client. It does not modify
  LockDown Browser files, settings, or licensing controls and is intended only for environments
  where such an assistant is permitted.

### 2.2 Minimal project skeleton

```text
hulk-smash/
├─ Cargo.toml                  # package hulk-smash; bins hulk-setup + hulk-helper; release profile
├─ Cargo.lock
├─ plan.md                     # this specification
├─ build.rs                    # generates .rc from Cargo version + payload paths; embeds resources
├─ assets/
│  ├─ setup.manifest           # own assembly identity, PerMonitorV2, Windows 10/11
│  ├─ helper.manifest
│  └─ payloads/
│     └─ README.md             # required asset names/formats; release binaries are not committed
├─ src/
│  ├─ lib.rs                   # module declarations and package exports
│  ├─ shared.rs                # names, paths, resource IDs, version/endpoint config, LDB discovery, uninstall
│  ├─ setup.rs                 # setup flow: args, resource staging, MSI, deployment, registration, shortcuts
│  ├─ bin/
│  │  ├─ hulk-setup.rs         # thin entry -> setup::run()
│  │  └─ hulk-helper.rs        # thin entry -> helper::run()
│  └─ helper/
│     ├─ mod.rs                # lifecycle, single instance, control window, tray, overlay, hotkeys
│     ├─ input.rs              # keyboard hook, clipboard, key/text translation, forwarding
│     ├─ webview.rs            # WebView2 loader/runtime, readiness page, assistant URL, JS bridge
│     ├─ auth.rs               # device fingerprint, key/credentials, account/checkout state
│     ├─ net.rs                # WinHTTP HTTPS JSON transport
│     ├─ update.rs             # manifest query, version comparison, force/optional prompt
│     └─ telemetry.rs          # event log, NDJSON queue, upload, diagnostics
└─ tests/
   ├─ wire_contract.rs         # JSON/state-machine contract against a mock transport
   └─ offline_state.rs         # key/credential/queue/atomic-file behavior on Windows
```

`build.rs` writes a `.rc` that embeds standard numeric `RT_MANIFEST` id `1`, version information
from `CARGO_PKG_VERSION`, and RCDATA slots 101–103. Release packaging is two-stage: build
`hulk-helper.exe` first, then build `hulk-setup.exe` with `HULK_HELPER_EXE`, optional
`WEBVIEW2_LOADER_DLL`, and optional `LDB_MSI` supplied to the build script. The helper RCDATA slot
is mandatory. Either external payload slot may be omitted when redistribution is not permitted;
in that case setup/helper surface the corresponding missing-loader or missing-MSI error at runtime.

### 2.3 Direct dependencies

| Crate | Kind | Used by | Purpose |
|---|---|---|---|
| `windows` | runtime | both binaries | Win32 bindings for registry/files/processes/shell links/COM, User32 hooks/hotkeys/tray/overlay, WinHTTP, CNG, DPAPI |
| `webview2-com` | runtime | helper | WebView2 COM interfaces, handler types, and runtime ABI |
| `serde` + `serde_json` | runtime | helper | typed API payloads, update manifest, telemetry serialization |
| `embed-resource` | build-only | both builds | compile the generated `.rc` containing manifests, version info, and RCDATA slots |

No other direct crates are needed. Standard-library threads/channels plus OS-provided WinHTTP, CNG,
DPAPI, and WebView2 cover concurrency, networking, cryptography, and the assistant view. This
avoids a Tokio runtime, a TLS suite, a GUI toolkit, and wrapper crates.

### 2.4 Module responsibilities and verified mapping

| Module | Responsibility | Verified basis |
|---|---|---|
| `shared.rs` | Single source for names, paths, registry keys, resource IDs, helper switches, hotkey/message constants, configurable endpoint/assistant URLs, and package version; LDB path/registry discovery; shared stop/uninstall routine | Outer path/registry/resource strings and process stop; helper paths, mutex/window/hotkey, LDB discovery strings |
| `setup.rs` | Parse `/quiet`, `/qn`, `--quiet`, `--uninstall`; stage embedded RCDATA in bounded chunks; stop old helper; create directories; deploy helper/loader; detect LDB; run elevated MSI; create shortcuts; write Run/Uninstall entries; launch helper; emit quiet-aware notices | Outer resource extraction, directory/file writes, shortcut COM calls, Run/Uninstall writes, LDB paths, `ShellExecuteExW("runas", "msiexec.exe", ...)`, and uninstall branch |
| `helper/mod.rs` | Handle helper `--uninstall` through the shared routine (with deferred self-deletion); single-instance mutex; hidden `HulkSmashWnd` control window and `HulkSmashMsg` handling; Win32 message loop; tray icon/menu/status; overlay show/hide, placement, z-order/display-affinity/capture self-checks; hotkeys Ctrl+Alt+L / Ctrl+Shift+B / Ctrl+Alt+Q; Esc hide; coordinate services | Helper mutex/window/message/menu/status/hotkey strings; User32/GDI imports; overlay/z-order/capture events; corrected uninstall registration |
| `helper/input.rs` | Install/remove keyboard hook; capture clipboard paste; translate key events to text; forward text to the WebView bridge only while the overlay is active; never alter the foreground target application's files/settings | Helper hook, clipboard, `GetAsyncKeyState`, `SendInput`, `ToUnicode`, z-order, and input/readiness instructions |
| `helper/webview.rs` | Locate `WebView2Loader.dll` under the install directory; detect missing loader/runtime and show the official Microsoft WebView2 prompt; host the local readiness page; load the configured assistant URL; provide insert/send/read/focus/scroll bridge calls; report bridge status | Helper `WebView2Loader.dll` / Microsoft Edge WebView2 strings, loader exports, embedded readiness HTML, assistant URL, JavaScript helpers |
| `helper/auth.rs` | Build device fingerprint; create/load CNG ECDSA P-256 key and DPAPI-protected credentials; drive challenge, device-session, validation, checkout-link, and local reset flows through `net.rs`; map result strings to tray/overlay states | Fingerprint/device strings, CNG/DPAPI imports, API routes/fields/status literals, `device.key` / `credentials.dat` |
| `helper/net.rs` | WinHTTP HTTPS JSON GET/POST with `Content-Type: application/json`, own User-Agent, bounded timeouts, bounded error mapping; no hard-coded target domain | Helper WinHTTP imports, `POST`, `Content-Type`, User-Agent, host/scheme, and route strings |
| `helper/update.rs` | Query own update manifest with `platform=windows&version=<package version>`; compare versions; handle forced vs optional branches; present prompt and notify UI; record update events. Apply/download mechanics are owned by the Hulk-Smash service contract | Update route, `force=1`/`force=0`, `update_check`/`update_available`/`update_forced`/`update_download`, version format |
| `helper/telemetry.rs` | Append local event log; maintain `telemetry.ndjson` → `telemetry.sending.ndjson` retry queue; upload batches to own `/api/telemetry`; expose diagnostics view and bounded cleanup | `nevents.log`, `telemetry.ndjson`, `telemetry.sending.ndjson`, event names, `/api/telemetry` |

### 2.5 Installed layout

| Item | Hulk-Smash layout | Observed target analogue |
|---|---|---|
| Install root | `%LOCALAPPDATA%\HulkSmash` | `%LOCALAPPDATA%\LDBypassX` |
| Binaries | `root\app\hulk-helper.exe`, `root\app\WebView2Loader.dll` | `root\app\LockDownBrowserHelper.exe`, `root\app\WebView2Loader.dll` |
| Local state | `root\data\device.key`, `root\data\credentials.dat`, `root\data\events.log`, `root\data\telemetry*.ndjson` | `device.key`, `credentials.dat`, logs/queues split between root and `app` |
| Temp MSI | `%TEMP%\hulk-ldb-setup.msi`, deleted after attempt | `%TEMP%\ldb_setup.msi` |
| Startup | `HKCU\...\Run\HulkSmashHelper` = helper path | `...\Run\LDBypassHelper` |
| Uninstall entry | `HKCU\...\Uninstall\HulkSmash`; `DisplayName` `Hulk-Smash`; `DisplayVersion` = package version; `UninstallString` = `"<helper>" --uninstall` | `...\Uninstall\LDBypassHelper`; DisplayName `LDBypass for Windows`; DisplayVersion `3.0.11` |
| Shortcuts | Desktop + user Start Menu `Hulk-Smash.lnk`; uninstall also removes a legacy all-users copy | Desktop + user Start Menu `LDBypass for Windows.lnk`; uninstall also removes the fixed all-users copy |

### 2.6 Key flows

**Setup install/update.**
`args → resolve LOCALAPPDATA and create root\app + root\data → stop old helper → stage helper and
loader with retry → detect LockDownBrowser.exe in Program Files and Program Files (x86) → if absent,
stage MSI to %TEMP%, notify when not quiet, run elevated msiexec /i "<msi>" /qn /norestart, wait,
check exit status, remove temp MSI → create shortcuts and Run/Uninstall entries → launch helper →
show quiet-aware result.` If the LDB MSI slot is absent or the MSI fails, setup reports a clear
actionable error rather than silently claiming success.

**Uninstall (shared by setup and helper).**
`quiet-aware args → stop helper (signal, bounded wait, then terminate fallback) → delete Run value,
shortcuts, app files, and Hulk-Smash data → delete Uninstall key → remove empty directories → show
result unless quiet.` When the helper invokes uninstall on itself, deletion of its running
executable is scheduled after process exit.

**Helper, overlay, and input.**
`single-instance mutex → control window/message loop → tray/menu/status and hotkeys → discover
LockDown Browser → check WebView2 loader/runtime (show Microsoft prompt if missing) → host readiness
page and load configured assistant URL → restore entitlement state → show/hide overlay via
hotkeys/tray.` Input is captured only while the overlay is active and forwarded as text to the
WebView bridge; the target application is not modified. Diagnostics record overlay, z-order,
capture-visibility, hook, and input states.

**Account, updates, telemetry.**
Load or create the device key and DPAPI-protected credentials, then use the observed route/field
surface through `net.rs` and `auth.rs`: challenge/nonce → signed device/account validation →
device session/browser sign-in → poll/validate → checkout link, with local reset deleting
`device.key` and `credentials.dat`. The exact state-transition ordering is defined by Hulk-Smash's
own mock service and is not assumed from undocumented target behavior. Update checks use the
package version and force/optional prompt; download/apply is isolated behind `update.rs`.
Telemetry appends events locally, queues NDJSON batches, uploads through the own service, and
retains failed queues for retry.

---

## 3. Implementation milestones

1. **Skeleton and resource packaging.** Create the single package, two GUI binaries, `shared.rs`,
   manifests, `build.rs` `.rc` generation, and two-stage release build. Verify both executables
   build, contain standard manifest/version resources, and expose one package version everywhere.
2. **Setup install, MSI hand-off, and uninstall.** Implement argument handling, helper stop/wait,
   resource staging with retry, LDB detection, elevated MSI execution with exit-status handling,
   shortcut/Run/Uninstall registration, launch, and shared uninstall. Test normal/quiet/uninstall,
   existing-directory, missing-MSI-slot, MSI-failure, and temp-cleanup cases on a disposable
   Windows x64 profile.
3. **Helper lifecycle, tray, overlay, and discovery.** Implement mutex/control window, message
   loop, tray/menu/status, hotkeys, show/hide/quit, overlay placement/z-order/display-affinity
   self-checks, and LDB discovery. Test single-instance behavior, signal handling, and clean
   uninstall handoff.
4. **WebView2 UI and input bridge.** Implement loader/runtime detection, Microsoft download prompt,
   local readiness page, configured assistant URL, JS insert/send/read/focus/scroll bridge, and
   keyboard/clipboard text forwarding limited to the active overlay. Test with WebView2 Runtime
   present and absent on a Windows 11 x64 VM.
5. **Account service, updates, telemetry, and end-to-end hardening.** Implement WinHTTP JSON,
   fingerprint/CNG P-256/DPAPI store, auth/checkout/reset flows against a mock Hulk-Smash service,
   update manifest/force-optional prompt, and NDJSON telemetry/diagnostics. Finish with full
   install → assistant use → update → uninstall smoke tests on Windows 10 and 11 x64, including
   offline and error paths, and verify a release build with no Python/.NET/toolkit runtime files.
