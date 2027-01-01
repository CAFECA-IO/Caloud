#!/usr/bin/env python3
# Info: (20261231 - Luphia) FR-ENV-06 只使用本機 Docker、合成資料和記憶體 S3。
from collections import Counter
from contextlib import ExitStack
import hashlib
import io
import re
import json
import logging
import os
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile
from threading import Thread
from urllib.parse import parse_qs

import boto3
from moto.server import DomainDispatcherApplication, MotoRequestHandler, create_backend_app
from werkzeug.serving import make_server

ROOT = Path(__file__).resolve().parents[1]
IMAGE = "python@sha256:632b142d1919e68b62ff253ce73cec78dc0ea7ae7809f096f50e36311ac3d0b2"
BUCKET = "caloud-backups"


def docker(*args):
    return subprocess.check_output(["docker", *args], text=True, timeout=90).strip()


# Info: (20270101 - Luphia) FR-ENV-06 五服務版只建立合成資料。程式不接受卷名、真實來源或 S3 位址。
def layout(site, script):
    mounts = {"app": ["site:/data", "control:/control"]}
    if site:
        mounts["app"] += ["evidence:/evidence", "orders:/orders:ro", "rewards:/rewards:ro",
                          "outbox:/outbox", "extra:/extra", "seed:/seed", "init:/init"]
        mounts.update({
            "legacy": ["old-data:/data", "seed:/seed:ro", "old-history:/before", "init:/init:ro"],
            "cron": [],
            "producer": ["engine:/engine:ro", "boot:/boot", "seats:/seats", "producer:/chain"],
            "reader": ["engine:/engine:ro", "boot:/boot:ro", "reader:/chain"],
        })
    jobs = {name: "import time; time.sleep(900)" for name in mounts}
    jobs["app"] = script
    if site:
        jobs["reader"] = "open('/chain/history', 'wb').truncate(256 << 20); import time; time.sleep(900)"
        jobs["producer"] = """from pathlib import Path
import time
open('/chain/history', 'wb').truncate(256 << 20)
while not Path('/chain/finish').exists():
    Path('/chain/writing').write_text(str(time.monotonic_ns()))
    time.sleep(0.003)
Path('/chain/stable').touch()
time.sleep(900)
"""
    volumes = {m.split(":")[0]: {} for service in mounts.values() for m in service}
    assert len(volumes) == (16 if site else 2)
    return mounts, jobs, volumes


# Info: (20270101 - Luphia) FR-ENV-06 Moto 不會強制檢查臨時角色。從收件端以獨立 SDK 查核每個測試請求。
def verify_sts(environ):
    from botocore.auth import S3SigV4Auth
    from botocore.awsrequest import AWSRequest
    from botocore.credentials import Credentials
    method = environ["REQUEST_METHOD"]
    purpose = {"PUT": 1, "GET": 2, "DELETE": 3}[method]
    supplied = environ["HTTP_AUTHORIZATION"]
    token = environ["HTTP_X_AMZ_SECURITY_TOKEN"]
    match = re.fullmatch(rf"session\+{purpose}/([1-9]\d*)", token)
    assert match and re.fullmatch(rf"/{BUCKET}/caloud/v1/[0-9a-f]{{32}}/\d{{8}}", environ["PATH_INFO"])
    serial = match[1]
    key_id = f"ASIATEST{purpose}{serial}"
    credentials = Credentials(key_id, "test-only-secret-" + serial, token)
    date = environ["HTTP_X_AMZ_DATE"]
    content = environ["HTTP_X_AMZ_CONTENT_SHA256"]
    headers = {"Host": environ["HTTP_HOST"], "X-Amz-Date": date, "X-Amz-Content-SHA256": content,
               "X-Amz-Security-Token": token}
    query = environ["QUERY_STRING"]
    if method == "PUT":
        assert not query and environ["HTTP_IF_NONE_MATCH"] == "*"
        headers["If-None-Match"] = "*"
        size = int(environ["CONTENT_LENGTH"])
        assert 0 < size <= 8 << 20
        body = environ["wsgi.input"].read(size)
        assert len(body) == size and hashlib.sha256(body).hexdigest() == content
        environ["wsgi.input"] = io.BytesIO(body)
    else:
        assert re.fullmatch(r"versionId=[a-f0-9-]{36}", query)
        assert hashlib.sha256(b"").hexdigest() == content
    request = AWSRequest(method=method, url=f'http://{headers["Host"]}{environ["PATH_INFO"]}?{query}', headers=headers)
    request.context["timestamp"] = date
    signer = S3SigV4Auth(credentials, "s3", "ap-east-2")
    text = signer.string_to_sign(request, signer.canonical_request(request))
    names = signer.signed_headers(signer.headers_to_sign(request))
    expected = (f"AWS4-HMAC-SHA256 Credential={key_id}/{signer.credential_scope(request)}, "
                f"SignedHeaders={names}, Signature={signer.signature(text, request)}")
    assert supplied == expected
    return method


