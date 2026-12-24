"""Counter and file protocol tests independent of an installed Borg or root."""
import io
import json
import os
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

sys.path.insert(0, sys.argv.pop(1))
import borg_progress as progress


class TransferTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.repository = SimpleNamespace(rx_bytes=100, tx_bytes=1000, path="secret")
        self.out, self.err = io.StringIO(), io.StringIO()
        self.enterContext(patch("sys.stderr", self.err))
        self.enterContext(patch("sys.stdout", self.out))
        self.enterContext(patch.object(progress, "SERVICE", "paperless"))

    def job(self):
        self.enterContext(patch.object(progress, "open_job",
                                       side_effect=lambda: os.open(self.root, os.O_DIRECTORY)))

    def single(self):
        path, = self.root.iterdir()
        self.assertRegex(path.name, r"^borg-\d+-[a-f0-9]{12}\.json$")
        self.assertEqual(path.stat().st_mode & 0o777, 0o600)
        self.assertNotIn("secret", path.read_text())
        return json.loads(path.read_text())

    def test_live_and_final_rates_and_separate_phases(self):
        self.job()
        with patch.object(progress.time, "monotonic", return_value=10) as clock:
            with progress.Progress(self.repository, "upload data", transfer=True) as meter:
                self.assertFalse(self.single()["finished"])
                meter.stats = SimpleNamespace(osize=7000)
                clock.return_value = 12
                self.repository.tx_bytes += 3000
                meter.report(heartbeat=True)
                live = self.single()
                self.assertEqual(live["upload_bps"], 1500)
                self.assertEqual(live["processed"], 7000)
                clock.return_value = 15
                self.repository.tx_bytes += 1000
                self.repository.rx_bytes += 25
            final = self.single()
            self.assertTrue(final["finished"])
            self.assertEqual(final["uploaded"], 4000)
            self.assertEqual(final["upload_bps"], 800)
            self.assertEqual(final["download_bps"], 5)
            self.assertEqual(final["elapsed_ms"], 5000)
            self.assertIn("4.0 kB sent  800 B/s average", self.out.getvalue())
        with progress.Progress(self.repository, "restore image", transfer=True):
            self.repository.rx_bytes += 123
        files = [json.loads(p.read_text()) for p in self.root.iterdir()]
        self.assertEqual(sorted(p["downloaded"] for p in files), [25, 123])

    def test_quiet_short_verification_never_writes_to_protocol(self):
        self.job()
        source = SimpleNamespace(read=1000, reused=2000)
        with progress.Progress(self.repository, "verify data", quiet=True, source=source) as meter:
            meter.incremental = SimpleNamespace(read=900, reused=2100)
            self.repository.rx_bytes += 10
        final = self.single()
        self.assertEqual(final["hashed"], 1000)
        self.assertEqual(final["reused"], 2000)
        self.assertEqual(final["remote_read"], 900)
        self.assertEqual(final["remote_reused"], 2100)
        self.assertEqual(final["downloaded"], 10)
        self.assertEqual(self.out.getvalue() + self.err.getvalue(), "")

    def test_check_keeps_native_progress_and_counter_protocol(self):
        self.job()
        with progress.Progress(self.repository, "check", counters=True) as meter:
            meter.set_work(4, 4, "archives")
            self.repository.rx_bytes += 900
        self.assertEqual(self.single()["done"], 4)
        self.assertEqual(self.out.getvalue().splitlines(), ["rx 0", "rx 900"])
        self.assertIn("MB received", self.err.getvalue())

    def test_no_job_keeps_plain_rates_and_failure(self):
        with patch.dict(os.environ, {"BACKUP_PROGRESS_DIR": str(self.root)}):
            with self.assertRaisesRegex(ValueError, "intentional"):
                with progress.Progress(self.repository, "restore data", transfer=True):
                    self.repository.rx_bytes += 400
                    raise ValueError("intentional")
        self.assertEqual(list(self.root.iterdir()), [])
        self.assertIn("400 B received", self.out.getvalue())
        self.assertIn("/s average", self.out.getvalue())

    def test_reject_untrusted_job_path(self):
        with patch("os.open") as opened:
            for path in ("/tmp/aaaaaaaaaaaaaaaa", "/run/backup-jobs/../aaaaaaaaaaaaaaaa",
                         "/run/backup-jobs/aaaaaaaaaaaaaaaa/"):
                with patch.dict(os.environ, {"BACKUP_PROGRESS_DIR": path}):
                    self.assertIsNone(progress.open_job())
            opened.assert_not_called()
        with patch.dict(os.environ, {"BACKUP_PROGRESS_DIR": "/run/backup-jobs/aaaaaaaaaaaaaaaa"}):
            with patch("os.open", return_value=33) as opened, patch("os.close") as closed, \
                    patch("os.fstat", return_value=SimpleNamespace(st_uid=0, st_mode=0o777)):
                self.assertIsNone(progress.open_job())
                opened.assert_called_once_with("/run/backup-jobs", os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=None)
                closed.assert_called_once_with(33)


if __name__ == "__main__":
    unittest.main()
