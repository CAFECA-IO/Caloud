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


class Witness:
    def __init__(self, env, config):
        self.env = environment(env).encode("ascii")
        ip, port = (config / "address").read_text(encoding="ascii").strip().split(":")
        self.host, self.port = str(IPv4Address(ip)), int(port)
        if not 0 < self.port < 65536:
            raise ValueError("invalid witness address")
        self.pin = fingerprint(config / "server.pem")
        self.client = fingerprint(config / "client.pem")
        self.context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        self.context.minimum_version = ssl.TLSVersion.TLSv1_3
        self.context.load_verify_locations(cafile=str(config / "server.pem"))
        self.context.load_cert_chain(config / "client.pem", config / "client.key")
        self.connection = None
        self.last_used = 0

    def exchange(self, head, op, data):
        # Info: (20261231 - Luphia) FR-OPS-49 Only accept the exact next version for this challenge.
        next_head = successor(head, op, data)
        body = os.urandom(32) + bytes([len(self.env)]) + self.env + head + op + data
        expected = sha256(body).digest() + next_head
        if self.connection is not None and time.monotonic() - self.last_used > 10:
            self.connection.close()
            self.connection = None
        if self.connection is None:
            self.connection = HTTPSConnection(self.host, self.port, timeout=2, context=self.context)
        conn = self.connection
        try:
            if conn.sock is None:
                conn.connect()
                if sha256(conn.sock.getpeercert(binary_form=True)).digest() != self.pin:
                    raise ValueError("wrong witness")
            conn.request("POST", ENDPOINT, body, {"Content-Type": "application/octet-stream"})
            response = conn.getresponse()
            if (response.status != 200 or response.getheader("Transfer-Encoding") is not None
                    or response.getheader("Content-Length") != str(len(expected))
                    or response.read(len(expected) + 1) != expected):
                raise ValueError("witness denied request")
            self.last_used = time.monotonic()
            return next_head
        except (OSError, HTTPException, ValueError) as err:
            conn.close()
            self.connection = None
            raise ValueError("no witness confirmation") from err
