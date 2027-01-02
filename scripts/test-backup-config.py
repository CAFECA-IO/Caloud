"""Info: (20270101 - Luphia) FR-ENV-06 只使用合成執行設定及本機 scratch 建置。"""
import base64
import json
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
ENV = {"PATH": os.environ["PATH"], "HOME": os.environ["HOME"], "COMPOSE_DISABLE_ENV_FILE": "1"}
if not __debug__ or set(sys.argv[1:]) - {"--local-build", "--binary"}:
    raise SystemExit("use python3 -I -B scripts/test-backup-config.py [--local-build] [--binary]")


def run(work, args, extra=None):
    return subprocess.run(args, env={**ENV, **(extra or {})}, cwd=work, timeout=90, capture_output=True, text=True)


def put(root, name, value):
    file = root / name
    file.parent.mkdir(mode=0o700, exist_ok=True, parents=True)
    file.write_text(value)
    return file


def lab(root):
    cfg = root / "repo"
    for name in ("deploy/docker-compose.yml", "deploy/backup-secret.yml", "deploy/backup-sts.yml", "deploy/backup-borg.yml",
                 "deploy/backup-identity.yml", ".dockerignore"):
        put(cfg, name, (ROOT / name).read_text())
    key = base64.b64encode(bytes([1]) * 32).decode()
    backup = base64.b64encode(bytes([2]) * 32).decode()
    original = put(root, "private/settings", "CALOUD_MASTER_KEY=" + key + "\n")
    secret = put(root, "private/recovery", backup + "\n")
    values = {"CONTROL_ENV_PATH": str(original), "RECOVERY_FILE_PATH": str(secret),
              "CONTROL_IMAGE": "example.invalid/local/control@sha256:" + "c" * 64,
              "CALOUD_BACKUP_ACCESS": "inspect:" + "b" * 64}
    markers = [".env", "deploy/.env", "nested/demo.pem", "crates/demo/.env",
               "web/nested/.env.local", "web/site.key", "web/proxy.env",
               "web/nested/.secrets/secret", "crates/.aws/config", "crates/key.p12",
               "crates/db.sqlite3", "web/dump.db-wal", "crates/token.secret", "control-secret", "crates/a/src/original-backup",
               "crates/a/src/blobs/recovery.json", "web/ds/secrets.js.env", "crates/a/src/secrets/example.rs",
               "crates/a/src/.aws/hidden.rs", "crates/a/src/.env.test.rs", "web/ds/.env.backup.js"]
    for marker in markers:
        put(cfg, marker, "DECOY=never-inherit\n")
    args = ["docker", "compose", "--profile", "relay", "-f", "deploy/docker-compose.yml",
            "-f", "deploy/backup-secret.yml", "config", "--format", "json"]
    result = run(cfg, args, values)
    assert result.returncode == 0, "Compose needs !override and !reset support"
    assert backup not in result.stdout and "never-inherit" not in result.stdout
    model = json.loads(result.stdout)
    control = model["services"]["caloud"]
    assert "build" not in control and control["image"] == values["CONTROL_IMAGE"] and control["pull_policy"] == "never"
    assert control["environment"]["CALOUD_MASTER_KEY"] == key
    assert control["environment"].get("CALOUD_BACKUP_KEY_FILE") == "/run/secrets/caloud_backup_key"
    assert "CALOUD_BACKUP_KEY" not in control["environment"]
    assert [s["source"] for s in control["secrets"]] == ["caloud_backup_key"]
    assert model["secrets"]["caloud_backup_key"]["file"] == str(secret)
    relay = model["services"]["relay"]
    assert "secrets" not in relay and "BACKUP" not in json.dumps(relay) and key not in json.dumps(relay)
    for variable in values:
        assert run(cfg, args, {k: v for k, v in values.items() if k != variable}).returncode != 0
    print("control-only Compose mount, no build/relay inheritance, four missing inputs blocked")
    # Info: (20270101 - Luphia) FR-ENV-06 掛整個專屬目錄，工作負載檔原子換檔後不會釘住舊 inode。
    token_root = root / "oidc"
    cmd = [*args[:-3], "-f", "deploy/backup-sts.yml", *args[-3:]]
    assert run(cfg, cmd, values).returncode != 0
    profile = {"bucket": "caloud-synthetic-backup", "subject": "caloud-backup", "audience": "sts.amazonaws.com",
               "issuer": "https://issuer.example.org",
               **{k: "arn:aws:iam::123456789012:role/" + k for k in ("write", "read", "retire")}}
    text = put(token_root, "profile.json", json.dumps(profile))
    claims = {"iss": profile["issuer"], "sub": profile["subject"], "aud": profile["audience"], "exp": int(time.time()) + 600}
    jwt = "dGVzdA." + base64.urlsafe_b64encode(json.dumps(claims).encode()).decode().rstrip("=") + ".dGVzdA"
    token = put(token_root, "token", jwt)
    rendered = run(cfg, cmd, {**values, "BACKUP_STS_DIR": str(token_root)})
    assert rendered.returncode == 0 and jwt not in rendered.stdout
    services = json.loads(rendered.stdout)["services"]
    assert str(token_root) not in json.dumps(services["relay"]) and "BACKUP" not in json.dumps(services["relay"])
    mounts = [v for v in services["caloud"]["volumes"] if v["target"] == "/run/caloud-sts"]
    assert len(mounts) == 1 and mounts[0]["read_only"] and mounts[0]["source"] == str(token_root)
    assert services["caloud"]["environment"]["CALOUD_BACKUP_TOKEN_FILE"] == "/run/caloud-sts/token"
    # Info: (20270101 - Luphia) FR-ENV-06 簽發來源、控制卷與鏈的固定值限控制面，不能繼承至轉接服務。
    def b64(data):
        return base64.urlsafe_b64encode(data).decode().rstrip("=")
    station = {"v": 2, "generation": 1, "environment": "production", "purpose": "pilot",
               "project": "site-a", "volume": "site-data", "origin": "https://site.example.test",
               "rpId": "site.example.test", "custodians": [b64(bytes([n]) * 32) for n in (6, 7)]}
    pins = {"project": "test-project", "chain": 13303498, "genesis": "0x" + "5"*64,
            "genesis_file": "6"*64, "height": 17, "block": "0x" + "7"*64,
            "station": b64(json.dumps(station).encode()), "supply": "a"*64, "audit_count": 1,
            "audit_hash": "b"*64, "contracts": {"0x" + format(i, "040x"): "f"*64 for i in range(1, 25)},
            "factory_tx": "0x" + "8"*64, "reward_tx": "0x" + "9"*64}
    borg = put(root, "private/checkpoint.json", json.dumps(pins))
    stack = [*cmd[:-3], "-f", "deploy/backup-borg.yml", *cmd[-3:]]
    combo = {**values, "BACKUP_STS_DIR": str(token_root)}
    assert run(cfg, stack, combo).returncode != 0
    check_mount = run(cfg, stack, {**combo, "BACKUP_BORG_FILE_PATH": str(borg)})
    assert check_mount.returncode == 0 and pins["station"] not in check_mount.stdout
    result = json.loads(check_mount.stdout)
    only = result["services"]["caloud"]
    assert {s["source"] for s in only["secrets"]} == {"caloud_backup_key", "caloud_backup_borg"}
    assert only["environment"]["CALOUD_BACKUP_BORG_FILE"] == "/run/secrets/caloud_backup_borg"
    assert result["secrets"]["caloud_backup_borg"]["file"] == str(borg)
    assert "secrets" not in result["services"]["relay"] and "BACKUP" not in json.dumps(result["services"]["relay"])
    print("isolated OIDC directory and Borg pins, no relay access")
    # Info: (20270102 - Luphia) FR-ENV-06 僅將公開鑰單檔交給控制面。
    public = put(root, "public/identity.json", "DECOY=public-key-only")
    identity_stack = [*stack[:-3], "-f", "deploy/backup-identity.yml", *stack[-3:]]
    bound = {**combo, "BACKUP_BORG_FILE_PATH": str(borg)}
    assert run(cfg, identity_stack, bound).returncode != 0
    check = run(cfg, identity_stack, {**bound, "BACKUP_PUBLIC_JWK_PATH": str(public)})
    assert check.returncode == 0 and "DECOY" not in check.stdout
    result = json.loads(check.stdout)
    only = result["services"]["caloud"]
    assert {s["source"] for s in only["secrets"]} == {"caloud_backup_key", "caloud_backup_borg", "caloud_backup_public_jwk"}
    assert only["environment"]["CALOUD_BACKUP_PUBLIC_JWK_FILE"] == "/run/secrets/caloud_backup_public_jwk"
    assert result["secrets"]["caloud_backup_public_jwk"]["file"] == str(public)
    assert "secrets" not in result["services"]["relay"] and "BACKUP" not in json.dumps(result["services"]["relay"])
    print("public JWK file mounted on control only")
    if "--binary" in sys.argv:
        check = [str(Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")).resolve() / "debug/caloud"), "--check-backup-config"]
        local = {"CALOUD_MASTER_KEY": key, "CALOUD_BACKUP_KEY_FILE": str(secret),
                 "CALOUD_BACKUP_ACCESS": values["CALOUD_BACKUP_ACCESS"]}
        for change, expected in [({}, True), ({"CALOUD_BACKUP_KEY": backup}, False),
                                 ({"CALOUD_MASTER_KEY": backup}, False),
                                 ({"CALOUD_BACKUP_KEY_FILE": str(root / "missing")}, False),
                                 ({"CALOUD_BACKUP_ACCESS": "once:bad"}, False)]:
            proc = run(root, check, {**local, **change})
            assert (proc.returncode == 0) == expected, (list(change), proc.returncode)
            assert all(x not in proc.stdout + proc.stderr for x in [key, backup, str(root)])
        identity = {"CALOUD_BACKUP_STS_FILE": str(text), "CALOUD_BACKUP_TOKEN_FILE": str(token)}
        def test(expected, override=None):
            proc = run(root, check, {**local, **identity, **(override or {})})
            assert (proc.returncode == 0) == expected, proc.returncode
            assert all(x not in proc.stdout + proc.stderr for x in [key, backup, jwt, str(root), profile["issuer"]])
        test(True)
        test(False, {"CALOUD_BACKUP_ACCESS": "once:" + "b" * 64 + ":" + "d" * 64})
        test(True, {"CALOUD_BACKUP_BORG_FILE": str(borg)})
        borg.chmod(0o640)
        test(False, {"CALOUD_BACKUP_BORG_FILE": str(borg)})
        borg.chmod(0o600)
        borg.write_text(json.dumps({**pins, "contracts": {}}))
        test(False, {"CALOUD_BACKUP_BORG_FILE": str(borg)})
        token.chmod(0o644)
        test(False)
        token.chmod(0o600)
        test(True)
        (root / "link").symlink_to(token)
        test(False, {"CALOUD_BACKUP_TOKEN_FILE": str(root / "link")})
        token.write_text("invalid")
        test(False)
        assert not (root / "data").exists()
        print("startup configuration tested without database, daemon or network")
    if "--local-build" in sys.argv:
        assert run(cfg, ["docker", "context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).stdout.startswith("unix://")
        rules = (ROOT / "Dockerfile").read_text().split("RUN cargo build", 1)[0].splitlines()
        copies = [step for step in rules if step.startswith("COPY ")]
        assert copies and all("COPY . " not in step for step in copies)
        # Info: (20270101 - Luphia) FR-ENV-06 同時測試建置內容邊界與 Dockerfile 實際會複製的內容。
        inputs = ["Cargo.toml", "Cargo.lock", "crates/a/src/lib.rs", "crates/caloud-core/migrations/fixture.sql",
                  "crates/a/Cargo.toml", "scripts/runner-setup.sh", "web/ds/style.css", "crates/a/build.rs",
                  "crates/caloud-runner/src/transfer/snapshot.py", "crates/caloud-runner/src/transfer/borg.py",
                  "crates/caloud-runner/src/transfer/borg.c", "crates/a/src/b/c/d.rs", "web/index.html"]
        for name in inputs:
            put(cfg, name, "build_input")
        for what, steps in [("context", ["COPY . ."]), ("build", copies)]:
            out = root / what
            put(cfg, "Dockerfile", "\n".join(["FROM scratch", *steps, ""]))
            built = run(cfg, ["docker", "build", "--no-cache", "--pull=false", "--network=none",
                              "--output", "type=local,dest=" + str(out), "."])
            if built.returncode:
                raise SystemExit("Local scratch build unavailable: " + built.stderr[-280:])
            found = set(p.relative_to(out).as_posix() for p in out.rglob("*") if p.is_file())
            assert found == set(inputs), found.symmetric_difference(inputs)
            print(f"scratch {what} contains {len(inputs)} required inputs and 0/{len(markers)} decoys")


os.umask(0o077)
with tempfile.TemporaryDirectory() as folder:
    lab(Path(folder).resolve())
