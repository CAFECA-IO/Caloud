# Info: (20261228 - Luphia) FR-OPS-41. No TPM or sensitive test fixture required.
import importlib.util
from pathlib import Path
import unittest
import tempfile
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("broker", Path(__file__).with_name("tpm-broker.py"))
broker = importlib.util.module_from_spec(spec)
spec.loader.exec_module(broker)


class BrokerTest(unittest.TestCase):
    def test_isolation_and_tampering(self):
        with patch.object(broker, "crypt", return_value=b"opaque") as crypt:
            blob = broker.exchange(b"S 01\n", "a", b"a" * 32)
            crypt.assert_called_once_with("encrypt", "a", b"\x01")
            crypt.reset_mock()
            wire = b"U " + blob.hex().encode() + b"\n"
            for key, request in [(b"b", wire), (b"a", wire[:-3] + b"00\n")]:
                with self.assertRaises(ValueError):
                    broker.exchange(request, "a", key * 32)
            crypt.assert_not_called()
            crypt.return_value = b"\x01"
            self.assertEqual(broker.exchange(wire, "a", b"a" * 32), b"\x01")
            crypt.assert_called_once_with("decrypt", "a", b"opaque")

    # Info: (20261229 - Luphia) FR-OPS-43.
    def test_ready_notification(self):
        for address, target in [("@test", "\0test"), ("/run/test", "/run/test")]:
            with patch.dict(broker.os.environ, NOTIFY_SOCKET=address), patch.object(broker.socket, "socket") as sock:
                broker.notify_ready()
                sock.return_value.__enter__.return_value.sendto.assert_called_once_with(b"READY=1", target)

    # Info: (20261231 - Luphia) FR-OPS-48
    def test_fence_survives_restart_and_rejects_replay(self):
        with tempfile.TemporaryDirectory() as root, patch.object(broker, "start_tick") as tick:
            path = Path(root)
            tick.side_effect = {11: 1, 12: 2}.__getitem__
            broker.claim(path, (11, 1))
            broker.claim(path, (11, 1))
            with self.assertRaises(ValueError):
                broker.claim(path, (12, 2))
            tick.side_effect = {11: 3, 12: 2}.__getitem__
            broker.claim(path, (12, 2))
            with self.assertRaises(ValueError):
                broker.claim(path, (11, 1))
            (path / "owner").write_text("corrupt")
            with self.assertRaises(ValueError):
                broker.claim(path, (12, 2))

    # Info: (20261231 - Luphia) FR-OPS-48
    def test_guest_rollback_and_deleted_anchor_fail_closed(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root)
            empty, a, b = bytes(32), b"a"*32, b"b"*32
            with self.assertRaises(FileNotFoundError):
                broker.advance(path, empty + a)
            (path / "head").write_bytes(empty)
            for prev, new in [(empty, a), (a, a), (a, b)]:
                self.assertEqual(broker.advance(path, prev + new), new)
            for frame in [a+a, a+b, b+empty, b]:
                with self.assertRaises(ValueError):
                    broker.advance(path, frame)
            self.assertEqual((path / "head").read_bytes(), b)

    # Info: (20261231 - Luphia) FR-OPS-48 Cross-check the same vector as the Rust runner.
    def test_helper_grant(self):
        import runpy
        helper = runpy.run_path(str(Path(__file__).with_name("authorize-pull.py")))
        identity = helper["scope"]("repo", "a" * 40, b"yaml", "ghcr.io/org/pkg@sha256:" + "b" * 64)
        self.assertEqual(identity, "60e356108a14cdf1b977530391bb7a3e5f060c2295b3100d12bc0dfac4084692")
        with tempfile.TemporaryDirectory() as root:
            path = Path(root)
            helper["configure"](path, identity, "example")
            config = path / identity / "config.json"
            self.assertEqual(config.stat().st_mode & 0o777, 0o600)
            self.assertIn("example", config.read_text())
            with self.assertRaises(ValueError):
                helper["configure"](path, identity, None, "invalid token")
            self.assertIn("example", config.read_text())
            helper["configure"](path, identity, None, "x"*42)
            self.assertIn("registrytoken", config.read_text())
            self.assertNotIn("example", config.read_text())
            helper["configure"](path, identity, None)
            self.assertFalse(config.parent.exists())

    def test_invalid_frames(self):
        with patch.object(broker, "crypt") as crypt:
            for frame in [b"", b"x 01\n", b"S \n", b"S 0\n", b"U aa\n", b"U 00\nX", b"S 01", b"S " + b"ff"*129 + b"\n"]:
                with self.assertRaises(ValueError):
                    broker.exchange(frame, "a", b"a"*32)
            crypt.assert_not_called()


if __name__ == "__main__":
    unittest.main()
