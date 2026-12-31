#!/bin/bash
# Info: (20261231 - Luphia) FR-OPS-48 Run only with a disposable filesystem and no Docker socket.
set -euo pipefail
cd "$(dirname "$0")"
docker run --rm --network none --pull never -v "$PWD/tpm-admin.sh:/admin.sh:ro" python:3.12-slim-bookworm bash -ec '
  test ! -S /var/run/docker.sock
  mkdir -p /etc/caloud/tpm
  printf "#!/bin/sh\\necho \$RUNNING\\n" >/tmp/docker
  printf "#!/bin/sh\\nexit 0\\n" >/tmp/systemctl
  chmod 700 /tmp/docker /tmp/systemctl
  export PATH=/tmp:$PATH
  id=seat01
  f=/etc/caloud/tpm/$id
  c=$(printf "%040d" 1)
  h=$(printf "%064d" 2)
  echo "$c $h" >"$f.grant"
  export RUNNING=active
  if bash /admin.sh retire "$id" "$c" "$h"; then exit 1; fi
  unset RUNNING
  if bash /admin.sh retire "$id" "$c" "$(printf "%064d" 3)"; then exit 1; fi
  test ! -e "$f.retired"
  bash /admin.sh retire "$id" "$c" "$h"
  test ! -f "$f.grant"
  cmp "$f.revoked" "$f.retired"
  bash /admin.sh retire "$id" "$c" "$h"
  if bash /admin.sh grant "$id" "$c" "$h"; then exit 1; fi
  test ! -e "$f.grant"
  echo retirement-ok
  # Info: (20261231 - Luphia) FR-OPS-49 A witness is installed once, before the first grant.
  mkdir -m 700 /tmp/config
  if bash /admin.sh witness seat02 /tmp/config; then exit 1; fi
  for file in address server.pem client.pem client.key; do echo fixture >"/tmp/config/$file"; done
  if bash /admin.sh witness seat01 /tmp/config; then exit 1; fi
  bash /admin.sh witness seat02 /tmp/config
  f=/etc/caloud/tpm/seat02
  test "$(stat -c %a "$f.witness/client.key")" = 600
  grep -qx RestrictAddressFamilies=AF_INET /etc/systemd/system/caloud-tpm@seat02.service.d/witness.conf
  bash /admin.sh grant seat02 "$c" "$h"
  test "$(stat -c %s "$f.key")" = 64
  test "$(stat -c %s /var/lib/caloud-safety/seat02/head)" = 40
  if bash /admin.sh witness seat02 /tmp/config; then exit 1; fi
  mv "$f.witness" "$f.missing"
  if bash /admin.sh grant seat02 "$c" "$h"; then exit 1; fi
  bash /admin.sh grant seat03 "$c" "$h"
  test "$(stat -c %s /etc/caloud/tpm/seat03.key)" = 32
  if bash /admin.sh witness seat03 /tmp/config; then exit 1; fi
  echo witness-grant-ok
'
