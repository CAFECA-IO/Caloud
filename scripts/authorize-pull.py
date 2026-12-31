#!/usr/bin/env python3
# Info: (20261231 - Luphia) FR-OPS-48 Local administrator, never installed in a guest.
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import sys
import tempfile


def scope(repo, commit, compose, image):
    if not repo or b"\0" in compose or not re.fullmatch(r"[a-f0-9]{40}", commit):
        raise ValueError("invalid approval source")
    if (not re.fullmatch(r"ghcr\.io/[a-z0-9._-]+(?:/[a-z0-9._-]+)+@sha256:[a-f0-9]{64}", image)
            or any(x in (".", "..") for x in image.split("@")[0].split("/"))):
        raise ValueError("expected a pinned GHCR package")
    return hashlib.sha256(b"\0".join((repo.encode(), commit.encode(), compose, image.encode()))).hexdigest()


def configure(root, identity, helper, token=None):
    directory = root / identity
    config = directory / "config.json"
    if helper is None and token is None:
        config.unlink()
        directory.rmdir()
        return
    if token is not None:
        if helper is not None or not re.fullmatch(r"[a-zA-Z0-9._~+/-]{16,8192}={0,2}", token):
            raise ValueError("invalid registry token")
        settings = {"auths": {"ghcr.io": {"registrytoken": token}}}
    elif not re.fullmatch(r"[a-zA-Z0-9_-]{1,64}", helper):
        raise ValueError("invalid credential helper")
    else:
        settings = {"credHelpers": {"ghcr.io": helper}}
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    for path in (root, directory):
        if path.is_symlink() or path.stat().st_uid != os.geteuid() or path.stat().st_mode & 0o077:
            raise ValueError("unsafe credential directory")
    with tempfile.NamedTemporaryFile(dir=directory, mode="w", delete=False) as f:
        json.dump(settings, f)
    os.replace(f.name, config)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("repo")
    parser.add_argument("commit")
    parser.add_argument("compose", type=Path)
    parser.add_argument("image")
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument("--helper")
    action.add_argument("--token-stdin", action="store_true")
    action.add_argument("--revoke", action="store_true")
    args = parser.parse_args()
    if os.geteuid() != 0:
        sys.exit("host administrator required")
    os.umask(0o077)
    target = scope(args.repo, args.commit, args.compose.read_bytes(), args.image)
    token = sys.stdin.read(8196).removesuffix("\n") if args.token_stdin else None
    configure(Path("/run/caloud-pull"), target, args.helper, token)
    print(target)
