#!/usr/bin/env python3
"""Deterministic unit tests for `.github/scripts/select_ci.py` (#28, #31, #35)."""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import select_ci  # noqa: E402

SAMPLE_METADATA = {
    "workspace_root": "/repo",
    "workspace_members": [
        "axon-buffer",
        "axon-core",
        "axon-platform",
        "axon-cli",
        "axon-tui",
        "axon-web",
        "axon-protocol",
    ],
    "packages": [
        {
            "id": "axon-protocol",
            "name": "axon-protocol",
            "manifest_path": "/repo/crates/axon-protocol/Cargo.toml",
            "dependencies": [{"name": "axon-core", "path": "/repo/crates/axon-core"}],
        },
        {
            "id": "axon-buffer",
            "name": "axon-buffer",
            "manifest_path": "/repo/crates/axon-buffer/Cargo.toml",
            "dependencies": [],
        },
        {
            "id": "axon-core",
            "name": "axon-core",
            "manifest_path": "/repo/crates/axon-core/Cargo.toml",
            "dependencies": [
                {"name": "axon-buffer", "path": "/repo/crates/axon-buffer"},
            ],
        },
        {
            "id": "axon-platform",
            "name": "axon-platform",
            "manifest_path": "/repo/crates/axon-platform/Cargo.toml",
            "dependencies": [],
        },
        {
            "id": "axon-cli",
            "name": "axon-cli",
            "manifest_path": "/repo/crates/axon-cli/Cargo.toml",
            "dependencies": [],
        },
        {
            "id": "axon-tui",
            "name": "axon-tui",
            "manifest_path": "/repo/crates/axon-tui/Cargo.toml",
            "dependencies": [],
        },
        {
            "id": "axon-web",
            "name": "axon-web",
            "manifest_path": "/repo/crates/axon-web/Cargo.toml",
            "dependencies": [
                {"name": "axon-core", "path": "/repo/crates/axon-core"},
            ],
        },
    ],
}

PORTABLE_SOURCES = {"crates/stub/src/lib.rs": "pub fn add(a: u32, b: u32) -> u32 { a + b }\n"}


def run_select(name_status: str, **kwargs):
    paths = select_ci.parse_name_status(name_status)
    kwargs.setdefault("repo_root", "/repo")
    kwargs.setdefault("source_overrides", PORTABLE_SOURCES)
    return select_ci.select_ci(paths, SAMPLE_METADATA, **kwargs)


