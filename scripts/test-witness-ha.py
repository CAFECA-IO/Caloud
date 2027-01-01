# Info: (20270101 - Luphia) FR-OPS-50 Faults at the store, broker and real mTLS boundaries.
from concurrent.futures import ThreadPoolExecutor
import importlib.util
import io
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import tempfile
import threading
import unittest
from unittest.mock import Mock, patch

from signing_witness import Server, StoreError, denial
from witness_ha import Authority, site_writer
from witness_protocol import HEAD, INTENT, ZERO, Witness, fingerprint
from witness_store import Dynamo, REGIONS, check_table, key

SPEC = importlib.util.spec_from_file_location("broker", Path(__file__).with_name("tpm-broker.py"))
broker = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(broker)

CHAIN = 99432002
SITES = ["11"*32, "22"*32]
ENV = "seat01"
CLIENT = b"c"*32
EMPTY = HEAD.pack(0, ZERO)
EVIDENCE = "33"*32


class Store:
    def __init__(self):
        self.cursor = self.fault = self.race = None
        self.log = {}
        self.lock = threading.Lock()

    def empty(self):
        return self.cursor is None and not self.log

    def head(self):
        if self.fault == "quorum":
            raise OSError()
        return self.cursor

    def commit(self, previous, updated, sort, event):
        if sort in self.log:
            raise OSError()
        self.log[sort] = event
        if self.race:
            self.race.wait(timeout=5)
        with self.lock:
            if self.cursor != previous or self.fault == "before":
                raise OSError()
            self.cursor = updated
            if self.fault == "after":
                raise OSError()

    def events(self, first, last):
        for sort in sorted(self.log, reverse=True):
            if key(first, "") <= sort <= key(last, "~"):
                yield sort, self.log[sort]


def frame(head, operation=b"Q", data=b""):
    return os.urandom(32) + bytes([len(ENV)]) + ENV.encode() + head + operation + data


