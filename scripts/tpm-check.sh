#!/bin/bash
# Info: (20261228 - Luphia) FR-OPS-41. Standalone acceptance, never use a validator volume.
set -euo pipefail
cd "$(dirname "$0")"
test -x ./caloud_check
id=smoke$(od -An -N8 -tx1 /dev/urandom | tr -d ' ')
test ! -e "/etc/caloud/tpm/$id.key"
test ! -e "/var/lib/caloud-safety/$id"
test ! -e "/run/caloud-tpm/$id"
test ! -e /etc/caloud/tpm/$id.grant
data=$(mktemp -d)
holder=
cleanup() {
    if [[ -n $holder ]]; then docker rm -f "$holder" >/dev/null; fi
    if [[ -e /etc/caloud/tpm/$id.grant ]]; then ./tpm-admin.sh revoke "$id"; fi
    systemctl disable --now "caloud-tpm@$id.service" || return 1
    rm -f "$data/probe.seal" "/etc/caloud/tpm/$id.key" "/etc/caloud/tpm/$id.revoked"
    rm -f "/run/caloud-tpm-admin-$id.lock"
    rm -rf "/var/lib/caloud-safety/$id" "/run/caloud-tpm/$id"
    rmdir "$data"
}
trap cleanup EXIT
chown 65532:65532 "$data"
docker pull -q ubuntu:24.04
image=$(docker image inspect ubuntu:24.04 --format '{{index .RepoDigests 0}}')
./tpm-admin.sh grant "$id" "$(printf %040d 0)" "$(sha256sum caloud_check | cut -d' ' -f1)"
dir=/run/caloud-tpm/$id/$(sha256sum /etc/caloud/tpm/$id.grant | cut -c1-32)
for i in {1..30}; do [[ -S "$dir/broker.sock" ]] && break; sleep 1; done
test -S "$dir/broker.sock"
probe() {
    local mode=$1
    shift
    docker run "$@" --network none --runtime runsc-tpm --user 65532:65532 --cap-drop ALL --read-only \
      -v "$PWD/caloud_check:/probe:ro" -v "$dir:/run/caloud-tpm:ro" -v "$data:/data" "$image" /probe "$mode"
}
# Info: (20261231 - Luphia) FR-OPS-48 Only count an explicit refusal while the first sandbox is alive.
probe create --rm
holder=$(probe hold -d)
for i in {1..60}; do
    if docker logs "$holder" | grep -q 'Caloud seal OK'; then break; fi
    sleep 0.25
done
docker logs "$holder" | grep -q 'Caloud seal OK'
if reason=$(probe open --rm 2>&1); then echo 'duplicate unseal allowed' >&2; exit 1; fi
[[ $reason == *'Caloud TPM request rejected'* ]]
[[ $(docker inspect -f '{{.State.Running}}' "$holder") == true ]]
docker rm -f "$holder" >/dev/null
holder=
probe open --rm
mv /etc/caloud/tpm/$id.grant /etc/caloud/tpm/$id.revoked
if probe open --rm; then echo "revocation failed" >&2; exit 1; fi
systemctl disable --now caloud-tpm@$id.service
echo 'TPM smoke passed'
