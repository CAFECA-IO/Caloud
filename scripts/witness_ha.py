#!/usr/bin/python3
# Info: (20270101 - Luphia) FR-OPS-50 Fenced writer with an untrusted local projection.
import argparse
import fcntl
from hashlib import sha256
from contextlib import contextmanager
import json
import os
from pathlib import Path
import resource
import sqlite3
import stat
import sys
import tempfile
import threading
import time

from signing_witness import Registry, SCHEMA, Server, binary, denial, require
from witness_protocol import HEAD, decode, fingerprint
from witness_store import Dynamo, checksum, encode, key


class Projection(Registry):
    def __init__(self):
        self.db = sqlite3.connect("", check_same_thread=False, isolation_level=None)
        self.db.row_factory = sqlite3.Row
        self.db.execute("PRAGMA foreign_keys=ON")
        self.db.executescript(SCHEMA)
        self.db.execute("CREATE TABLE used(cert BLOB PRIMARY KEY NOT NULL) WITHOUT ROWID")
        self.db.execute("""CREATE TABLE receipts(
            id TEXT PRIMARY KEY, env TEXT NOT NULL, cert BLOB NOT NULL, op TEXT NOT NULL,
            payload TEXT NOT NULL, prior BLOB NOT NULL, successor BLOB NOT NULL, version INTEGER NOT NULL,
            approved INTEGER NOT NULL DEFAULT 0, UNIQUE(env, version))""")

    @contextmanager
    def write(self, initial=False):
        require(self.db.in_transaction and not initial)
        yield self.db

    def apply(self, operation, args):
        if operation == "enroll":
            env, cert, chain, seat, generation = args
            cert = binary(cert, 32)
            self.db.execute("INSERT INTO used VALUES(?)", (cert,))
            return self.enroll(env, cert, chain, seat, generation)
        if operation == "activate":
            env, genesis, pubkey, proposal = args
            return self.activate(env, binary(genesis, 32), binary(pubkey, 48),
                                 None if proposal is None else binary(proposal, 32))
        if operation == "retire":
            env, scope = args
            return self.retire(env, binary(scope, 32))
        if operation == "rotate":
            env, previous, new, evidence = args
            binary(evidence, 32)
            row = self.find(self.db, env)
            require(row["retired"] is None and row["cert"] == binary(previous, 32))
            cert = binary(new, 32)
            self.db.execute("INSERT INTO used VALUES(?)", (cert,))
            self.db.execute("UPDATE seats SET cert=? WHERE env=?", (cert, env))
            return cert
        if operation == "approve-checkpoint":
            env, request_id, digest, first, second = args
            require(binary(first, 32) != binary(second, 32))
            seat = self.find(self.db, env)
            require(seat["retired"] is None and HEAD.unpack(seat["head"])[1] == binary(digest, 32))
            approved = self.db.execute("""UPDATE receipts SET approved=1 WHERE id=? AND env=? AND
                cert=? AND op='W' AND successor=? AND approved=0""",
                (request_id, env, seat["cert"], seat["head"]))
            require(approved.rowcount == 1)
            return seat["head"]
        if operation == "exchange":
            cert, message = args
            client = binary(cert, 32)
            body = bytes.fromhex(message)
            env, prior, op, payload, after = decode(body)
            result = self.exchange(client, body)
            if prior != after:
                self.db.execute("""INSERT INTO receipts(id,env,cert,op,payload,prior,successor,version)
                    VALUES(?,?,?,?,?,?,?,?)""", (sha256(body).hexdigest(), env, client, op.decode(),
                    sha256(payload).hexdigest(), prior, after, HEAD.unpack(after)[0]))
            return result
        raise ValueError("unknown witness operation")


@contextmanager
def transaction(db):
    db.execute("BEGIN")
    try:
        yield
        db.commit()
    finally:
        if db.in_transaction:
            db.rollback()


def history(store, current, target):
    # Info: (20270101 - Luphia) FR-OPS-50 Bound cold-start memory, skip uncommitted branches.
    number, digest = target["sequence"], target["hash"]
    require(type(number) is int and current["sequence"] < number < 2**63)
    with tempfile.SpooledTemporaryFile(max_size=1 << 20) as spool:
        for sort, event in store.events(current["sequence"] + 1, number):
            if sort != key(number, digest):
                continue
            require(len(event) <= 4096 and checksum(event) == digest)
            entry = json.loads(event)
            require(entry["sequence"] == number)
            spool.write(event.encode("ascii"))
            spool.write(len(event).to_bytes(2, "big"))
            number -= 1
            digest = entry["previous"]
            if number == current["sequence"]:
                break
        require(number == current["sequence"] and digest == current["hash"])
        offset = spool.tell()
        while offset:
            spool.seek(offset - 2)
            size = int.from_bytes(spool.read(2), "big")
            offset -= size + 2
            spool.seek(offset)
            yield spool.read(size).decode("ascii")


