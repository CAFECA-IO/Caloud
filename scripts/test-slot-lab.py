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
import time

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
    # Info: (20270102 - Luphia) FR-OPS-51 只允許盤點本批兩槽的服務標籤。
    if args[:3] == ["ps", "-a", "--filter"]:
        assert args[3] in ("label=com.docker.compose.project="+project, "label=com.docker.compose.project="+project+"-b")
        assert args[4:] == ["--format", 'service={{.Label "com.docker.compose.service"}}']
        listing = docker(*args)
        if listing:
            print(listing)
        return
    # Info: (20270101 - Luphia) FR-ENV-26 實際引擎查核限本輪合成卷、容器與映像。
    if os.environ.get("CALOUD_SLOT_WRITER") == "1" and args[0]!="compose":
        import re
        if args[0] == "ps":
            assert args[:4] == ["ps","-aq","--no-trunc","--filter"] and len(args)==5
            assert args[4] in ("label=io.caloud.env="+sub, "volume="+project+"_records", "volume="+project+"_history")
        elif args[0] == "volume":
            assert args[1:3]==["inspect","--format"] and set(args[4:])=={project+"_records", project+"_history"}
        elif args[0] == "image":
            assert args==["image","inspect","--format","{{.Id}}",IMAGE]
        elif args[0] == "start":
            assert len(args)==2 and re.fullmatch("[0-9a-f]{64}",args[1])
            assert docker("inspect","--format",'{{index .Config.Labels "io.caloud.env"}}',args[1])==sub
        elif args[0] == "exec":
            assert len(args)==5 and args[2:4] == ["/bin/sh", "-c"]
            assert args[1]==docker("inspect","--format","{{.Id}}",container(sub,"borg-node"))
            src = (ROOT/"crates/caloud-runner/src/envs/writer.rs").read_text()
            assert args[4] == src.split('const IDLE: &str = r#"',1)[1].split('"#;',1)[0]
            docker(*args)
            return
        elif args[0]=="posts":
            print(docker("exec",container(sub,"app"),"cat","/records/requests"))
            return
        elif args[0] == "history":
            print(docker("exec",container(sub,"app"),"cat","/records/history"))
            return
        elif args[0] == "block":
            if args[1]=="open":
                docker("run","--name",project+"-collision","-d","--pull=never","--network","none","--read-only",
                       "--cap-drop=ALL","--security-opt=no-new-privileges","--label","io.caloud.fixture="+sub,
                       "-v",project+"_records:/records",IMAGE,"sleep","180")
            else:
                docker("rm","-f",project+"-collision")
            return
        else:
            assert args[:3]==["container","inspect","--format"]
            known=set(docker("ps","-aq","--no-trunc","--filter","label=io.caloud.env="+sub).splitlines())
            known.update(docker("ps","-aq","--no-trunc","--filter","label=io.caloud.fixture="+sub).splitlines())
            assert args[4:] and set(args[4:])<=known
        print(docker(*args))
        return
    assert args[0:2] == ["compose", "-p"] and args[2] in (project, project + "-b")
    assert Path(args[4]).resolve() == (folder / "envs" / sub).resolve()
    assert args[9] in ("up", "ps", "stop", "rm", "start", "down", "config")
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
    ids.extend(docker("ps", "-aq", "--filter", "label=io.caloud.fixture=" + sub).splitlines())
    if ids:
        docker("rm", "-f", *ids)
    project = "caloud-env-" + sub
    if docker("network", "ls", "-q", "--filter", "label=com.docker.compose.project=" + project):
        docker("network", "rm", project)
    for v in docker("volume", "ls", "-q", "--filter", "label=com.docker.compose.project=" + project).splitlines():
        assert v in {project+"_"+name for name in ("ledger","records","history")}
        docker("volume", "rm", v)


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


def writer_edge(stack, sub, tmp, env):
    # Info: (20270101 - Luphia) FR-DOM-04 只轉接兩個槽位。壞候選對控制面健康檢查回 502。
    class Relay(BaseHTTPRequestHandler):
        def send(self, data=None):
            from ipaddress import ip_address
            addr = ip_address((tmp / "slots").read_text().split()[self.server.slot])
            assert addr.version == 4 and addr.packed[0] == 10
            command = ("import urllib.request; "
                       f"print(urllib.request.urlopen('http://{addr}:3000/ready',data={data!r},timeout=3).read().decode())")
            value = docker("exec", container(sub, "borg-reader"), "python3","-I","-B","-c",command)
            assert value in ("v1","v2","v3","v4","v6")
            self.send_response(502 if value=="v3" and data is None else 200)
            self.send_header("Content-Length",str(len(value)))
            self.end_headers()
            self.wfile.write(value.encode())

        def do_GET(self):
            self.send()

        def do_POST(self):
            size=int(self.headers["Content-Length"])
            assert 1 <= size <= 12
            data=self.rfile.read(size)
            assert data.isdigit()
            self.send(data)

        def log_message(self,*args):
            pass

    for i in (0,1):
        adapter = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 0), Relay))
        adapter.slot=i
        threading.Thread(target=adapter.serve_forever,daemon=True).start()
        stack.callback(adapter.shutdown)
        env["CALOUD_SLOT_"+"AB"[i]]=str(adapter.server_port)
    args=["cargo","test","--offline","--locked"]
    subprocess.run([*args,"-p","caloud-runner","--lib","--no-run"],cwd=ROOT,check=True,env=env,timeout=900)
    proc=subprocess.Popen([*args,"-p","caloud-api","--lib","isolated_writer_edge","--","--ignored","--nocapture"],cwd=ROOT,env=env,start_new_session=True)

    def finish():
        if proc.poll() is None:
            import signal
            os.killpg(proc.pid,signal.SIGTERM)
            proc.wait(timeout=15)

    stack.callback(finish)
    end=time.monotonic()+600
    while not (tmp/"edge-ready").exists():
        assert proc.poll() is None and time.monotonic()<end
        time.sleep(0.05)
    subprocess.run([*args,"-p","caloud-runner","--lib","slot_compose_lab","--","--ignored","--nocapture"],cwd=ROOT,check=True,env=env,timeout=300)
    assert proc.wait(timeout=30)==0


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
                   CALOUD_SLOT_INDEX=str(20 + secrets.randbelow(200)), CALOUD_SLOT_GVISOR=str(int(gvisor)),
                   CALOUD_SLOT_WRITER=str(int("--writer" in sys.argv)))
        if "--writer" in sys.argv:
            writer_edge(stack,sub,tmp,env)
            return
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
