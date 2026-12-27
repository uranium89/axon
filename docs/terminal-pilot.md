# Axon private terminal pilot

Use a disposable copy of an existing UTF-8 file in a real terminal. These unsigned native builds are for internal evaluation. Do not redistribute them. No admin access, installer or background service is needed. The LSP and recovery guides are included in the pilot ZIP. Other optional source links (such as agent-isolation.md) refer to the source checkout at the commit recorded in BUILD.json.

## Build and verify

Use a clean checkout of the reviewed commit, Python 3.11+, the repository's Rust 1.101.0 toolchain, a native linker and C compiler, and cached locked dependencies. Run from the repository root. Use `python` on Windows if needed.

```sh
python3 -B scripts/package_terminal.py
```

The script builds the host release target, verifies every ZIP entry against its source, then launches the extracted executable. Find the ZIP and its .sha256 file under target/pilot. BUILD.json records the source commit, Rust version, target, canonical committed lockfile digest, checkout lockfile digest (which can differ
with Windows line endings), and member hashes, including Apache-2.0 LICENSE and the complete workspace THIRD_PARTY_NOTICES.txt and the matching reviewed
SPDX 2.3 source/build dependency graph (SBOM.spdx.json). The SBOM describes
Cargo reachability, not all code actually linked or native runtime libraries. The packaging step is stable for identical inputs. Different linkers, host libraries or compiler environments can change binary hashes.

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
| Ctrl+C, Ctrl+X, Ctrl+V | Session-local copy, cut, paste (not system clipboard) |
| Ctrl+P, F1 | File picker, command palette |
| Ctrl+F, Ctrl+R | Search, replace; F3 switches literal/regex in the overlay |
| Y | Confirm the reviewed regex replacement; Enter alone never applies it |
| Esc | Dismiss the active prompt or overlay |

Omit --readonly to edit a copy. Use -- before a file beginning with a dash.
Launch with --help for options and **actual** active AXON_KEY_* bindings;
the palette lists them too. Ordinary editing is the default. Optional
AXON_MODAL_NAV=1 starts NAV (h/j/k/l, 0/$; i enters INSERT, Esc returns
NAV); the named status mode and topmost overlay own navigation.

Use `axon .` to open a bounded workspace picker, and
`axon --new /existing/parent/new.txt` to start a new unsaved buffer.
Ctrl+S creates it without clobbering an existing target. Direct terminal
files accept up to 128 MiB; the picker refuses opening above 8 MiB and
keeps the previous session. The bounded picker probes each candidate's
full contents for valid UTF-8/no NUL within its 8 MiB per-file and
32 MiB aggregate validation budgets, excludes ineligible files before
display, reports skipped/partial results and revalidates on selection.
Unix uses scoped root-relative no-follow reads; Windows reparse/concurrent
parent replacement limitations remain documented. Files above the syntax
limit use plain text; initial lines over 1 MiB are refused rather than
truncated. Complete .gitignore semantics are not yet accepted.

## Optional Rust support

Leave AXON_LSP_BIN and AXON_LSP_ROOT unset for ordinary editing. For a trusted Rust project only, set both to absolute paths in the launching shell. The former must name a trusted server executable outside the latter, which must contain the file. F6 starts or stops it, F7 restarts, F12 jumps within the document and F2 opens completion. The child runs with your environment and privileges. See [LSP boundaries](lsp-client.md). Do not enable it on untrusted projects.

## Optional offline agent

For ordinary terminal pilots, leave agent mode disabled. The Linux-only
offline preview requires an explicitly owner-selected profile, a trusted
already-local isolated image and deliberate review; it neither discovers
provider credentials nor contacts a model. New named JSON profiles use
integer schema_version 1; unversioned v1 profiles remain accepted.
See [offline profile and migration](agent-isolation.md). Unsupported or
invalid versions refuse before editor/worker startup.

## Recovery and removal

- Open failed? Check the path, permissions, UTF-8, and the file/line size limits. Directory startup uses the workspace picker.
- Save conflict? Keep editing, preserve both versions separately and compare
  before saving again. Avoid discarding pending changes. The regular-file
  compare-and-rename is not a cross-process atomic compare-and-swap.
- Linux crash recovery is explicit: use `--recovery-dir <private-dir>` and
  review the exact recovered revision before restoring, or export a reviewed
  copy to a new path. See [recovery and limitations](recovery-journal.md).
  Leave recovery and agent options disabled for ordinary editing.
- No response to shortcuts? Check terminal key interception, flow control and remaps. Try another terminal. If a shell remains garbled after an abnormal exit, open a new session or use `stty sane` on Unix.
- If the native loader or OS security policy blocks launch, record the OS, architecture and sanitized error. Use a compatible approved build. Keep platform protections enabled.
- Quit and remove the extracted pilot folder to uninstall. Keep test documents separately.

## macOS owner checklist

Only after explicit owner approval and a private build for the correct CPU, compare the commit and SHA-256 using `shasum -a 256 -c axon-*.zip.sha256`. Extract into a fresh directory and follow the Unix launch steps. Keep Gatekeeper enabled. Record OS, CPU, terminal, keyboard layout, hash, launch result, Unicode rendering, resize, search, edit, conflict recovery and terminal restoration. Stop on security warnings or data loss. No Mac artifact or test is implied by the Linux and Windows workflow.