# Info: (20270102 - Luphia) FR-OPS-50 Coordinate the local CLI and service. Only storage fences sites.
@contextmanager
def site_writer(path):
    if path is None:
        yield
        return
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    try:
        require(stat.S_ISREG(os.fstat(fd).st_mode))
        deadline = time.monotonic() + 0.75
        while True:
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                break
            except BlockingIOError:
                if time.monotonic() >= deadline:
                    raise TimeoutError("local witness busy") from None
                time.sleep(0.01)
        require(os.path.samestat(os.fstat(fd), os.stat(path, follow_symlinks=False)))
        yield
    finally:
        os.close(fd)


class Authority:
    def __init__(self, store, deployment, sites, local, lock_path=None):
        require(len(sites) == 2 and sites[0] != sites[1] and local in sites)
        for site in sites:
            require(binary(site, 32).hex() == site)
        self.store = store
        self.lock_path = lock_path
        self.sites = sites
        self.local = local
        self.lock = threading.Lock()
        self.projection = Projection()
        self.term = None
        root = checksum(encode(["caloud-ha-v1", deployment, sites]))
        self.tip = dict(sequence=0, term=0, writer=sites[0], hash=root)

    def close(self):
        self.projection.db.close()

    def apply(self, current, raw):
        event = json.loads(raw)
        require(raw == encode(event) and event["previous"] == current["hash"])
        require(event["sequence"] == current["sequence"] + 1)
        op, args = event["operation"], event["args"]
        writer, term = current["writer"], current["term"]
        result = None
        if op == "init":
            require(not args and current["sequence"] == 0)
            term = 1
        elif op == "promote":
            expected, evidence = args
            require(term and expected == current["hash"])
            binary(evidence, 32)
            writer = self.sites[1 - self.sites.index(writer)]
            term += 1
        else:
            require(term > 0)
            result = self.projection.apply(op, args)
        require(event["writer"] == writer and event["term"] == term)
        return dict(sequence=event["sequence"], term=term, writer=writer, hash=checksum(raw)), result

    def sync(self):
        raw = self.store.head()
        require(raw is not None)
        if raw == encode(self.tip):
            require(self.tip["term"] > 0)
            return
        target = json.loads(raw)
        cursor = self.tip
        with transaction(self.projection.db):
            for event in history(self.store, cursor, target):
                cursor, _ = self.apply(cursor, event)
            require(encode(cursor) == raw)
        self.tip = cursor

    # Info: (20270101 - Luphia) FR-OPS-50 Keep the passive site warm without electing it.
    def follow(self, stop):
        while not stop.wait(5):
            try:
                with self.lock:
                    if self.tip["writer"] != self.local:
                        self.sync()
            except (ValueError, OSError, OverflowError, KeyError, TypeError, sqlite3.Error):
                print("standby cannot verify the committed log", file=sys.stderr, flush=True)

    def writer(self):
        require(self.tip["writer"] == self.local and self.tip["term"] > 0)
        if self.term is None:
            self.term = self.tip["term"]
        require(self.tip["term"] == self.term)

    def update(self, operation, args):
        # Info: (20270102 - Luphia) FR-OPS-50 Catch up off the shared lock, then refresh inside it.
        if self.lock_path is not None and operation != "init" and not self.tip["sequence"]:
            with self.lock:
                self.sync()
        with self.lock, site_writer(self.lock_path):
            if operation == "init":
                require(self.local == self.sites[0] and self.tip["sequence"] == 0)
                require(self.store.empty())
            else:
                self.sync()
                if operation == "promote":
                    require(self.local != self.tip["writer"])
                else:
                    self.writer()
            old = self.tip
            number = old["sequence"] + 1
            term = old["term"] + int(operation in ("init", "promote"))
            raw = encode(dict(sequence=number, previous=old["hash"], term=term, writer=self.local,
                              operation=operation, args=args, nonce=os.urandom(16).hex()))
            with transaction(self.projection.db):
                new, result = self.apply(old, raw)
                if operation == "exchange":
                    _, before, _, _, after = decode(bytes.fromhex(args[1]))
                    if before == after:
                        return result
                self.store.commit(encode(old) if old["sequence"] else None, encode(new),
                                  key(number, new["hash"]), raw)
            self.tip = new
            return result

    def exchange(self, cert, body):
        return self.update("exchange", [cert.hex(), body.hex()])

    def ready(self, cert):
        with self.lock:
            self.sync()
            self.writer()
            require(self.projection.db.execute(
                "SELECT 1 FROM seats WHERE cert=? AND retired IS NULL", (cert,)).fetchone())

    def audit(self, env, version):
        with self.lock:
            self.sync()
            row = self.projection.db.execute(
                "SELECT * FROM receipts WHERE env=? AND version=?", (env, version)).fetchone()
            result = dict(env=env, version=version, tip=self.tip.copy(), confirmed=row is not None)
            if row is not None:
                result.update({k: v.hex() if isinstance(v, bytes) else v for k, v in dict(row).items()})
            return result

    def receipt(self, cert, body):
        require(len(body) == 64)
        with self.lock:
            self.sync()
            self.writer()
            row = self.projection.db.execute("""SELECT r.prior,r.successor FROM receipts r
                JOIN seats s ON r.env=s.env AND r.cert=s.cert AND r.successor=s.head
                WHERE r.id=? AND r.cert=? AND r.op='W' AND r.approved=1 AND s.retired IS NULL""",
                (body[32:].hex(), cert)).fetchone()
            require(row is not None)
            return sha256(body).digest() + row["prior"] + row["successor"]

    def check(self):
        with self.lock:
            self.sync()
            require(self.projection.db.execute("PRAGMA quick_check").fetchone()[0] == "ok")
            return self.tip.copy()

    def status(self, env):
        with self.lock:
            self.sync()
            with transaction(self.projection.db):
                return dict(self.projection.status(env), tip=self.tip.copy())