class Failover(unittest.TestCase):
    def site(self, index):
        site = Authority(self.store, "deployment", self.sites, self.sites[index])
        self.addCleanup(site.close)
        return site

    def prepare(self, sites, client):
        self.sites = sites
        self.store = Store()
        self.a, self.b = self.site(0), self.site(1)
        self.a.update("init", [])
        self.a.update("enroll", [ENV, client.hex(), CHAIN, 1, 0])
        self.scope = self.a.update("activate", [ENV, "aa"*32, "bb"*48, None])

    def setUp(self):
        self.prepare(SITES, CLIENT)

    def test_original_reconnect_and_retirement(self):
        h = self.a.exchange(CLIENT, frame(EMPTY, b"W", self.scope + ZERO + CLIENT))[32:]
        old = self.a.check()
        self.assertEqual(self.b.check(), old)
        with self.assertRaises(ValueError):
            self.b.ready(CLIENT)
        for bad in [["01"*32, EVIDENCE], [old["hash"], ZERO.hex()]]:
            with self.assertRaises(ValueError):
                self.b.update("promote", bad)
        self.b.update("promote", [old["hash"], EVIDENCE])
        for site in [self.a, self.site(0)]:
            with self.assertRaises(ValueError):
                site.exchange(CLIENT, frame(h))
        self.assertEqual(self.b.exchange(CLIENT, frame(h))[32:], h)
        with self.assertRaises(ValueError):
            self.b.exchange(CLIENT, frame(EMPTY))
        receipt = self.b.update("retire", [ENV, self.scope.hex()])
        with self.assertRaises(ValueError):
            self.b.exchange(CLIENT, frame(h))
        original = self.site(0)
        original.update("promote", [self.b.check()["hash"], EVIDENCE])
        self.assertEqual(original.check()["term"], 3)
        self.assertEqual(original.status(ENV)["retired"], receipt.hex())
        with self.assertRaises(ValueError):
            self.a.update("enroll", ["seat02", EVIDENCE, CHAIN, 2, 0])
        with self.assertRaises(ValueError):
            original.exchange(CLIENT, frame(h))

    def test_concurrent_writers_and_cross_site_fence(self):
        for promote in (False, True):
            other = self.site(int(promote))
            current = self.a.status(ENV)
            h = HEAD.pack(current["version"], bytes.fromhex(current["digest"]))
            def run(index):
                try:
                    if index and promote:
                        other.update("promote", [current["tip"]["hash"], EVIDENCE])
                    else:
                        value = b"ab"[index:index+1]*32
                        intent = INTENT.pack(self.scope, b"V", 1, h[7] + 1, value)
                        (other if index else self.a).exchange(CLIENT, frame(h, b"J", intent))
                    return True
                except OSError:
                    return False
            self.store.race = threading.Barrier(2)
            with ThreadPoolExecutor(2) as pool:
                self.assertEqual(sum(pool.map(run, (0, 1))), 1)
            self.store.race = None
            self.assertEqual(self.site(1).check()["sequence"], current["tip"]["sequence"] + 1)

    # Info: (20270102 - Luphia) FR-OPS-50 Independent projections racing on one writer host.
    def test_rotate_during_another_seats_write(self):
        self.a.update("enroll", ["seat02", EVIDENCE, CHAIN, 2, 0])
        other = self.site(0)
        entered, release, caught = threading.Event(), threading.Event(), threading.Event()
        commit, sync = self.store.commit, other.sync
        replacement = "44"*32
        def delay(*args):
            if not entered.is_set():
                entered.set()
                self.assertTrue(release.wait(4))
            return commit(*args)

        def catch_up():
            sync()
            caught.set()

        with tempfile.TemporaryDirectory() as base, ThreadPoolExecutor(2) as pool:
            path = Path(base) / "storage.json"
            path.write_text("{}")
            self.a.lock_path = other.lock_path = path
            self.store.commit = delay
            other.sync = catch_up
            first = pool.submit(self.a.exchange, CLIENT, frame(EMPTY, b"W", self.scope + ZERO + CLIENT))
            try:
                self.assertTrue(entered.wait(3))
                rotation = pool.submit(other.update, "rotate", ["seat02", EVIDENCE, replacement, SITES[0]])
                self.assertTrue(caught.wait(2))
                self.assertFalse(rotation.done())
            finally:
                release.set()
            self.assertEqual(first.result()[32:], HEAD.pack(1, CLIENT))
            self.assertEqual(rotation.result(), bytes.fromhex(replacement))
            self.assertEqual(len(self.store.log), 6)
            self.assertEqual(self.b.check(), self.a.check())
            self.assertEqual(self.b.status("seat02")["cert"], replacement)
            self.assertEqual(self.b.status(ENV)["version"], 1)

    def test_busy_local_lock_fails_without_any_commit(self):
        with tempfile.TemporaryDirectory() as base:
            path = Path(base) / "storage.json"
            path.write_text("{}")
            self.a.lock_path = path
            old = self.a.check()
            with site_writer(path), self.assertRaises(TimeoutError):
                self.a.update("retire", [ENV, self.scope.hex()])
            self.assertEqual(self.a.check(), old)
            self.assertEqual(len(self.store.log), old["sequence"])
            self.a.update("retire", [ENV, self.scope.hex()])
            self.assertEqual(self.b.check()["sequence"], old["sequence"] + 1)

    def test_ambiguous_outcomes_do_not_authorize_conflicts(self):
        intent = INTENT.pack(self.scope, b"V", 2, 3, CLIENT)
        for fault in ("before", "after"):
            self.store.fault = fault
            with self.assertRaises(OSError):
                self.a.exchange(CLIENT, frame(EMPTY, b"J", intent))
            self.store.fault = None
            self.assertEqual(self.site(1).status(ENV)["intents"], int(fault == "after"))
        with self.assertRaises(ValueError):
            self.a.exchange(CLIENT, frame(EMPTY))
        latest = HEAD.pack(1, ZERO)
        with self.assertRaises(ValueError):
            self.site(0).exchange(CLIENT, frame(latest, b"J", intent[:-1] + b"d"))
        self.assertEqual(self.a.status(ENV)["version"], 1)

    def test_lost_quorum_missing_head_corrupt_log_and_rollback(self):
        snapshot = self.store.cursor
        old = self.a.check()
        self.a.update("retire", [ENV, self.scope.hex()])
        self.store.fault = "quorum"
        for action in (self.a.check, lambda: self.b.update("promote", [old["hash"], EVIDENCE]),
                       lambda: self.a.exchange(CLIENT, frame(EMPTY))):
            with self.assertRaises(OSError):
                action()
        self.store.fault = None
        final = self.store.cursor
        self.store.cursor = snapshot
        with self.assertRaises(ValueError):
            self.a.exchange(CLIENT, frame(EMPTY))
        self.store.cursor = None
        with self.assertRaises(ValueError):
            self.site(0).update("init", [])
        with self.assertRaises(ValueError):
            self.b.check()
        self.store.cursor = final
        latest = max(self.store.log)
        value = self.store.log.pop(latest)
        with self.assertRaises(ValueError):
            self.b.check()
        self.store.log[latest] = value + " "
        with self.assertRaises(ValueError):
            self.b.check()
        self.store.log[latest] = value
        self.assertEqual(self.b.status(ENV), self.a.status(ENV))

    def test_permanent_revocation(self):
        fresh = b"n"*32
        self.a.update("rotate", [ENV, CLIENT.hex(), fresh.hex(), EVIDENCE])
        self.b.update("promote", [self.a.check()["hash"], EVIDENCE])
        with self.assertRaises(ValueError):
            self.b.exchange(CLIENT, frame(EMPTY))
        with self.assertRaises(sqlite3.IntegrityError):
            self.b.update("enroll", ["seat02", CLIENT.hex(), CHAIN, 2, 0])
        with self.assertRaises(sqlite3.IntegrityError):
            self.b.update("rotate", [ENV, fresh.hex(), CLIENT.hex(), EVIDENCE])
        self.b.ready(fresh)

    def test_mtls_selection_rotation_and_broker_crash(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        spare = root / "other"
        spare.mkdir()
        for name in ("server", "standby", "client", "fresh"):
            usage = "serverAuth" if name in ("server", "standby") else "clientAuth"
            subprocess.run(["openssl", "req", "-x509", "-newkey", "ec",
                            "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes",
                            "-keyout", str(root / (name + ".key")), "-days", "1",
                            "-subj", "/CN=" + name, "-addext", "subjectAltName=IP:127.0.0.1",
                            "-addext", "extendedKeyUsage=" + usage,
                            "-addext", "basicConstraints=critical,CA:FALSE",
                            "-out", str(root / (name + ".pem"))], check=True, capture_output=True)
        for suffix in (".pem", ".key"):
            shutil.copy(root / ("standby"+suffix), spare / ("server"+suffix))
        shutil.copy(root / "client.pem", root / "binding.pem")
        for directory in (root, spare):
            (directory / "clients.pem").write_bytes((root / "client.pem").read_bytes() +
                                                    (root / "fresh.pem").read_bytes())
        self.prepare([fingerprint(d / "server.pem").hex() for d in (root, spare)],
                     fingerprint(root / "client.pem"))
        for directory, site, name in [(root, self.a, "address"), (spare, self.b, "standby-address")]:
            server = Server(("127.0.0.1", 0), site, directory)
            self.addCleanup(server.server_close)
            threading.Thread(target=server.serve_forever, args=(0.02,), daemon=True).start()
            self.addCleanup(server.shutdown)
            (root / name).write_text(f"127.0.0.1:{server.server_port}")
        (root / "head").write_bytes(EMPTY)
        old = Witness(ENV, root)
        self.addCleanup(lambda: old.connection and old.connection.close())
        self.assertEqual(old.exchange(EMPTY, b"Q", b""), EMPTY)
        self.b.update("promote", [self.a.check()["hash"], EVIDENCE])
        with self.assertRaises(ValueError):
            old.exchange(EMPTY, b"W", self.scope + ZERO + CLIENT)
        self.assertEqual(self.b.status(ENV)["version"], 0)
        self.assertEqual(old.exchange(EMPTY, b"Q", b""), EMPTY)
        self.assertEqual(old.preferred, 1)
        self.b.update("rotate", [ENV, old.client.hex(), fingerprint(root / "fresh.pem").hex(),
                                 EVIDENCE])
        for suffix in (".pem", ".key"):
            shutil.copy(root / ("fresh"+suffix), root / ("client"+suffix))
        with self.assertRaises(ValueError):
            old.exchange(EMPTY, b"Q", b"")
        fresh = Witness(ENV, root)
        self.addCleanup(lambda: fresh.connection and fresh.connection.close())
        self.assertNotEqual(old.client, fresh.client)
        self.assertEqual(old.binding, fresh.binding)
        with patch.object(broker, "store_head", side_effect=OSError):
            with self.assertRaises(OSError):
                broker.witnessed(root, fresh, b"W", self.scope + ZERO + CLIENT)
        with self.assertRaises(ValueError):
            broker.witnessed(root, fresh, b"Q", b"")
        self.assertEqual(self.site(1).status(ENV)["version"], 1)
        audit = self.site(0).audit(ENV, 1)
        self.assertFalse(self.b.audit(ENV, 2)["confirmed"])
        self.assertEqual(audit["op"], "W")
        with self.assertRaises(ValueError):
            broker.recover_checkpoint(root, fresh, audit["id"])
        with self.assertRaises(ValueError):
            self.b.update("approve-checkpoint", [ENV, audit["id"], CLIENT.hex(), EVIDENCE, EVIDENCE])
        self.b.update("approve-checkpoint", [ENV, audit["id"], CLIENT.hex(), EVIDENCE, "44"*32])
        with self.assertRaises(ValueError):
            broker.recover_checkpoint(root, fresh, EVIDENCE)
        broker.recover_checkpoint(root, fresh, audit["id"])
        self.assertEqual((root / "head").read_bytes(), HEAD.pack(1, CLIENT))
        self.assertFalse((root / "pending").exists())
        broker.witnessed(root, fresh, b"J", INTENT.pack(self.scope, b"V", 1, 2, CLIENT))
        with self.assertRaises(ValueError):
            self.b.receipt(fresh.client, os.urandom(32) + bytes.fromhex(audit["id"]))
        with self.assertRaises(ValueError):
            self.b.update("approve-checkpoint", [ENV, self.b.audit(ENV, 2)["id"],
                                                 CLIENT.hex(), EVIDENCE, "44"*32])


class StorageTests(unittest.TestCase):
    def test_only_transient_strong_reads_can_retry_once(self):
        d = Dynamo.__new__(Dynamo)
        d.arn = "test"
        d.client = Mock()
        d.errors = (OSError,)
        d.disconnects = (ConnectionResetError,)
        transient = OSError("do not log")
        transient.response = {"Error": {"Code": "InternalServerError"}}
        denied = OSError("do not log")
        denied.response = {"Error": {"Code": "AccessDeniedException"}}
        with patch("sys.stderr", new_callable=io.StringIO) as output:
            for method, strong, error, duration, retry in [
                ("get_item", True, transient, 0.10, True),
                ("query", True, ConnectionResetError(), 0.01, True),
                ("get_item", True, denied, 0.05, False),
                ("get_item", True, transient, 0.25, False),
                ("get_item", False, transient, 0.10, False),
                ("put_item", False, transient, 0.01, False),
                ("put_item", True, ConnectionResetError(), 0.01, False),
            ]:
                call = getattr(d.client, method)
                call.reset_mock()
                call.side_effect = [error, {"success": True}]
                with patch("witness_store.time.monotonic", side_effect=[0, duration]):
                    if retry:
                        self.assertTrue(d.request(method, ConsistentRead=strong)["success"])
                        self.assertEqual(call.call_args_list[0], call.call_args_list[1])
                    else:
                        with self.assertRaises(StoreError):
                            d.request(method, ConsistentRead=strong)
                self.assertEqual(call.call_count, 2 if retry else 1)
            d.client.query.reset_mock()
            d.client.query.side_effect = transient
            with self.assertRaises(StoreError):
                d.request("query", ConsistentRead=True)
            self.assertEqual(d.client.query.call_count, 2)
        self.assertNotIn("do not log", output.getvalue())
        self.assertEqual(denial(StoreError()), "store")
        self.assertEqual(denial(OSError()), "local")
        self.assertEqual(denial(ValueError()), "policy")

    def test_table_identity_and_topology(self):
        region = "ap-northeast-1"
        good = dict(TableArn="arn", TableId="fixed", MultiRegionConsistency="STRONG",
                    TableStatus="ACTIVE", Replicas=[dict(RegionName=r, ReplicaStatus="ACTIVE")
                                                    for r in REGIONS if r != region],
                    KeySchema=[dict(AttributeName="pk", KeyType="HASH"),
                               dict(AttributeName="sk", KeyType="RANGE")],
                    AttributeDefinitions=[dict(AttributeName=s, AttributeType="S") for s in ("pk", "sk")])
        check_table(good, "arn", "fixed", region)
        for change in [dict(TableId="new"), dict(TableArn="other"), dict(Replicas=[]),
                       dict(MultiRegionConsistency="EVENTUAL"), dict(TableStatus="UPDATING")]:
            with self.assertRaises(ValueError):
                check_table({**good, **change}, "arn", "fixed", region)

    def test_strong_pagination_and_conditional_publish(self):
        d = Dynamo.__new__(Dynamo)
        d.partition = {"S": "test"}
        with patch.object(d, "request") as call:
            row = {"sk": {"S": "value"}, "payload": {"S": "event"}}
            call.side_effect = [{}, {"Items": [], "LastEvaluatedKey": {"k": "p"}},
                                {"Items": [row]}, {}, {}]
            self.assertIsNone(d.head())
            self.assertEqual(list(d.events(1, 10)), [("value", "event")])
            d.commit("old", "new", "k", "v")
            requests = [c.kwargs for c in call.call_args_list]
            self.assertTrue(all(r["ConsistentRead"] for r in requests[:3]))
            self.assertEqual(requests[2]["ExclusiveStartKey"], {"k": "p"})
            self.assertEqual(requests[3]["ConditionExpression"], "attribute_not_exists(pk)")
            self.assertEqual(requests[4]["ExpressionAttributeValues"][":old"]["S"], "old")


if __name__ == "__main__":
    unittest.main()
