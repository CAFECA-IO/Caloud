#!/usr/bin/python3
# Info: (20261231 - Luphia) FR-OPS-49 One independent authority, never on a signing host.
import argparse
from contextlib import contextmanager
from hashlib import sha256
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import resource
import sqlite3
import ssl
import sys
import threading

from witness_protocol import (ENDPOINT, HEAD, INTENT, MAX_FRAME, ROTATION, ZERO,
                              decode, environment, fingerprint, identity)


SCHEMA = """
CREATE TABLE seats (
    env TEXT PRIMARY KEY NOT NULL,
    cert BLOB UNIQUE NOT NULL CHECK(length(cert)=32),
    chain INTEGER NOT NULL CHECK(chain>0),
    seat INTEGER NOT NULL CHECK(seat BETWEEN 1 AND 4),
    generation INTEGER NOT NULL CHECK(generation IN (0,1)),
    genesis BLOB,
    pubkey BLOB UNIQUE,
    scope BLOB UNIQUE,
    head BLOB NOT NULL CHECK(length(head)=40),
    retired BLOB UNIQUE,
    UNIQUE(chain,seat,generation)
);
CREATE TABLE intents (
    env TEXT NOT NULL REFERENCES seats(env),
    kind BLOB NOT NULL,
    epoch INTEGER NOT NULL,
    round INTEGER NOT NULL,
    digest BLOB NOT NULL,
    PRIMARY KEY(env,epoch,round,kind)
) WITHOUT ROWID;
CREATE TABLE approvals (
    env TEXT PRIMARY KEY NOT NULL REFERENCES seats(env),
    epoch INTEGER NOT NULL,
    retirement BLOB NOT NULL REFERENCES seats(retired),
    replacement BLOB NOT NULL,
    proposal BLOB NOT NULL
);
PRAGMA user_version=1;
"""


# Info: (20270101 - Luphia) FR-OPS-50 Classify failures without exposing request data.
class StoreError(OSError):
    pass


def denial(error):
    if isinstance(error, StoreError):
        return "store"
    if isinstance(error, (sqlite3.Error, OSError)):
        return "local"
    return "policy"


def require(ok):
    if not ok:
        raise ValueError("witness policy denied")


def binary(value, size):
    data = bytes.fromhex(value.removeprefix("0x"))
    require(len(data) == size and any(data))
    return data


