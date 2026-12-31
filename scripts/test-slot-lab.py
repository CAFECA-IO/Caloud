#!/usr/bin/env python3
# Info: (20261231 - Luphia) FR-ENV-26 本機 Compose 五服務演練。無外部流量、主機對外埠、真實資料或發布。
from contextlib import ExitStack
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import secrets
import shlex
import subprocess
import sys
import tempfile
import threading

ROOT = Path(__file__).resolve().parents[1]
IMAGE = "python@sha256:632b142d1919e68b62ff253ce73cec78dc0ea7ae7809f096f50e36311ac3d0b2"


def docker(*args):
    return subprocess.check_output(["docker", *args], timeout=65, text=True).strip()


def local():
    host = os.environ.get("DOCKER_HOST") or docker("context", "inspect", "--format", "{{.Endpoints.docker.Host}}")
    if not host.startswith("unix:///"):
        raise SystemExit("local Docker only")


def container(sub, name):
    result = docker("ps", "-q", "--filter", "label=io.caloud.env=" + sub,
                    "--filter", "label=com.docker.compose.service=" + name)
    if not result or "\n" in result:
        raise RuntimeError("expected a single " + name)
    return result


def fetch(sub, service, host):
    return docker("exec", container(sub, service), "python3", "-I", "-B", "-c",
                  f"import urllib.request; print(urllib.request.urlopen('http://{host}:3000/ready', timeout=2).read().decode())")


def compose(args):
    # Info: (20261231 - Luphia) FR-ENV-26 只對這份合成範例轉換本機 Docker runtime。正式程式一律由平台套用隔離。
    local()
    sub = os.environ["CALOUD_SLOT_LAB"]
    folder = Path(os.environ["CALOUD_SLOT_TMP"])
    project = "caloud-env-" + sub
    assert sub.startswith("slab") and len(sub) == 20 and (folder / "id").read_text() == sub
    if args == ["fixture"]:
        stable = [container(sub, k) for k in ("borg-producer", "borg-reader")]
        assert container(sub, "borg-node")
        print(*stable, fetch(sub, "cron", "app"))
        return
    assert args[0:2] == ["compose", "-p"] and args[2] in (project, project + "-b")
    assert Path(args[4]).resolve() == (folder / "envs" / sub).resolve()
    assert args[9] in ("up", "ps", "stop", "rm", "start", "down")
    model = json.loads(docker(*args[:9], "config", "--format", "json"))
    assert model["name"] == args[2]
    network = model["networks"]["caloud_env"]
    if not network.get("external"):
        network["internal"] = True
        network.pop("driver_opts", None)
    for svc in model["services"].values():
        assert svc["image"] == IMAGE and not svc.get("ports") and svc.pop("runtime") == "runsc"
        assert all(m["type"] == "volume" or (m["target"] == "/etc/resolv.conf" and m["read_only"]) for m in svc["volumes"])
        svc["platform"] = "linux/amd64"
        svc["pull_policy"] = "never"
        svc["cap_drop"] = ["ALL"]
        svc["read_only"] = True
        svc["tmpfs"] = ["/tmp:rw,noexec,nosuid,nodev,size=2m"]
        svc["restart"] = "no"
        svc["stop_grace_period"] = "1s"
        if os.environ["CALOUD_SLOT_GVISOR"] == "1":
            svc["runtime"] = "runsc"
    with tempfile.NamedTemporaryFile("w", suffix=".json", dir=folder) as fd:
        json.dump(model, fd)
        fd.flush()
        subprocess.run(["docker", *args[:5], "-f", fd.name, *args[9:]], check=True, timeout=90)


def cleanup(sub):
    ids = docker("ps", "-aq", "--filter", "label=io.caloud.env=" + sub).splitlines()
    if ids:
        docker("rm", "-f", *ids)
    project = "caloud-env-" + sub
    if docker("network", "ls", "-q", "--filter", "label=com.docker.compose.project=" + project):
        docker("network", "rm", project)
    if docker("volume", "ls", "-q", "--filter", "label=com.docker.compose.project=" + project):
        docker("volume", "rm", project + "_ledger")


