#!/usr/bin/env python3
"""Deterministic CI impact selector for the Axon Cargo workspace (issue #28).

Uses only the Python 3 standard library. Reads `cargo metadata --no-deps
--format-version 1 --locked` JSON and `git diff --name-status` output, then
computes the affected workspace crates via reverse transitive path dependencies.

Any ambiguity, failed diff, unknown path, workflow/shared-config edit,
manifest/lockfile/toolchain edit, new/unknown crate, or explicit full-run
request fails safe to `mode = "full"`.
"""

from __future__ import annotations

import argparse
import json
import os
import sys
from collections import deque
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Iterable

ALL_NATIVE_OS = ("ubuntu-latest", "macos-latest", "windows-latest")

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
    mode: str  # "full" | "scoped" | "docs-only"
    reason: str
    run_fmt: bool
    run_native: bool
    run_wasm: bool
    check_wasm_core: bool
    native_packages: list[str]
    native_os: list[str]
    affected_crates: list[str]
    changed_paths: list[str]

    def to_github_outputs(self) -> dict[str, str]:
        return {
            "mode": self.mode,
            "reason": self.reason,
            "run_fmt": "true" if self.run_fmt else "false",
            "run_native": "true" if self.run_native else "false",
            "run_wasm": "true" if self.run_wasm else "false",
            "check_wasm_core": "true" if self.check_wasm_core else "false",
            "native_packages_args": " ".join(
                f"-p {pkg}" for pkg in self.native_packages
            ),
            "native_os_json": json.dumps(self.native_os),
            "affected_crates_json": json.dumps(self.affected_crates),
        }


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
    """Return `(crate_dir -> crate_name, crate_name -> reverse_dependents)`.

    Workspace root paths are normalized relative to `repo_root` (or
    `metadata["workspace_root"]`).
    """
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
            # Path dependencies inside the workspace have a non-null `path`.
            if dep_name in name_set and dep.get("path") is not None:
                rev_deps.setdefault(dep_name, set()).add(consumer)

    return dir_to_name, rev_deps


def _is_doc_path(path: str) -> bool:
    if path in DOC_EXACT or path.startswith(DOC_PREFIXES):
        return True
    # Top-level Markdown ADRs / notes (e.g., ADR-001.md) are docs-only.
    return "/" not in path and path.lower().endswith(".md")


