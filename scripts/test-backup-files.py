#!/usr/bin/env python3
# Info: (20261231 - Luphia) FR-ENV-06 與工作容器同一個 Python 標準函式庫，僅建立合成資料。
import importlib.util
import io
import os
from pathlib import Path
import tempfile
import unittest
from unittest import mock

SOURCE = Path(__file__).resolve().parents[1] / "crates/caloud-runner/src/transfer/snapshot.py"
SPEC = importlib.util.spec_from_file_location("snapshot", SOURCE)
S = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(S)


class SnapshotCases(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        S.WORK = self.temp.name
        self.src = self.root / "source"
        self.keys = ["control", "ledger", "site"]
        for key in self.keys:
            (self.src/key).mkdir(parents=True)
        self.dst = self.root / "verify"
        self.dst.mkdir()
        self.data = self.src / "site/試辦"
        self.data.write_bytes(b"record-1")
        self.data.chmod(0o600)
        (self.src/"control/.pin").write_bytes(b"synthetic")
        (self.src/"ledger/chain").write_bytes(bytes(S.BLOCK) + b"final")
        (self.src/"ledger/empty").mkdir()

    def archive(self):
        b = io.BytesIO()
        S.snapshot(str(self.src), self.keys, "c"*64, b)
        return b.getvalue()

    def verify(self, data, keys=None):
        S.restore(io.BytesIO(data), str(self.dst), keys or self.keys)

    # Info: (20270101 - Luphia) FR-ENV-06 限中繼資料，無暫存副本、無正文讀取、無路徑。
    def test_measure_metadata_only(self):
        with mock.patch.object(S, "body", side_effect=AssertionError), \
             mock.patch.object(S.os, "fdopen", side_effect=AssertionError), \
             mock.patch.object(S.tempfile, "TemporaryFile", side_effect=AssertionError):
            stats = S.measure(str(self.src), self.keys)
        self.assertEqual(set(stats), {"volumes", "entries", "logical_bytes", "stream_upper", "stable"})
        self.assertTrue(stats["stable"])
        self.assertEqual(stats["entries"], 7)
        self.assertEqual(stats["volumes"], 3)
        self.assertEqual(stats["logical_bytes"], S.BLOCK+5+len(b"record-1synthetic"))
        self.assertGreaterEqual(stats["stream_upper"], len(self.archive()))
        self.assertLess(len(S.line(stats)), 512)
        self.assertNotIn(b"site", S.line(stats))

    def test_measure_limit_is_not_capture_permission(self):
        with mock.patch.object(S, "LIMIT", 100):
            stats = S.measure(str(self.src), self.keys)
            self.assertGreater(stats["logical_bytes"], S.LIMIT)
            with self.assertRaises(S.SizeLimit):
                self.archive()
        with mock.patch.object(S, "STREAM_LIMIT", stats["stream_upper"] - 1):
            with self.assertRaises(S.SizeLimit):
                self.archive()
        with mock.patch.object(S, "ITEMS", 2), self.assertRaises(S.SizeLimit):
            S.measure(str(self.src), self.keys)

    def test_measure_unstable_or_link(self):
        original = S.inventory
        def changing(*args, **kwargs):
            result = original(*args, **kwargs)
            self.data.write_bytes(self.data.read_bytes() + b"!")
            return result
        with mock.patch.object(S, "inventory", changing):
            self.assertFalse(S.measure(str(self.src), self.keys)["stable"])
        (self.src/"site/alias").symlink_to("../control/.pin")
        with self.assertRaises(ValueError):
            S.measure(str(self.src), self.keys)

    # Info: (20270101 - Luphia) FR-ENV-06 檔案正確不保證不同卷屬於同一業務檢查點。
    def test_cross_volume_boundary(self):
        def agree(path):
            return len({(path / key / "checkpoint").read_bytes() for key in self.keys}) == 1
        for key in self.keys:
            (self.src / key / "checkpoint").write_bytes(b"epoch-1")
        (self.src / "ledger/checkpoint").write_bytes(b"epoch-2")
        self.verify(self.archive())
        self.assertFalse(agree(self.dst))
        for key in self.keys:
            (self.src / key / "checkpoint").write_bytes(b"epoch-2")
        with tempfile.TemporaryDirectory(dir=self.root) as restored:
            S.restore(io.BytesIO(self.archive()), restored, self.keys)
            self.assertTrue(agree(Path(restored)))

    def test_rebuild_all(self):
        self.verify(self.archive())
        self.assertEqual(self.data.read_bytes(), (self.dst/"site/試辦").read_bytes())
        self.assertEqual(self.data.stat().st_mtime_ns, (self.dst/"site/試辦").stat().st_mtime_ns)
        self.assertEqual(0o600, (self.dst/"site/試辦").stat().st_mode & 0o777)
        self.assertTrue((self.dst/"ledger/empty").is_dir())
        self.assertEqual((self.dst/"control/.pin").read_bytes(), b"synthetic")
        self.assertEqual((self.dst/"ledger/chain").stat().st_size, S.BLOCK+5)

    def test_drift(self):
        body = S.body
        def mutate(*args):
            answer = body(*args)
            self.data.write_bytes(self.data.read_bytes()+b"1")
            return answer
        with mock.patch.object(S, "body", mutate):
            with self.assertRaises(S.Changed):
                self.archive()

    def test_decline_links(self):
        target = self.src/"site/link"
        target.symlink_to("../control/.pin")
        with self.assertRaises(ValueError):
            self.archive()
        target.unlink()
        os.link(self.data, target)
        with self.assertRaises(ValueError):
            self.archive()

    def test_decline_devices_and_mode(self):
        target = self.src/"site/pipe"
        os.mkfifo(target)
        with self.assertRaises(ValueError):
            self.archive()
        target.unlink()
        self.data.chmod(0o4755)
        with self.assertRaises(ValueError):
            self.archive()

    def test_no_merge(self):
        (self.dst/"existing").write_text("old")
        with self.assertRaises(ValueError):
            self.verify(self.archive())
        self.assertEqual((self.dst/"existing").read_text(), "old")

    def test_truncation_and_corruption(self):
        raw = self.archive()
        for corrupted in [raw[:-1], raw+b"tail", raw.replace(b"record-1",b"record-2"),raw.replace(b"control/.pin",b"control/../outside"),
                          raw.replace(b"control/.pin",b"control"),raw.replace(b"control/.pin",b"/outside"),
                          raw.replace(b"control/.pin",b"other/.pin"),raw.replace(b'"control/.pin",9,',b'"control/.pin",99999999999,')]:
            with self.subTest(size=len(corrupted)), tempfile.TemporaryDirectory(dir=self.root) as tmp:
                self.assertNotEqual(raw, corrupted)
                with self.assertRaises(ValueError):
                    S.restore(io.BytesIO(corrupted), tmp, self.keys)
        self.assertFalse((self.root/"outside").exists())

    def test_different_volume_set(self):
        with self.assertRaises(ValueError):
            self.verify(self.archive(), ["control","ledger","new"])


if __name__ == "__main__":
    unittest.main()
