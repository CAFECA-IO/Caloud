# Info: (20270101 - Luphia) FR-ENV-06 Agent concatenates this adapter before snapshot.py.
# The fixed helper receives no deployment scripts, paths, URLs or operator commands.
import base64
import ctypes
import hmac
from contextlib import contextmanager


def check(ok):
    if not ok:
        raise CheckpointError()


def reader(binary, expected, folder="/caloud-lib"):
    check(64 <= len(binary) <= 4 << 20 and hashlib.sha256(binary).hexdigest() == expected)
    path = os.path.join(folder, "reader.so")
    with open(path, "xb") as stream:
        stream.write(binary)
    try:
        library = ctypes.CDLL(path)
    finally:
        os.unlink(path)
    ptr, string, size = ctypes.c_void_p, ctypes.c_char_p, ctypes.c_size_t
    library.checkpoint_open.argtypes = [string]
    library.checkpoint_open.restype = ptr
    library.checkpoint_close.argtypes = [ptr]
    library.checkpoint_close.restype = None
    library.checkpoint_read.argtypes = [ptr, string, string, size, ptr, size]
    library.checkpoint_read.restype = ctypes.c_int
    return library


# Info: (20270101 - Luphia) FR-ENV-06 Only hardlink a private immutable copy, never the source.
# MDBX lock data stays in a separate empty directory for this one transaction.
@contextmanager
def database(library, path):
    check(os.stat(path, follow_symlinks=False).st_nlink == 1)
    with tempfile.TemporaryDirectory(dir=WORK) as scratch:
        os.link(path, os.path.join(scratch, "mdbx.dat"), follow_symlinks=False)
        db = library.checkpoint_open(os.fsencode(scratch))
        check(db)
        try:
            buf = ctypes.create_string_buffer(BLOCK)

            def get(table, key, limit=BLOCK, optional=False):
                n = library.checkpoint_read(db, table, key, len(key), buf, limit)
                check((optional and n == 0) or 0 < n <= limit)
                return buf[:n]
            yield get
        finally:
            library.checkpoint_close(db)


def hex_bytes(value, n):
    check(isinstance(value, str) and re.fullmatch("0x[0-9a-fA-F]{" + str(n*2) + "}", value))
    return bytes.fromhex(value[2:])


def uint(value):
    check(len(value) == 8)
    return int.from_bytes(value, "big")


def number(n):
    check(type(n) is int and 0 <= n <= 2**53-1)
    return n.to_bytes(8, "big")


def parse(data):
    def strict(pairs):
        result = dict(pairs)
        check(len(pairs) == len(result))
        return result
    return json.loads(data.decode("utf-8"), object_pairs_hook=strict, parse_constant=lambda _: check(False))


def compact(item):
    return json.dumps(item, ensure_ascii=False, separators=(",", ":"), allow_nan=False).encode()


def digest(data):
    return hashlib.sha256(data).hexdigest()


# Info: (20270101 - Luphia) FR-ENV-06 Decode only bounded, canonical flat RLP lists.
def rlp(data, nested_at=None):
    def split(offset):
        check(offset < len(data))
        tag = data[offset]
        if tag < 128:
            return False, data[offset:offset+1], offset+1
        is_list = tag >= 192
        count = tag - (192 if is_list else 128)
        start = offset + 1
        if count > 55:
            width = count - 55
            check(start + width <= len(data) and data[start] != 0)
            count = int.from_bytes(data[start:start+width], "big")
            start += width
            check(count > 55)
        end = start + count
        check(end <= len(data) and (count != 1 or is_list or data[start] >= 128))
        return is_list, data[start:end], end

    is_list, payload, end = split(0)
    check(is_list and end == len(data))
    pos = end - len(payload)
    fields = []
    while pos < end:
        nested, value, pos = split(pos)
        check(nested == (len(fields) == nested_at) and len(fields) < 4096)
        fields.append(value)
    return fields


def block(get, n, known=None):
    key = number(n)
    raw = get(b"headers", key, 1536)
    fields = rlp(raw)
    check(len(fields) >= 15 and len(fields[8]) <= 8 and len(fields[11]) <= 8)
    check(int.from_bytes(fields[8], "big") == n)
    if known is not None:
        check(get(b"hash_num", hex_bytes(known, 32), 8) == key)
    return raw, int.from_bytes(fields[11], "big")


