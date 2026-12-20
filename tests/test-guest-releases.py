import importlib
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

planner = importlib.import_module("guest-releases")


class GuestReleases(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.base, self.head = (Path(tmp.name) / name for name in ("before", "after"))
        for tree in (self.base, self.head):
            for guest in ("alpha", "beta"):
                path = tree / "guests" / guest
                path.mkdir(parents=True)
                (path / "VERSION").write_text("1.9.0\n")
        self.version = self.head / "guests/alpha/VERSION"

    def test_stable_versions(self):
        for bad in ["1", "1.2.3-rc1", "1.02.3", "0.0.1+meta", "1.2.3\n\n", "1.2.-3"]:
            with self.assertRaises(ValueError):
                planner.version(bad)

    @patch.object(planner, "evaluate", return_value={"image": "same"})
    def test_unchanged_explicit_release_and_downgrade(self, _):
        self.assertEqual(planner.compare(self.base, self.head), [])
        self.version.write_text("1.10.0")
        self.assertEqual(planner.compare(self.base, self.head), ["alpha"])
        self.version.write_text("1.8.9")
        with self.assertRaisesRegex(SystemExit, "decreased"):
            planner.compare(self.base, self.head)

    def test_shared_change_requires_both_bumps(self):
        for key in ("image", "metadata", "deployment"):
            with patch.object(planner, "evaluate", side_effect=lambda root, guest: {key: root}):
                with self.assertRaisesRegex(SystemExit, "alpha: bump.*\nbeta: bump"):
                    planner.compare(self.base, self.head)
        with patch.object(planner, "evaluate", side_effect=lambda root, guest: {"image": root}):
            self.version.write_text("2.0.0")
            beta = self.head / "guests/beta/VERSION"
            with self.assertRaisesRegex(SystemExit, "beta: bump"):
                planner.compare(self.base, self.head)
            self.assertEqual(self.version.read_text(), "2.0.0")
            self.assertEqual(beta.read_text(), "1.9.0\n")
            beta.write_text("1.9.1\n")
            self.assertEqual(planner.compare(self.base, self.head), ["alpha", "beta"])


if __name__ == "__main__":
    unittest.main()
