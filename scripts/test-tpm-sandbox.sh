#!/bin/bash
# Info: (20261231 - Luphia) FR-OPS-48 Linux host authority, two containers, no device or keys.
set -euo pipefail
cd "$(dirname "$0")"
image=python:3.12-slim-bookworm
volume=$(docker volume create)
server=
client=
finish() {
  if [[ -n $client ]]; then docker rm -f "$client" >/dev/null; fi
  if [[ -n $server ]]; then docker rm -f "$server" >/dev/null; fi
  docker volume rm "$volume" >/dev/null
}
trap finish EXIT
args=(--network none -v "$volume:/shared" --pull never)
server=$(docker run -d "${args[@]}" -v "$PWD/tpm-broker.py:/broker.py:ro" "$image" python -B -c '
import broker as b
from pathlib import Path
import socket
root=Path("/shared")
with socket.socket(socket.AF_UNIX) as s:
    s.bind("/shared/test.sock")
    s.listen()
    while True:
        conn,_=s.accept()
        with conn:
            try:
                b.claim(root,b.peer_identity(conn))
                conn.sendall(b"yes")
            except ValueError:
                conn.sendall(b"no")
')
args+=(--pid="container:$server")
probe='import socket,sys,time
for _ in range(100):
    try:
        s=socket.socket(socket.AF_UNIX)
        s.connect("/shared/test.sock")
        break
    except OSError:
        time.sleep(.05)
result=s.recv(10).decode()
assert result==sys.argv[1],result
print(result,flush=True)
if len(sys.argv)>2:time.sleep(60)'
client=$(docker run -d "${args[@]}" "$image" python -c "$probe" yes hold)
for _ in {1..100}; do
  if [[ $(docker logs "$client") == yes ]]; then break; fi
  sleep .05
done
[[ $(docker logs "$client") == yes ]]
docker run --rm "${args[@]}" "$image" python -c "$probe" no
docker rm -f "$client" >/dev/null
client=
docker run --rm "${args[@]}" "$image" python -c "$probe" yes