def receipt(get, tx_hash, policy, deployer, nonce, previous):
    key = hex_bytes(tx_hash, 32)
    location = get(b"tx_index", key, 12)
    check(len(location) == 12 and previous < location and 0 < uint(location[:8]) <= policy["height"])
    offset = int.from_bytes(location[8:], "big")
    ids = location[:8]
    receipts = rlp(get(b"receipts", ids))
    txs = rlp(get(b"bodies", ids))
    senders = get(b"senders", ids)
    check(offset < len(receipts) == len(txs) and len(senders) == 20 * len(txs))
    tx, raw = txs[offset], receipts[offset]
    check(tx[:1] == raw[:1] == b"\x02")
    fields = rlp(tx[1:], nested_at=8)
    check(len(fields) == 12 and fields[0] == number(policy["chain"]).lstrip(b"\0"))
    check(fields[1] == number(nonce).lstrip(b"\0"))
    if deployer is None:
        # Info: (20270101 - Luphia) FR-ENV-06 CAFECA's only reward is claim(uint32) for seat 1.
        check(fields[5] == bytes.fromhex("b017000000000000000000000000000000000003") and not fields[6])
        check(fields[7] == bytes.fromhex("04951891") + (1).to_bytes(32, "big"))
    else:
        check(senders[20*offset:20*(offset+1)] == deployer)
        if nonce == 29:
            check(not fields[5] and not fields[6] and fields[7])
    parts = rlp(raw[1:], nested_at=3)
    check(len(parts) == 4 and parts[0] == b"\x01")
    return location, key + location + hashlib.sha256(tx).digest() + hashlib.sha256(raw).digest()


# Info: (20270101 - Luphia) FR-ENV-06 parse a bounded snapshot and preserve JS numbers as
# written by JSON.stringify. Removing formatting whitespace must not change strings.
def compact_store(raw):
    return re.sub(rb'"(?:[^"\\]|\\.)*"|[ \t\r\n]+', lambda m: m[0] if m[0].startswith(b'"') else b'', raw)


def site_data(file, plan):
    policy = plan["policy"]
    raw = file("data", "store.json", 32 << 20)
    site = parse(raw)
    activation = site["activation"]
    seed = file("control", ".cafeca-seed")
    record = parse(file("control", ".cafeca-control"))
    value = record["value"]
    seal = file("data", ".cafeca-initialized")
    marker = file("data", ".cafeca-station")
    check(len(seed) == len(marker) == 32 and len(seal) == 64)
    station = parse(base64.b64decode(policy["station"] + "==="[:(-len(policy["station"])) % 4],
                                     altchars=b"-_", validate=True))
    check(station["v"] == 2 and station["environment"] == "production" and station["volume"] == plan["data"])
    anchor = digest(compact(["station", station, digest(seal), digest(marker), digest(seed)]))
    check(value["anchor"] == anchor and value["claimed"] is True and value["serial"] == activation["claimed"]["serial"])
    check(hmac.compare_digest(record["mac"], hmac.digest(seed, compact(value), "sha256").hex()))
    if "pending" in value or value["head"] != digest(compact_store(raw)):
        raise Changed()
    supply = file("control", ".cafeca-pilot-supply", BLOCK)
    check(digest(supply) == policy["supply"] and activation["directory"]["supply"] == "sealed-v1")
    check(activation["directory"]["installed"] and site["federation"])
    current = activation["contracts"]["current"]
    deployment = current["deployment"]
    check(current["confirmed"] and deployment["chainId"] == policy["chain"] and
          deployment["genesisHash"] == policy["genesis"])
    manifest = current["manifest"]["body"]
    deployer = hex_bytes(manifest["roles"]["deployer"], 20)
    targets = {deployment[key].lower() for key in manifest["code"]}
    check(len(targets) == 22)
    targets.add(activation["owner"]["factory"].lower())
    check(len(targets) == 23 and targets <= set(policy["contracts"]))
    batch = manifest["receipts"]
    hashes = batch["hashes"]
    check(len(hashes) == 29 and len({hex_bytes(h, 32) for h in hashes + [policy["factory_tx"], policy["reward_tx"]]}) == 31)
    check(0 < batch["first"] <= batch["last"] <= policy["height"])
    reward = parse(file("funding", policy["reward_tx"][2:] + ".confirmed"))
    check(reward["hash"] == policy["reward_tx"])
    return value["head"], deployer, batch


def audit_chain(file, policy):
    count, prev = 0, "0"*64
    raw = file("data", "audit/audit.jsonl", 32 << 20)
    check(raw.endswith(b"\n"))
    for raw_line in raw.splitlines():
        check(0 < len(raw_line) <= BLOCK)
        item = parse(raw_line)
        count += 1
        check(item["seq"] == count and item["prev"] == prev)
        expected = item.pop("hash")
        canon = json.dumps(item, ensure_ascii=False, separators=(",", ":"), sort_keys=True, allow_nan=False).encode()
        prev = digest(prev.encode() + canon)
        check(prev == expected)
        if count == policy["audit_count"]:
            check(prev == policy["audit_hash"])
    check(count >= policy["audit_count"])
    return count, prev


