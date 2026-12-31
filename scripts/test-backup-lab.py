#!/usr/bin/env python3
# Info: (20261231 - Luphia) FR-ENV-06 只使用本機 Docker、合成資料和記憶體 S3。
from contextlib import ExitStack
import hashlib
import json
import logging
import os
from pathlib import Path
import secrets
import subprocess
import tempfile

import boto3
from moto.server import ThreadedMotoServer

ROOT = Path(__file__).resolve().parents[1]
IMAGE = "python@sha256:632b142d1919e68b62ff253ce73cec78dc0ea7ae7809f096f50e36311ac3d0b2"
BUCKET = "caloud-backups"


def docker(*args):
    return subprocess.check_output(["docker", *args], text=True, timeout=90).strip()


def main():
    url = os.environ.get("DOCKER_HOST") or docker("context", "inspect", "--format", "{{.Endpoints.docker.Host}}")
    if not url.startswith("unix:///"):
        raise SystemExit("local Docker socket required")
    docker("image", "inspect", "--format", "{{.Id}}", IMAGE)
    sub = "m804" + secrets.token_hex(10)
    project = "caloud-env-" + sub
    logging.getLogger("werkzeug").setLevel(logging.ERROR)
    with ExitStack() as cleanup:
        server = ThreadedMotoServer(ip_address="127.0.0.1", port=0, verbose=False)
        server.start()
        cleanup.callback(server.stop)
        host, port = server.get_host_and_port()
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
        conf.write_text(json.dumps({
            "services": {"app": {"image": IMAGE, "platform": "linux/amd64", "read_only": True,
                                 "labels": {"io.caloud.env": sub}, "volumes": ["site:/data", "control:/control"],
                                 "command": ["python3", "-I", "-B", "-c", script]}},
            "volumes": {"site": {}, "control": {}},
            "networks": {"default": {"name": project, "internal": True}}
        }))
        compose = ["compose", "--project-name", project, "--env-file", "/dev/null", "-f", str(conf)]
        assert not docker("volume", "ls", "-q", "--filter", "name=" + project)
        assert not docker("ps", "-qa", "--filter", "label=com.docker.compose.project=" + project)
        assert not docker("network", "ls", "-q", "--filter", "name=" + project)
        cleanup.callback(docker, *compose, "down", "-v", "--timeout", "1")
        docker(*compose, "up", "-d", "--no-build", "--pull", "never")
        cid = docker(*compose, "ps", "-q", "app")
        ip = docker("inspect", "--format", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", cid)
        assert docker("network", "inspect", "--format", "{{.Internal}}", project) == "true"
        descr = json.loads(docker(*compose, "ps", "-a", "--format", "json"))
        assert descr["Service"] == "app" and descr["Image"] == IMAGE, descr["Image"]

        def check_live():
            assert docker("inspect", "--format", "{{.State.Running}} {{.RestartCount}}", cid) == "true 0"
            assert docker("exec", cid, "sha256sum", "/data/archive").split()[0] == hashlib.sha256(block).hexdigest()
            assert docker("exec", cid, "stat", "-c", "%a %u", "/control/sample") == "400 1000"
        docker("exec", cid, "sh", "-ec", "for n in $(seq 1 15); do test ! -f /data/sparse || exit 0; sleep 1; done; exit 1")
        check_live()
        subprocess.run(["cargo", "test", "--offline", "--locked", "-p", "caloud-api", "--lib",
                        "isolated_docker_s3_roundtrip", "--", "--ignored", "--nocapture"], cwd=ROOT, check=True,
                       env=dict(os.environ, CALOUD_LAB_PORT=str(port), CALOUD_LAB_SUB=sub, CALOUD_LAB_IP=ip), timeout=900)
        check_live()
        versions = client.list_object_versions(Bucket=BUCKET).get("Versions", [])
        assert len(versions) == 3
        for obj in versions:
            assert obj["VersionId"] != "null"
            payload = client.get_object(Bucket=BUCKET, Key=obj["Key"], VersionId=obj["VersionId"])["Body"].read()
            assert b"synthetic-test-credential" not in payload and b"synthetic-site-file" not in payload
        print("isolated_restore=verified versions=3 original_restarts=0 original_unchanged=true")


if __name__ == "__main__":
    main()