def main():
    os.umask(0o077)
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    parser = argparse.ArgumentParser()
    parser.add_argument("--config", required=True, type=Path)
    commands = parser.add_subparsers(dest="cmd", required=True)
    commands.add_parser("init")
    commands.add_parser("tip")
    commands.add_parser("status").add_argument("env")
    audit = commands.add_parser("audit")
    audit.add_argument("env")
    audit.add_argument("version", type=int)
    approve = commands.add_parser("approve-checkpoint")
    for name in ("env", "request_id", "digest", "first", "second"):
        approve.add_argument(name)
    enroll = commands.add_parser("enroll")
    enroll.add_argument("env")
    enroll.add_argument("certificate", type=Path)
    enroll.add_argument("chain", type=int)
    enroll.add_argument("seat", type=int, choices=range(1, 5))
    enroll.add_argument("generation", type=int, choices=(0, 1))
    activate = commands.add_parser("activate")
    activate.add_argument("env")
    activate.add_argument("genesis")
    activate.add_argument("public_key")
    activate.add_argument("--proposal")
    retire = commands.add_parser("retire")
    retire.add_argument("env")
    retire.add_argument("scope")
    rotate = commands.add_parser("rotate")
    rotate.add_argument("env")
    rotate.add_argument("previous")
    rotate.add_argument("certificate", type=Path)
    rotate.add_argument("evidence")
    promote = commands.add_parser("promote")
    promote.add_argument("expected")
    promote.add_argument("evidence")
    serve = commands.add_parser("serve")
    serve.add_argument("address")
    serve.add_argument("port", type=int)
    args = parser.parse_args()
    path = args.config / "storage.json"
    require(stat.S_ISREG(path.lstat().st_mode))
    config = json.loads(path.read_text(encoding="ascii"))
    authority = Authority(Dynamo(config), config["deployment"], config["sites"],
                          fingerprint(args.config / "server.pem").hex(), path)
    try:
        if args.cmd == "serve":
            with Server((args.address, args.port), authority, args.config) as server:
                stop = threading.Event()
                follower = threading.Thread(target=authority.follow, args=(stop,), daemon=True)
                follower.start()
                try:
                    server.serve_forever()
                finally:
                    stop.set()
                    follower.join()
            return
        if args.cmd == "audit":
            print(encode(authority.audit(args.env, args.version)))
            return
        if args.cmd == "status":
            print(encode(authority.status(args.env)))
            return
        if args.cmd == "tip":
            print(encode(authority.check()))
            return
        inputs = {
            "init": lambda: [],
            "approve-checkpoint": lambda: [args.env, args.request_id, args.digest, args.first, args.second],
            "promote": lambda: [args.expected, args.evidence],
            "enroll": lambda: [args.env, fingerprint(args.certificate).hex(), args.chain,
                               args.seat, args.generation],
            "activate": lambda: [args.env, args.genesis, args.public_key, args.proposal],
            "rotate": lambda: [args.env, args.previous, fingerprint(args.certificate).hex(),
                               args.evidence],
            "retire": lambda: [args.env, args.scope],
        }
        result = authority.update(args.cmd, inputs[args.cmd]())
        print(encode({"result": result.hex() if result else None, "tip": authority.tip}))
    finally:
        authority.close()


if __name__ == "__main__":
    try:
        main()
    except Exception as error:
        sys.exit("witness command failed " + denial(error))
