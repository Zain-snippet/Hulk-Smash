# Release payload inputs

Binaries, DLLs, MSIs, and other third-party payloads are **not** committed.
`.gitignore` keeps everything in this directory except this README. Do not add
the original target binary, extracted target payloads, or redistributable
third-party binaries without confirming that their licences permit it.

`build.rs` embeds payload files supplied through environment variables when
building `hulk-setup.exe`:

| Variable | Required | Embedded as | Expected file |
|---|---|---|---|
| `HULK_HELPER_EXE` | Yes, when building `hulk-setup` | `RCDATA` 101 | The `hulk-helper.exe` built first from this same package version |
| `WEBVIEW2_LOADER_DLL` | No | `RCDATA` 102 | x64 `WebView2Loader.dll` (Microsoft WebView2 loader) |
| `LDB_MSI` | No | `RCDATA` 103 | Genuine third-party Respondus LockDown Browser MSI, only where redistribution is permitted |

The helper payload is mandatory. Building `hulk-setup` without
`HULK_HELPER_EXE` fails with an actionable compile error. Optional payload
slots are omitted when their variable is unset; setup/helper modules surface a
missing-slot error at runtime. A variable that is set must name an existing
file.

## Two-stage build

Build the helper first, then point setup at that helper. Paths are relative to
the package root (or absolute). PowerShell:

```powershell
cargo build --release --bin hulk-helper
$env:HULK_HELPER_EXE = (Resolve-Path 'target\release\hulk-helper.exe').Path
cargo build --release --bin hulk-setup
```

Set `WEBVIEW2_LOADER_DLL` and/or `LDB_MSI` before the second command to embed
the optional payloads:

```powershell
$env:WEBVIEW2_LOADER_DLL = 'C:\path\to\x64\WebView2Loader.dll'
$env:LDB_MSI = 'C:\path\to\LockDownBrowser.msi'
cargo build --release --bin hulk-setup
```

Use the same profile (`debug` or `release`) for both stages. Only the helper
target is compiled in stage one, and only the setup target is linked in stage
two, so the embedded helper bytes are exactly the helper built in stage one.
