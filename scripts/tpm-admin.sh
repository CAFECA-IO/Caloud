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
    install -D -m 644 witness_protocol.py /usr/local/lib/caloud/witness_protocol.py
    install -D -m 755 tpm-broker.py /usr/local/lib/caloud/tpm-broker.py
    /usr/local/lib/caloud/tpm-broker.py --check
    install -m 644 ../deploy/caloud-tpm@.service /etc/systemd/system/
    systemctl daemon-reload
    ;;
  grant|witness|rotate-witness|confirm-checkpoint|revoke|retire)
    id=${2:?environment}
    [[ $id =~ ^[a-z0-9]{6,32}$ ]]
    root=/etc/caloud/tpm/$id
    unit=caloud-tpm@$id.service
    # Info: (20261231 - Luphia) FR-OPS-48 Serialize grant changes with permanent retirement.
    exec 9>"/run/caloud-tpm-admin-$id.lock"
    flock -x 9
    if [[ $1 == retire ]]; then
      [[ ${3:-} =~ ^[0-9a-f]{40}$ && ${4:-} =~ ^[0-9a-f]{64}$ ]]
      record=$root.grant
      if [[ ! -f $record ]]; then record=$root.revoked; fi
      cmp -s "$record" <(printf '%s %s\n' "$3" "$4")
      running=$(docker ps -q --filter "label=com.docker.compose.project=caloud-env-$id")
      [[ -z $running ]]
      if [[ ! -e $root.retired ]]; then
        ln "$record" "$root.retired"
        sync -f "$root.retired"
      fi
      cmp -s "$record" "$root.retired"
      if [[ -f $root.grant ]]; then mv "$root.grant" "$root.revoked"; fi
      systemctl disable --now "$unit"
      exit 0
    fi
    [[ ! -e $root.retired ]]
    # Info: (20261231 - Luphia) FR-OPS-49 Only a fresh environment may install a witness.
    if [[ $1 == witness ]]; then
      src=${3:?witness configuration directory}
      [[ $src = /* && -d $src ]]
      [[ ! -e $root.key && ! -e $root.grant && ! -e $root.revoked && ! -e $root.witness ]]
      [[ ! -e /var/lib/caloud-safety/$id ]]
      files=(address server.pem client.pem client.key)
      if [[ -e $src/standby-address || -e $src/standby.pem ]]; then
        files+=(standby-address standby.pem)
      fi
      for entry in "${files[@]}"; do
        [[ -f $src/$entry && ! -L $src/$entry && -s $src/$entry ]]
      done
      mkdir -m 700 "$root.witness"
      for entry in "${files[@]}"; do
        install -m 600 "$src/$entry" "$root.witness/$entry"
      done
      if [[ -e $src/standby-address ]]; then
        install -m 600 "$root.witness/client.pem" "$root.witness/binding.pem"
      fi
      override=/etc/systemd/system/$unit.d
      install -d -m 755 "$override"
      printf '[Service]\nRestrictAddressFamilies=AF_INET\n' > "$override/witness.conf"
      systemctl daemon-reload
      exit 0
    fi
    # Info: (20270101 - Luphia) FR-OPS-50 Keep the sealing identity across mTLS renewals.
    if [[ $1 == rotate-witness || $1 == confirm-checkpoint ]]; then
      [[ -f $root.revoked && ! -e $root.grant ]]
      [[ -f $root.witness/binding.pem && -f $root.witness/standby.pem ]]
      ! systemctl is-active --quiet "$unit" || exit 1
      running=$(docker ps -q --filter "label=com.docker.compose.project=caloud-env-$id")
      [[ -z $running ]]
      if [[ $1 == confirm-checkpoint ]]; then
        [[ ${3:-} =~ ^[0-9a-f]{64}$ ]]
        /usr/local/lib/caloud/tpm-broker.py --confirm-checkpoint "$id" "$3"
        exit 0
      fi
      [[ ! -e /var/lib/caloud-safety/$id/pending ]]
      src=${3:?new client directory}
      [[ $src = /* && -d $src ]]
      for entry in client.pem client.key; do
        [[ -s $src/$entry && -f $src/$entry && ! -L $src/$entry ]]
        install -m 600 "$src/$entry" "$root.witness/$entry.next"
      done
      python3 -I -B -c 'import ssl,sys
ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT).load_cert_chain(*sys.argv[1:])' \
        "$root.witness/client.pem.next" "$root.witness/client.key.next"
      for entry in client.pem client.key; do
        mv "$root.witness/$entry.next" "$root.witness/$entry"
      done
      sync -f "$root.witness"
      exit 0
    fi
    if [[ $1 == revoke ]]; then
      mv "$root.grant" "$root.revoked"
      systemctl disable --now "$unit"
      echo 'Stop all processes that previously obtained the credential.'
      exit 0
    fi
    [[ ${3:-} =~ ^[0-9a-f]{40}$ && ${4:-} =~ ^[0-9a-f]{64}$ ]]
    key_size=32
    head_size=32
    if [[ -d $root.witness ]]; then
      key_size=64
      head_size=40
    fi
    if [[ ! -e $root.key ]]; then
      [[ ! -e $root.grant && ! -e $root.revoked ]]
      # Info: (20261231 - Luphia) FR-OPS-48 Never reset a prior high-water mark.
      install -d -m 700 "/var/lib/caloud-safety/$id"
      (set -C; head -c "$head_size" /dev/zero > "/var/lib/caloud-safety/$id/head")
      (set -C; head -c "$key_size" /dev/urandom > "$root.key")
    fi
    test "$(stat -c %s "$root.key")" = "$key_size"
    test "$(stat -c %s "/var/lib/caloud-safety/$id/head")" = "$head_size"
    printf '%s %s\n' "$3" "$4" > "$root.new"
    mv "$root.new" "$root.grant"
    systemctl enable "$unit"
    systemctl restart "$unit"
    ;;
  *) echo 'Use install, witness ENV ABSOLUTE_CONFIG_DIR, rotate-witness ENV ABSOLUTE_CONFIG_DIR, confirm-checkpoint ENV ID, grant ENV COMMIT COMPOSE_SHA256, revoke ENV or retire ENV COMMIT COMPOSE_SHA256' >&2; exit 2 ;;
esac