def main():
    if not __debug__ or sys.argv[1:] not in ([], ["--site"]):
        raise SystemExit("use python3 -I -B scripts/test-backup-lab.py [--site]")
    site = bool(sys.argv[1:])
    url = os.environ.get("DOCKER_HOST") or docker("context", "inspect", "--format", "{{.Endpoints.docker.Host}}")
    if not url.startswith("unix:///"):
        raise SystemExit("local Docker socket required")
    docker("image", "inspect", "--format", "{{.Id}}", IMAGE)
    sub = "m804" + secrets.token_hex(10)
    project = "caloud-env-" + sub
    logging.getLogger("werkzeug").setLevel(logging.ERROR)
    with ExitStack() as cleanup:
        # Info: (20270101 - Luphia) FR-ENV-06 於本機儲存端計數，避免為驗證次數又下載一次封存。
        app = DomainDispatcherApplication(create_backend_app)
        reads = Counter()
        signed = Counter()
        prefix = f"/{BUCKET}/"

        def track(environ, respond):
            path = environ["PATH_INFO"]
            if site and path.startswith(prefix) and path != prefix:
                signed[verify_sts(environ)] += 1
            if environ["REQUEST_METHOD"] == "GET" and path.startswith(prefix) and path != prefix:
                versions = parse_qs(environ["QUERY_STRING"]).get("versionId", [])
                reads[path[len(prefix):], tuple(versions)] += 1
            return app(environ, respond)

        server = make_server("127.0.0.1", 0, track, request_handler=MotoRequestHandler)
        worker = Thread(target=server.serve_forever, daemon=True)
        worker.start()
        cleanup.callback(server.server_close)
        cleanup.callback(worker.join)
        cleanup.callback(server.shutdown)
        host, port = server.server_address
        assert host == "127.0.0.1"
        client = boto3.client("s3", region_name="us-east-1", endpoint_url=f"http://127.0.0.1:{port}",
                              aws_access_key_id="test", aws_secret_access_key="test")
        client.create_bucket(Bucket=BUCKET)
        client.put_bucket_versioning(Bucket=BUCKET, VersioningConfiguration={"Status": "Enabled"})
        block = b"synthetic-site-file" * 300000
        script = """from pathlib import Path
import time, os
Path('/data/archive').write_bytes(b'synthetic-site-file' * 300000)
Path('/control/sample').write_bytes(b'synthetic-test-credential')
os.chown('/control/sample',1000,1000)
os.chmod('/control/sample',0o400)
with open('/data/sparse', 'wb') as f: f.truncate(16 << 20)
time.sleep(600)
"""
        # Info: (20261231 - Luphia) FR-ENV-06 讓 Compose 產生真實的實體名稱、擁有者與設定摘要。
        folder = Path(cleanup.enter_context(tempfile.TemporaryDirectory(prefix="caloud-backup-")))
        conf = folder / "compose.json"
        mounts, jobs, volumes = layout(site, script)
        services = {name: {"image": IMAGE, "volumes": paths} for name, paths in mounts.items()}
        containers = {name: dict(cfg, platform="linux/amd64", read_only=True, labels={"io.caloud.env": sub},
                                command=["python3", "-I", "-B", "-c", jobs[name]]) for name, cfg in services.items()}
        if site:
            for name in ("legacy", "cron"):
                containers[name]["depends_on"] = ["app"]
        conf.write_text(json.dumps({"services": containers, "volumes": volumes,
                                    "networks": {"default": {"name": project, "internal": True}}}))
        compose = ["compose", "--project-name", project, "--env-file", "/dev/null", "-f", str(conf)]
        assert not docker("volume", "ls", "-q", "--filter", "name=" + project)
        assert not docker("ps", "-qa", "--filter", "label=com.docker.compose.project=" + project)
        assert not docker("network", "ls", "-q", "--filter", "name=" + project)
        cleanup.callback(docker, *compose, "down", "-v", "--timeout", "1")
        docker(*compose, "up", "-d", "--no-build", "--pull", "never")
        def instances():
            return {name: docker(*compose, "ps", "-q", name) for name in services}

        before = instances()
        assert all(len(c) == 64 for c in before.values())
        cid = before["app"]
        assert docker("network", "inspect", "--format", "{{.Internal}}", project) == "true"
        live = []
        for name, instance in before.items():
            ip = docker("inspect", "--format", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", instance)
            assert docker("inspect", "--format", '{{index .Config.Labels "io.caloud.env"}}', instance) == sub
            live.append({"name": name, "ip": ip, "image": IMAGE})
        assert len({s["ip"] for s in live}) == len(services)

        def check_live():
            assert instances() == before
            for c in before.values():
                assert docker("inspect", "--format", "{{.State.Running}} {{.RestartCount}}", c) == "true 0"
            assert docker("exec", cid, "sha256sum", "/data/archive").split()[0] == hashlib.sha256(block).hexdigest()
            assert docker("exec", cid, "stat", "-c", "%a %u", "/control/sample") == "400 1000"
        docker("exec", cid, "sh", "-ec", "for n in $(seq 1 15); do test ! -f /data/sparse || exit 0; sleep 1; done; exit 1")
        check_live()
        def run(phase=None):
            env = {k: v for k, v in os.environ.items() if not k.startswith(("CALOUD_", "AWS_"))}
            env.update(CALOUD_LAB_PORT=str(port), CALOUD_LAB_SUB=sub, CALOUD_LAB_IP=live[0]["ip"],
                       AWS_CONFIG_FILE="/dev/null", AWS_SHARED_CREDENTIALS_FILE="/dev/null", AWS_EC2_METADATA_DISABLED="true")
            if phase:
                env.update(CALOUD_LAB_LAYOUT=phase, CALOUD_LAB_INSTANCES=json.dumps(live),
                           CALOUD_LAB_COMPOSE=json.dumps({"services": services, "volumes": volumes}))
            subprocess.run(["cargo", "test", "--offline", "--locked", "-p", "caloud-api", "--lib",
                            "isolated_docker_s3_roundtrip", "--", "--ignored", "--nocapture"],
                           cwd=ROOT, check=True, env=env, timeout=900)
            check_live()

        if site:
            # Info: (20270101 - Luphia) FR-ENV-06 兩輪各用全新合成控制面，失敗的工作不得留下版本或還原點。
            for name in ("reader", "producer"):
                assert docker("exec", before[name], "stat", "-c", "%s", "/chain/history") == str(256 << 20)
            run("writing")
            assert not client.list_object_versions(Bucket=BUCKET).get("Versions")
            docker("exec", before["producer"], "sh", "-ec",
                   "touch /chain/finish; for i in $(seq 1 10); do test ! -f /chain/stable || exit 0; sleep 1; done; exit 1")
            run("frozen")
        else:
            run()
        versions = client.list_object_versions(Bucket=BUCKET).get("Versions", [])
        assert len(versions) == 3
        if site:
            assert all(v["VersionId"] != "null" for v in versions)
            expected = {(obj["Key"], (obj["VersionId"],)) for obj in versions}
            assert all(reads[item] == 2 for item in expected)
            # Info: (20270101 - Luphia) FR-ENV-06 兩次獨立演練，各有一個設定測試物件，讀回一次即移除。
            probes = set(reads) - expected
            assert len(probes) == 2
            assert signed == Counter(PUT=len(expected)+4, GET=2*len(expected)+2, DELETE=2)
            print(f"temporary_role_requests={sum(signed.values())} independently_verified=true")
            assert all(len(version) == 1 and reads[key, version] == 1 for key, version in probes)
            print(f"services={len(before)} volumes={len(volumes)} versions={len(versions)} reads_per_version=2 original_restarts=0")
            return
        for obj in versions:
            assert obj["VersionId"] != "null"
            payload = client.get_object(Bucket=BUCKET, Key=obj["Key"], VersionId=obj["VersionId"])["Body"].read()
            assert b"synthetic-test-credential" not in payload and b"synthetic-site-file" not in payload
        print("isolated_restore=verified versions=3 original_restarts=0 original_unchanged=true")


if __name__ == "__main__":
    main()
