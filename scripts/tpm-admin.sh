#!/bin/bash
# Info: (20261228 - Luphia) FR-OPS-41. Host administrator only.
set -euo pipefail
umask 077
[[ $EUID == 0 ]]
cd "$(dirname "$0")"
case "${1:-}" in
  install)
    test -c /dev/tpmrm0
    install -d -m 700 /etc/caloud/tpm
    install -D -m 755 tpm-broker.py /usr/local/lib/caloud/tpm-broker.py
    /usr/local/lib/caloud/tpm-broker.py --check
    install -m 644 ../deploy/caloud-tpm@.service /etc/systemd/system/
    systemctl daemon-reload
    ;;
  grant|revoke)
    id=${2:?environment}
    [[ $id =~ ^[a-z0-9]{6,32}$ ]]
    root=/etc/caloud/tpm/$id
    unit=caloud-tpm@$id.service
    if [[ $1 == revoke ]]; then
      mv "$root.grant" "$root.revoked"
      systemctl disable --now "$unit"
      echo 'Stop all processes that previously obtained the credential.'
      exit 0
    fi
    [[ ${3:-} =~ ^[0-9a-f]{40}$ && ${4:-} =~ ^[0-9a-f]{64}$ ]]
    if [[ ! -e $root.key ]]; then
      [[ ! -e $root.grant && ! -e $root.revoked ]]
      (set -C; head -c 32 /dev/urandom > "$root.key")
    fi
    test "$(stat -c %s "$root.key")" = 32
    printf '%s %s\n' "$3" "$4" > "$root.new"
    mv "$root.new" "$root.grant"
    systemctl enable "$unit"
    systemctl restart "$unit"
    ;;
  *) echo 'Use install, grant ENV COMMIT COMPOSE_SHA256 or revoke ENV' >&2; exit 2 ;;
esac
