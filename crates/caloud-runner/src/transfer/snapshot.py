# Info: (20261231 - Luphia) FR-ENV-06 僅由 Agent 在固定映像中執行。沒有網路或主機目錄。
import hashlib
import json
import os
import re
import shutil
import signal
import stat
import sys
import tempfile
import time

LIMIT = 2 << 30
STREAM_LIMIT = 2304 << 20
ITEMS = 50000
BLOCK = 1 << 20
LINE = 8192
WORK = "/work"
NO_LINK = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
ZERO = bytes(BLOCK)


class SizeLimit(ValueError):
    pass


class CheckpointError(Exception):
    pass


class Changed(Exception):
    pass


def require(ok):
    if not ok:
        raise ValueError()


def line(row):
    return json.dumps(row, separators=(",", ":"), ensure_ascii=False).encode("utf-8") + b"\n"


def valid_path(name, keys):
    require(type(name) is str and len(name.encode("utf-8")) <= 2048)
    pieces = name.split("/")
    require(0 < len(pieces) <= 64 and pieces[0] in keys)
    for part in pieces:
        require(part not in ("", ".", "..") and len(part.encode("utf-8")) <= 255)
        require(part.isprintable() and "\\" not in part)
    return pieces


def open_path(root, name, keys):
    # Info: (20261231 - Luphia) 每層以目錄 fd 開啟，途中替換為符號連結也不會被跟隨。
    pieces = valid_path(name, keys)
    fd = os.open(root, NO_LINK | os.O_DIRECTORY)
    try:
        for n, piece in enumerate(pieces):
            child = os.open(piece, NO_LINK | (os.O_DIRECTORY if n+1 < len(pieces) else 0), dir_fd=fd)
            os.close(fd)
            fd = child
        return fd
    except BaseException:
        os.close(fd)
        raise


def meta(fd, name):
    s = os.fstat(fd)
    directory = stat.S_ISDIR(s.st_mode)
    require(directory or (stat.S_ISREG(s.st_mode) and s.st_nlink == 1))
    mode = stat.S_IMODE(s.st_mode)
    require(mode <= 0o1777 and not os.listxattr(fd))
    row = [name, -1 if directory else s.st_size, mode, s.st_uid, s.st_gid, s.st_mtime_ns]
    return row, (s.st_dev, s.st_ino, s.st_ctime_ns)


# Info: (20270102 - Luphia) FR-ENV-06 Only the Agent-supplied v2 plan may raise the ceiling.
def capacity(plan):
    gib = 2 if plan is None else plan["policy"].get("capacity_gib", 2)
    require(type(gib) is int and gib in (2, 6, 8))
    return (LIMIT, STREAM_LIMIT) if gib == 2 else (gib << 30, (gib << 30) + (256 << 20))


def inventory(root, keys, *, measuring=False, limit=None):
    if limit is None:
        limit = LIMIT
    found = []
    total = 0

    def visit(name):
        nonlocal total
        if len(found) >= ITEMS:
            raise SizeLimit()
        fd = open_path(root, name, keys)
        try:
            row, identity = meta(fd, name)
            found.append((row, identity))
            if row[1] == -1:
                children = []
                with os.scandir(fd) as scope:
                    for child in scope:
                        require(len(children) < ITEMS and (child.is_dir(follow_symlinks=False) or child.is_file(follow_symlinks=False)))
                        children.append(child.name)
                for child in sorted(children):
                    visit(name + "/" + child)
            else:
                require("/" in name)
                total += row[1]
                if total > limit and not measuring:
                    raise SizeLimit()
        finally:
            os.close(fd)
    for key in keys:
        visit(key)
    return found, total


def stream_upper(items, total, header=LINE):
    # Info: (20270101 - Luphia) FR-ENV-06 包含 v2 標頭上限，檔案不假設全零壓縮。
    upper = header + total
    for row, _ in items:
        size = len(line(row))
        require(size <= LINE)
        upper += size + (max(0, row[1]) + BLOCK - 1) // BLOCK
    if upper >= (1 << 63):
        raise SizeLimit()
    return upper


def measure(root, keys):
    # Info: (20270101 - Luphia) FR-ENV-06 只開啟描述符核對中繼資料。兩輪列舉不一致時標示變動。
    items, total = inventory(root, keys, measuring=True)
    upper = stream_upper(items, total)
    stable = items == inventory(root, keys, measuring=True)[0]
    return dict(volumes=len(keys), entries=len(items), logical_bytes=total, stream_upper=upper, stable=stable)


def body(root, keys, items, write, *, staged=False):
    # Info: (20261231 - Luphia) 固定分塊，全零區間只存旗標。雜湊包含路徑、擁有者、權限、時間與每塊內容。
    digest = hashlib.sha256()

    def emit(data):
        digest.update(data)
        if write is not None:
            write(data)
    for item in items:
        row, _ = item
        encoded = line(row)
        require(len(encoded) <= LINE)
        emit(encoded)
        if row[1] < 0:
            continue
        with os.fdopen(open_path(root, row[0], keys), "rb") as stream:
            if not staged and meta(stream.fileno(), row[0]) != item:
                raise Changed()
            for start in range(0, row[1], BLOCK):
                n = min(row[1]-start, BLOCK)
                data = stream.read(n)
                if len(data) != n:
                    raise Changed()
                if data == ZERO[:n]:
                    emit(b"\x00")
                else:
                    emit(b"\x01")
                    emit(data)
            if stream.read(1) or (not staged and meta(stream.fileno(), row[0]) != item):
                raise Changed()
    return digest.hexdigest()


