# AX-001 · Terminal and browser dependency review

Reviewed 2026-12-27 from f8498f337329d9a822f5b9f78fffb7d903d2c830 with Rust 1.101.0 on Linux x86-64. Keep [#2](https://github.com/uranium89/axon/issues/2) and [#20](https://github.com/uranium89/axon/issues/20) open. No release authorization.

## Evidence and reproduction

[Inventory](dependencies.csv) covers 112 external Cargo.lock entries. Each row gives the exact version, registry, archive SHA-256, declared SPDX expression, target membership, evidence tier and versioned manifest. Axon workspace members use the project's [Apache-2.0 license](../LICENSE). Legacy MIT/Apache-2.0 and Apache-2.0/MIT declarations use OR in the inventory. Preserve AND and WITH conditions. Declarations alone do not settle bundled file rights.

Use Python 3.11+ and the repository toolchain from a clean Linux checkout with the corresponding crates.io sparse index and cached archives. The generator reads only local data. No archive is extracted to disk. Review any new source or missing archive before updating the snapshot.

```sh
python3 -B scripts/audit_licenses.py --check
python3 -B -m unittest discover -s scripts -p test_audit_licenses.py -v
```

Omit --check to regenerate both files. Cargo tree uses normal and build edges, including proc macros, default features and exact targets. A 1 means reachable, including build inputs. It does not prove code is linked. Zero in both columns includes optional, platform-specific and other locked packages.

| Graph | External packages | Evidence |
|---|---:|---|
| axon-cli · x86_64-unknown-linux-gnu | 87 | All archives checked |
| axon-web · wasm32-unknown-unknown | 5 | Ropey, smallvec, str_indices, unicode-segmentation, unicode-width. All five also in Linux |
| Entire lock | 112 | 102 cached archives match checksums. Ten manifest-only rows |

[Third-party notices](../THIRD_PARTY_NOTICES.txt) groups identical texts by package path after normalizing line endings and trailing whitespace. It includes available license alternatives and nested LICENSE, LICENCE, NOTICE, COPYRIGHT and COPYING files. Review this conservative set before selecting obligations. No automatic permissive-license verdict, vulnerability scan or signed SBOM is implied.

## Manual file review

- ident_case 1.0.1 declares MIT OR Apache-2.0 but its packaged LICENSE contains MIT permission text only. Retain MIT terms. foldhash 0.2.0 carries the Zlib notice from Orson Peters. Preserve the notice and mark modified source. rustix 1.1.7 and linux-raw-sys 0.12.1 explicitly offer MIT separately in COPYRIGHT. The GPLv2 reference in the optional LLVM exception is conditional.
- unicode-ident 1.0.27 requires Unicode-3.0 **and** the chosen MIT or Apache terms. regex-syntax 0.8.12 has a separate Unicode data agreement. Tree-sitter 0.26.13 includes a composite ICU/Unicode license with additional third-party notices in src/unicode/LICENSE. Retain the entire file. Confirm Unicode table provenance and applicable data terms for width and segmentation before distribution.
- axon-syntax uses tree-sitter-rust 0.24.2's generated parser and queries/highlights.scm through HIGHLIGHTS_QUERY. Its MIT notice credits Maxim Sokolov. These assets are native only. The tracked project contains no separate bundled fonts, icons, screenshots or grammar files. Terminal fonts are supplied by the user's environment. rust-analyzer is external and opt-in.
- Ten declarations transcribed from the linked docs.rs Cargo.toml pages are held fixed in MANIFEST_ONLY. The local cache lacks crossterm_winapi, redox_syscall, wasi, three winapi packages and two versions each of windows-link and windows-sys. No license text verification is claimed for these. Windows GNU import libraries in particular need separate provenance checks. Before Windows distribution capture the actual MSVC graph with Cargo tree, verify the corresponding archives and nested notices, then remove reviewed exceptions and regenerate. Repeat the graph review on macOS.
- Before shipping, inspect file headers and generated/bundled code beyond the filename scan, account for Rust runtime and native libraries, decide required notices and include the reviewed set in each ZIP and web delivery. The #51 pilot bundle currently carries the project LICENSE only. Review advisories and attach a release SBOM. No external code or license choice was changed here.

## Naming risk

Read-only checks on 2026-12-27 found [axon 0.3.0](https://index.crates.io/ax/on/axon) already registered on crates.io and [another developer CLI](https://github.com/harshkedia177/axon) using `axon analyze`. GitHub names are owner-scoped. [Axon Framework](https://github.com/AxonIQ/AxonFramework), [npm axon](https://registry.npmjs.org/axon/latest) and [PyPI axon](https://pypi.org/project/axon/) are further collision signals. A missing local PATH command or missing crate index entry for axon-cli does not reserve a name. Keep publishing disabled and use explicit local paths. Before public distribution, select a distinct brand and executable, check registries and package managers again, and obtain jurisdiction-specific trademark review. No trademark clearance or reservation was performed.

### 2026-12-27: native transport test graph supplement (#68)

Owner approved Axum 0.8.9 and Tokio 1.55.0 and their necessary registry
dependencies for a private loopback harness. Refer to
[remote-protocol.md](remote-protocol.md#private-websocket-transport-test-harness-68)
for exact scope, MSRV, checksums, OSV and license evidence. The inventory
now records 161 lock entries (158 archive-verified, 3 target-only
manifest-only); archived notice evidence for eight previous target-only
entries was recovered. All four selected Linux CLI, WASM web, Linux
server-test and Windows/MSVC server-test graphs have archive notices.
The target-only r-efi license has permissive alternatives but no archive
license file; two Windows GNU architecture archives likewise lack notices.
Neither transport testing nor this audit resolves GPUI/brand/public
distribution gates under #2 and #20.

### 2026-12-27: E03 portable regex graph supplement (#110)

The existing locked registry packages regex 1.13.2, regex-automata 0.4.19,
regex-syntax 0.8.12 (MIT OR Apache-2.0) and aho-corasick 1.1.5
(Unlicense OR MIT) now enter the WASM and native server-test graphs through
the portable core. Exact archive hashes and licenses unchanged; the local
generator verified them and the full retained notices, including Unicode
data terms for regex-syntax. No new package/source/version, no OS/runtime
or process edge in WASM. The explicit reviewed WASM graph allowlist now
includes these four only. Reachability is not linked binary size; continue
actual browser build/smoke and release payload verification.

### 2026-12-27: M6 SPDX and vulnerability evidence (#126)

`docs/sbom-reviewed.json` binds the canonical LF Cargo.lock SHA-256, the
reviewed license inventory SHA-256 and exact normal/build Cargo tree
package and relationship fingerprints per target. The snapshot creation
time is the actual review time; repeated emission of an unchanged graph
is deterministic. The [SPDX 2.3 exporter](../scripts/sbom.py) builds
a document from that snapshot and rejects any stale or unreviewed graph.
Linux and MSVC CLI are native build targets; two macOS graphs were
resolved from metadata only (no Mac build or test). WASM web is separate.
Reachability includes build inputs and does **not** identify the final
linked binary, system libraries, external tools, fonts, runtime or full
asset inventory. Archive checksums are registry source package hashes;
declared SPDX licenses are not concluded legal rights. The package's
BUILD.json ties the matching target SBOM to the exact candidate and member
hashes. A lock or graph change requires explicit evidence review and
refresh, not silent acceptance.

Reproduce offline with the pinned toolchain and locked sources:

```sh
python3 -B scripts/sbom.py --check
python3 -B scripts/sbom.py --emit --package axon-cli --target x86_64-unknown-linux-gnu --output /tmp/axon.spdx.json
```

Review graph changes first, then `--refresh` when the evidence is
approved. The five documents passed local validation against the official
[SPDX 2.3 JSON schema](https://github.com/spdx/spdx-spec/blob/v2.3/schemas/spdx-schema.json)
(SHA-256 `239208b7ac287b3cf5d9a9af23f9d69863971102a5e1587a27a398b43490b89b`).
No schema fetch or extra Python package is required in CI; independent
structural tests and target graph verification fail closed on drift.

The [OSV read-only query](../scripts/check_osv.py) sends only public
crates.io package names and exact versions, in bounded batches, and
requires a complete paginated response. Review dated results after lock
changes and before any release. On 2026-12-27 at 09:46:40 UTC all
161 registry package/version pairs in canonical lock
`b27bb4e229bdf9e3f721ef9159e4471e4dc689451dc39d89e7e7107bb3cf3b02`
returned no matching advisory IDs through
[OSV querybatch](https://google.github.io/osv.dev/post-v1-querybatch/).
This is a point-in-time database check, not proof of no vulnerabilities,
not an audit of code or external artifacts and not a replacement for
Dependabot or incident response. No credentials or source files sent.
Keep release blockers #2, #13, #19 and #20 open.


### Native desktop GPUI supplement (#161)

Owner-approved official published GPUI/gpui_platform 0.3.0 are pinned in
desktop/Cargo.lock, independently of the terminal/browser lock. The selected
Linux dependency inventory and fail-closed audit script live in desktop/.
443 actual normal/build packages were reviewed prior to the private native
build. The lock includes target-specific/unselected records; the actual
Linux tree did not select screen-capture crates. The unmodified option-ext
MPL-2.0 file-level dependency and self_cell Apache-2.0 alternative are
recorded in the desktop inventory, not a distribution legal signoff.
Physical GPU, platform-native libraries/assets/notices, signing, brand and
release review remain open. See [GPUI feasibility](gpui-feasibility.md).
