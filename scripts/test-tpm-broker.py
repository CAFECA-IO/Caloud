# Info: (20261228 - Luphia) FR-OPS-41. No TPM or sensitive test fixture required.
import importlib.util
from pathlib import Path
import unittest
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

    def test_invalid_frames(self):
        with patch.object(broker, "crypt") as crypt:
            for frame in [b"", b"x 01\n", b"S \n", b"S 0\n", b"U aa\n", b"U 00\nX", b"S 01", b"S " + b"ff"*129 + b"\n"]:
                with self.assertRaises(ValueError):
                    broker.exchange(frame, "a", b"a"*32)
            crypt.assert_not_called()


if __name__ == "__main__":
    unittest.main()