def verify_boot(file, policy):
    genesis = file("boot", "genesis.json", BLOCK*4)
    check(digest(genesis) == policy["genesis_file"])
    g = parse(genesis)
    boot = parse(file("boot", "chain.json"))
    check(boot["chain"] == g["config"]["chainId"] == policy["chain"])
    check(boot["genesisFile"] == policy["genesis_file"] and re.fullmatch(r"12D3KooW[1-9A-HJ-NP-Za-km-z]{44}", boot["peer"]))
    keys = set()
    for i in range(1, 5):
        seat = parse(file("seats", "seat-" + str(i) + ".json"))
        check(seat["version"] == 4 and seat["crypto"])
        keys.add("0x" + seat["pubkey"].lower())
    check(len(keys) == 4 and keys == {v["blsPubkey"].lower() for v in g["devValidators"]})
    for role in ("producer", "reader"):
        witness = parse(file(role, "witness.json"))
        check(witness["chain"] == policy["chain"] and witness["genesisFile"] == policy["genesis_file"])
        check(witness["zero"] == policy["genesis"] and witness["peer"] == boot["peer"])
    for role in ("seats", "reader"):
        check(len(file(role, "transport.sealed")) > 32)


def chain_check(get, policy, deployer, batch, committed, when):
    height = uint(get(b"meta", b"head", 8))
    base = get(b"meta", b"base", 8, True)
    check(not base or uint(base) == 0)
    check(height >= policy["height"])
    if not (height-3 <= committed["height"] <= height):
        raise Changed()
    # Info: (20270101 - Luphia) FR-ENV-06 Always inspect the archive tables, not metrics or witnesses alone.
    genesis, _ = block(get, 0, policy["genesis"])
    floor, _ = block(get, policy["height"], policy["block"])
    head, ts = block(get, height)
    block(get, committed["height"], committed["hash"])
    if not when-180 <= ts <= when+20:
        raise Changed()
    state = hashlib.sha256()
    for address, expected in sorted(policy["contracts"].items()):
        account = get(b"accounts", hex_bytes(address, 20), 104)
        check(len(account) == 104)
        bytecode = get(b"codes", account[40:72])
        check(len(bytecode) > 4 and digest(bytecode) == expected)
        state.update(account)
    previous, proof = receipt(get, policy["reward_tx"], policy, None, 0, b"")
    state.update(proof)
    for nonce, tx in enumerate(batch["hashes"] + [policy["factory_tx"]]):
        previous, proof = receipt(get, tx, policy, deployer, nonce, previous)
        if nonce in (0, 28):
            check(uint(previous[:8]) == batch["first" if nonce == 0 else "last"])
        state.update(proof)
    return dict(height=height, headers=[raw.hex() for raw in (genesis, floor, head)], records=state.hexdigest())


def checkpoint(root, keys, plan, library, when):
    # Info: (20270101 - Luphia) FR-ENV-06 All paths are fixed under previously checked volume keys.
    policy = plan["policy"]
    volumes = [plan[key] for key in ("producer", "reader", "data", "control", "funding", "boot", "seats")]
    check(len(set(volumes)) == 7 and all(v in keys for v in volumes))

    def file(role, name, limit=65536):
        with os.fdopen(open_path(root, plan[role] + "/" + name, keys), "rb") as stream:
            content = stream.read(limit+1)
            check(0 < len(content) <= limit)
            return content

    verify_boot(file, policy)
    head, deployer, batch = site_data(file, plan)
    count, audit = audit_chain(file, policy)
    committed = parse(file("producer", "chain/consensus/consensus-state.json", BLOCK*4))["committed"]
    checks = []
    for role in ("producer", "reader"):
        db = os.path.join(root, plan[role], "chain", "mdbx.dat")
        check(not os.path.lexists(os.path.join(os.path.dirname(db), "mdbx.lck")))
        with database(library, db) as get:
            checks.append(chain_check(get, policy, deployer, batch, committed, when))
    if checks[0]["height"] != checks[1]["height"]:
        raise Changed()
    check(checks[0] == checks[1])
    return dict(**checks[0], site=head, audit_count=count, audit_hash=audit)


