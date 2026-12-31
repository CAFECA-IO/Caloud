# Info: (20261229 - Luphia) FR-OPS-46 雙閘道選路與分歧拒絕。
import time
import tempfile
from pathlib import Path
import unittest
from unittest.mock import patch
import select_gateway as gw


class Gateways(unittest.TestCase):
    def setUp(self):
        self.pin = dict(chainId=99432002, genesisHash="0x" + "1"*64)
        self.urls = ["https://a.example", "https://b.example"]
        self.state = dict(hash="0x" + "2"*64, stateRoot="0x" + "3"*64, number="0xb")
        self.a = dict(ready=True, live=True, role="gw-a", time=time.time(), height=11,
                      chainId=99432002, genesis=self.pin["genesisHash"],
                      blockHash=self.state["hash"], stateRoot=self.state["stateRoot"])
        self.b = dict(self.a, role="gw-b", height=12)

    def choose(self, *answers):
        with patch.object(gw, "request", side_effect=answers):
            return gw.select(self.urls, self.pin)

    def test_incident_is_not_an_outage(self):
        with patch.object(gw.http.client, "HTTPSConnection") as client:
            response = client.return_value.getresponse.return_value
            response.status = 503
            response.headers.get_content_type.return_value = "application/json"
            response.read.return_value = b'{"status":"finality_conflict"}'
            with self.assertRaises(ValueError):
                gw.request("a.example")
            response.read.return_value = b'{"status":"waiting_genesis"}'
            with self.assertRaises(OSError):
                gw.request("a.example")

    def test_common_height(self):
        self.assertEqual(self.choose(self.a, self.b, self.state, self.state), self.urls[1])

    def test_failover(self):
        self.assertEqual(self.choose(self.a, OSError(), self.state), self.urls[0])
        self.assertEqual(self.choose(OSError(), dict(self.b, height=11), self.state), self.urls[1])

    def test_rpc_failure_during_handover(self):
        self.assertEqual(self.choose(self.a, self.b, self.state, OSError()), self.urls[0])

    def test_watch_rejects_rollback_and_recovers(self):
        b = dict(self.b, height=11)
        with patch.object(gw.time, "sleep"), patch.object(gw, "request", side_effect=[
            self.a, OSError(), self.state,
            OSError(), dict(b, height=10),
            OSError(), b, dict(self.state, hash="0x"+"4"*64),
            OSError(), b, self.state,
        ]):
            stream = gw.watch(self.urls, self.pin, 2)
            self.assertEqual([next(stream) for _ in range(4)], [self.urls[0], None, None, self.urls[1]])

    # Info: (20261231 - Luphia) FR-OPS-48
    def test_hold_healthy_secondary_after_primary_recovers(self):
        b = dict(self.b, height=11)
        with patch.object(gw.time, "sleep"), patch.object(gw, "request", side_effect=[
            OSError(), b, self.state,
            self.a, b, self.state, self.state,
            self.a, OSError(), self.state,
        ]):
            stream = gw.watch(self.urls, self.pin, 1)
            self.assertEqual([next(stream) for _ in range(3)], [self.urls[1], self.urls[1], self.urls[0]])

    # Info: (20261231 - Luphia) FR-OPS-48
    def test_checkpoint_survives_monitor_restart(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "checkpoint"
            with patch.object(gw, "request", side_effect=[self.a, OSError(), self.state]):
                self.assertEqual(next(gw.watch(self.urls, self.pin, 1, path)), self.urls[0])
            with patch.object(gw, "request", side_effect=[OSError(), dict(self.b, height=10)]):
                self.assertIsNone(next(gw.watch(self.urls, self.pin, 1, path)))
            with self.assertRaises(ValueError):
                gw.restore(path, self.urls, dict(self.pin, chainId=1))
            path.write_text("broken")
            with self.assertRaises(ValueError):
                next(gw.watch(self.urls, self.pin, 1, path))

    def test_reject_conflicts(self):
        for args in [(self.a, dict(self.b, chainId=1)), (self.a, dict(self.b, role="gw-a")),
                     (self.a, self.b, self.state, dict(self.state, stateRoot="0x" + "4"*64)),
                     (dict(self.a, time=0), OSError()), (OSError(), OSError())]:
            with self.assertRaises(ValueError):
                self.choose(*args)


if __name__ == "__main__":
    unittest.main()
