#!/bin/bash
# Info: (20261228 - Luphia) FR-OPS-41. Standalone acceptance, never use a validator volume.
set -euo pipefail
cd "$(dirname "$0")"
test -x ./caloud_check
id=tpmsmoke
test ! -e /etc/caloud/tpm/$id.grant
data=$(mktemp -d)
trap 'if [[ -e /etc/caloud/tpm/$id.grant ]]; then ./tpm-admin.sh revoke "$id"; fi; rm -f "$data/probe.seal"; rmdir "$data"' EXIT
chown 65532:65532 "$data"
docker pull -q ubuntu:24.04
image=$(docker image inspect ubuntu:24.04 --format '{{index .RepoDigests 0}}')
./tpm-admin.sh grant "$id" "$(printf %040d 0)" "$(sha256sum caloud_check | cut -d' ' -f1)"
dir=/run/caloud-tpm/$id/$(sha256sum /etc/caloud/tpm/$id.grant | cut -c1-32)
for i in {1..30}; do [[ -S "$dir/broker.sock" ]] && break; sleep 1; done
test -S "$dir/broker.sock"
probe() {
    docker run --rm --network none --runtime runsc-tpm --user 65532:65532 --cap-drop ALL --read-only \
      -v "$PWD/caloud_check:/probe:ro" -v "$dir:/run/caloud-tpm:ro" -v "$data:/data" "$image" /probe "$1"
}
probe create
probe open
mv /etc/caloud/tpm/$id.grant /etc/caloud/tpm/$id.revoked
if probe open; then echo "revocation failed" >&2; exit 1; fi
systemctl disable --now caloud-tpm@$id.service
echo 'TPM smoke passed'