def snapshot(root, keys, binding, out):
    for _ in range(3):
        try:
            with tempfile.TemporaryFile(dir=WORK) as spool:
                items, total = inventory(root, keys)
                if any(row[0].endswith("/chain/mdbx.dat") for row, _ in items):
                    raise CheckpointError()
                if stream_upper(items, total) > STREAM_LIMIT:
                    raise SizeLimit()
                started = int(time.time())
                expected = body(root, keys, items, spool.write)
                if inventory(root, keys)[0] != items:
                    raise Changed()
                # Info: (20261231 - Luphia) mmap 變更可能未更新時間。第二遍讀取所有檔案，連同目錄在內再次核對。
                if body(root, keys, items, None) != expected or inventory(root, keys)[0] != items:
                    raise Changed()
                header = line(["caloud-backup-v1", started, len(keys), len(items), total, binding, expected])
                require(len(header) <= 512)
                out.write(header)
                spool.seek(0)
                shutil.copyfileobj(spool, out, BLOCK)
                out.flush()
                return
        except (Changed, FileNotFoundError):
            continue
    raise Changed()


def read_line(stream):
    raw = stream.readline(LINE + 1)
    require(0 < len(raw) <= LINE and raw.endswith(b"\n"))
    row = json.loads(raw)
    require(type(row) is list and raw == line(row))
    return row


def restore(stream, root, keys, plan=None, library=None):
    require(not os.listdir(root))
    logical_limit, stream_limit = capacity(plan)
    header = read_line(stream)
    upper = LINE
    point = None
    if plan is not None:
        require(len(header) == 8 and header[0] == "caloud-backup-v2")
        point = header.pop()
    else:
        require(len(header) == 7 and header[0] == "caloud-backup-v1")
    _, when, count, entries, total, binding, expected = header
    require(count == len(keys) and type(when) is int and when > 0)
    require(type(entries) is int and count <= entries <= ITEMS and type(total) is int and 0 <= total <= logical_limit)
    require(all(re.fullmatch(r"[a-f0-9]{64}", x) for x in (binding, expected)))
    seen = set()
    dirs = set()
    rows = []
    size = 0
    for _ in range(entries):
        row = read_line(stream)
        name, length, mode, uid, gid, mtime = row
        parts = valid_path(name, keys)
        require(name not in seen and (len(parts) == 1 or name.rsplit("/", 1)[0] in dirs))
        require(all(type(v) is int for v in row[1:]))
        require(0 <= mode <= 0o1777 and 0 <= uid < 4294967295 and 0 <= gid < 4294967295)
        # Info: (20270102 - Luphia) FR-ENV-06 Reserve the same worst-case framing as capture, before allocation.
        upper += len(line(row)) + (max(length, 0) + BLOCK - 1) // BLOCK
        if upper + total > stream_limit:
            raise SizeLimit()
        path = os.path.join(root, name)
        seen.add(name)
        rows.append(row)
        if length == -1:
            os.mkdir(path, 0o700)
            dirs.add(name)
            continue
        require(len(parts) > 1 and 0 <= length <= total - size)
        size += length
        with open(path, "xb") as f:
            for start in range(0, length, BLOCK):
                n = min(BLOCK, length-start)
                flag = stream.read(1)
                if flag == b"\x00":
                    f.seek(n, os.SEEK_CUR)
                else:
                    require(flag == b"\x01")
                    chunk = stream.read(n)
                    require(len(chunk) == n)
                    f.write(chunk)
            f.truncate(length)
    require(size == total and set(keys) <= dirs and not stream.read(1))
    for name, _, mode, uid, gid, mtime in reversed(rows):
        path = os.path.join(root, name)
        os.chown(path, uid, gid, follow_symlinks=False)
        os.chmod(path, mode)
        os.utime(path, ns=(mtime, mtime), follow_symlinks=False)
    actual, restored_size = inventory(root, keys, limit=logical_limit)
    require(restored_size == total and len(actual) == entries)
    require(body(root, keys, actual, None) == expected)
    if plan is not None:
        check(point == checkpoint(root, keys, plan, library, when))


def main():
    signal.alarm(3600)
    os.umask(0o077)
    operation, binding, *keys = sys.argv[1:]
    plan = library = None
    if keys and keys[0] == "--borg":
        _, size, expected, plan_json, *keys = keys
        require(operation in ("capture", "verify") and 64 <= int(size) <= 4 << 20)
        check(len(plan_json) <= 16384)
        plan = json.loads(plan_json)
        library = reader(sys.stdin.buffer.read(int(size)), expected)
    require(0 < len(keys) <= 64 and keys == sorted(set(keys)))
    require(all(re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,63}", k) for k in keys))
    if operation in ("capture", "measure"):
        require(re.fullmatch(r"[a-f0-9]{64}", binding))
        if operation == "measure":
            sys.stdout.buffer.write(line(measure("/source", keys)))
        elif plan is not None:
            live_snapshot("/source", keys, binding, sys.stdout.buffer, plan, library)
        else:
            snapshot("/source", keys, binding, sys.stdout.buffer)
    else:
        require(operation == "verify" and binding == "-" and not os.path.exists("/source"))
        with tempfile.TemporaryDirectory(dir=WORK) as target:
            restore(sys.stdin.buffer, target, keys, plan, library)
        print("VERIFIED")


if __name__ == "__main__":
    try:
        main()
    except Changed:
        sys.exit("SOURCE_CHANGED")
    except SizeLimit:
        sys.exit("SIZE_LIMIT")
    except CheckpointError:
        sys.exit("CHECKPOINT_MISMATCH")
    except (OSError, ValueError, TypeError, KeyError, IndexError, AttributeError, OverflowError, RecursionError, MemoryError):
        sys.exit("INVALID_CONTENT")
