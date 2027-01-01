# Info: (20261231 - Luphia) FR-OPS-49 No management endpoints or secrets in the workload.
from hashlib import sha256
from http.client import HTTPException, HTTPSConnection
from ipaddress import IPv4Address
import os
from pathlib import Path
import re
import ssl
import struct
import time

ENDPOINT = "/v1/witness"
HEAD = struct.Struct(">Q32s")
ZERO = bytes(32)
INTENT = struct.Struct(">32scQQ32s")
ROTATION = struct.Struct(">32sQB32s48s32s")
LENGTHS = {b"Q": 0, b"W": 96, b"J": INTENT.size, b"R": ROTATION.size}
MAX_FRAME = 32 + 1 + 32 + HEAD.size + 1 + max(LENGTHS.values())


def identity(chain, genesis, seat, generation, public_key):
    return sha256(b"caloud/signing/v1\0" + struct.pack(
        ">Q32sBB48s", chain, genesis, seat, generation, public_key)).digest()


def environment(value):
    if not re.fullmatch("[a-z0-9]{6,32}", value):
        raise ValueError("invalid environment")
    return value


def fingerprint(path):
    der = ssl.PEM_cert_to_DER_cert(Path(path).read_text(encoding="ascii"))
    return sha256(der).digest()


def successor(head, op, data):
    if op not in LENGTHS or len(data) != LENGTHS[op] or len(head) != HEAD.size:
        raise ValueError("invalid witness frame")
    version, digest = HEAD.unpack(head)
    if op == b"Q":
        return head
    if op == b"W":
        if digest != data[32:64]:
            raise ValueError("unexpected local checkpoint")
        if digest == data[64:]:
            return head
        digest = data[64:]
        if digest == ZERO:
            raise ValueError("checkpoint reset")
    if version >= 2**63 - 1:
        raise ValueError("witness version exhausted")
    return HEAD.pack(version + 1, digest)


def decode(body):
    if not 32 < len(body) <= MAX_FRAME:
        raise ValueError("invalid frame")
    offset = 33 + body[32]
    env = environment(body[33:offset].decode("ascii"))
    head = body[offset:offset + HEAD.size]
    offset += HEAD.size
    op, data = body[offset:offset + 1], body[offset + 1:]
    return env, head, op, data, successor(head, op, data)


def site(config, address, certificate):
    ip, port = (config / address).read_text(encoding="ascii").strip().split(":")
    if not 0 < int(port) < 65536:
        raise ValueError("invalid witness address")
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    context.minimum_version = ssl.TLSVersion.TLSv1_3
    context.load_verify_locations(cafile=str(config / certificate))
    context.load_cert_chain(config / "client.pem", config / "client.key")
    return str(IPv4Address(ip)), int(port), fingerprint(config / certificate), context


class Witness:
    def __init__(self, env, config):
        self.env = environment(env).encode("ascii")
        self.host, self.port, self.pin, self.context = site(config, "address", "server.pem")
        self.client = fingerprint(config / "client.pem")
        self.binding = self.client
        self.standby = None
        self.preferred = 0
        if any((config / name).exists() for name in ("standby-address", "standby.pem", "binding.pem")):
            self.standby = site(config, "standby-address", "standby.pem")
            if self.standby[:2] == (self.host, self.port) or self.standby[2] == self.pin:
                raise ValueError("witness sites must be distinct")
            self.binding = fingerprint(config / "binding.pem")
        self.connection = None
        self.last_used = 0

    def connect(self):
        # Info: (20270101 - Luphia) FR-OPS-50 Select the writer before sending any intent.
        sites = [(self.host, self.port, self.pin, self.context)]
        if self.standby:
            sites.append(self.standby)
        for index in (self.preferred, 1 - self.preferred) if self.standby else (0,):
            host, port, pin, context = sites[index]
            conn = HTTPSConnection(host, port, timeout=2, context=context)
            try:
                conn.connect()
                conn.auto_open = False
                if sha256(conn.sock.getpeercert(binary_form=True)).digest() != pin:
                    raise ValueError("wrong witness")
                if self.standby:
                    conn.request("HEAD", ENDPOINT)
                    with conn.getresponse() as response:
                        if response.status == 503:
                            conn.close()
                            continue
                        if response.status != 204 or response.will_close:
                            raise ValueError("invalid witness readiness")
                        response.read()
                self.preferred = index
                return conn
            except (ssl.SSLError, HTTPException, ValueError):
                conn.close()
                raise
            except OSError:
                conn.close()
        raise ValueError("no active witness")

    def exchange(self, head, op, data, stage=None):
        # Info: (20261231 - Luphia) FR-OPS-49 Only accept the exact next version for this challenge.
        next_head = successor(head, op, data)
        body = os.urandom(32) + bytes([len(self.env)]) + self.env + head + op + data
        expected = sha256(body).digest() + next_head
        def prepare():
            if self.standby and stage is not None and head != next_head:
                stage(op + expected[:32] + head + next_head)

        self.post(ENDPOINT, body, expected, prepare)
        return next_head

    def confirm_checkpoint(self, pending):
        if not self.standby or len(pending) != 113 or pending[:1] != b"W":
            raise ValueError("invalid pending checkpoint")
        body = os.urandom(32) + pending[1:33]
        self.post(ENDPOINT + "/receipt", body, sha256(body).digest() + pending[33:])

    def post(self, endpoint, body, expected, prepare=None):
        if self.connection is not None and (self.connection.sock is None or
                                            time.monotonic() - self.last_used > 10):
            self.connection.close()
            self.connection = None
        try:
            if self.connection is None:
                self.connection = self.connect()
            conn = self.connection
            if prepare is not None:
                prepare()
            conn.request("POST", endpoint, body, {"Content-Type": "application/octet-stream"})
            response = conn.getresponse()
            if (response.status != 200 or response.getheader("Transfer-Encoding") is not None
                    or response.getheader("Content-Length") != str(len(expected))
                    or response.read(len(expected) + 1) != expected):
                raise ValueError("witness denied request")
            self.last_used = time.monotonic()
        except (OSError, HTTPException, ValueError) as err:
            if self.connection is not None:
                self.connection.close()
                self.connection = None
            raise ValueError("no witness confirmation") from err
