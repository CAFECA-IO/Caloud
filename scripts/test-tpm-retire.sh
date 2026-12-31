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
'