# Info: (20261231 - Luphia) FR-ENV-25 持續從固定服務循站內 IP 請求已發布版本，與候選就緒探針分開。
def observe(sub, tmp, stop):
    task = """
from ipaddress import ip_address
from urllib.request import urlopen
import sys
for line in sys.stdin:
    host = ip_address(line.strip())
    assert host.version == 4 and host.packed[0] == 10
    try:
        with urlopen(f'http://{host}:3000/ready', timeout=2) as r:
            print(r.read(8).decode(), flush=True)
    except Exception:
        print('failed',flush=True)
"""
    while not (tmp / "target").exists():
        if stop.wait(0.05):
            return {}, 0
    counts = {}
    failed = 0
    cmd = ["docker", "exec", "-i", container(sub, "borg-reader"), "python3", "-I", "-B", "-c", task]
    with subprocess.Popen(cmd, text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as probe:
        try:
            while not stop.is_set():
                address, expected = (tmp / "target").read_text().split()
                assert expected in ("v1", "v2", "v4")
                probe.stdin.write(address + "\n")
                probe.stdin.flush()
                if probe.stdout.readline().strip() == expected:
                    counts[expected] = counts.get(expected, 0) + 1
                    if counts[expected] == 1:
                        (tmp / ("seen-" + expected)).touch()
                else:
                    failed += 1
                stop.wait(0.1)
        finally:
            probe.stdin.close()
            probe.wait(timeout=10)
    return counts, failed


def main():
    local()
    docker("image", "inspect", "--format", "{{.Id}}", IMAGE)
    gvisor = "runsc" in json.loads(docker("info", "--format", "{{json .Runtimes}}"))
    sub = "slab" + secrets.token_hex(8)
    project = "caloud-env-" + sub
    assert not docker("ps", "-aq", "--filter", "label=io.caloud.env=" + sub)
    for kind in ("volume", "network"):
        assert not docker(kind, "ls", "-q", "--filter", "name=" + project)
    print("isolated Docker fixture, runtime=" + ("runsc" if gvisor else "local Docker default"), flush=True)
    with ExitStack() as stack:
        tmp = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="caloud-slot-"))).resolve()
        (tmp / "id").write_text(sub)
        script = tmp / "compose-test"
        script.write_text("#!/bin/sh\nexec " + shlex.join([sys.executable, "-I", "-B", str(Path(__file__).resolve()),
                                                             "--compose"]) + ' "$@"\n')
        script.chmod(0o700)
        stack.callback(cleanup, sub)

        # Info: (20261231 - Luphia) FR-ENV-26 Docker Desktop 不可從主機直連內網 IP。探針從固定服務向候選 IP 發出 HTTP。
        class Probe(BaseHTTPRequestHandler):
            def do_GET(self):
                ok = False
                if self.path == "/ready":
                    host, version = (tmp / "candidate").read_text().split()
                    try:
                        ok = fetch(sub, "borg-reader", host) == version
                    except (RuntimeError, subprocess.SubprocessError):
                        pass
                self.send_response(200 if ok else 503)
                self.send_header("Content-Length", "0")
                self.end_headers()

            def log_message(self, *args):
                pass

        server = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 0), Probe))
        threading.Thread(target=server.serve_forever, daemon=True).start()
        stack.callback(server.shutdown)
        env = dict(os.environ, CALOUD_SLOT_LAB=sub, CALOUD_SLOT_TMP=str(tmp), CALOUD_SLOT_PROBE=str(server.server_port),
                   CALOUD_SLOT_INDEX=str(20 + secrets.randbelow(200)), CALOUD_SLOT_GVISOR=str(int(gvisor)))
        stop = threading.Event()
        with ThreadPoolExecutor(max_workers=1) as executor:
            observer = executor.submit(observe, sub, tmp, stop)
            try:
                subprocess.run(["cargo", "test", "--offline", "--locked", "-p", "caloud-runner", "--lib", "slot_compose_lab",
                                "--", "--ignored", "--nocapture"], cwd=ROOT, check=True, timeout=900, env=env)
            finally:
                stop.set()
                counts, failed = observer.result(timeout=15)
                print(f"live_http={counts} failures={failed}", flush=True)
        assert failed == 0 and set(counts) == {"v1", "v2", "v4"}


if __name__ == "__main__":
    if sys.argv[1:2] == ["--compose"]:
        compose(sys.argv[2:])
    else:
        main()
