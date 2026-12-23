"""Offline tests for the cloud installer's non-destructive checks."""

import copy
import importlib.util
import sys
import unittest

spec = importlib.util.spec_from_file_location("guard", sys.argv.pop(1))
guard = importlib.util.module_from_spec(spec)
spec.loader.exec_module(guard)

ROOT = "a41de13f-3fc1-4ae1-9067-52b8aa341438"


class Guard(unittest.TestCase):
    def setUp(self):
        self.disk = {
            "name": "sda",
            "type": "disk",
            "pttype": "gpt",
            "size": 160_000_000_000,
            "fstype": None,
            "ro": False,
            "children": [
                {
                    "type": "part",
                    "parttype": "c12a7328-f81f-11d2-ba4b-00a0c93ec93b",
                    "fstype": "vfat",
                    "size": 104857600,
                    "mountpoints": [None],
                },
                {
                    "type": "part",
                    "parttype": "0fc63daf-8483-4772-8e79-3d69d8477de4",
                    "fstype": "ext4",
                    "uuid": ROOT,
                    "mountpoints": [None],
                },
            ],
        }

    def test_debian(self):
        self.assertEqual(
            guard.validate([self.disk, {"type": "rom"}], ROOT), self.disk["size"]
        )

    def test_ambiguous(self):
        for devices in [[], [self.disk, self.disk], [self.disk, {"type": "crypt"}]]:
            with self.assertRaises(ValueError):
                guard.validate(devices, ROOT)
        for uuid in ["", ROOT.replace("a", "b"), "x" * 36]:
            with self.assertRaises(ValueError):
                guard.validate([self.disk], uuid)

    def test_disk(self):
        for change in [
            {"ro": True},
            {"name": "sdb"},
            {"fstype": "zfs_member"},
            {"size": 159_999_999_999},
            {"pttype": "dos"},
            {"children": []},
            {"children": self.disk["children"] * 2},
        ]:
            with self.assertRaises(ValueError):
                guard.validate([self.disk | change], ROOT)

    def test_previous_install_or_in_use(self):
        for change in [
            {"mountpoints": ["/"]},
            {"children": [{}]},
            {"fstype": "zfs_member"},
            {"parttype": "unknown"},
        ]:
            disk = copy.deepcopy(self.disk)
            disk["children"][1].update(change)
            with self.assertRaises(ValueError):
                guard.validate([disk], ROOT)

    def test_provider_config(self):
        self.assertIn("IPv4", guard.network("none"))
        self.assertIn("Gateway=fe80::1", guard.network("2a01:4f8::1/64"))
        for bad in [
            "fe80::1/64",
            "fd00::1/64",
            "2a01:4f8::1/32",
            "1.2.3.4",
            "none\n[Route]",
        ]:
            with self.assertRaises(ValueError):
                guard.network(bad)


if __name__ == "__main__":
    unittest.main()
