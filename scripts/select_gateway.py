# Info: (20261229 - Luphia) FR-OPS-46 只探測已指定的兩個獨立 HTTPS 閘道。
import argparse
import http.client
import json
from pathlib import Path
import re
import sys
import time
from urllib.parse import urlsplit


def require(ok, message):
    if not ok:
        raise ValueError(message)


def request(host, height=None):
    conn = http.client.HTTPSConnection(host, timeout=5)
    try:
        if height is None:
            conn.request("GET", "/ready")
        else:
            body = dict(jsonrpc="2.0", id=1, method="eth_getBlockByNumber", params=[hex(height), False])
            conn.request("POST", "/rpc", json.dumps(body), {"Content-Type": "application/json"})
        res = conn.getresponse()
        if res.status != 200 and not (height is None and res.status == 503):
            raise OSError(f"HTTP {res.status}")
        limit = 65536 if height is None else 12 * 1024 * 1024
        body = res.read(limit + 1)
        require(len(body) <= limit, "閘道回應過大")
        if res.status == 503 and res.headers.get_content_type() != "application/json":
            raise OSError("HTTP 503")
        data = json.loads(body)
        require(isinstance(data, dict), "閘道回應格式錯誤")
        if res.status == 503:
            require(data.get("status") not in ("identity_mismatch", "finality_conflict", "supply_mismatch",
                                                "certificates_mismatch"), "閘道回報鏈上事故")
            raise OSError("閘道未就緒")
        return data if height is None else data["result"]
    finally:
        conn.close()


def block(data):
    pair = data["hash"], data["stateRoot"]
    require(all(re.fullmatch(r"0x[0-9a-fA-F]{64}", x) for x in pair), "區塊摘要格式錯誤")
    return pair


def select(urls, pin):
    hosts = [urlsplit(url) for url in urls]
    require(len(hosts) == 2 and hosts[0].hostname != hosts[1].hostname, "需要兩個不同的主機")
    live = []
    for role, url in zip(("gw-a", "gw-b"), hosts):
        require(url.scheme == "https" and url.hostname and url.username is None
                and not url.query and not url.fragment and url.path in ("", "/"), "需要 HTTPS 來源")
        try:
            data = request(url.netloc)
        except (OSError, http.client.HTTPException) as error:
            print(role, error, file=sys.stderr)
            continue
        require(data["role"] == role and data["chainId"] == pin["chainId"]
                and data["genesis"] == pin["genesisHash"], "閘道身分或創世不符")
        if data["ready"] is True and data["live"] is True and abs(time.time() - data["time"]) <= 60:
            require(type(data["height"]) is int and data["height"] > 0, "無有效確定高度")
            live.append((url.netloc, data))
    require(live, "沒有可用的閘道")
    at = min(data["height"] for _, data in live)
    states = set()
    for host, data in live:
        result = request(host, at)
        require(int(result["number"], 16) == at, "閘道回傳錯誤高度")
        state = block(result)
        if data["height"] == at:
            require(state == (data["blockHash"], data["stateRoot"]), "就緒資料與 RPC 不符")
        states.add(state)
    require(len(states) == 1, "閘道的共同確定區塊或狀態根分歧")
    if len(live) == 1:
        print("僅一個閘道可用，須另外核對獨立觀測者。", file=sys.stderr)
    return "https://" + max(live, key=lambda item: item[1]["height"])[0]


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--pin", required=True, type=Path)
    parser.add_argument("urls", nargs=2)
    args = parser.parse_args()
    try:
        print(select(args.urls, json.loads(args.pin.read_bytes())))
    except (OSError, ValueError, KeyError, TypeError, http.client.HTTPException) as exc:
        sys.exit(str(exc))