# Info: (20270101 - Luphia) FR-ENV-06 Two full observations straddle one common cut.
# The three MDBX pages include the rotating transaction identifiers (also with mmap writers).
def generation(root, keys, plan):
    tables = [plan[k] + "/chain/mdbx.dat" for k in ("producer", "reader")]
    pages = []
    for name in tables:
        with os.fdopen(open_path(root, name, keys), "rb") as stream:
            # Include three pages even for 64 KiB page builds.
            data = stream.read(3*65536)
            check(len(data) == 3*65536)
            pages.append(data)
    items, total = inventory(root, keys, limit=capacity(plan)[0])
    files = {n[:-3]+"lck" for n in tables}
    rows = []
    for item in items:
        if item[0][0] in files:
            check(0 <= item[0][1] <= BLOCK)
            total -= item[0][1]
        else:
            rows.append(item)
    return pages, rows, total


def observe(root, target, keys, items, compare):
    for item in items:
        row = item[0]
        name, size = row[:2]
        if size == -1:
            if not compare:
                os.mkdir(os.path.join(target, name), 0o700)
            continue
        with os.fdopen(open_path(root, name, keys), "rb", buffering=0) as src, \
             open(os.path.join(target, name), "rb" if compare else "xb", buffering=0) as copy:
            if meta(src.fileno(), name) != item:
                raise Changed()
            for start in range(0, size, BLOCK):
                n = min(BLOCK, size-start)
                data = src.read(n)
                if len(data) != n:
                    raise Changed()
                if compare:
                    if data != copy.read(n):
                        raise Changed()
                elif data == ZERO[:n]:
                    copy.seek(n, os.SEEK_CUR)
                else:
                    check(copy.write(data) == n)
            if not compare:
                copy.truncate(size)
            if src.read(1) or meta(src.fileno(), name) != item:
                raise Changed()


# Info: (20270102 - Luphia) FR-ENV-06 Bound static observations around the fast-changing cut.
# Only whole volume roots move between groups. Each source file must still match on both reads.
def checked_cut(root, stage, keys, plan, library, deadline):
    logical, wire = capacity(plan)
    fixed = set(plan[k] for k in ("data", "control", "producer", "reader", "funding", "boot", "seats"))
    hot = [v for v in keys if v in fixed or logical == LIMIT]
    cold = [v for v in keys if v not in hot]
    check(fixed.issubset(hot))
    base, base_size = inventory(root, cold, limit=logical)
    if stream_upper(base, base_size) > wire:
        raise SizeLimit()
    if cold:
        observe(root, stage, cold, base, False)
    for attempt in range(32):
        if time.monotonic() >= deadline:
            raise Changed()
        try:
            with tempfile.TemporaryDirectory(dir=WORK) as active:
                before = generation(root, hot, plan)
                _, dirty, length = before
                total = base_size + length
                if len(base) + len(dirty) > ITEMS or total > logical:
                    raise SizeLimit()
                # Info: (20270102 - Luphia) FR-ENV-06 Keep the same depth-first order used by isolated restore.
                rows = {v: [] for v in keys}
                for item in base + dirty:
                    rows[item[0][0].split("/", 1)[0]].append(item)
                items = [item for v in keys for item in rows[v]]
                if stream_upper(items, total) > wire:
                    raise SizeLimit()
                observe(root, active, hot, dirty, False)
                when = int(time.time())
                if before != generation(root, hot, plan):
                    raise Changed()
                observe(root, active, hot, dirty, True)
                if before != generation(root, hot, plan):
                    raise Changed()
                point = checkpoint(active, hot, plan, library, when)
                for key in hot:
                    os.rename(os.path.join(active, key), os.path.join(stage, key))
            break
        except (Changed, FileNotFoundError):
            if attempt == 31:
                raise Changed()
            time.sleep(0.12 + (attempt % 7)*0.05)
    if time.monotonic() >= deadline:
        raise Changed()
    if cold:
        observe(root, stage, cold, base, True)
    if (base, base_size) != inventory(root, cold, limit=logical) or time.monotonic() >= deadline:
        raise Changed()
    return when, items, total, point


def live_snapshot(root, keys, binding, out, plan, library):
    with tempfile.TemporaryDirectory(dir=WORK) as stage:
        try:
            when, items, total, point = checked_cut(root, stage, keys, plan, library, time.monotonic()+90)
        except FileNotFoundError:
            raise Changed() from None
        # Info: (20270101 - Luphia) No stream, including the header, leaves the helper before validation.
        expected = body(stage, keys, items, None, staged=True)
        header = line(["caloud-backup-v2", when, len(keys), len(items), total, binding, expected, point])
        check(len(header) <= LINE)
        out.write(header)
        check(body(stage, keys, items, out.write, staged=True) == expected)
        out.flush()
