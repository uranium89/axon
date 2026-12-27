# Axon private terminal pilot

Use a disposable copy of an existing UTF-8 file in a real terminal. These unsigned native builds are for internal evaluation. Do not redistribute them. No admin access, installer or background service is needed.

## Build and verify

Use a clean checkout of the reviewed commit, Python 3.11+, the repository's Rust 1.101.0 toolchain, a native linker and C compiler, and cached locked dependencies. Run from the repository root. Use `python` on Windows if needed.

```sh
python3 -B scripts/package_terminal.py
```

The script builds the host release target, verifies every ZIP entry against its source, then launches the extracted executable. Find the ZIP and its .sha256 file under target/pilot. BUILD.json records the source commit, Rust version, target, lockfile digest and member hashes. The packaging step is stable for identical inputs. Different linkers, host libraries or compiler environments can change binary hashes.

For a transferred ZIP, confirm the exact commit and compare its SHA-256 with the trusted builder's record before extraction. A sidecar alone cannot authenticate a download. Stop on any mismatch. Use a new private folder containing only one ZIP and its sidecar.

### Linux

```sh
sha256sum -c axon-*.zip.sha256 && unzip axon-*.zip -d pilot
cd pilot
chmod u+x axon
./axon --version
./axon --readonly PILOT.md
```

### Windows PowerShell

```powershell
$zip = Get-Item .\axon-*.zip
$expected = (Get-Content ($zip.FullName + '.sha256') -Raw).Split(' ')[0]
if ((Get-FileHash $zip.FullName -Algorithm SHA256).Hash -ne $expected) { throw 'Checksum mismatch' }
Expand-Archive -LiteralPath $zip.FullName -DestinationPath .\pilot
Set-Location .\pilot
.\axon.exe --version
.\axon.exe --readonly PILOT.md
```

## Keyboard guide

| Keys | Action |
|---|---|
| q | Exit read-only mode by quitting |
| Ctrl+S, Ctrl+Q | Save, quit. With unsaved edits press Esc to keep editing |
| Ctrl+Z, Ctrl+Y | Undo, redo |
| Ctrl+P, F1 | File picker, command palette |
| Ctrl+F, Ctrl+R | Search, replace |
| Esc | Dismiss the active prompt or overlay |

Omit --readonly to edit a copy. Use -- before a file beginning with a dash. Launch with --help for options. Shortcuts above assume default AXON_KEY_* settings.

## Optional Rust support

Leave AXON_LSP_BIN and AXON_LSP_ROOT unset for ordinary editing. For a trusted Rust project only, set both to absolute paths in the launching shell. The former must name a trusted server executable outside the latter, which must contain the file. F6 starts or stops it, F7 restarts, F12 jumps within the document and F2 opens completion. The child runs with your environment and privileges. See [LSP boundaries](lsp-client.md). Do not enable it on untrusted projects.

## Recovery and removal

- Open failed? Check the file exists, is readable and contains UTF-8. Directory startup is unsupported.
- Save conflict? Keep editing, preserve both versions separately and compare before saving again. Avoid discarding pending changes.
- No response to shortcuts? Check terminal key interception, flow control and remaps. Try another terminal. If a shell remains garbled after an abnormal exit, open a new session or use `stty sane` on Unix.
- If the native loader or OS security policy blocks launch, record the OS, architecture and sanitized error. Use a compatible approved build. Keep platform protections enabled.
- Quit and remove the extracted pilot folder to uninstall. Keep test documents separately.

## macOS owner checklist

After owner approval and a private build for the correct CPU, compare the commit and SHA-256 using `shasum -a 256 -c axon-*.zip.sha256`. Extract into a fresh directory and follow the Unix launch steps. Keep Gatekeeper enabled. Record OS, CPU, terminal, keyboard layout, hash, launch result, Unicode rendering, resize, search, edit, conflict recovery and terminal restoration. Stop on security warnings or data loss. No Mac artifact or test is implied by the Linux and Windows workflow.
