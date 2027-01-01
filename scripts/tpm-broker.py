#!/usr/bin/python3
# Info: (20261228 - Luphia) FR-OPS-41. One root-managed authorization per environment.
import fcntl
import struct
import hashlib
import hmac
import os
from pathlib import Path
import re
import resource
import socket
import subprocess
import sys


def crypt(action, name, data):
    args = ["/usr/bin/systemd-creds", action, "--name=" + name]
    if action == "encrypt":
        args += ["--with-key=tpm2", "--tpm2-pcrs=", "--tpm2-device=/dev/tpmrm0"]
    return subprocess.run(args + ["-", "-"], input=data, capture_output=True,
                          timeout=6, check=True).stdout


def exchange(line, name, key):
    op, sep, text = line.partition(b" ")
    if not sep or not re.fullmatch(rb"[0-9a-f]+\n", text) or len(text) > 16385:
        raise ValueError()
    data = bytes.fromhex(text.decode())
    if op == b"S" and 1 <= len(data) <= 128:
        blob = crypt("encrypt", name, data)
        if not 1 <= len(blob) <= 8160:
            raise ValueError()
        return hmac.digest(key, blob, "sha256") + blob
    if op == b"U" and len(data) > 32 and hmac.compare_digest(data[:32], hmac.digest(key, data[32:], "sha256")):
        secret = crypt("decrypt", name, data[32:])
        if 1 <= len(secret) <= 128:
            return secret
    raise ValueError()


def check():
    sample = os.urandom(32)
    blob = crypt("encrypt", "caloud-test", sample)
    if not hmac.compare_digest(crypt("decrypt", "caloud-test", blob), sample):
        raise ValueError()


# Info: (20261229 - Luphia) FR-OPS-43. Support filesystem and abstract systemd sockets.
def notify_ready():
    address = os.environ.get("NOTIFY_SOCKET")
    if address:
        with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as client:
            client.sendto(b"READY=1", "\0" + address[1:] if address.startswith("@") else address)


