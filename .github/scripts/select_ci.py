#!/usr/bin/env python3
"""Deterministic two-tier CI impact selector for the Axon Cargo workspace (#28, #31, #35).

Uses only the Python 3 standard library. Reads `cargo metadata --no-deps
--format-version 1 --locked` JSON and `git diff --name-status` output, then
computes the affected workspace crates via reverse transitive path dependencies.

Temporary macOS CI policy (#35):
- By default (`include_macos=False`), `macos-latest` is **skipped** across ALL
  automatic CI tiers (portable, OS-specific, full, nightly schedule, release/RC
  tags, and manual default) because GitHub-hosted macOS runners repeatedly hit
  15-minute queue timeouts on this private repository. Vinh tests macOS locally
  after release.
- Passing `include_macos=True` via explicit `workflow_dispatch` opt-in restores
  `macos-latest` for manual verification without rewriting workflow logic.
- Skipped OSes are never mislabeled as passed; `ci-summary` stays fail-closed
  for every actually selected check.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
from collections import deque
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Iterable

DEFAULT_FULL_NATIVE_OS = ("ubuntu-latest", "windows-latest")
FULL_NATIVE_OS_WITH_MACOS = ("ubuntu-latest", "macos-latest", "windows-latest")
PORTABLE_NATIVE_OS = ("ubuntu-latest",)

# Crates that inherently own OS/terminal/filesystem/host/desktop/FFI surfaces.
OS_SPECIFIC_CRATES = frozenset(
    {
        "axon-platform",
        "axon-tui",
        "axon-host",
        "axon-lsp",
        "axon-agent",
        "axon-server",
        "axon-gpui",
    }
)

# Source-level patterns that conservatively require the full native OS matrix.
OS_SPECIFIC_PATTERNS = tuple(
    re.compile(p)
    for p in (
        r"\btarget_os\b",
        r"\btarget_family\b",
        r"\btarget_env\b",
        r"\btarget_vendor\b",
        r"\btarget_endian\b",
        r"\bcfg\s*\([^)]*\b(unix|windows|macos|linux|ios|android|freebsd)\b",
        r"\bstd::os::",
        r"\bstd::process::",
        r"\bstd::fs::",
        r'\bextern\s+"(?:C|system|stdcall|win64|cdecl)"',
        r"#\s*\[\s*link\b",
        r"\bunsafe\b",
    )
)

# Files that always trigger a full workspace verification across all targets.
FULL_TRIGGER_EXACT = frozenset(
    {
        "Cargo.toml",
        "Cargo.lock",
        "rust-toolchain.toml",
        "rust-toolchain",
        "rustfmt.toml",
        ".rustfmt.toml",
        "clippy.toml",
        ".clippy.toml",
        "deny.toml",
        ".gitignore",
    }
)

FULL_TRIGGER_PREFIXES = (
    ".github/",
    ".cargo/",
)

# Documentation-only paths that skip heavy Rust/WASM builds while still passing
# the always-run aggregate summary check.
DOC_EXACT = frozenset(
    {
        "LICENSE",
        "LICENSE-APACHE",
        "LICENSE-MIT",
        "NOTICE",
        "README.md",
        "AGENTS.md",
        "PRD.md",
        "ARCHITECTURE.md",
    }
)

DOC_PREFIXES = ("docs/",)


@dataclass(frozen=True)
class Selection:
    mode: str  # "full" | "scoped" | "docs-only" | "desktop-only"
    tier: str  # "full" | "os-specific" | "portable" | "docs-only"
    reason: str
    run_fmt: bool
    run_native: bool
    run_wasm: bool
    run_desktop: bool
    check_wasm_core: bool
    include_macos: bool
    native_packages: list[str]
    native_os: list[str]
    affected_crates: list[str]
    changed_paths: list[str]

    def to_github_outputs(self) -> dict[str, str]:
        return {
            "mode": self.mode,
            "tier": self.tier,
            "reason": self.reason,
            "run_fmt": "true" if self.run_fmt else "false",
            "run_native": "true" if self.run_native else "false",
            "run_wasm": "true" if self.run_wasm else "false",
            "run_desktop": "true" if self.run_desktop else "false",
            "check_wasm_core": "true" if self.check_wasm_core else "false",
            "include_macos": "true" if self.include_macos else "false",
            "native_packages_args": " ".join(
                f"-p {pkg}" for pkg in self.native_packages
            ),
            "native_os_json": json.dumps(self.native_os),
            "affected_crates_json": json.dumps(self.affected_crates),
        }


def _full_native_os(include_macos: bool) -> list[str]:
    if include_macos:
        return list(FULL_NATIVE_OS_WITH_MACOS)
    return list(DEFAULT_FULL_NATIVE_OS)


def parse_name_status(raw: str) -> list[str]:
    """Parse `git diff --name-status` output into unique normalized paths.

    For renames (`R...`) and copies (`C...`), BOTH the old path and the new path
    are emitted so moving a file across crates marks both crates affected.
    """
    paths: list[str] = []
    seen: set[str] = set()
    for line in raw.splitlines():
        line = line.strip("\r")
        if not line:
            continue
        parts = line.split("\t")
        if len(parts) < 2:
            raise ValueError(f"malformed name-status line: {line!r}")
        status = parts[0]
        if status.startswith(("R", "C")):
            if len(parts) < 3:
                raise ValueError(f"malformed rename/copy line: {line!r}")
            candidates = (parts[1], parts[2])
        else:
            candidates = (parts[1],)
        for p in candidates:
            norm = _normalize_path(p)
            if norm and norm not in seen:
                seen.add(norm)
                paths.append(norm)
    return paths


def _normalize_path(path: str) -> str:
    norm = path.replace("\\", "/").strip()
    while norm.startswith("./"):
        norm = norm[2:]
    return norm


def load_workspace_graph(
    metadata: dict, repo_root: str | None = None
) -> tuple[dict[str, str], dict[str, set[str]]]:
    """Return `(crate_dir -> crate_name, crate_name -> reverse_dependents)`."""
    ws_root = Path(repo_root or metadata["workspace_root"]).resolve()
    member_ids = set(metadata.get("workspace_members", []))
    packages = metadata.get("packages", [])

    name_set: set[str] = set()
    dir_to_name: dict[str, str] = {}
    rev_deps: dict[str, set[str]] = {}

    for pkg in packages:
        if member_ids and pkg.get("id") not in member_ids:
            continue
        name = pkg["name"]
        manifest_dir = Path(pkg["manifest_path"]).resolve().parent
        try:
            rel_dir = manifest_dir.relative_to(ws_root).as_posix()
        except ValueError:
            rel_dir = _normalize_path(manifest_dir.as_posix())
        name_set.add(name)
        dir_to_name[rel_dir] = name
        rev_deps.setdefault(name, set())

    for pkg in packages:
        if member_ids and pkg.get("id") not in member_ids:
            continue
        consumer = pkg["name"]
        for dep in pkg.get("dependencies", []):
            dep_name = dep.get("name")
            if dep_name in name_set and dep.get("path") is not None:
                rev_deps.setdefault(dep_name, set()).add(consumer)

    return dir_to_name, rev_deps


def _is_doc_path(path: str) -> bool:
    if path in DOC_EXACT or path.startswith(DOC_PREFIXES):
        return True
    return "/" not in path and path.lower().endswith(".md")


def has_os_specific_constructs(source: str) -> str | None:
    """Return the first matched OS-specific/FFI pattern name, or `None`."""
    for pattern in OS_SPECIFIC_PATTERNS:
        if pattern.search(source):
            return pattern.pattern
    return None


def detect_os_sensitivity(
    affected_crates: Iterable[str],
    dir_to_name: dict[str, str],
    changed_paths: Iterable[str],
    *,
    repo_root: str | None = None,
    source_overrides: dict[str, str] | None = None,
) -> tuple[bool, str]:
    """Return `(needs_all_os, reason)` for the affected crate closure."""
    _ = dir_to_name
    affected_set = set(affected_crates)
    for crate in sorted(affected_set):
        if crate in OS_SPECIFIC_CRATES:
            return True, f"OS-specific crate affected: {crate}"

    if source_overrides is not None:
        for path, content in sorted(source_overrides.items()):
            match = has_os_specific_constructs(content)
            if match is not None:
                return True, f"OS-specific construct in {path} ({match})"
        return False, "portable changed sources only"

    if repo_root is None:
        return True, "repo root unavailable for portability scan"

    root = Path(repo_root)
    for rel_path in sorted(set(changed_paths)):
        if _is_doc_path(rel_path):
            continue
        full_path = root / rel_path
        if not full_path.exists():
            return True, f"deleted or missing changed path: {rel_path}"
        if not rel_path.endswith(".rs"):
            continue
        try:
            text = full_path.read_text(encoding="utf-8")
        except OSError as exc:
            return True, f"unreadable changed source {rel_path}: {exc}"
        match = has_os_specific_constructs(text)
        if match is not None:
            return True, f"OS-specific construct in {rel_path} ({match})"

    return False, "portable changed sources only"


def _full_selection(
    reason: str, changed_paths: Iterable[str], *, include_macos: bool = False
) -> Selection:
    suffix = " (macos-latest opted in)" if include_macos else " (macos-latest skipped by default)"
    return Selection(
        mode="full",
        tier="full",
        reason=f"{reason}{suffix}",
        run_fmt=True,
        run_native=True,
        run_wasm=True,
        run_desktop=True,
        check_wasm_core=True,
        include_macos=include_macos,
        native_packages=[],
        native_os=_full_native_os(include_macos),
        affected_crates=[],
        changed_paths=list(changed_paths),
    )


def select_ci(
    changed_paths: list[str],
    metadata: dict,
    *,
    repo_root: str | None = None,
    force_full: bool = False,
    diff_failed: bool = False,
    diff_reason: str = "",
    event_name: str = "",
    git_ref: str = "",
    include_macos: bool = False,
    source_overrides: dict[str, str] | None = None,
) -> Selection:
    """Compute the deterministic CI selection plan."""
    if force_full:
        return _full_selection(
            "manual or explicit full run requested",
            changed_paths,
            include_macos=include_macos,
        )
    if event_name == "schedule":
        return _full_selection(
            "scheduled nightly full verification",
            changed_paths,
            include_macos=include_macos,
        )
    if git_ref.startswith("refs/tags/"):
        return _full_selection(
            f"release tag full verification: {git_ref}",
            changed_paths,
            include_macos=include_macos,
        )
    if diff_failed:
        msg = diff_reason or "git diff unavailable or ambiguous"
        return _full_selection(msg, changed_paths, include_macos=include_macos)
    if not changed_paths:
        return _full_selection(
            "empty diff; failing safe to full",
            changed_paths,
            include_macos=include_macos,
        )

    dir_to_name, rev_deps = load_workspace_graph(metadata, repo_root=repo_root)
    crate_dirs = sorted(dir_to_name.items(), key=lambda kv: len(kv[0]), reverse=True)

    direct_crates: set[str] = set()
    docs_seen = False
    desktop_seen = False

    for path in changed_paths:
        if path in FULL_TRIGGER_EXACT or path.startswith(FULL_TRIGGER_PREFIXES):
            return _full_selection(
                f"shared/workflow config changed: {path}",
                changed_paths,
                include_macos=include_macos,
            )
        if _is_doc_path(path):
            docs_seen = True
            continue
        # Desktop is deliberately a separate Cargo workspace and lock.
        # Its dedicated job is required, not a root workspace build.
        if path.startswith("desktop/"):
            desktop_seen = True
            continue

        matched_crate: str | None = None
        matched_dir: str | None = None
        for crate_dir, crate_name in crate_dirs:
            if path == crate_dir or path.startswith(crate_dir + "/"):
                matched_crate = crate_name
                matched_dir = crate_dir
                break

        if matched_crate is None or matched_dir is None:
            return _full_selection(
                f"unknown or new crate path: {path}",
                changed_paths,
                include_macos=include_macos,
            )

        rel_in_crate = path[len(matched_dir) + 1 :] if path != matched_dir else ""
        if rel_in_crate == "Cargo.toml":
            return _full_selection(
                f"crate manifest changed: {path}",
                changed_paths,
                include_macos=include_macos,
            )

        direct_crates.add(matched_crate)

    if not direct_crates:
        if docs_seen or desktop_seen:
            return Selection(
                mode="desktop-only" if desktop_seen else "docs-only",
                tier="desktop-only" if desktop_seen else "docs-only",
                reason="separate desktop workspace changed" if desktop_seen else "documentation-only changes",
                run_fmt=False,
                run_native=False,
                run_wasm=False,
                run_desktop=desktop_seen,
                check_wasm_core=False,
                include_macos=False,
                native_packages=[],
                native_os=[],
                affected_crates=[],
                changed_paths=list(changed_paths),
            )
        return _full_selection(
            "no classified paths; failing safe to full",
            changed_paths,
            include_macos=include_macos,
        )

    affected: set[str] = set(direct_crates)
    queue: deque[str] = deque(sorted(direct_crates))
    while queue:
        current = queue.popleft()
        for dependent in sorted(rev_deps.get(current, ())):
            if dependent not in affected:
                affected.add(dependent)
                queue.append(dependent)

    affected_sorted = sorted(affected)
    check_wasm_core = "axon-core" in affected or "axon-protocol" in affected
    # The actual browser gate exercises the native server as well as the
    # WASM frontend. This test dependency is not a Cargo reverse dependency.
    run_wasm = bool({"axon-web", "axon-core", "axon-server"} & affected)

    effective_root = repo_root or metadata.get("workspace_root")
    needs_all_os, os_reason = detect_os_sensitivity(
        affected_sorted,
        dir_to_name,
        changed_paths,
        repo_root=effective_root,
        source_overrides=source_overrides,
    )
    if needs_all_os:
        native_os = _full_native_os(include_macos)
        tier = "os-specific"
        macos_note = (
            "macos-latest opted in"
            if include_macos
            else "macos-latest skipped by default"
        )
        reason = f"affected crates: {', '.join(affected_sorted)} ({os_reason}; {macos_note})"
    else:
        native_os = list(PORTABLE_NATIVE_OS)
        tier = "portable"
        reason = f"affected crates: {', '.join(affected_sorted)} ({os_reason})"

    return Selection(
        mode="scoped",
        tier=tier,
        reason=reason,
        run_fmt=True,
        run_native=True,
        run_wasm=run_wasm,
        run_desktop=desktop_seen or bool({"axon-core", "axon-buffer", "axon-platform", "axon-syntax"} & affected),
        check_wasm_core=check_wasm_core,
        include_macos=include_macos if needs_all_os else False,
        native_packages=affected_sorted,
        native_os=native_os,
        affected_crates=affected_sorted,
        changed_paths=list(changed_paths),
    )


def evaluate_summary(
    *,
    changes_result: str,
    run_native: bool,
    native_result: str,
    run_wasm: bool,
    wasm_result: str,
    run_desktop: bool = False,
    desktop_result: str = "skipped",
) -> tuple[bool, str]:
    """Validate the aggregate `ci-summary` gate without masking failures."""
    if changes_result != "success":
        return False, f"changes job did not succeed (result={changes_result})"
    if run_native and native_result != "success":
        return False, f"required native job did not succeed (result={native_result})"
    if run_wasm and wasm_result != "success":
        return False, f"required wasm job did not succeed (result={wasm_result})"
    if run_desktop and desktop_result != "success":
        return False, f"required desktop job did not succeed (result={desktop_result})"
    if not run_desktop and desktop_result not in ("skipped", "success"):
        return False, f"unselected desktop job failed (result={desktop_result})"
    if not run_native and native_result not in ("skipped", "success"):
        return False, f"unselected native job failed (result={native_result})"
    if not run_wasm and wasm_result not in ("skipped", "success"):
        return False, f"unselected wasm job failed (result={wasm_result})"
    return True, "all selected CI checks passed"


def _write_github_output(path: str, outputs: dict[str, str]) -> None:
    with open(path, "a", encoding="utf-8") as fh:
        for key, value in outputs.items():
            fh.write(f"{key}={value}\n")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Axon two-tier CI selector")
    parser.add_argument("--metadata", help="Path to cargo metadata JSON file")
    parser.add_argument(
        "--name-status-file",
        help="Path to git diff --name-status output (default: stdin)",
    )
    parser.add_argument("--repo-root", help="Override workspace root path")
    parser.add_argument("--event", default="", help="GitHub event name")
    parser.add_argument("--ref", dest="git_ref", default="", help="Git ref")
    parser.add_argument("--force-full", action="store_true")
    parser.add_argument("--include-macos", action="store_true")
    parser.add_argument("--diff-failed", action="store_true")
    parser.add_argument("--diff-reason", default="")
    parser.add_argument(
        "--github-output",
        default=os.environ.get("GITHUB_OUTPUT"),
        help="Write KEY=VALUE outputs to this file",
    )
    args = parser.parse_args(argv)

    if (
        args.diff_failed
        or args.force_full
        or args.event == "schedule"
        or args.git_ref.startswith("refs/tags/")
    ):
        selection = select_ci(
            [],
            {"workspace_root": ".", "workspace_members": [], "packages": []},
            force_full=args.force_full,
            diff_failed=args.diff_failed,
            diff_reason=args.diff_reason,
            event_name=args.event,
            git_ref=args.git_ref,
            include_macos=args.include_macos,
        )
    else:
        if not args.metadata:
            parser.error("--metadata is required unless full run is already triggered")
        with open(args.metadata, encoding="utf-8") as fh:
            metadata = json.load(fh)
        if args.name_status_file:
            with open(args.name_status_file, encoding="utf-8") as fh:
                raw = fh.read()
        else:
            raw = sys.stdin.read()
        try:
            paths = parse_name_status(raw)
            selection = select_ci(
                paths,
                metadata,
                repo_root=args.repo_root,
                event_name=args.event,
                git_ref=args.git_ref,
                include_macos=args.include_macos,
            )
        except ValueError as exc:
            selection = _full_selection(
                f"diff parse error: {exc}", [], include_macos=args.include_macos
            )

    if args.github_output:
        _write_github_output(args.github_output, selection.to_github_outputs())
    print(json.dumps(asdict(selection), indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