class SelectCiTests(unittest.TestCase):
    def test_portable_cli_only_skips_macos_windows_and_wasm(self):
        sel = run_select("M\tcrates/axon-cli/src/shaping_spike.rs\n")
        self.assertEqual(sel.mode, "scoped")
        self.assertEqual(sel.tier, "portable")
        self.assertFalse(sel.include_macos)
        self.assertFalse(sel.run_wasm)
        self.assertEqual(sel.affected_crates, ["axon-cli"])
        self.assertEqual(sel.native_os, ["ubuntu-latest"])

    def test_cli_with_std_process_runs_linux_and_windows_by_default(self):
        sel = run_select(
            "M\tcrates/axon-cli/examples/m0_startup_shaping.rs\n",
            source_overrides={
                "crates/axon-cli/examples/m0_startup_shaping.rs": "use std::process::Command;\n"
            },
        )
        self.assertEqual(sel.mode, "scoped")
        self.assertEqual(sel.tier, "os-specific")
        self.assertFalse(sel.include_macos)
        self.assertEqual(sel.native_os, ["ubuntu-latest", "windows-latest"])

    def test_portable_buffer_and_core_run_linux_and_wasm_without_macos(self):
        sel = run_select("M\tcrates/axon-buffer/src/lib.rs\n")
        self.assertEqual(sel.tier, "portable")
        self.assertTrue(sel.run_wasm)
        self.assertTrue(sel.check_wasm_core)
        self.assertEqual(sel.affected_crates, ["axon-buffer", "axon-core", "axon-protocol", "axon-web"])
        self.assertEqual(sel.native_os, ["ubuntu-latest"])

        core = run_select("M\tcrates/axon-core/src/lib.rs\n")
        self.assertEqual(core.tier, "portable")
        self.assertTrue(core.run_wasm)
        self.assertTrue(core.check_wasm_core)
        self.assertEqual(core.native_os, ["ubuntu-latest"])

    def test_protocol_only_checks_wasm_without_browser(self):
        sel = run_select("M\tcrates/axon-protocol/src/wire.rs\n")
        self.assertTrue(sel.check_wasm_core)
        self.assertFalse(sel.run_wasm)
        self.assertEqual(sel.native_packages, ["axon-protocol"])

    def test_server_only_selects_actual_browser_transport_gate(self):
        metadata = {
            **SAMPLE_METADATA,
            "workspace_members": [*SAMPLE_METADATA["workspace_members"], "axon-server"],
            "packages": [*SAMPLE_METADATA["packages"], {
                "id": "axon-server",
                "name": "axon-server",
                "manifest_path": "/repo/crates/axon-server/Cargo.toml",
                "dependencies": [{"name": "axon-protocol", "path": "/repo/crates/axon-protocol"}],
            }],
        }
        sel = select_ci.select_ci(
            select_ci.parse_name_status("M\tcrates/axon-server/src/preview.rs\n"),
            metadata, repo_root="/repo", source_overrides=PORTABLE_SOURCES,
        )
        self.assertEqual(sel.affected_crates, ["axon-server"])
        self.assertTrue(sel.run_wasm)
        self.assertFalse(sel.check_wasm_core)
        self.assertEqual(sel.native_os, ["ubuntu-latest", "windows-latest"])

    def test_web_only_runs_wasm_and_ubuntu_native(self):
        sel = run_select("M\tcrates/axon-web/browser.mjs\n")
        self.assertEqual(sel.tier, "portable")
        self.assertTrue(sel.run_wasm)
        self.assertFalse(sel.check_wasm_core)
        self.assertEqual(sel.native_os, ["ubuntu-latest"])

    def test_platform_and_tui_skip_macos_by_default_and_include_on_opt_in(self):
        for path, crate in [
            ("crates/axon-platform/src/native.rs", "axon-platform"),
            ("crates/axon-tui/src/lib.rs", "axon-tui"),
        ]:
            with self.subTest(crate=crate, opt_in=False):
                sel = run_select(f"M\t{path}\n")
                self.assertEqual(sel.tier, "os-specific")
                self.assertFalse(sel.include_macos)
                self.assertEqual(sel.native_os, ["ubuntu-latest", "windows-latest"])
            with self.subTest(crate=crate, opt_in=True):
                sel = run_select(f"M\t{path}\n", include_macos=True)
                self.assertEqual(sel.tier, "os-specific")
                self.assertTrue(sel.include_macos)
                self.assertEqual(
                    sel.native_os,
                    ["ubuntu-latest", "macos-latest", "windows-latest"],
                )

    def test_os_specific_source_patterns_require_linux_windows_by_default(self):
        samples = [
            '#[cfg(target_os = "macos")] fn f() {}',
            "#[cfg(unix)] fn f() {}",
            "#[cfg(windows)] fn f() {}",
            "use std::os::unix::fs::PermissionsExt;",
            "use std::fs::File;",
            'extern "C" { fn foo(); }',
            '#[link(name = "z")] extern "C" {}',
            "pub fn bad() { unsafe {} }",
        ]
        for snippet in samples:
            with self.subTest(snippet=snippet):
                sel = run_select(
                    "M\tcrates/axon-core/src/lib.rs\n",
                    source_overrides={"crates/axon-core/src/lib.rs": snippet},
                )
                self.assertEqual(sel.tier, "os-specific")
                self.assertEqual(sel.native_os, ["ubuntu-latest", "windows-latest"])

    def test_shared_config_and_workflow_skip_macos_by_default(self):
        for path in [
            "Cargo.toml",
            "Cargo.lock",
            "rust-toolchain.toml",
            ".github/workflows/check.yml",
            ".github/scripts/select_ci.py",
            "crates/axon-cli/Cargo.toml",
        ]:
            with self.subTest(path=path):
                sel = run_select(f"M\t{path}\n")
                self.assertEqual(sel.mode, "full")
                self.assertEqual(sel.tier, "full")
                self.assertFalse(sel.include_macos)
                self.assertTrue(sel.run_wasm)
                self.assertEqual(sel.native_os, ["ubuntu-latest", "windows-latest"])

    def test_schedule_release_tags_and_manual_full_skip_macos_unless_opted_in(self):
        for label, kwargs in [
            ("schedule", {"event_name": "schedule"}),
            (
                "release_tag",
                {"event_name": "push", "git_ref": "refs/tags/v0.1.0-rc.1"},
            ),
            ("manual_full", {"event_name": "workflow_dispatch", "force_full": True}),
            ("diff_failed", {"diff_failed": True, "diff_reason": "missing sha"}),
        ]:
            with self.subTest(label=label, opt_in=False):
                sel = select_ci.select_ci([], SAMPLE_METADATA, **kwargs)
                self.assertEqual(sel.mode, "full")
                self.assertFalse(sel.include_macos)
                self.assertEqual(sel.native_os, ["ubuntu-latest", "windows-latest"])
                self.assertIn("macos-latest skipped by default", sel.reason)
            with self.subTest(label=label, opt_in=True):
                sel = select_ci.select_ci(
                    [], SAMPLE_METADATA, include_macos=True, **kwargs
                )
                self.assertEqual(sel.mode, "full")
                self.assertTrue(sel.include_macos)
                self.assertEqual(
                    sel.native_os,
                    ["ubuntu-latest", "macos-latest", "windows-latest"],
                )
                self.assertIn("macos-latest opted in", sel.reason)

    def test_docs_only_skips_heavy_builds(self):
        sel = run_select("M\tREADME.md\nM\tADR-001.md\nA\tdocs/ci-selection.md\n")
        self.assertEqual(sel.mode, "docs-only")
        self.assertFalse(sel.run_native)
        self.assertFalse(sel.run_wasm)
        self.assertFalse(sel.include_macos)

    def test_separate_desktop_workspace_is_selected_without_root_build(self):
        desktop = run_select("M\tdesktop/src/main.rs\nM\tdesktop/Cargo.lock\n")
        self.assertEqual(desktop.mode, "desktop-only")
        self.assertTrue(desktop.run_desktop)
        self.assertFalse(desktop.run_native)
        self.assertFalse(desktop.run_wasm)
        cli = run_select("M\tcrates/axon-cli/src/main.rs\n")
        self.assertFalse(cli.run_desktop)
        core = run_select("M\tcrates/axon-core/src/lib.rs\n")
        self.assertTrue(core.run_desktop)
        self.assertTrue(core.run_native)
        syntax = run_select("M\tcrates/axon-syntax/src/lib.rs\n")
        self.assertTrue(syntax.run_desktop)
        self.assertTrue(syntax.run_native)

    def test_desktop_summary_is_fail_closed(self):
        base = dict(changes_result="success", run_native=False, native_result="skipped",
                    run_wasm=False, wasm_result="skipped", run_desktop=True)
        self.assertTrue(select_ci.evaluate_summary(**base, desktop_result="success")[0])
        for status in ("skipped", "failure", "cancelled", ""):
            self.assertFalse(select_ci.evaluate_summary(**base, desktop_result=status)[0])

    def test_rename_marks_both_crates_and_new_unknown_fails_safe(self):
        sel = run_select(
            "R090\tcrates/axon-cli/src/helper.rs\tcrates/axon-platform/src/helper.rs\n"
        )
        self.assertEqual(sel.tier, "os-specific")
        self.assertEqual(sel.affected_crates, ["axon-cli", "axon-platform"])
        self.assertEqual(sel.native_os, ["ubuntu-latest", "windows-latest"])

        for path in ["crates/axon-new/src/lib.rs", "random/untracked.txt"]:
            with self.subTest(path=path):
                unknown = run_select(f"A\t{path}\n")
                self.assertEqual(unknown.mode, "full")
                self.assertEqual(
                    unknown.native_os, ["ubuntu-latest", "windows-latest"]
                )

    def test_summary_gate_is_fail_closed(self):
        self.assertTrue(
            select_ci.evaluate_summary(
                changes_result="success",
                run_native=False,
                native_result="skipped",
                run_wasm=False,
                wasm_result="skipped",
            )[0]
        )
        for bad in ("failure", "cancelled", "abandoned", "skipped"):
            with self.subTest(native_result=bad):
                self.assertFalse(
                    select_ci.evaluate_summary(
                        changes_result="success",
                        run_native=True,
                        native_result=bad,
                        run_wasm=False,
                        wasm_result="skipped",
                    )[0]
                )

    def test_cli_include_macos_flag(self):
        with tempfile.TemporaryDirectory() as tmp:
            out_default = Path(tmp) / "default.txt"
            out_opt_in = Path(tmp) / "opt_in.txt"
            select_ci.main(
                [
                    "--force-full",
                    "--event",
                    "workflow_dispatch",
                    "--github-output",
                    str(out_default),
                ]
            )
            select_ci.main(
                [
                    "--force-full",
                    "--event",
                    "workflow_dispatch",
                    "--include-macos",
                    "--github-output",
                    str(out_opt_in),
                ]
            )
            self.assertIn(
                'native_os_json=["ubuntu-latest", "windows-latest"]\n',
                out_default.read_text(encoding="utf-8"),
            )
            self.assertIn(
                'native_os_json=["ubuntu-latest", "macos-latest", "windows-latest"]\n',
                out_opt_in.read_text(encoding="utf-8"),
            )


if __name__ == "__main__":
    unittest.main()
