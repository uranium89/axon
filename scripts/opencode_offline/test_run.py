"""Pure archive and command policy tests; no network or Docker execution."""
import io
from contextlib import redirect_stdout
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest import mock

from run import extract_executable, create_args, scratch_archive, fetch_and_verify, version_failure, validate_version_output, DIGEST, URL


def archive(path, entries):
    with tarfile.open(path, "w:gz") as tar:
        for name, kind, data in entries:
            info = tarfile.TarInfo(name)
            if kind == "link":
                info.type = tarfile.SYMTYPE
                info.linkname = "outside"
                tar.addfile(info)
            else:
                info.size = len(data)
                tar.addfile(info, io.BytesIO(data))


class OfflinePolicyTests(unittest.TestCase):
    def test_exact_source_and_sandbox_profile(self):
        self.assertEqual(URL, "https://github.com/anomalyco/opencode/releases/download/v2.6.7/opencode-linux-x64.tar.gz")
        self.assertEqual(len(DIGEST), 64)
        args = create_args("fixture", "sha256:" + "a" * 64, Path("/tmp/fixture"), "acp", True)
        for option in ("--pull=never", "--network=none", "--cap-drop=ALL",
                       "--read-only", "--user=65532:65532", "--interactive",
                       "--attach=stdin", "--security-opt=no-new-privileges=true",
                       "--log-driver=local"):
            self.assertIn(option, args)
        self.assertNotIn("--privileged", args)
        self.assertIn("max-size=1m", args)
        self.assertIn("max-file=1", args)
        self.assertIn("compress=false", args)
        self.assertEqual(args.count("--mount"), 1)
        self.assertEqual(args[-2:], ["/opencode", "acp"])
        self.assertNotIn("GH_TOKEN", " ".join(args))

    def test_ci_token_only_reaches_two_verification_commands(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            captured = []

            def checked(command, env, timeout=30):
                captured.append((list(command), dict(env)))
                if command[1] == "--version":
                    return "gh version 2.107.0"
                if Path(command[0]).name == "curl":
                    Path(command[command.index("--output") + 1]).write_bytes(b"fixture")
                return ""

            with mock.patch("run.checked", side_effect=checked), \
                    mock.patch("run.shutil.which", side_effect=lambda name, **_: "/usr/bin/" + name), \
                    mock.patch("run.sha256", return_value=DIGEST), redirect_stdout(io.StringIO()):
                fetch_and_verify(root, {"PATH": "/usr/bin"}, "synthetic-ephemeral-token")
            with_token = [(args[1:3], env["GH_TOKEN"]) for args, env in captured if "GH_TOKEN" in env]
            self.assertEqual(with_token, [(["release", "verify"], "synthetic-ephemeral-token"),
                                          (["release", "verify-asset"], "synthetic-ephemeral-token")])

    def test_version_requires_one_exact_line_not_a_loose_substring(self):
        for text in ("2.6.7", "v2.6.7", "opencode 2.6.7", "OpenCode version: v2.6.7",
                     "\x1b[1mopencode 2.6.7 (latest)\x1b[0m", "log noise\n2.6.7"):
            with self.subTest(text=text):
                validate_version_output(text)
        for text in ("log says 2.6.7", "2.6.70", "opencode 2.6.7-dev",
                     "2.6.7\n2.6.8", "untrusted sensitive text"):
            with self.subTest(text=text), self.assertRaises(RuntimeError):
                validate_version_output(text)

    def test_version_failure_is_classified_without_raw_output(self):
        self.assertEqual(version_failure("error while loading shared libraries: libfoo.so.1: cannot open"),
                         "missing runtime library libfoo.so.1")
        self.assertEqual(version_failure("sensitive fixture text: permission denied"),
                         "permission denied")
        self.assertEqual(version_failure("arbitrary untrusted \x1b[31mtext"),
                         "unclassified runtime failure (raw output withheld)")

    def test_select_exact_regular_elf_without_extracting_other_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            tar = root / "asset.tar.gz"
            archive(tar, [("./dir/opencode", "file", b"\x7fELFsynthetic"),
                          ("README.md", "file", b"not extracted")])
            selected = root / "selected"
            extract_executable(tar, selected)
            self.assertEqual(selected.read_bytes(), b"\x7fELFsynthetic")
            self.assertFalse((root / "README.md").exists())

    def test_reject_unsafe_and_ambiguous_archive(self):
        valid = ("opencode", "file", b"\x7fELFsynthetic")
        for entries in [
            [("../escape", "file", b"bad"), valid],
            [("link", "link", b""), valid],
            [valid, ("nested/opencode", "file", b"\x7fELFother")],
            [valid, ("./opencode", "file", b"duplicate")],
            [("opencode", "file", b"not ELF")],
            [("other", "file", b"no executable")],
        ]:
            with self.subTest(entries=entries), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                nested = root / "nested"
                nested.mkdir()
                asset = nested / "asset.tar.gz"
                archive(asset, entries)
                with self.assertRaises(RuntimeError):
                    extract_executable(asset, nested / "selected")
                self.assertFalse((root / "escape").exists())

    def test_scratch_tar_has_only_selected_runtime_and_synthetic_identity(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            binary = root / "binary"
            binary.write_bytes(b"fixture")
            library = root / "lib"
            library.write_bytes(b"library")
            image = root / "scratch.tar"
            scratch_archive(binary, {"/lib/x86_64-linux-gnu/libtest.so.1": library}, image)
            with tarfile.open(image) as tar:
                files = {entry.name for entry in tar if entry.isfile()}
                self.assertEqual(files, {"opencode", "lib/x86_64-linux-gnu/libtest.so.1",
                                         "etc/passwd", "etc/group"})
                self.assertEqual(tar.extractfile("opencode").read(), b"fixture")
                self.assertTrue(b"65532" in tar.extractfile("etc/passwd").read())


if __name__ == "__main__":
    unittest.main()
