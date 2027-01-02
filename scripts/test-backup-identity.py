"""Info: (20270102 - Luphia) FR-ENV-06 合成權杖與真實控制面啟動檢查。無網路、資料庫、AWS 或 Docker。"""
import base64
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time

if not __debug__:
    raise SystemExit("tests require assertions")

PROJECT = Path(__file__).resolve().parents[1]
BINARY = Path(os.environ.get("CARGO_TARGET_DIR", PROJECT / "target")).resolve() / "debug/caloud"
ORIGIN = "https://control.example.org"
BUCKET = "test-only-backup-store"
DEST = hashlib.sha256(f"https://s3.ap-east-2.amazonaws.com\nap-east-2\n{BUCKET}".encode()).hexdigest()


def compact(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":")).encode()


def b64(data):
    return base64.urlsafe_b64encode(data).rstrip(b"=")


def run(root, args, data=None, extra=None):
    return subprocess.run(args, cwd=root, env={"PATH": os.environ["PATH"], "HOME": str(root), **(extra or {})},
                          input=data, capture_output=True, timeout=30)


def main(root):
    key = root / "only-for-this-test.pem"
    public = root / "public.json"
    token = root / "token"
    profile = root / "profile.json"
    backup = root / "recovery"
    master = base64.b64encode(os.urandom(32)).decode()
    backup.write_bytes(base64.b64encode(os.urandom(32)))
    assert run(root, ["openssl", "genrsa", "-out", str(key), "3072"]).returncode == 0
    mod = run(root, ["openssl", "rsa", "-noout", "-modulus", "-in", str(key)])
    assert mod.returncode == 0 and mod.stdout.startswith(b"Modulus=")
    n = b64(bytes.fromhex(mod.stdout.split(b"=")[1].decode())).decode()
    jwk = {"kty": "RSA", "n": n, "e": "AQAB"}
    kid = b64(hashlib.sha256(compact(jwk)).digest()).decode()
    public.write_bytes(json.dumps(jwk, indent=2).encode())
    issuer = ORIGIN + "/backup-identity/" + kid
    sub = "caloud:backup:" + kid
    policy = {"issuer": issuer, "subject": sub, "audience": "sts.amazonaws.com", "bucket": BUCKET,
              **{role: "arn:aws:iam::123456789012:role/" + role for role in ("write", "read", "retire")}}
    profile.write_bytes(compact(policy))
    base = {"CALOUD_PUBLIC_ORIGIN": ORIGIN, "CALOUD_BACKUP_PUBLIC_JWK_FILE": str(public)}
    live = {**base, "CALOUD_BACKUP_ACCESS": "once:" + "f"*64 + ":" + DEST, "CALOUD_MASTER_KEY": master,
            "CALOUD_BACKUP_KEY_FILE": str(backup), "CALOUD_BACKUP_STS_FILE": str(profile), "CALOUD_BACKUP_TOKEN_FILE": str(token)}
    now = int(time.time())
    head = {"alg": "RS256", "typ": "JWT", "kid": kid}
    body = {"iss": issuer, "aud": policy["audience"], "sub": sub, "exp": now + 600, "iat": now, "nbf": now}

    def issue(h=None, c=None):
        request = b64(compact({**head, **(h or {})})) + b"." + b64(compact({**body, **(c or {})}))
        signed = run(root, ["openssl", "dgst", "-sha256", "-sign", str(key)], request)
        assert signed.returncode == 0
        new = root / "new"
        new.write_bytes(request + b"." + b64(signed.stdout))
        os.replace(new, token)

    results = []

    def check(settings, expected):
        result = run(root, [str(BINARY), "--check-backup-config"], extra=settings)
        assert result.returncode == (0 if expected else 1), len(results)
        if expected:
            assert b"BACKUP_CONFIG_OK" in result.stdout
        for value in (str(root).encode(), master.encode(), backup.read_bytes(), token.read_bytes(), key.read_bytes(), kid.encode(), n.encode()):
            assert value not in result.stdout + result.stderr
        results.append(expected)

    issue()
    check({}, True)
    check(base, True)
    check({**base, "CALOUD_BACKUP_ACCESS": "off"}, True)
    check({**base, "CALOUD_BACKUP_ACCESS": "inspect:" + "f"*64}, True)
    check({"CALOUD_BACKUP_PUBLIC_JWK_FILE": str(public)}, False)
    check(live, True)
    for name in ("PUBLIC_JWK_FILE", "TOKEN_FILE", "STS_FILE", "KEY_FILE"):
        check({k: v for k, v in live.items() if k != "CALOUD_BACKUP_" + name}, False)
    check({k: v for k, v in live.items() if k not in ("CALOUD_BACKUP_TOKEN_FILE", "CALOUD_BACKUP_STS_FILE")}, False)
    for bad in ("http://control.example.org", ORIGIN + "/", ORIGIN + ":443", ORIGIN + "/other", "https://user@control.example.org",
                "https://127.0.0.1", "https://localhost", ORIGIN + "?foo", ORIGIN + "#foo"):
        check({**base, "CALOUD_PUBLIC_ORIGIN": bad}, False)
    for field in ("issuer", "subject", "audience"):
        profile.write_bytes(compact({**policy, field: policy[field] + "x"}))
        check(live, False)
    profile.write_bytes(compact(policy))
    public.chmod(0o644)
    check(base, False)
    public.chmod(0o600)
    link = root / "alias"
    link.symlink_to(public)
    check({**base, "CALOUD_BACKUP_PUBLIC_JWK_FILE": str(link)}, False)
    check({**base, "CALOUD_BACKUP_PUBLIC_JWK_FILE": str(key)}, False)
    for bad in ({"d": "never-serve"}, {"kty": "oct"}, {"jku": "https://other.invalid"}, {"e": "Aw"}, {"n": n + "="},
                {"n": n[:-1]}, {"n": b64(bytes(384)).decode()}, {"n": b64(bytes([254])*384).decode()}):
        public.write_bytes(compact({**jwk, **bad}))
        check(base, False)
    public.write_bytes(b'{"e":"AQAB",' + compact(jwk)[1:])
    check(base, False)
    public.write_bytes(b" " * 2049 + compact(jwk))
    check(base, False)
    public.write_bytes(compact(jwk))
    # Info: (20270102 - Luphia) FR-ENV-06 先保留合法的編碼與簽章長度，只更動一個字元。
    signed = token.read_bytes()
    token.write_bytes(signed[:-1] + (b"A" if signed[-1:] != b"A" else b"B"))
    check(live, False)
    token.write_bytes(token.read_bytes()[:-4] + b"????")
    check(live, False)
    for change in ({"alg": "none"}, {"kid": "other"}, {"typ": "other"}, {"jwk": jwk}):
        issue(h=change)
        check(live, False)
    for change in ({"iss": ORIGIN}, {"aud": "other"}, {"aud": [policy["audience"]]}, {"sub": "other"}, {"azp": "another"},
                   {"exp": now + 601}, {"exp": now + 30}, {"exp": now - 10}, {"nbf": now + 60},
                   {"iat": now + 120, "nbf": now + 120}, {"iat": -(1 << 63), "nbf": -(1 << 63)}):
        issue(c=change)
        check(live, False)
    issue(c={"iat": now-1, "nbf": now-1, "exp": now+590})
    check(live, True)
    assert not (root / "data").exists()
    print(f"Offline identity checks passed: {len(results)}, accepted {sum(results)}, rejected {results.count(False)}")


if __name__ == "__main__":
    os.umask(0o077)
    with tempfile.TemporaryDirectory() as folder:
        main(Path(folder).resolve())