class Registry:
    def __init__(self, path):
        self.path = Path(path).absolute()

    def initialize(self):
        # Info: (20261231 - Luphia) FR-OPS-49 Never implicitly create or reset lost state.
        for suffix in ("-wal", "-shm", "-journal"):
            require(not Path(str(self.path) + suffix).exists())
        fd = os.open(self.path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
        os.close(fd)
        with self.write(initial=True) as db:
            require(db.execute("PRAGMA journal_mode=WAL").fetchone()[0] == "wal")
            db.executescript(SCHEMA)

    @contextmanager
    def write(self, initial=False):
        require(not self.path.is_symlink() and self.path.is_file())
        db = sqlite3.connect(self.path.as_uri() + "?mode=rw", uri=True, timeout=1)
        try:
            db.row_factory = sqlite3.Row
            db.execute("PRAGMA synchronous=FULL")
            db.execute("PRAGMA foreign_keys=ON")
            if not initial:
                require(db.execute("PRAGMA user_version").fetchone()[0] == 1)
                db.execute("BEGIN IMMEDIATE")
            yield db
            db.commit()
        finally:
            db.close()

    def check(self):
        with self.write() as db:
            require(db.execute("PRAGMA quick_check").fetchone()[0] == "ok")

    @staticmethod
    def find(db, env):
        row = db.execute("SELECT * FROM seats WHERE env=?", (environment(env),)).fetchone()
        require(row is not None)
        return row

    def enroll(self, env, cert, chain, seat, generation):
        with self.write() as db:
            if generation:
                prior = db.execute(
                    "SELECT retired FROM seats WHERE chain=? AND seat=? AND generation=0",
                    (chain, seat)).fetchone()
                require(prior is not None and prior["retired"] is not None)
            db.execute("""INSERT INTO seats(env,cert,chain,seat,generation,head)
                          VALUES(?,?,?,?,?,?)""",
                       (environment(env), cert, chain, seat, generation, HEAD.pack(0, ZERO)))

    def activate(self, env, genesis, pubkey, proposal=None):
        with self.write() as db:
            row = self.find(db, env)
            require(row["scope"] is None and row["retired"] is None)
            require(len(genesis) == 32 and any(genesis) and len(pubkey) == 48 and any(pubkey))
            chain, seat, gen = row["chain"], row["seat"], row["generation"]
            require(db.execute(
                "SELECT 1 FROM seats WHERE chain=? AND genesis<>?", (chain, genesis)
            ).fetchone() is None)
            if gen:
                votes = db.execute("""
                    SELECT COUNT(DISTINCT voters.seat) FROM approvals AS a
                    JOIN seats AS old ON old.retired=a.retirement
                    JOIN seats AS voters ON voters.env=a.env
                    WHERE old.chain=? AND old.seat=? AND old.generation=0 AND old.genesis=?
                    AND a.replacement=? AND a.proposal=? AND voters.retired IS NULL
                    GROUP BY a.epoch""", (chain, seat, genesis, pubkey, proposal)).fetchall()
                require(len(votes) == 1 and votes[0][0] == 3)
            else:
                require(proposal is None)
            scope = identity(chain, genesis, seat, gen, pubkey)
            db.execute("UPDATE seats SET genesis=?,pubkey=?,scope=? WHERE env=?",
                       (genesis, pubkey, scope, env))
            return scope

    def retire(self, env, scope):
        # Info: (20261231 - Luphia) FR-OPS-49 No contact with the lost host is necessary.
        with self.write() as db:
            row = self.find(db, env)
            require(scope and row["scope"] == scope)
            if row["retired"] is not None:
                return row["retired"]
            receipt = sha256(b"caloud/retire/v1\0" + scope + row["cert"] + row["head"]).digest()
            db.execute("UPDATE seats SET retired=? WHERE env=?", (receipt, env))
            return receipt

    def status(self, env):
        with self.write() as db:
            row = dict(self.find(db, env))
            version, digest = HEAD.unpack(row.pop("head"))
            row.update(version=version, digest=digest)
            row["intents"] = db.execute(
                "SELECT count(*) FROM intents WHERE env=?", (env,)).fetchone()[0]
            approval = db.execute("SELECT proposal FROM approvals WHERE env=?", (env,)).fetchone()
            row["proposal"] = None if approval is None else approval[0]
            return {k: v.hex() if isinstance(v, bytes) else v for k, v in row.items()}

    @staticmethod
    def reserve(db, row, data):
        _, kind, epoch, number, digest = INTENT.unpack(data)
        require(kind in (b"V", b"T", b"P", b"B") and number > 0 and any(digest))
        env = row["env"]
        previous = db.execute("""SELECT epoch,round FROM intents WHERE env=?
                                 ORDER BY epoch DESC,round DESC LIMIT 1""", (env,)).fetchone()
        if previous:
            require(epoch >= previous["epoch"])
        # Info: (20261231 - Luphia) FR-OPS-49 The replacement cannot sign in the retired term.
        if row["generation"]:
            decision = db.execute("""
                SELECT a.epoch FROM approvals AS a JOIN seats AS old ON old.retired=a.retirement
                WHERE old.chain=? AND old.seat=? AND old.generation=0 AND a.replacement=?
                GROUP BY a.epoch,a.proposal HAVING COUNT(*)=3""",
                (row["chain"], row["seat"], row["pubkey"])).fetchall()
            require(len(decision) == 1 and epoch > decision[0][0])
        approval = db.execute("SELECT * FROM approvals WHERE env=?", (env,)).fetchone()
        if approval is not None:
            require(epoch > approval["epoch"])
            require(db.execute("""SELECT 1 FROM seats WHERE chain=? AND generation=1
                                  AND pubkey=? AND retired IS NULL""",
                               (row["chain"], approval["replacement"])).fetchone())
        # Info: (20261231 - Luphia) FR-OPS-49 Heights and voting rounds have different orderings.
        if kind != b"B":
            latest = db.execute("""SELECT round FROM intents WHERE env=? AND epoch=? AND kind<>?
                                   ORDER BY round DESC LIMIT 1""", (env, epoch, b"B")).fetchone()
            require(latest is None or number >= latest["round"])
        existing = dict(db.execute(
            "SELECT kind,digest FROM intents WHERE env=? AND epoch=? AND round=?",
            (env, epoch, number)))
        if kind in existing:
            require(existing[kind] == digest)
            return
        if kind in (b"V", b"P"):
            require(b"T" not in existing)
        db.execute("INSERT INTO intents VALUES(?,?,?,?,?)", (env, kind, epoch, number, digest))

    @staticmethod
    def approve(db, row, data):
        _, epoch, seat, receipt, key, proposal = ROTATION.unpack(data)
        require(row["generation"] == 0 and row["seat"] != seat and any(key) and any(proposal))
        require(db.execute("""SELECT 1 FROM seats WHERE chain=? AND genesis=? AND seat=?
                              AND generation=0 AND retired=?""",
                           (row["chain"], row["genesis"], seat, receipt)).fetchone())
        require(db.execute("SELECT 1 FROM seats WHERE pubkey=?", (key,)).fetchone() is None)
        require(db.execute("SELECT 1 FROM intents WHERE env=? AND epoch>? LIMIT 1",
                           (row["env"], epoch)).fetchone() is None)
        existing = db.execute("SELECT * FROM approvals WHERE env=?", (row["env"],)).fetchone()
        vote = (row["env"], epoch, receipt, key, proposal)
        if existing:
            require(tuple(existing) == vote)
        else:
            db.execute("INSERT INTO approvals VALUES(?,?,?,?,?)", vote)

    def exchange(self, cert, body):
        env, before, op, data, after = decode(body)
        with self.write() as db:
            row = self.find(db, env)
            require(row["cert"] == cert and row["retired"] is None and row["head"] == before)
            if op != b"Q":
                require(row["scope"] == data[:32])
            if op == b"J":
                self.reserve(db, row, data)
            elif op == b"R":
                self.approve(db, row, data)
            if before != after:
                changed = db.execute("""UPDATE seats SET head=? WHERE env=? AND head=?
                                        AND retired IS NULL""", (after, env, before))
                require(changed.rowcount == 1)
        return sha256(body).digest() + after


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        # Info: (20261231 - Luphia) FR-OPS-49 Never log untrusted requests.
        pass

    # Info: (20270101 - Luphia) FR-OPS-50 Readiness grants no signing permission.
    def do_HEAD(self):
        try:
            require(self.path == ENDPOINT and "Transfer-Encoding" not in self.headers)
            require("Content-Length" not in self.headers and hasattr(self.server.registry, "ready"))
            self.server.registry.ready(sha256(self.connection.getpeercert(binary_form=True)).digest())
        except (ValueError, OSError, OverflowError, sqlite3.Error):
            self.send_response(503)
            self.close_connection = True
        else:
            self.send_response(204)
        self.send_header("Cache-Control", "no-store")
        self.end_headers()

    def do_POST(self):
        try:
            recovery = self.path == ENDPOINT + "/receipt" and hasattr(self.server.registry, "receipt")
            require((self.path == ENDPOINT or recovery) and "Transfer-Encoding" not in self.headers)
            lengths = self.headers.get_all("Content-Length")
            require(lengths and len(lengths) == 1 and lengths[0].isdigit())
            size = int(lengths[0])
            require(0 < size <= MAX_FRAME)
            body = self.rfile.read(size)
            require(len(body) == size)
            cert = sha256(self.connection.getpeercert(binary_form=True)).digest()
            registry = self.server.registry
            reply = registry.receipt(cert, body) if recovery else registry.exchange(cert, body)
        except (ValueError, OSError, OverflowError, sqlite3.Error) as error:
            print("witness request denied", denial(error), file=sys.stderr, flush=True)
            self.send_error(403)
            return
        self.send_response(200)
        self.send_header("Content-Length", str(len(reply)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(reply)


class Server(ThreadingHTTPServer):
    # Info: (20261231 - Luphia) FR-OPS-49 Bound both handshake and idle connection resources.
    def __init__(self, address, registry, config):
        self.registry = registry
        self.slots = threading.BoundedSemaphore(32)
        self.context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        self.context.minimum_version = ssl.TLSVersion.TLSv1_3
        self.context.verify_mode = ssl.CERT_REQUIRED
        self.context.load_cert_chain(config / "server.pem", config / "server.key")
        self.context.load_verify_locations(cafile=str(config / "clients.pem"))
        registry.check()
        super().__init__(address, Handler)

    def process_request(self, request, client_address):
        if not self.slots.acquire(blocking=False):
            self.shutdown_request(request)
            return
        try:
            super().process_request(request, client_address)
        except Exception:
            self.slots.release()
            raise

    def handle_error(self, request, client_address):
        print("witness request denied local", file=sys.stderr, flush=True)

    def process_request_thread(self, request, client_address):
        try:
            request.settimeout(15)
            with self.context.wrap_socket(request, server_side=True) as conn:
                self.finish_request(conn, client_address)
        except OSError:
            pass
        finally:
            request.close()
            self.slots.release()


def main():
    os.umask(0o077)
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    parser = argparse.ArgumentParser()
    parser.add_argument("--db", required=True, type=Path)
    commands = parser.add_subparsers(dest="cmd", required=True)
    commands.add_parser("init")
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
    commands.add_parser("status").add_argument("env")
    serve = commands.add_parser("serve")
    serve.add_argument("address")
    serve.add_argument("port", type=int)
    serve.add_argument("config", type=Path)
    args = parser.parse_args()
    registry = Registry(args.db)
    if args.cmd == "init":
        registry.initialize()
    elif args.cmd == "serve":
        with Server((args.address, args.port), registry, args.config) as server:
            server.serve_forever()
    elif args.cmd == "enroll":
        registry.enroll(args.env, fingerprint(args.certificate), args.chain, args.seat, args.generation)
    elif args.cmd == "activate":
        digest = binary(args.proposal, 32) if args.proposal else None
        print(registry.activate(args.env, binary(args.genesis, 32),
                                binary(args.public_key, 48), digest).hex())
    elif args.cmd == "retire":
        print(registry.retire(args.env, binary(args.scope, 32)).hex())
    elif args.cmd == "status":
        print(json.dumps(registry.status(args.env), sort_keys=True))


if __name__ == "__main__":
    main()