# Info: (20261231 - Luphia) FR-OPS-48 Only the kernel identifies the host-side peer.
def peer_identity(conn):
    pid, _, _ = struct.unpack("3i", conn.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
    if pid <= 0:
        raise ValueError()
    return pid, start_tick(pid)


def start_tick(pid):
    # Info: (20261231 - Luphia) FR-OPS-48 comm may contain spaces or parentheses.
    return int(Path(f"/proc/{pid}/stat").read_bytes().rsplit(b") ", 1)[1].split()[19])


def claim(directory, identity):
    pid, tick = identity
    owner = directory / "owner"
    with (directory / "mutex").open("a") as mutex:
        fcntl.flock(mutex, fcntl.LOCK_EX)
        try:
            record = owner.read_text()
        except FileNotFoundError:
            record = None
        if record is not None:
            if not re.fullmatch(r"[1-9][0-9]* [0-9]+", record):
                raise ValueError()
            incumbent, since = map(int, record.split())
            try:
                if start_tick(incumbent) == since and (incumbent, since) != identity:
                    raise ValueError("another sandbox owns this environment")
            except (FileNotFoundError, ProcessLookupError):
                pass
        if start_tick(pid) != tick:
            raise ValueError()
        if record != f"{pid} {tick}":
            tmp = directory / "owner.new"
            tmp.write_text(f"{pid} {tick}")
            tmp.replace(owner)


# Info: (20261231 - Luphia) FR-OPS-49 A torn or unconfirmed receipt must never enable a signature.
def store_head(directory, data):
    store_record(directory, "head", data)


def store_record(directory, name, data):
    tmp = directory / (name + ".new")
    with tmp.open("wb") as f:
        f.write(data)
        f.flush()
        os.fsync(f.fileno())
    tmp.replace(directory / name)
    sync_directory(directory)


def sync_directory(directory):
    fd = os.open(directory, os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def witnessed(directory, witness, op, data):
    with (directory / "guard").open("a") as guard:
        fcntl.flock(guard, fcntl.LOCK_EX)
        head = (directory / "head").read_bytes()
        pending = directory / "pending"
        if pending.exists():
            raise ValueError("pending witness receipt requires review")
        next_head = witness.exchange(head, op, data, lambda data: store_record(directory, "pending", data))
        if head != next_head:
            store_head(directory, next_head)
            if pending.exists():
                pending.unlink()
                sync_directory(directory)
    return data[-32:]


# Info: (20261231 - Luphia) FR-OPS-48 State lives outside the guest volume.
def advance(directory, payload):
    if len(payload) != 64:
        raise ValueError()
    before, after = payload[:32], payload[32:]
    head = directory / "head"
    with (directory / "guard").open("a") as guard:
        fcntl.flock(guard, fcntl.LOCK_EX)
        if head.read_bytes() != before:
            raise ValueError("stale consensus state")
        if before != after:
            if not any(after):
                raise ValueError()
            store_head(directory, after)
    return after


# Info: (20261231 - Luphia) FR-OPS-49 The 64-byte key and distinct seal name prevent downgrade.
def request(line, env, key, state, witness):
    if witness is not None:
        if re.fullmatch(rb"[WJR] [0-9a-f]+\n", line):
            return witnessed(state, witness, line[:1], bytes.fromhex(line[2:].decode()))
        if not line.startswith((b"L ", b"S ", b"U ")):
            raise ValueError()
        witnessed(state, witness, b"Q", b"")
        name = "caloud-witness-" + env
        key = hmac.digest(key, b"caloud/witness/v1\0" + witness.binding, "sha256")
    else:
        name = "caloud-" + env
        if re.fullmatch(rb"H [0-9a-f]{128}\n", line):
            return advance(state, bytes.fromhex(line[2:].decode()))
    if re.fullmatch(rb"L [0-9a-f]{64}\n", line):
        return bytes.fromhex(line[2:].decode())
    return exchange(line, name, key)


# Info: (20270101 - Luphia) FR-OPS-50 One approved checkpoint only. No intent replay.
def recover_checkpoint(directory, witness, identifier):
    with (directory / "guard").open("a") as guard:
        fcntl.flock(guard, fcntl.LOCK_EX)
        pending = (directory / "pending").read_bytes()
        head = (directory / "head").read_bytes()
        prior, after = pending[33:73], pending[73:]
        if (len(pending) != 113 or pending[:1] != b"W" or pending[1:33].hex() != identifier
                or head not in (prior, after)
                or int.from_bytes(prior[:8], "big") + 1 != int.from_bytes(after[:8], "big")):
            raise ValueError("no matching pending checkpoint")
        witness.confirm_checkpoint(pending)
        if head == prior:
            store_head(directory, after)
        (directory / "pending").unlink()
        sync_directory(directory)


def serve(env):
    if not re.fullmatch("[a-z0-9]{6,32}", env):
        raise ValueError()
    root = Path("/etc/caloud/tpm")
    grant = root / (env + ".grant")
    retired = root / (env + ".retired")
    if retired.exists():
        raise ValueError("retired environment")
    approval = grant.read_bytes()
    if not re.fullmatch(rb"[a-f0-9]{40} [a-f0-9]{64}\n", approval):
        raise ValueError()
    keyfile = root / (env + ".key")
    key = keyfile.read_bytes()
    state = Path("/var/lib/caloud-safety") / env
    config = root / (env + ".witness")
    witness = None
    if config.is_dir() and len(key) == 64:
        from witness_protocol import Witness
        witness = Witness(env, config)
        witnessed(state, witness, b"Q", b"")
    elif config.exists() or len(key) != 32 or (state / "head").stat().st_size != 32:
        raise ValueError()
    check()
    directory = Path("/run/caloud-tpm") / env / hashlib.sha256(approval).hexdigest()[:32]
    directory.mkdir(parents=True, exist_ok=True)
    directory.chmod(0o711)
    path = directory / "broker.sock"
    path.unlink(missing_ok=True)
    with socket.socket(socket.AF_UNIX) as server:
        server.bind(str(path))
        os.chown(path, 65532, 65532)
        path.chmod(0o600)
        server.listen(4)
        notify_ready()
        while True:
            conn, _ = server.accept()
            with conn:
                try:
                    conn.settimeout(3)
                    with conn.makefile("rb") as stream:
                        line = stream.readline(16388)
                    if retired.exists() or grant.read_bytes() != approval or keyfile.read_bytes() != key:
                        raise ValueError()
                    if witness is not None or line.startswith((b"L ", b"U ", b"H ")):
                        if not line:
                            continue
                        claim(directory.parent, peer_identity(conn))
                    result = request(line, env, key, state, witness)
                    conn.sendall(result.hex().encode() + b"\n")
                except (OSError, ValueError, subprocess.SubprocessError):
                    continue


if __name__ == "__main__":
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    os.umask(0o077)
    if len(sys.argv) == 4 and sys.argv[1] == "--confirm-checkpoint":
        from witness_protocol import Witness, environment
        name = environment(sys.argv[2])
        base = Path("/etc/caloud/tpm")
        if (not (base / (name + ".revoked")).is_file() or (base / (name + ".grant")).exists()
                or (base / (name + ".retired")).exists()):
            raise ValueError("inactive recoverable environment required")
        recover_checkpoint(Path("/var/lib/caloud-safety") / name,
                           Witness(name, base / (name + ".witness")), sys.argv[3])
    elif sys.argv[1:] == ["--check"]:
        check()
    elif len(sys.argv) == 2:
        serve(sys.argv[1])
    else:
        sys.exit(2)
