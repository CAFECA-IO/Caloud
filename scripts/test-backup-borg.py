#!/usr/bin/env python3
# Info: (20270101 - Luphia) FR-ENV-06 Synthetic inputs only. Real MDBX replay is a separate Docker test.
import base64
import hashlib
import hmac
import io
import json
import tempfile
import types
import unittest
from contextlib import contextmanager
from pathlib import Path
from unittest.mock import patch

TRANSFER = Path(__file__).resolve().parents[1] / "crates/caloud-runner/src/transfer"
S = types.ModuleType("test_snapshot")
for name in ("borg.py", "snapshot.py"):
    exec(compile((TRANSFER/name).read_bytes(), name, "exec"), vars(S))


def h(n):
    return "0x" + ("%064x" % n)


def small_rlp(items):
    def wrap(tag, data):
        n = len(data)
        return (bytes([tag+n]) if n < 56 else bytes([tag+56,n])) + data

    def encode(v):
        if isinstance(v, list):
            return small_rlp(v)
        return v if len(v) == 1 and v[0] < 128 else wrap(128, v)
    return wrap(192, b"".join(encode(v) for v in items))


class Checkpoint(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        S.WORK = scratch.name
        self.root = Path(scratch.name) / "source"
        self.keys = ["boot", "control", "data", "funding", "producer", "reader", "seats"]
        for name in self.keys:
            (self.root/name).mkdir(parents=True)
        self.plan = {name:name for name in self.keys}
        data = self.root/"data"
        control = self.root/"control"
        self.txids = [h(200+i) for i in range(31)]
        self.addresses = ["0x%040x" % i for i in range(100,124)]
        station = {"volume":"data","v":2,"environment":"production"}
        self.site = {"activation":{"directory":{"supply":"sealed-v1","installed":True},
            "claimed":{"serial":"example"}, "owner":{"factory":self.addresses[22]},
            "contracts":{"current":{"confirmed":True,
                "deployment":{"chainId":120, "genesisHash":h(1),**dict(enumerate(self.addresses[:22]))},
                "manifest":{"body":{"code":dict.fromkeys(range(22)), "roles":{"deployer":self.addresses[-1]},
                               "receipts":{"hashes":self.txids[:29],"first":2,"last":30}}}}}}, "federation":{"test":True}}
        seed = b"s"*32
        (control/".cafeca-seed").write_bytes(seed)
        (control/".cafeca-pilot-supply").write_bytes(b"sealed-test")
        (data/".cafeca-station").write_bytes(b"m"*32)
        (data/".cafeca-initialized").write_bytes(b"i"*64)
        anchor = S.digest(S.compact(["station",station,S.digest(b"i"*64),S.digest(b"m"*32),S.digest(seed)]))
        raw = S.compact(self.site)
        (data/"store.json").write_bytes(raw)
        value = dict(anchor=anchor, serial="example", claimed=True, head=S.digest(raw))
        self.record = control/".cafeca-control"
        self.record.write_bytes(S.compact(dict(value=value,mac=hmac.digest(seed,S.compact(value),"sha256").hex())))
        audit = {"prev":"0"*64, "seq":1}
        audit["hash"] = S.digest(audit["prev"].encode()+S.compact(audit))
        (data/"audit").mkdir()
        (data/"audit/audit.jsonl").write_bytes(S.line(audit))
        (self.root/"funding"/(self.txids[-1][2:]+".confirmed")).write_bytes(S.compact({"hash":self.txids[-1]}))
        genesis = S.compact({"config":{"chainId":120},"devValidators":[{"blsPubkey":h(n)} for n in range(4)]})
        (self.root/"boot/genesis.json").write_bytes(genesis)
        boot = {"genesisFile":S.digest(genesis),"chain":120,"peer":"12D3KooW"+"b"*44}
        (self.root/"boot/chain.json").write_bytes(S.compact(boot))
        for n in range(4):
            (self.root/"seats"/f"seat-{n+1}.json").write_bytes(S.compact({"version":4,"crypto":True,"pubkey":h(n)[2:]}))
        for role in ("seats","reader"):
            (self.root/role/"transport.sealed").write_bytes(b"test"*20)
        for role in ("producer","reader"):
            folder = self.root/role
            (folder/"witness.json").write_bytes(S.compact(dict(boot,zero=h(1))))
            (folder/"chain/consensus").mkdir(parents=True)
            (folder/"chain/consensus/consensus-state.json").write_bytes(S.compact({"committed":{"hash":h(3),"height":42}}))
            (folder/"chain/mdbx.dat").write_bytes(b"t"*(3*65536))
            (folder/"chain/mdbx.lck").write_bytes(b"volatile-lock")
        self.policy = self.plan["policy"] = dict(chain=120, genesis=h(1), height=40, block=h(2), genesis_file=S.digest(genesis),
            station=base64.urlsafe_b64encode(S.compact(station)).decode().strip("="),
            supply=S.digest(b"sealed-test"),audit_count=1,audit_hash=audit["hash"],contracts={v:S.digest(b"runtime") for v in self.addresses},
            reward_tx=self.txids[-1],factory_tx=self.txids[-2])
        self.time = int(S.time.time())
        self.bad = None
        self.visits = []
        fixture = patch.object(S, "database", self.db)
        fixture.start()
        self.addCleanup(fixture.stop)

    @contextmanager
    def db(self, lib, path):
        self.assertFalse(Path(path).is_relative_to(self.root))
        self.visits.append(path)
        def get(table,key,*_):
            if table==b"meta":
                return S.number(42) if key==b"head" else b""
            if table==b"headers":
                stamp = self.time - (301 if self.bad=="stale" else 0)
                items = [b""]*15
                items[8], items[11] = key, S.number(stamp)
                if self.bad=="mixed" and Path(path).parts[-3]=="reader":
                    items[2] = b"x"
                return small_rlp(items)
            if table==b"hash_num":
                return S.number({1:0,2:40,3:42}.get(int.from_bytes(key,"big"),50))
            if table==b"accounts":
                return b"0"*104
            if table==b"codes":
                return b"runtime"
            if table==b"tx_index":
                i = int.from_bytes(key,"big") - 200
                if self.bad == "duplicate" and i == 4:
                    i = 3
                return S.number(1 if i == 30 else i+2)+bytes(4)
            if table==b"senders":
                return S.hex_bytes(self.addresses[-1],20)
            if table==b"receipts":
                return small_rlp([b"\x02" + small_rlp([b"" if self.bad=="reverted" else b"\x01",b"",b"",[]])])
            if table==b"bodies":
                i = S.uint(key)
                nonce = 2 if self.bad=="nonce" else max(0,i-2)
                chain = 119 if self.bad=="wrong-chain" else 120
                to, call = b"", b"init"
                if i == 1:
                    to = bytes.fromhex("b017000000000000000000000000000000000003")
                    call = bytes.fromhex("04951891") + (2 if self.bad=="seat" else 1).to_bytes(32,"big")
                fields = [bytes([chain]),S.number(nonce).lstrip(b"\0"),b"",b"",b"",to,b"",call,[],b"",b"",b""]
                return small_rlp([b"\x02"+small_rlp(fields)])
            raise AssertionError(table)
        yield get

    def snapshot(self):
        self.out = io.BytesIO()
        with patch.object(S.time,"sleep",lambda _:None):
            S.live_snapshot(str(self.root),self.keys,"0"*64,self.out,self.plan,None)
        return self.out.getvalue()

    def verify(self, blob, plan=True):
        with tempfile.TemporaryDirectory(dir=S.WORK) as target:
            S.restore(io.BytesIO(blob),target,self.keys,self.plan if plan else None,None)

    def test_recheck_every_time(self):
        blob = self.snapshot()
        self.assertNotIn(b"volatile-lock",blob)
        hdr = json.loads(blob.split(b"\n")[0])
        self.assertEqual(hdr[0],"caloud-backup-v2")
        self.assertEqual(hdr[7]["height"],42)
        with patch.object(S.time,"time",return_value=self.time+8*86400):
            self.verify(blob)
            self.verify(blob)
        self.assertEqual(len(self.visits),6)
        with self.assertRaises(ValueError):
            self.verify(blob,False)
        with self.assertRaises(S.CheckpointError):
            S.snapshot(self.root,self.keys,"0"*64,io.BytesIO())
        self.bad="mixed"
        with self.assertRaises(S.CheckpointError):
            self.verify(blob)
        self.bad=None
        hdr[7]["height"]=44
        with self.assertRaises(S.CheckpointError):
            self.verify(S.line(hdr)+blob.split(b"\n",1)[1])

    def test_reject_without_any_output(self):
        for fault in ("mixed","stale","reverted","duplicate","nonce","wrong-chain","seat"):
            self.bad=fault
            with self.assertRaises((S.Changed,S.CheckpointError)):
                self.snapshot()
            self.assertEqual(self.out.getvalue(), b"")
        self.bad=None
        for k,bad in [("genesis",h(4)),("block",h(4)),("audit_count",2),("audit_hash","0"*64),("supply","1"*64)]:
            with patch.dict(self.policy,{k:bad}), self.assertRaises(S.CheckpointError):
                self.snapshot()
            self.assertEqual(self.out.getvalue(), b"")
        x=S.parse(self.record.read_bytes())
        x["mac"]="0"*64
        self.record.write_bytes(S.compact(x))
        with self.assertRaises(S.CheckpointError):
            self.snapshot()
        self.assertFalse(self.out.getvalue())

    def test_writer_retries_whole_set(self):
        observe=S.observe
        runs=[]
        def change(*args):
            observe(*args)
            if not runs:
                with (self.root/"producer/chain/mdbx.dat").open("r+b") as f:
                    f.write(b"new")
            runs.append(1)
        with patch.object(S,"observe",change):
            self.verify(self.snapshot())
        self.assertGreaterEqual(len(runs),3)
        self.assertEqual(len(self.visits),4)

    # Info: (20270102 - Luphia) FR-ENV-06 Guard both sides of the live cut and reject implicit capacity raises.
    def test_cold_volumes_straddle_live_cut(self):
        self.policy["capacity_gib"] = 6
        for v in ("data-old", "another"):
            self.keys.append(v)
            (self.root/v).mkdir()
        self.keys.sort()
        path = self.root/"data-old"/"state"
        path.write_bytes(b"before")
        self.verify(self.snapshot())
        observe = S.observe
        for mode in ("content", "add", "delete"):
            changed = []
            path.write_bytes(b"before")
            def change(*args):
                observe(*args)
                if "producer" in args[2] and not changed:
                    if mode == "content":
                        path.write_bytes(b"after!")
                    elif mode == "add":
                        (path.parent/"new").touch()
                    else:
                        path.unlink()
                    changed.append(mode)
            with patch.object(S, "observe", change), self.assertRaises(S.Changed):
                self.snapshot()
            self.assertEqual(changed, [mode])
            self.assertFalse(self.out.getvalue())
            self.assertEqual(list(Path(S.WORK).iterdir()), [self.root])

    def test_large_limits_and_timeout_before_stream(self):
        self.assertEqual(S.capacity(None), (2<<30,2304<<20))
        for bad in (0, 3, 9, False, "6", 8.0, None):
            self.policy["capacity_gib"] = bad
            with self.assertRaises(ValueError):
                self.snapshot()
        self.policy["capacity_gib"] = 8
        with patch.object(S.time,"monotonic",side_effect=[1,92]), self.assertRaises(S.Changed):
            self.snapshot()
        path = self.root/"boot"/"over"
        with path.open("wb") as stream:
            stream.truncate((8<<30)+1)
        with self.assertRaises(S.SizeLimit):
            self.snapshot()
        self.assertFalse(self.out.getvalue())

    @unittest.skipUnless(S.os.environ.get("CALOUD_TEST_LARGE")=="1", "opt-in 5.42 GiB synthetic verification")
    def test_over_32bit_logical_roundtrip(self):
        self.keys.extend("side%02d"%i for i in range(9))
        for v in self.keys[-9:]:
            (self.root/v).mkdir()
        self.keys.sort()
        size = 5819931302 - S.measure(self.root,self.keys)["logical_bytes"]
        path = self.root/"side06"/"archive"
        with path.open("wb") as stream:
            stream.seek(size-8)
            stream.write(b"lastpart")
        self.assertEqual(S.measure(self.root,self.keys)["logical_bytes"],5819931302)
        with self.assertRaises(S.SizeLimit):
            self.snapshot()
        self.policy["capacity_gib"] = 6
        saved = self.snapshot()
        self.assertIn(b"lastpart", saved)
        self.verify(saved)
        self.verify(saved)
        with self.assertRaises(ValueError):
            self.verify(saved.replace(b"lastpart", b"bad-part", 1))
        self.policy.pop("capacity_gib")
        with self.assertRaises(ValueError):
            self.verify(saved)
        self.assertEqual(list(Path(S.WORK).iterdir()), [self.root])

    # Info: (20270102 - Luphia) FR-ENV-06 Run only inside a disposable Linux test container. Every block is nonzero.
    @unittest.skipUnless(S.os.environ.get("CALOUD_TEST_DENSE")=="1", "opt-in full 5.42 GiB stream and two restores")
    def test_dense_roundtrip(self):
        self.assertTrue(S.os.path.ismount("/work"))
        self.keys.extend("side%02d"%i for i in range(9))
        for v in self.keys[-9:]:
            (self.root/v).mkdir()
        self.keys.sort()
        self.policy["capacity_gib"] = 6
        total = 5819931302
        size = total - S.measure(self.root,self.keys)["logical_bytes"]
        path = self.root/"side06"/"archive"
        with path.open("wb") as stream:
            block = bytes(range(256))*(S.BLOCK//256)
            for start in range(0,size,S.BLOCK):
                data = block[:min(S.BLOCK,size-start)]
                stream.write(start.to_bytes(8,"big")+data[8:])
        stats = S.measure(self.root,self.keys)
        self.assertEqual(stats["logical_bytes"],total)
        self.assertGreaterEqual(path.stat().st_blocks*512,size)
        with tempfile.TemporaryFile() as out, patch.object(S,"WORK","/work"):
            S.live_snapshot(str(self.root),self.keys,"0"*64,out,self.plan,None)
            actual = out.tell()
            self.assertTrue(2**32 < actual <= stats["stream_upper"])
            self.assertGreaterEqual(actual,size)
            for _ in range(2):
                out.seek(0)
                with tempfile.TemporaryDirectory(dir=S.WORK) as target:
                    S.restore(out,target,self.keys,self.plan,None)
                    restored = Path(target)/"side06"/"archive"
                    self.assertEqual(restored.stat().st_size,size)
                    with restored.open("rb") as other:
                        other.seek(1<<32)
                        self.assertEqual(int.from_bytes(other.read(8),"big"),1<<32)
                self.assertEqual(out.tell(),actual)
            print("dense_bytes=%d stream=%d restores=2" % (size,actual))

    def test_reader_is_built_in_and_bounded(self):
        with self.assertRaises(S.CheckpointError):
            S.reader(bytes(512),"a"*64,S.WORK)
        for raw in (b"",b"\xc1\x81",b"\xc1\xff",b"\xf9\x00\x01\xa1",b"\xc0\xc0"):
            with self.assertRaises(S.CheckpointError):
                S.rlp(raw)


if __name__ == "__main__":
    unittest.main()
