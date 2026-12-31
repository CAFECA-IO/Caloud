# Info: (20261231 - Luphia) FR-OPS-49 Exercise the actual broker, receipt checks and durable store.
import concurrent.futures
from hashlib import sha256
from http.client import HTTPSConnection
import importlib.util
import os
from pathlib import Path
import ssl
import sqlite3
import subprocess
import sys
import tempfile
import threading
import unittest
from unittest.mock import patch

from signing_witness import Registry, Server
from witness_protocol import ENDPOINT, HEAD, INTENT, ROTATION, ZERO, Witness, fingerprint, identity

spec = importlib.util.spec_from_file_location("broker", Path(__file__).with_name("tpm-broker.py"))
broker = importlib.util.module_from_spec(spec)
spec.loader.exec_module(broker)
CHAIN = 99432002
GENESIS = b"g" * 32
EMPTY = HEAD.pack(0, ZERO)
DENIED = (ValueError, sqlite3.Error)


def frame(env, head, op, data):
    return os.urandom(32) + bytes([len(env)]) + env.encode() + head + op + data


class WitnessTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.db = self.root / "witness.db"
        self.registry = Registry(self.db)
        self.registry.initialize()
        self.env, self.client = "seat01", b"x" * 32
        self.registry.enroll(self.env, self.client, CHAIN, 1, 0)
        self.scope = self.registry.activate(self.env, GENESIS, b"a" * 48)

    def call(self, op, data, head=EMPTY):
        body = frame(self.env, head, op, data)
        receipt = self.registry.exchange(self.client, body)
        self.assertEqual(receipt[:32], sha256(body).digest())
        return receipt[32:]

    def test_stable_identity_vector(self):
        self.assertEqual(self.scope.hex(), "2d1ca7af5e61b5726aad36d4d169acd482ca0af7476f0bb096e1fc2ad497755a")
        for args in [(1, GENESIS, 1, 0), (CHAIN, b"b"*32, 1, 0),
                     (CHAIN, GENESIS, 2, 0), (CHAIN, GENESIS, 1, 1)]:
            self.assertNotEqual(self.scope, identity(*args, b"a"*48))

    def test_no_reset_rebinding_or_implicit_enrollment(self):
        with self.assertRaises(FileExistsError):
            self.registry.initialize()
        for env, cert, seat, gen in [("seat02", self.client, 2, 0), ("seat02", b"z"*32, 1, 0),
                                     ("seat02", b"z"*32, 1, 1), (self.env, b"z"*32, 2, 0)]:
            with self.assertRaises(DENIED):
                self.registry.enroll(env, cert, CHAIN, seat, gen)
        self.registry.enroll("seat02", b"z"*32, CHAIN, 2, 0)
        for genesis, pk in [(b"b"*32, b"b"*48), (GENESIS, b"a"*48)]:
            with self.assertRaises(DENIED):
                self.registry.activate("seat02", genesis, pk)
        for env, cert in [(self.env, b"z"*32), ("seat02", self.client), ("seat03", self.client)]:
            with self.assertRaises(ValueError):
                self.registry.exchange(cert, frame(env, EMPTY, b"Q", b""))
        with self.assertRaises(ValueError):
            self.registry.exchange(b"z"*32, frame("seat02", EMPTY, b"W", self.scope + ZERO*2))
        self.db.unlink()
        with self.assertRaises(ValueError):
            self.call(b"Q", b"")
        self.assertFalse(self.db.exists())

    def test_both_disks_restored_even_to_a_repeated_digest_are_rejected(self):
        a, b = b"a"*32, b"b"*32
        first = self.call(b"W", self.scope + ZERO + a)
        second = self.call(b"W", self.scope + a + b, first)
        last = self.call(b"W", self.scope + b + a, second)
        self.registry = Registry(self.db)
        for stale in (EMPTY, first, second):
            with self.assertRaises(ValueError):
                self.call(b"Q", b"", stale)
        self.assertEqual(self.call(b"W", self.scope + a + a, last), last)
        for op, msg in [(b"W", self.scope + a + ZERO), (b"W", self.scope + b + a),
                        (b"W", ZERO + a + b), (b"H", a + b), (b"R", b""), (b"J", b""),
                        (b"W", b"x"*256), (b"Q", b"x")]:
            with self.assertRaises(ValueError):
                self.call(op, msg, last)
        self.assertEqual(HEAD.unpack(last), (3, a))

    def test_racing_signers_only_one_wins(self):
        def issue(byte):
            try:
                self.call(b"J", INTENT.pack(self.scope, b"V", 2, 3, bytes([byte])*32))
                return True
            except ValueError:
                return False
        with concurrent.futures.ThreadPoolExecutor(8) as pool:
            self.assertEqual(sum(pool.map(issue, range(1, 9))), 1)
        self.assertEqual(self.registry.status(self.env)["version"], 1)

    # Info: (20261231 - Luphia) FR-OPS-49 Recover the committed log after an abrupt process exit.
    def test_committed_vote_survives_exit_before_wal_checkpoint(self):
        vote = INTENT.pack(self.scope, b"V", 0, 1, b"a"*32)
        body = frame(self.env, EMPTY, b"J", vote)
        writer = """
import os, sqlite3, sys
from signing_witness import Registry
path = sys.argv[1]
reader = sqlite3.connect(path)
snapshot = reader.execute("SELECT * FROM seats")
receipt = Registry(path).exchange(bytes.fromhex(sys.argv[2]), sys.stdin.buffer.read())
os.write(1, receipt)
os._exit(0)
"""
        result = subprocess.run([sys.executable, "-B", "-c", writer, str(self.db), self.client.hex()],
                                cwd=Path(__file__).resolve().parent, input=body, check=True,
                                stdout=subprocess.PIPE, timeout=10)
        self.assertGreater(Path(str(self.db) + "-wal").stat().st_size, 0)
        head = HEAD.pack(1, ZERO)
        self.assertEqual(result.stdout, sha256(body).digest() + head)
        self.registry = Registry(self.db)
        with self.assertRaises(ValueError):
            self.call(b"Q", b"", EMPTY)
        with self.assertRaises(ValueError):
            self.call(b"J", INTENT.pack(self.scope, b"V", 0, 1, b"b"*32), head)
        self.assertEqual(self.call(b"Q", b"", head), head)
        self.assertEqual(self.registry.status(self.env)["intents"], 1)

    def test_intent_conflict_timeout_and_epoch_regression(self):
        def msg(kind, epoch, number, byte=b"a"):
            return INTENT.pack(self.scope, kind, epoch, number, byte*32)
        head = EMPTY
        for kind in (b"P", b"V", b"V", b"T", b"B"):
            head = self.call(b"J", msg(kind, 0, 1), head)
        for kind in (b"P", b"V", b"T", b"B", b"X"):
            with self.assertRaises(ValueError):
                self.call(b"J", msg(kind, 0, 1, b"z"), head)
        head = self.call(b"J", msg(b"T", 0, 4), head)
        for kind in (b"P", b"V"):
            with self.assertRaises(ValueError):
                self.call(b"J", msg(kind, 0, 4), head)
        with self.assertRaises(ValueError):
            self.call(b"J", msg(b"V", 0, 2), head)
        head = self.call(b"J", msg(b"V", 1, 1), head)
        with self.assertRaises(ValueError):
            self.call(b"J", msg(b"V", 0, 5), head)
        self.assertEqual(self.registry.status(self.env)["intents"], 6)

    def test_permanent_loss_and_three_independent_survivors(self):
        with self.assertRaises(ValueError):
            self.registry.retire(self.env, ZERO)
        receipt = self.registry.retire(self.env, self.scope)
        self.assertEqual(receipt, Registry(self.db).retire(self.env, self.scope))
        self.registry.enroll("new001", b"y"*32, CHAIN, 1, 1)
        pk, proposal = b"n"*48, b"p"*32
        for i in range(2, 5):
            with self.assertRaises(ValueError):
                self.registry.activate("new001", GENESIS, pk, proposal)
            env, cert = f"seat0{i}", bytes([i])*32
            self.registry.enroll(env, cert, CHAIN, i, 0)
            scope = self.registry.activate(env, GENESIS, bytes([i])*48)
            def approve(head, proof, digest):
                data = ROTATION.pack(scope, 0, 1, proof, pk, digest)
                return self.registry.exchange(cert, frame(env, head, b"R", data))[32:]
            with self.assertRaises(ValueError):
                approve(EMPTY, ZERO, proposal)
            after = approve(EMPTY, receipt, proposal)
            with self.assertRaises(ValueError):
                approve(after, receipt, b"h"*32)
            with self.assertRaises(ValueError):
                self.registry.exchange(cert, frame(env, after, b"J",
                                       INTENT.pack(scope, b"V", 1, 1, proposal)))
        with self.assertRaises(ValueError):
            self.registry.activate("new001", GENESIS, b"z"*48, proposal)
        with self.assertRaises(ValueError):
            self.registry.activate("new001", GENESIS, pk, ZERO)
        new = self.registry.activate("new001", GENESIS, pk, proposal)
        self.assertNotEqual(self.scope, new)
        def replacement(epoch):
            return self.registry.exchange(b"y"*32, frame("new001", EMPTY, b"J",
                                          INTENT.pack(new, b"V", epoch, 1, proposal)))
        with self.assertRaises(ValueError):
            replacement(0)
        self.assertEqual(replacement(1)[32:], HEAD.pack(1, ZERO))
        self.registry.exchange(cert, frame(env, after, b"J", INTENT.pack(scope, b"V", 1, 1, proposal)))
        for op, data in [(b"Q", b""), (b"W", self.scope + ZERO*2),
                         (b"J", INTENT.pack(self.scope, b"V", 1, 1, proposal))]:
            with self.assertRaises(ValueError):
                self.call(op, data)


class TransportTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = self.root = Path(temp.name)
        for name, usage in [("server", "serverAuth"), ("client", "clientAuth")]:
            subprocess.run(["openssl", "req", "-x509", "-newkey", "ec",
                            "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes",
                            "-keyout", str(root / (name + ".key")), "-days", "1",
                            "-subj", "/CN=" + name, "-addext", "subjectAltName=IP:127.0.0.1",
                            "-addext", "extendedKeyUsage=" + usage,
                            "-addext", "basicConstraints=critical,CA:FALSE",
                            "-out", str(root / (name + ".pem"))], check=True, capture_output=True)
        (root / "clients.pem").write_bytes((root / "client.pem").read_bytes())
        registry = self.registry = Registry(root / "db")
        registry.initialize()
        registry.enroll("seat01", fingerprint(root / "client.pem"), CHAIN, 1, 0)
        self.scope = registry.activate("seat01", GENESIS, b"a"*48)
        server = Server(("127.0.0.1", 0), registry, root)
        self.addCleanup(server.server_close)
        thread = threading.Thread(target=server.serve_forever, args=(0.02,), daemon=True)
        thread.start()
        self.addCleanup(server.shutdown)
        (root / "address").write_text(f"127.0.0.1:{server.server_port}")
        (root / "head").write_bytes(EMPTY)
        self.witness = Witness("seat01", root)
        self.addCleanup(self.disconnect)

    def disconnect(self):
        if self.witness.connection is not None:
            self.witness.connection.close()

    def request(self, op, body):
        line = op + b" " + body.hex().encode() + b"\n"
        return broker.request(line, "seat01", b"x"*64, self.root, self.witness)

    def test_joint_rollback_and_retired_host_cannot_open_or_sign(self):
        with patch.object(broker, "crypt", return_value=b"sealed"):
            blob = self.request(b"S", b"secret")
            with self.assertRaises(ValueError):
                broker.request(b"U " + blob.hex().encode() + b"\n", "seat01",
                               b"x"*64, self.root, None)
        self.assertEqual(self.request(b"L", GENESIS), GENESIS)
        self.request(b"W", self.scope + ZERO + GENESIS)
        intent = INTENT.pack(self.scope, b"V", 1, 1, GENESIS)
        self.assertEqual(self.request(b"J", intent), GENESIS)
        current = (self.root / "head").read_bytes()
        (self.root / "head").write_bytes(EMPTY)
        for op, payload in [(b"W", self.scope + ZERO + b"b"*32), (b"J", intent),
                            (b"H", ZERO + GENESIS), (b"U", blob), (b"L", ZERO)]:
            with self.assertRaises(ValueError):
                self.request(op, payload)
        (self.root / "head").write_bytes(current)
        self.registry.retire("seat01", self.scope)
        with patch.object(broker, "crypt") as crypt:
            for op, payload in [(b"S", b"secret"), (b"U", blob), (b"J", intent)]:
                with self.assertRaises(ValueError):
                    self.request(op, payload)
            crypt.assert_not_called()

    def test_commit_with_lost_acknowledgement_requires_intervention(self):
        with patch.object(broker, "store_head", side_effect=OSError("disk full")):
            with self.assertRaises(OSError):
                self.request(b"W", self.scope + ZERO + GENESIS)
        self.assertEqual((self.root / "head").read_bytes(), EMPTY)
        self.assertEqual(self.registry.status("seat01")["version"], 1)
        with self.assertRaises(ValueError):
            self.request(b"W", self.scope + ZERO + b"b"*32)

    def test_wrong_pin_wrong_receipt_and_offline_are_not_confirmations(self):
        self.witness.pin = ZERO
        with self.assertRaises(ValueError):
            self.request(b"L", ZERO)
        self.witness.pin = fingerprint(self.root / "server.pem")
        with patch.object(self.registry, "exchange", return_value=ZERO + EMPTY):
            with self.assertRaises(ValueError):
                self.request(b"L", ZERO)
        with patch("witness_protocol.HTTPSConnection.connect", side_effect=OSError("offline")):
            with self.assertRaises(ValueError):
                self.request(b"J", INTENT.pack(self.scope, b"P", 1, 1, GENESIS))
        self.assertEqual(self.registry.status("seat01")["version"], 0)

    # Info: (20261231 - Luphia) FR-OPS-49 Authentication and framing precede mutation.
    def test_mtls_and_http_framing_guard_the_checkpoint(self):
        body = frame("seat01", EMPTY, b"W", self.scope + ZERO + GENESIS)
        def connect(context):
            conn = HTTPSConnection(self.witness.host, self.witness.port,
                                   context=context, timeout=2)
            self.addCleanup(conn.close)
            return conn
        anonymous = connect(ssl.create_default_context(cafile=str(self.root / "server.pem")))
        with self.assertRaises(OSError):
            anonymous.request("POST", ENDPOINT, body)
            anonymous.getresponse()
        for path, headers in [
            ("/admin", []),
            (ENDPOINT, [("Content-Length", str(len(body)))]),
            (ENDPOINT, [("Transfer-Encoding", "chunked")]),
        ]:
            conn = connect(self.witness.context)
            conn.putrequest("POST", path)
            conn.putheader("Content-Length", str(len(body)))
            for name, value in headers:
                conn.putheader(name, value)
            # Info: (20261231 - Luphia) FR-OPS-49 Unread bytes can reset an early 403 on Linux.
            conn.endheaders()
            with conn.getresponse() as response:
                self.assertEqual(response.status, 403)
        conn = connect(self.witness.context)
        conn.request("POST", ENDPOINT, frame("seat01", EMPTY, b"W", ZERO + ZERO + GENESIS))
        with conn.getresponse() as response:
            self.assertEqual(response.status, 403)
        self.assertEqual(self.registry.status("seat01")["version"], 0)
        self.assertEqual(self.request(b"W", self.scope + ZERO + GENESIS), GENESIS)


if __name__ == "__main__":
    unittest.main()