def _full_selection(reason: str, changed_paths: Iterable[str]) -> Selection:
    return Selection(
        mode="full",
        reason=reason,
        run_fmt=True,
        run_native=True,
        run_wasm=True,
        check_wasm_core=True,
        native_packages=[],
        native_os=list(ALL_NATIVE_OS),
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
) -> Selection:
    """Compute the deterministic CI selection plan."""
    if force_full:
        return _full_selection("manual or explicit full run requested", changed_paths)
    if diff_failed:
        msg = diff_reason or "git diff unavailable or ambiguous"
        return _full_selection(msg, changed_paths)
    if not changed_paths:
        return _full_selection("empty diff; failing safe to full", changed_paths)

    dir_to_name, rev_deps = load_workspace_graph(metadata, repo_root=repo_root)
    # Match longest prefix first in case crates are ever nested.
    crate_dirs = sorted(dir_to_name.items(), key=lambda kv: len(kv[0]), reverse=True)

    direct_crates: set[str] = set()
    docs_seen = False

    for path in changed_paths:
        if path in FULL_TRIGGER_EXACT or path.startswith(FULL_TRIGGER_PREFIXES):
            return _full_selection(
                f"shared/workflow config changed: {path}", changed_paths
            )
        if _is_doc_path(path):
            docs_seen = True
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
                f"unknown or new crate path: {path}", changed_paths
            )

        # Crate manifest changes can add/remove deps or targets -> full check.
        rel_in_crate = path[len(matched_dir) + 1 :] if path != matched_dir else ""
        if rel_in_crate == "Cargo.toml":
            return _full_selection(
                f"crate manifest changed: {path}", changed_paths
            )

        direct_crates.add(matched_crate)

    if not direct_crates:
        if docs_seen:
            return Selection(
                mode="docs-only",
                reason="documentation-only changes",
                run_fmt=False,
                run_native=False,
                run_wasm=False,
                check_wasm_core=False,
                native_packages=[],
                native_os=[],
                affected_crates=[],
                changed_paths=list(changed_paths),
            )
        return _full_selection("no classified paths; failing safe to full", changed_paths)

    # Reverse transitive closure over workspace path dependencies.
    affected: set[str] = set(direct_crates)
    queue: deque[str] = deque(sorted(direct_crates))
    while queue:
        current = queue.popleft()
        for dependent in sorted(rev_deps.get(current, ())):
            if dependent not in affected:
                affected.add(dependent)
                queue.append(dependent)

    affected_sorted = sorted(affected)
    check_wasm_core = "axon-core" in affected
    run_wasm = "axon-web" in affected or check_wasm_core

    # Keep all 3 native OSes whenever non-web-only crates are affected.
    if affected == {"axon-web"}:
        native_os = ["ubuntu-latest"]
    else:
        native_os = list(ALL_NATIVE_OS)

    return Selection(
        mode="scoped",
        reason=f"affected crates: {', '.join(affected_sorted)}",
        run_fmt=True,
        run_native=True,
        run_wasm=run_wasm,
        check_wasm_core=check_wasm_core,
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
) -> tuple[bool, str]:
    """Validate the aggregate `ci-summary` gate without masking failures."""
    if changes_result != "success":
        return False, f"changes job did not succeed (result={changes_result})"
    if run_native and native_result != "success":
        return False, f"required native job did not succeed (result={native_result})"
    if run_wasm and wasm_result != "success":
        return False, f"required wasm job did not succeed (result={wasm_result})"
    if not run_native and native_result not in ("skipped", "success"):
        return False, f"unselected native job failed (result={native_result})"
    if not run_wasm and wasm_result not in ("skipped", "success"):
        return False, f"unselected wasm job failed (result={wasm_result})"
    return True, "all required CI checks passed"


def _write_github_output(path: str, outputs: dict[str, str]) -> None:
    with open(path, "a", encoding="utf-8") as fh:
        for key, value in outputs.items():
            fh.write(f"{key}={value}\n")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Axon CI affected-crate selector")
    parser.add_argument("--metadata", help="Path to cargo metadata JSON file")
    parser.add_argument(
        "--name-status-file",
        help="Path to git diff --name-status output (default: stdin)",
    )
    parser.add_argument("--repo-root", help="Override workspace root path")
    parser.add_argument("--force-full", action="store_true")
    parser.add_argument("--diff-failed", action="store_true")
    parser.add_argument("--diff-reason", default="")
    parser.add_argument(
        "--github-output",
        default=os.environ.get("GITHUB_OUTPUT"),
        help="Write KEY=VALUE outputs to this file",
    )
    args = parser.parse_args(argv)

    if args.diff_failed or args.force_full:
        selection = select_ci(
            [],
            {"workspace_root": ".", "workspace_members": [], "packages": []},
            force_full=args.force_full,
            diff_failed=args.diff_failed,
            diff_reason=args.diff_reason,
        )
    else:
        if not args.metadata:
            parser.error("--metadata is required unless --force-full or --diff-failed")
        with open(args.metadata, encoding="utf-8") as fh:
            metadata = json.load(fh)
        if args.name_status_file:
            with open(args.name_status_file, encoding="utf-8") as fh:
                raw = fh.read()
        else:
            raw = sys.stdin.read()
        try:
            paths = parse_name_status(raw)
            selection = select_ci(paths, metadata, repo_root=args.repo_root)
        except ValueError as exc:
            selection = _full_selection(f"diff parse error: {exc}", [])

    if args.github_output:
        _write_github_output(args.github_output, selection.to_github_outputs())
    print(json.dumps(asdict(selection), indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
