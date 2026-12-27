"""Pure checks: no Docker call, no network, no external files."""
import copy
from pathlib import Path
import tarfile
import tempfile
import unittest

from run import create_args, fixture_archive, validate_config, MIB


class IsolationPlanTests(unittest.TestCase):
    def test_scratch_tar_has_only_original_fixture(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            binary = root / "fixture"
            binary.write_bytes(b"synthetic")
            image = root / "fixture.tar"
            fixture_archive(binary, image)
            with tarfile.open(image) as archive:
                self.assertEqual(archive.getnames(),
                                 ["workspace", "tmp", "probe", "root-write-canary"])
                self.assertEqual(archive.extractfile("probe").read(), b"synthetic")
                self.assertEqual(archive.getmember("probe").mode, 0o555)
                self.assertEqual(archive.getmember("root-write-canary").mode, 0o666)
                self.assertTrue(all(item.uid == 0 and item.gid == 0 for item in archive))

    def test_command_no_external_image_or_privileged_mode(self):
        args = create_args("fixture", "sha256:" + "a" * 64, Path("/tmp/test-workspace"),
                           12345, "check", ["pid:[1]", "net:[2]", "mnt:[3]"],
                           Path("/tmp/test-outside"))
        for option in ("--pull=never", "--network=none", "--cap-drop=ALL",
                       "--read-only", "--user=65532:65532",
                       "--security-opt=no-new-privileges=true", "--pids-limit=32"):
            self.assertIn(option, args)
        self.assertNotIn("--privileged", args)
        self.assertNotIn("--pid=host", args)
        self.assertEqual(args.count("--mount"), 1)
        self.assertEqual(args[args.index("--mount") + 1],
                         "type=bind,source=/tmp/test-workspace,target=/workspace,readonly")
        self.assertEqual(args.count("--env"), 2)
        self.assertNotIn("AXON_HOST_CANARY", " ".join(args))

    def test_supervisor_lease_is_only_explicit_offline_fixture(self):
        args = create_args("fixture", "sha256:" + "a" * 64, Path("/tmp/test-workspace"),
                           12345, "supervisor-hang", ["pid:[1]", "net:[2]", "mnt:[3]"],
                           Path("/tmp/test-outside"), "b" * 32)
        for flag in ("--interactive", "--log-driver=local", "--log-opt=max-size=1m",
                     "--log-opt=max-file=1", "--log-opt=compress=false"):
            self.assertIn(flag, args)
        self.assertEqual(args[args.index("--label") + 1], "org.axon.lease=" + "b" * 32)
        self.assertIn("--network=none", args)
        self.assertIn("--read-only", args)
        self.assertEqual(args.count("--mount"), 1)

    def test_inspection_fails_closed_if_restrictions_missing(self):
        workspace = Path("/tmp/fixture-workspace")
        config = {
            "HostConfig": {
                "NetworkMode": "none", "IpcMode": "private", "CgroupnsMode": "private",
                "PidMode": "", "ReadonlyRootfs": True, "Privileged": False,
                "PidsLimit": 32, "Memory": 64 * MIB, "MemorySwap": 64 * MIB,
                "NanoCpus": 500_000_000, "CapDrop": ["ALL"], "CapAdd": None,
                "SecurityOpt": ["no-new-privileges=true"],
                "PortBindings": None, "PublishAllPorts": False,
                "Tmpfs": {"/tmp": "rw,nosuid,nodev,noexec,size=4m,mode=1777"},
            },
            "Config": {"User": "65532:65532", "Env": ["HOME=/tmp"]},
            "Mounts": [{"Type": "bind", "Source": str(workspace),
                        "Destination": "/workspace", "RW": False}],
        }
        validate_config(config, workspace)
        for key, bad in [("NetworkMode", "host"), ("Privileged", True),
                         ("ReadonlyRootfs", False), ("PidsLimit", -1),
                         ("Memory", 0), ("CapDrop", []), ("SecurityOpt", []),
                         ("PortBindings", {"80/tcp": [{}]}), ("Tmpfs", {})]:
            with self.subTest(key=key):
                changed = copy.deepcopy(config)
                changed["HostConfig"][key] = bad
                with self.assertRaises(RuntimeError):
                    validate_config(changed, workspace)
        changed = copy.deepcopy(config)
        changed["Mounts"][0]["RW"] = True
        with self.assertRaises(RuntimeError):
            validate_config(changed, workspace)
        changed = copy.deepcopy(config)
        changed["Config"]["Env"].append("AXON_HOST_CANARY=synthetic")
        with self.assertRaises(RuntimeError):
            validate_config(changed, workspace)


if __name__ == "__main__":
    unittest.main()
