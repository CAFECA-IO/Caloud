#!/usr/bin/python3
# Info: (20261228 - Luphia) FR-OPS-41. One root-managed authorization per environment.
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


def serve(env):
    if not re.fullmatch("[a-z0-9]{6,32}", env):
        raise ValueError()
    root = Path("/etc/caloud/tpm")
    grant = root / (env + ".grant")
    approval = grant.read_bytes()
    if not re.fullmatch(rb"[a-f0-9]{40} [a-f0-9]{64}\n", approval):
        raise ValueError()
    keyfile = root / (env + ".key")
    key = keyfile.read_bytes()
    if len(key) != 32:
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
                    if grant.read_bytes() != approval or keyfile.read_bytes() != key:
                        raise ValueError()
                    result = exchange(line, "caloud-" + env, key)
                    conn.sendall(result.hex().encode() + b"\n")
                except (OSError, ValueError, subprocess.SubprocessError):
                    continue


if __name__ == "__main__":
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    os.umask(0o077)
    if sys.argv[1:] == ["--check"]:
        check()
    elif len(sys.argv) == 2:
        serve(sys.argv[1])
    else:
        sys.exit(2)
