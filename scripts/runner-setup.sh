#!/usr/bin/env bash
# Info: (20261219 - Luphia) Runner 主機設定（ADR 0015、ADR 0018、FR-OPS-11）：gVisor runtime、環境防火牆、建置環境與 agent 服務。
#
# Info: (20261219 - Luphia)   curl -fsSL https://<控制面>/runner-setup.sh -o runner-setup.sh
# Info: (20261219 - Luphia)   sudo bash runner-setup.sh install --server https://<控制面> --join <加入權杖> [--work-dir <建置目錄>]
# Info: (20261219 - Luphia)                                            # 缺少的套件（Docker、NVIDIA 驅動與 toolkit 等）自動安裝；
# Info: (20261219 - Luphia)                                            # agent 從控制面下載（與控制面同一版本），安裝並啟動 agent 服務
# Info: (20261219 - Luphia)   sudo scripts/runner-setup.sh install [--agent <caloud-agent 執行檔>]
# Info: (20261219 - Luphia)                                            # 只安裝 Runner 環境，或以本機的 agent 執行檔安裝
# Info: (20261219 - Luphia)   sudo runner-setup.sh upgrade --server <控制面> --id <更新 id> --commit <版本> --expect <agent SHA-256>
# Info: (20261219 - Luphia)                                            # 遠端更新（ADR 0051，由 agent 以 systemd-run 執行）：不安裝套件，
# Info: (20261219 - Luphia)                                            # 套用主機設定、換 agent，等新 agent 連上並通過自我檢查，否則換回舊版
# Info: (20261219 - Luphia)   sudo scripts/runner-setup.sh status      # 顯示目前狀態
# Info: (20261219 - Luphia)   sudo scripts/runner-setup.sh uninstall   # 完整移除（含 agent 服務、節點權杖、建置網路與映像）
# Info: (20261219 - Luphia)   sudo scripts/runner-setup.sh containerd-dir --dir <目錄>
# Info: (20261219 - Luphia)                                            # 把 containerd 的資料（映像、建置快取）搬到較大的磁碟；會停止 Docker（ADR 0018 補充）
#
# Info: (20261219 - Luphia) 函式名稱以 do_ 開頭，避免遮蔽同名指令（例如 install）。
# Info: (20261219 - Luphia) 只動 Caloud 自己的檔案與 chain：
# Info: (20261219 - Luphia)   /usr/local/lib/caloud/gvisor/            runsc 與 gvisor-bin/
# Info: (20261219 - Luphia)   /etc/docker/daemon.json                  只合併 runtimes.runsc 與（有 GPU 時）runtimes.runsc-gpu（預設 runtime 不變）
# Info: (20261219 - Luphia)   缺少時安裝（apt）：ca-certificates curl gnupg iptables python3 pciutils；
# Info: (20261219 - Luphia)     Docker 官方 apt 套件庫的 docker-ce（/etc/apt/keyrings/docker.asc、/etc/apt/sources.list.d/docker.list）
# Info: (20261219 - Luphia)   有 NVIDIA GPU 時（ADR 0022）：Ubuntu 的 nvidia-headless-<分支>-server-open（gVisor 支援的最新分支）、
# Info: (20261219 - Luphia)     NVIDIA 官方 apt 套件 nvidia-container-toolkit、/etc/cdi/caloud-gpu.json
# Info: (20261219 - Luphia)   iptables CALOUD-ENV-FWD（DOCKER-USER）、CALOUD-ENV-IN（INPUT）
# Info: (20261219 - Luphia)   /etc/systemd/system/caloud-firewall.service  開機還原規則
# Info: (20261219 - Luphia)   docker 網路 caloud-build（bridge cldbuild，10.239.0.0/24）與 BuildKit 映像（ADR 0018）
# Info: (20261219 - Luphia)   /etc/systemd/system/caloud-agent.service、/etc/caloud/agent.env、/var/lib/caloud-agent/
set -euo pipefail

# Info: (20261231 - Luphia) FR-ENV-13 升級前以 runsc nvproxy list-supported-drivers 核對現有驅動及 620.70.10。
GVISOR_VERSION="20261231.0"
GVISOR_SHA256="d2f16f65f82d3d8d2e6eb138de574f66d253bcb2adaceecd312d89ecd3e3f3ea"
GVISOR_URL="https://storage.googleapis.com/gvisor/releases/pool/${GVISOR_VERSION}/binary-amd64/runsc.deb"
PREFIX=/usr/local/lib/caloud
RUNSC="$PREFIX/gvisor/runsc"
DAEMON_JSON=/etc/docker/daemon.json
MARKER="$PREFIX/daemon-json-created"
UNIT=/etc/systemd/system/caloud-firewall.service
AGENT_UNIT=/etc/systemd/system/caloud-agent.service
AGENT_ENV=/etc/caloud/agent.env
AGENT_STATE=/var/lib/caloud-agent
# Info: (20261219 - Luphia) 建置與驗證沙箱（ADR 0018、ADR 0020）：介面名稱符合 cld+，沿用環境防火牆
BUILD_NET=caloud-build
BUILD_SUBNET=10.239.0.0/24
BUILDKIT_IMAGE="moby/buildkit@sha256:5987568f92dafbfb679879de59c1cd8d26597f5f6635c314e166164e2615870c"
# Info: (20261219 - Luphia) 驗證的相依套件漏洞掃描（ADR 0020）：osv-scanner v2.3.0
OSV_IMAGE="ghcr.io/google/osv-scanner@sha256:6421cdd773a54fad5fd991895b4f3840beba55a2f30a8182185919e13979a2c8"
# Info: (20261219 - Luphia) 帶資料遷移的輔助容器（ADR 0049）：GNU tar／findutils；安裝時拉取並以 digest 固定給 agent
HELPER_TAG="debian:bookworm-slim"
# Info: (20261231 - Luphia) FR-ENV-06 與備份工作容器使用相同的固定摘要。
BACKUP_IMAGE="python@sha256:632b142d1919e68b62ff253ce73cec78dc0ea7ae7809f096f50e36311ac3d0b2"
HELPER=""
# Info: (20261219 - Luphia) 環境網段介面（ADR 0015：bridge 名稱 cld<索引>）
IFACE="cld+"
BLOCKED="10.0.0.0/8 172.16.0.0/12 192.168.0.0/16 169.254.0.0/16 100.64.0.0/10"

# Info: (20261219 - Luphia) apt 安裝後不要詢問或自動重啟服務（Ubuntu needrestart）
export DEBIAN_FRONTEND=noninteractive NEEDRESTART_SUSPEND=1

need_root() { [ "$(id -u)" = 0 ] || { echo "請以 root 執行（sudo）。" >&2; exit 1; }; }

# Info: (20261219 - Luphia) ---------------------------------------------------------------- 防火牆
firewall_up() {
  for c in CALOUD-ENV-FWD CALOUD-ENV-IN; do iptables -N "$c" 2>/dev/null || iptables -F "$c"; done
  iptables -A CALOUD-ENV-FWD -i "$IFACE" -o "$IFACE" -j RETURN
  iptables -A CALOUD-ENV-FWD -i "$IFACE" -m conntrack --ctstate ESTABLISHED,RELATED -j RETURN
  for n in $BLOCKED; do iptables -A CALOUD-ENV-FWD -i "$IFACE" -d "$n" -j DROP; done
  iptables -A CALOUD-ENV-FWD -i "$IFACE" -p tcp --dport 25 -j DROP
  iptables -A CALOUD-ENV-IN -i "$IFACE" -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT
  iptables -A CALOUD-ENV-IN -i "$IFACE" -j DROP
  iptables -N DOCKER-USER 2>/dev/null || true
  iptables -C DOCKER-USER -j CALOUD-ENV-FWD 2>/dev/null || iptables -I DOCKER-USER 1 -j CALOUD-ENV-FWD
  iptables -C INPUT -j CALOUD-ENV-IN 2>/dev/null || iptables -I INPUT 1 -j CALOUD-ENV-IN
}

firewall_down() {
  while iptables -D DOCKER-USER -j CALOUD-ENV-FWD 2>/dev/null; do :; done
  while iptables -D INPUT -j CALOUD-ENV-IN 2>/dev/null; do :; done
  for c in CALOUD-ENV-FWD CALOUD-ENV-IN; do iptables -F "$c" 2>/dev/null || true; iptables -X "$c" 2>/dev/null || true; done
}

# Info: (20261219 - Luphia) ---------------------------------------------------------------- daemon.json
# Info: (20261219 - Luphia) 合併或移除 runtimes.runsc／runsc-gpu；其他設定原樣保留
daemon_json() {
  python3 - "$1" "$DAEMON_JSON" "$RUNSC" <<'PY'
import json, os, sys
action, path, runsc = sys.argv[1], sys.argv[2], sys.argv[3]
cfg = {}
if os.path.exists(path):
    with open(path) as f:
        text = f.read().strip()
        cfg = json.loads(text) if text else {}
rt = cfg.setdefault("runtimes", {})
if action == "add":
    rt["runsc"] = {"path": runsc}
    if os.path.exists("/dev/tpmrm0"):
        rt["runsc-tpm"] = {"path": runsc, "runtimeArgs": ["--host-uds=open"]}
elif action == "add-gpu":
    # Info: (20261219 - Luphia) ADR 0022：同一個 runsc，帶 --nvproxy；只給宣告 GPU 的服務使用
    rt["runsc-gpu"] = {"path": runsc, "runtimeArgs": ["--nvproxy"]}
elif action == "remove-gpu":
    rt.pop("runsc-gpu", None)
else:
    rt.pop("runsc", None)
    rt.pop("runsc-tpm", None)
    rt.pop("runsc-gpu", None)
tmp = path + ".caloud-tmp"
with open(tmp, "w") as f:
    json.dump(cfg, f, indent=2)
    f.write("\n")
os.replace(tmp, path)
PY
}

# Info: (20261219 - Luphia) ---------------------------------------------------------------- GPU（ADR 0022）
NV_KEYRING=/usr/share/keyrings/nvidia-container-toolkit-keyring.gpg
NV_LIST=/etc/apt/sources.list.d/nvidia-container-toolkit.list
CDI_SPEC=/etc/cdi/caloud-gpu.json

# Info: (20261219 - Luphia) 驅動版本；驅動未載入時（剛安裝或更新、尚未重新開機）nvidia-smi 會把錯誤印在 stdout 並失敗，視為沒有驅動
gpu_driver() {
  local v
  v=$(nvidia-smi --query-gpu=driver_version --format=csv,noheader 2>/dev/null | head -1 | tr -d ' ') || true
  case "$v" in [0-9]*.[0-9]*) echo "$v" ;; esac
}

# Info: (20261219 - Luphia) CDI 規格 caloud.dev/gpu：去掉 nvidia-persistenced 的 socket 與執行檔（gVisor 無法 bind mount Unix socket）
gpu_cdi() {
  local tmp; tmp=$(mktemp --suffix .json)
  nvidia-ctk cdi generate --quiet --vendor caloud.dev --class gpu --format json --output "$tmp"
  mkdir -p "$(dirname "$CDI_SPEC")"
  python3 - "$tmp" "$CDI_SPEC" <<'PY'
import json, os, sys
src, dst = sys.argv[1], sys.argv[2]
spec = json.load(open(src))
def strip(edits):
    if edits.get("mounts"):
        edits["mounts"] = [m for m in edits["mounts"] if "nvidia-persistenced" not in m.get("hostPath", "")]
strip(spec.get("containerEdits", {}))
for d in spec.get("devices", []):
    strip(d.get("containerEdits", {}))
tmp = dst + ".caloud-tmp"
with open(tmp, "w") as f:
    json.dump(spec, f, indent=1)
os.replace(tmp, dst)
PY
  rm -f "$tmp"
}

# Info: (20261219 - Luphia) 驅動更新後 CDI 規格引用的函式庫會失效：版本不在規格中時重新產生（ADR 0022）
AGENT_DROPIN=/etc/systemd/system/caloud-agent.service.d/gpu-refresh.conf
gpu_refresh() {
  need_root
  local driver; driver=$(gpu_driver)
  [ -n "$driver" ] || { echo "▸ GPU：沒有 NVIDIA 驅動，略過"; return 0; }
  # Info: (20261219 - Luphia) 安裝時剛裝驅動（重新開機前無法設定）：開機後在這裡完成 toolkit、CDI 與 runsc-gpu
  if ! grep -q '"runsc-gpu"' "$DAEMON_JSON" 2>/dev/null && "$RUNSC" nvproxy list-supported-drivers 2>/dev/null | grep -qx "$driver"; then
    echo "▸ GPU：尚未註冊 runsc-gpu，完成 GPU 設定（驅動 $driver）"
    gpu_setup
    systemctl reload docker
    return 0
  fi
  command -v nvidia-ctk >/dev/null || { echo "▸ GPU：沒有 nvidia-ctk，略過"; return 0; }
  if [ -f "$CDI_SPEC" ] && grep -q "\.so\.$driver\"" "$CDI_SPEC"; then
    echo "▸ GPU：CDI 規格已符合驅動 $driver"
    return 0
  fi
  echo "▸ GPU：重新產生 CDI 規格（驅動 $driver）"
  gpu_cdi
}

# Info: (20261219 - Luphia) 開機或 agent 重新啟動前自動更新 CDI 規格；失敗不影響 agent 啟動
gpu_dropin() {
  mkdir -p "$(dirname "$AGENT_DROPIN")"
  cat > "$AGENT_DROPIN" <<UNIT
[Service]
# Info: (20261219 - Luphia) 開機後第一次可能要等網路並安裝 toolkit
TimeoutStartSec=300
ExecStartPre=-$PREFIX/runner-setup.sh gpu-refresh
UNIT
  systemctl daemon-reload
}

# Info: (20261219 - Luphia) 有 NVIDIA GPU 時：安裝 nvidia-container-toolkit、產生 CDI 規格、註冊 runsc-gpu；驅動不在 gVisor 支援清單時略過
gpu_setup() {
  if ! command -v nvidia-smi >/dev/null || [ -z "$(gpu_driver)" ]; then
    if [ -n "$REBOOT_NEEDED" ]; then echo "▸ GPU：驅動尚未載入，重新開機後自動設定"; else echo "▸ GPU：未偵測到 NVIDIA GPU，略過"; fi
    daemon_json remove-gpu
    rm -f "$CDI_SPEC"
    return 0
  fi
  local driver; driver=$(gpu_driver)
  if ! "$RUNSC" nvproxy list-supported-drivers 2>/dev/null | grep -qx "$driver"; then
    echo "▸ GPU：驅動 $driver 不在 gVisor ${GVISOR_VERSION} 的 nvproxy 支援清單，略過（請更新驅動或 gVisor）" >&2
    daemon_json remove-gpu
    rm -f "$CDI_SPEC"
    return 0
  fi
  if ! command -v nvidia-ctk >/dev/null; then
    echo "▸ GPU：安裝 nvidia-container-toolkit（NVIDIA 官方 apt 套件庫，以其簽章金鑰驗證）"
    command -v apt-get >/dev/null || { echo "只支援以 apt 安裝 nvidia-container-toolkit。" >&2; exit 1; }
    # Info: (20261219 - Luphia) 開機時（agent 啟動前的 gpu-refresh）網路可能還沒通：最多等 120 秒
    for _ in $(seq 60); do curl -fsI --max-time 5 https://nvidia.github.io/libnvidia-container/gpgkey >/dev/null 2>&1 && break; sleep 2; done
    curl -fsSL https://nvidia.github.io/libnvidia-container/gpgkey | gpg --dearmor --yes -o "$NV_KEYRING"
    chmod 644 "$NV_KEYRING"   # Info: (20261219 - Luphia) apt 以 _apt 讀取，不受呼叫端 umask 影響
    curl -fsSL https://nvidia.github.io/libnvidia-container/stable/deb/nvidia-container-toolkit.list \
      | sed "s#deb https://#deb [signed-by=$NV_KEYRING] https://#g" > "$NV_LIST"
    chmod 644 "$NV_LIST"
    apt-get update -q -o Dir::Etc::sourcelist="$NV_LIST" -o Dir::Etc::sourceparts=- -o APT::Get::List-Cleanup=0 >/dev/null
    DEBIAN_FRONTEND=noninteractive apt-get install -y -q -o Acquire::Retries=5 nvidia-container-toolkit >/dev/null
  fi
  echo "▸ GPU：產生 CDI 規格 $CDI_SPEC（caloud.dev/gpu）"
  gpu_cdi
  echo "▸ GPU：註冊 Docker runtime runsc-gpu（nvproxy，驅動 $driver）"
  daemon_json add-gpu
  gpu_dropin
}

# Info: (20261219 - Luphia) ---------------------------------------------------------------- 相依套件（ADR 0018 補充：遠端安裝）
# Info: (20261219 - Luphia) 只在缺少時安裝，不升級既有套件（升級 Docker 會重啟所有容器）；版本取各套件庫當下的最新穩定版
DOCKER_KEYRING=/etc/apt/keyrings/docker.asc
DOCKER_LIST=/etc/apt/sources.list.d/docker.list
REBOOT_NEEDED=""

apt_install() {
  DEBIAN_FRONTEND=noninteractive apt-get install -y -q --no-install-recommends "$@" >/dev/null
}

ensure_base() {
  local missing="" c p
  for c in curl:curl gpg:gnupg iptables:iptables python3:python3 lspci:pciutils dpkg-deb:dpkg sha256sum:coreutils; do
    command -v "${c%%:*}" >/dev/null || missing="$missing ${c#*:}"
  done
  [ -f /etc/ssl/certs/ca-certificates.crt ] || missing="$missing ca-certificates"
  [ -z "$missing" ] && return 0
  command -v apt-get >/dev/null || { echo "缺少：$missing；只支援以 apt 自動安裝，請先自行安裝。" >&2; exit 1; }
  echo "▸ 安裝基本套件：$missing"
  apt-get update -q >/dev/null
  # shellcheck disable=SC2086
  for p in $missing; do apt_install "$p"; done
}

# Info: (20261219 - Luphia) Docker 官方 apt 套件庫（以其簽章金鑰驗證）；已有 docker 時不動
ensure_docker() {
  if command -v docker >/dev/null; then
    systemctl is-active --quiet docker || systemctl start docker
    return 0
  fi
  command -v apt-get >/dev/null || { echo "找不到 docker；只支援以 apt 自動安裝，請先自行安裝 Docker Engine。" >&2; exit 1; }
  # shellcheck disable=SC1091
  local id codename; id=$(. /etc/os-release; echo "$ID"); codename=$(. /etc/os-release; echo "${VERSION_CODENAME:-}")
  case "$id" in ubuntu|debian) ;; *) echo "自動安裝 Docker 只支援 Ubuntu 與 Debian（目前：$id）。" >&2; exit 1 ;; esac
  local repo="https://download.docker.com/linux/$id"
  curl -fsI "$repo/dists/$codename/Release" >/dev/null \
    || { echo "Docker 官方套件庫尚未提供 $id $codename，請先自行安裝 Docker Engine。" >&2; exit 1; }
  echo "▸ 安裝 Docker Engine（Docker 官方 apt 套件庫，$id $codename）"
  install -m 755 -d "$(dirname "$DOCKER_KEYRING")"
  curl -fsSL "$repo/gpg" -o "$DOCKER_KEYRING"
  chmod 644 "$DOCKER_KEYRING"
  echo "deb [arch=$(dpkg --print-architecture) signed-by=$DOCKER_KEYRING] $repo $codename stable" > "$DOCKER_LIST"
  chmod 644 "$DOCKER_LIST"
  apt-get update -q >/dev/null
  DEBIAN_FRONTEND=noninteractive apt-get install -y -q docker-ce docker-ce-cli containerd.io docker-buildx-plugin docker-compose-plugin >/dev/null
  systemctl enable --now docker >/dev/null 2>&1
  echo "  Docker $(docker version --format '{{.Server.Version}}' 2>/dev/null)"
}

nvidia_gpu_present() { lspci -nd 10de: 2>/dev/null | grep -Eq ' 03(00|02):'; }

# Info: (20261219 - Luphia) 有 NVIDIA GPU 但沒有驅動：安裝 gVisor nvproxy 支援的最新 Ubuntu server-open 分支（無圖形介面套件）。
# Info: (20261219 - Luphia) 優先使用 Canonical 簽章的預先建置模組（Secure Boot 可用），否則 DKMS。需要重新開機才會載入。
ensure_gpu_driver() {
  nvidia_gpu_present || return 0
  if [ -n "$(gpu_driver)" ]; then return 0; fi
  if command -v nvidia-smi >/dev/null; then
    echo "▸ GPU：已安裝 NVIDIA 驅動但尚未載入（需要重新開機）"
    REBOOT_NEEDED=1; return 0
  fi
  command -v apt-get >/dev/null || { echo "▸ GPU：偵測到 NVIDIA GPU，但只支援以 apt 安裝驅動，略過" >&2; return 0; }
  local supported branch ver chosen=""
  supported=$("$RUNSC" nvproxy list-supported-drivers 2>/dev/null || true)
  apt-get update -q >/dev/null
  for branch in $(apt-cache pkgnames nvidia-headless-no-dkms- | sed -nE 's/^nvidia-headless-no-dkms-([0-9]+)-server-open$/\1/p' | sort -rn); do
    ver=$(apt-cache policy "nvidia-utils-$branch-server" | sed -nE 's/^ *Candidate: ([0-9.]+)-.*/\1/p')
    if [ -n "$ver" ] && echo "$supported" | grep -qx "$ver"; then chosen=$branch; break; fi
    echo "  分支 $branch（$ver）不在 gVisor ${GVISOR_VERSION} 的 nvproxy 支援清單"
  done
  [ -n "$chosen" ] || { echo "▸ GPU：套件庫中沒有 gVisor ${GVISOR_VERSION} 支援的驅動，略過 GPU（請更新 gVisor 或自行安裝驅動）" >&2; return 0; }
  echo "▸ GPU：安裝 NVIDIA 驅動 $chosen-server-open（$ver）"
  if apt-cache show "linux-modules-nvidia-$chosen-server-open-$(uname -r)" >/dev/null 2>&1; then
    apt_install "nvidia-headless-no-dkms-$chosen-server-open" "nvidia-utils-$chosen-server" "linux-modules-nvidia-$chosen-server-open-$(uname -r)"
  else
    if mokutil --sb-state 2>/dev/null | grep -q enabled; then
      echo "  警告：Secure Boot 已啟用且沒有預先建置的模組，DKMS 模組需自行登錄 MOK 才能載入" >&2
    fi
    apt_install "linux-headers-$(uname -r)" dkms
    apt_install "nvidia-headless-$chosen-server-open" "nvidia-utils-$chosen-server"
  fi
  # Info: (20261219 - Luphia) 重開機後由 agent 啟動前的 gpu-refresh 完成 toolkit、CDI 與 runsc-gpu 設定
  REBOOT_NEEDED=1
}

do_install() {
  need_root
  do_install_steps
}

do_install_steps() {
  [ "$(uname -m)" = x86_64 ] || { echo "目前只支援 x86_64。" >&2; exit 1; }
  if [ -z "$UPGRADE" ]; then
    ensure_base
    ensure_docker
  fi
  local tmp; tmp=$(mktemp -d)
  INSTALL_TMP=$tmp
  # shellcheck disable=SC2064
  [ -n "$UPGRADE" ] || trap "rm -rf '$tmp'" EXIT
  echo "▸ 下載 gVisor ${GVISOR_VERSION}"
  curl -fsSL -o "$tmp/runsc.deb" "$GVISOR_URL"
  echo "${GVISOR_SHA256}  $tmp/runsc.deb" | sha256sum -c --quiet
  dpkg-deb -x "$tmp/runsc.deb" "$tmp/x"
  mkdir -p "$PREFIX/gvisor"
  install -m 755 "$tmp/x/usr/bin/runsc" "$tmp/x/usr/bin/containerd-shim-runsc-v1" "$PREFIX/gvisor/"
  rm -rf "$PREFIX/gvisor/gvisor-bin"; cp -r "$tmp/x/usr/bin/gvisor-bin" "$PREFIX/gvisor/"; chmod -R a+rx "$PREFIX/gvisor"
  [ -n "$UPGRADE" ] || ensure_gpu_driver
  echo "▸ 註冊 Docker runtime runsc（reload，不重啟容器）"
  mkdir -p "$(dirname "$DAEMON_JSON")"
  [ -e "$DAEMON_JSON" ] || touch "$MARKER"
  daemon_json add
  gpu_setup
  systemctl reload docker
  echo "▸ 環境防火牆"
  firewall_up
  cat > "$UNIT" <<UNIT
[Unit]
Description=Caloud Runner environment firewall (ADR 0015)
After=docker.service
Wants=docker.service

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=$PREFIX/runner-setup.sh firewall-up
ExecStop=$PREFIX/runner-setup.sh firewall-down

[Install]
WantedBy=multi-user.target
UNIT
  self_install
  systemctl daemon-reload
  systemctl enable caloud-firewall.service >/dev/null 2>&1
  echo "▸ 建置環境（網路 $BUILD_NET、BuildKit 映像）"
  docker network inspect "$BUILD_NET" >/dev/null 2>&1 \
    || docker network create --driver bridge --subnet "$BUILD_SUBNET" -o com.docker.network.bridge.name=cldbuild "$BUILD_NET" >/dev/null
  docker pull -q "$BUILDKIT_IMAGE" >/dev/null
  docker pull -q "$OSV_IMAGE" >/dev/null
  docker pull -q "$HELPER_TAG" >/dev/null
  docker image inspect "$BACKUP_IMAGE" >/dev/null 2>&1 || docker pull -q "$BACKUP_IMAGE" >/dev/null \
    || echo "異地備份映像尚未下載，第一次備份將自動重試。" >&2
  HELPER=$(docker image inspect --format '{{index .RepoDigests 0}}' "$HELPER_TAG" 2>/dev/null || true)
  if [ -n "$REBOOT_NEEDED" ]; then gpu_dropin; fi
  agent_install
  echo "✓ 完成。用 $PREFIX/bin/caloud-agent --self-check --state-dir $AGENT_STATE 驗證。"
  if [ -n "$REBOOT_NEEDED" ]; then
    echo "！已安裝 NVIDIA 驅動，請重新開機；開機後 agent 啟動前會自動完成 GPU 設定（nvidia-container-toolkit、CDI、runsc-gpu）。"
  fi
}

# Info: (20261219 - Luphia) ---------------------------------------------------------------- 遠端更新（ADR 0051）
# Info: (20261219 - Luphia) 結果寫在 agent 狀態目錄的 upgrade.json，agent 重新連線時回報控制面
UPGRADE_WAIT=180

upgrade_result() {
  local status=$1 error=${2:-}
  python3 - "$AGENT_STATE/upgrade.json" "$UPID" "$status" "$error" <<'PY'
import json, os, sys, time
path, uid, status, error = sys.argv[1:5]
rep = {"id": uid, "status": status, "at": int(time.time())}
if error:
    rep["error"] = error
tmp = path + ".tmp"
with open(tmp, "w") as f:
    json.dump(rep, f)
os.chmod(tmp, 0o600)
os.replace(tmp, path)
PY
}

# Info: (20261219 - Luphia) 新 agent 連上控制面後寫 session.json（commit、隔離自我檢查）；等它出現且比開始時間新
upgrade_wait() {
  local since=$1
  for _ in $(seq "$UPGRADE_WAIT"); do
    if [ -f "$BRIDGE.connected" ] && [ -f "$AGENT_STATE/session.json" ] && python3 - "$AGENT_STATE/session.json" "$since" "$COMMIT" <<'PY'
import json, sys
s = json.load(open(sys.argv[1]))
ok = s.get("at", 0) >= int(sys.argv[2]) and s.get("commit") == sys.argv[3] and s.get("isolation") is True
sys.exit(0 if ok else 1)
PY
    then return 0; fi
    sleep 1
  done
  return 1
}

upgrade_rollback() {
  local why=$1
  echo "▸ 換回舊版：$why" >&2
  [ -f "$PREFIX/bin/caloud-agent.prev" ] && install -m 755 "$PREFIX/bin/caloud-agent.prev" "$PREFIX/bin/caloud-agent"
  [ -f "$PREFIX/runner-setup.sh.prev" ] && install -m 755 "$PREFIX/runner-setup.sh.prev" "$PREFIX/runner-setup.sh"
  upgrade_result rolled_back "$why"
  systemctl restart caloud-agent.service || true
  sleep 40
}

# Info: (20261231 - Luphia) FR-OPS-28 等控制面確認轉送能力，排空舊通道後才能重啟。
bridge_start() {
  rm -f "$BRIDGE.ready" "$BRIDGE.connected"
  "$PREFIX/bin/caloud-agent" --state-dir "$AGENT_STATE" --upgrade-bridge "$UPID" &
  BRIDGE_PID=$!
  for _ in $(seq 15); do
    kill -0 "$BRIDGE_PID" || return 1
    if [ -f "$BRIDGE.ready" ]; then
      sleep 20
      kill -0 "$BRIDGE_PID" || return 1
      [ ! -f "$BRIDGE.connected" ] || return 1
      return 0
    fi
    sleep 1
  done
  return 1
}

upgrade_trap() {
  local code=$?
  set +e
  rm -rf "${INSTALL_TMP:-}"
  if [ "$code" != 0 ] && [ -z "$UPGRADE_SWAPPED" ]; then
    install -m 755 "$PREFIX/bin/caloud-agent.prev" "$PREFIX/bin/caloud-agent"
    [ ! -f "$PREFIX/runner-setup.sh.prev" ] || install -m 755 "$PREFIX/runner-setup.sh.prev" "$PREFIX/runner-setup.sh"
    upgrade_result failed "交接前停止更新（結束碼 $code），詳見 journalctl -u caloud-upgrade-${UPID:0:8}"
  fi
  if [ -n "${BRIDGE_PID:-}" ]; then
    kill "$BRIDGE_PID" 2>/dev/null
    wait "$BRIDGE_PID" 2>/dev/null
  fi
  rm -f "$BRIDGE.ready" "$BRIDGE.connected"
  return "$code"
}

do_upgrade() {
  need_root
  [ -n "$SERVER" ] && [ -n "$UPID" ] && [ -n "$COMMIT" ] && [ -n "$EXPECT" ] \
    || { echo "upgrade 需要 --server、--id、--commit、--expect。" >&2; exit 2; }
  [ -x "$PREFIX/bin/caloud-agent" ] || { echo "這台主機尚未安裝 agent，請先執行 install。" >&2; exit 1; }
  [[ "$UPID" =~ ^[a-zA-Z0-9-]{1,64}$ ]] || exit 2
  BRIDGE="$AGENT_STATE/bridge-$UPID"
  UPGRADE=1
  echo "▸ 遠端更新 $UPID → $COMMIT"
  cp -p "$PREFIX/bin/caloud-agent" "$PREFIX/bin/caloud-agent.prev"
  [ -f "$PREFIX/runner-setup.sh" ] && cp -p "$PREFIX/runner-setup.sh" "$PREFIX/runner-setup.sh.prev"
  trap upgrade_trap EXIT
  local started; started=$(date +%s)
  # Info: (20261219 - Luphia) 與 install 相同的步驟，但不安裝或升級套件；agent 從控制面下載並核對雜湊，最後重新啟動
  UPGRADE_SWAPPED=""
  do_install_steps
  echo "▸ 等待新 agent 連上控制面並通過自我檢查（最多 ${UPGRADE_WAIT} 秒）"
  if upgrade_wait "$started"; then
    upgrade_result "done"
    echo "✓ 更新完成"
  else
    upgrade_rollback "新 agent 在 ${UPGRADE_WAIT} 秒內沒有以 $COMMIT 連上控制面或隔離自我檢查未通過"
    exit 1
  fi
}

# Info: (20261219 - Luphia) 把腳本本身裝到 $PREFIX（開機還原防火牆、gpu-refresh 使用）；以管線執行時（沒有檔案）從控制面下載
self_install() {
  [ "$0" -ef "$PREFIX/runner-setup.sh" ] && return 0
  if [ -f "$0" ] && head -1 "$0" | grep -q bash; then
    install -m 755 "$0" "$PREFIX/runner-setup.sh"
  elif [ -n "$SERVER" ]; then
    curl -fsSL "$SERVER/runner-setup.sh" -o "$PREFIX/runner-setup.sh.tmp"
    chmod 755 "$PREFIX/runner-setup.sh.tmp"; mv -f "$PREFIX/runner-setup.sh.tmp" "$PREFIX/runner-setup.sh"
  else
    echo "無法取得腳本檔案，請先下載後再執行：curl -fsSL <控制面>/runner-setup.sh -o runner-setup.sh" >&2; exit 1
  fi
}

# Info: (20261219 - Luphia) 從控制面下載與其同一版本的 agent，核對 X-Caloud-Agent-Sha256
agent_download() {
  local dir hdr sum
  dir=$(mktemp -d)
  echo "▸ 下載 caloud-agent（$SERVER）"
  curl -fsSL -D "$dir/h" -o "$dir/caloud-agent" "$SERVER/runner/caloud-agent" \
    || { rm -rf "$dir"; echo "無法從 $SERVER 下載 caloud-agent，請以 --agent 指定執行檔。" >&2; exit 1; }
  hdr=$(tr -d '\r' < "$dir/h" | sed -nE 's/^[Xx]-[Cc]aloud-[Aa]gent-[Ss]ha256: *([0-9a-f]{64})$/\1/p' | tail -1)
  sum=$(sha256sum "$dir/caloud-agent" | cut -d' ' -f1)
  if [ -z "$hdr" ] || [ "$hdr" != "$sum" ] || { [ -n "$EXPECT" ] && [ "$EXPECT" != "$sum" ]; } || [ "$(head -c4 "$dir/caloud-agent" | od -An -tx1 | tr -d ' ')" != 7f454c46 ]; then
    rm -rf "$dir"; echo "下載的 caloud-agent 校驗失敗。" >&2; exit 1
  fi
  mkdir -p "$PREFIX/bin"
  install -m 755 "$dir/caloud-agent" "$PREFIX/bin/caloud-agent"
  rm -rf "$dir"
}

# Info: (20261219 - Luphia) agent 執行檔與 systemd 服務；加入權杖只寫入 root 可讀的 env 檔，註冊後改用節點權杖
agent_install() {
  if [ -n "$AGENT_BIN" ]; then
    mkdir -p "$PREFIX/bin"
    install -m 755 "$AGENT_BIN" "$PREFIX/bin/caloud-agent"
  elif [ -n "$SERVER" ]; then
    agent_download
  fi
  [ -n "$SERVER" ] || return 0
  [ -x "$PREFIX/bin/caloud-agent" ] || { echo "找不到 caloud-agent，請以 --agent 指定執行檔。" >&2; exit 1; }
  echo "▸ agent 服務（$SERVER）"
  # Info: (20261219 - Luphia) 重新執行 install（例如更新 agent）時沿用既有的建置目錄
  if [ -z "$WORK" ] && [ -f "$AGENT_ENV" ]; then
    WORK=$(sed -n 's/^CALOUD_AGENT_WORK_DIR=//p' "$AGENT_ENV" | tail -1)
  fi
  mkdir -p "$(dirname "$AGENT_ENV")" "$AGENT_STATE"
  chmod 700 "$AGENT_STATE"
  # Info: (20261219 - Luphia) 自行加入的設定（例如 CALOUD_LAN_ADDR）原樣保留
  ( umask 077
    { [ -f "$AGENT_ENV" ] && grep -vE '^(CALOUD_AGENT_SERVER|CALOUD_AGENT_JOIN|CALOUD_AGENT_WORK_DIR|CALOUD_HELPER_IMAGE)=' "$AGENT_ENV" || true
      echo "CALOUD_AGENT_SERVER=$SERVER"; [ -n "$JOIN" ] && echo "CALOUD_AGENT_JOIN=$JOIN"; [ -n "$WORK" ] && echo "CALOUD_AGENT_WORK_DIR=$WORK"; [ -n "$HELPER" ] && echo "CALOUD_HELPER_IMAGE=$HELPER"; } > "$AGENT_ENV.tmp"
    mv -f "$AGENT_ENV.tmp" "$AGENT_ENV" )
  cat > "$AGENT_UNIT" <<UNIT
[Unit]
Description=Caloud Runner agent (ADR 0012, ADR 0018)
After=docker.service caloud-firewall.service network-online.target
Wants=docker.service network-online.target

[Service]
EnvironmentFile=$AGENT_ENV
ExecStart=$PREFIX/bin/caloud-agent --state-dir $AGENT_STATE
Restart=always
RestartSec=10

[Install]
WantedBy=multi-user.target
UNIT
  systemctl daemon-reload
  systemctl enable caloud-agent.service >/dev/null 2>&1
  if [ -n "$UPGRADE" ]; then
    bridge_start
    UPGRADE_SWAPPED=1
    systemctl restart caloud-agent.service || { upgrade_rollback "無法重新啟動 agent"; exit 1; }
  else
    systemctl restart caloud-agent.service
  fi
}

do_uninstall() {
  need_root
  systemctl disable --now caloud-agent.service >/dev/null 2>&1 || true
  # Info: (20261219 - Luphia) 建置工作目錄（ADR 0018 補充）：只移除 Caloud 自己的子目錄
  local work; work=$(sed -n 's/^CALOUD_AGENT_WORK_DIR=//p' "$AGENT_ENV" 2>/dev/null || true)
  [ -n "$work" ] && rm -rf "$work/builds" "$work/bkcache" && rmdir "$work" 2>/dev/null || true
  rm -f "$AGENT_UNIT" "$AGENT_ENV" "$AGENT_DROPIN"; rm -rf "$AGENT_STATE"
  docker network rm "$BUILD_NET" >/dev/null 2>&1 || true
  docker image rm "$BUILDKIT_IMAGE" "$OSV_IMAGE" >/dev/null 2>&1 || true
  systemctl disable caloud-firewall.service >/dev/null 2>&1 || true
  rm -f "$UNIT"; systemctl daemon-reload
  firewall_down
  if [ -e "$DAEMON_JSON" ]; then
    # Info: (20261219 - Luphia) 先移除 runsc 並 reload（直接刪檔再 reload 不會清掉已註冊的 runtime）
    daemon_json remove
    rm -f "$CDI_SPEC"
    systemctl reload docker
    if [ -e "$MARKER" ]; then
      python3 -c 'import json,sys; c=json.load(open(sys.argv[1])); c.get("runtimes") == {} and c.pop("runtimes"); sys.exit(0 if c == {} else 1)' "$DAEMON_JSON" \
        && rm -f "$DAEMON_JSON"
    fi
  fi
  rm -rf "$PREFIX"
  echo "✓ 已移除。"
}

# Info: (20261219 - Luphia) containerd 資料目錄搬到大磁碟（ADR 0018 補充，2026-12-13）：停止 docker／containerd、複製、原路徑改為 bind mount。
# Info: (20261219 - Luphia) 會暫停主機上的容器（依 restart 原則自動回來），所以不放進 install。原目錄留在 <原目錄>.old，確認後再手動刪除。
do_containerd_dir() {
  need_root
  local src=/var/lib/containerd dst="$DIR" parent mnt before after
  [ -n "$dst" ] || { echo "請用 --dir 指定目錄，例如 --dir /workspace/containerd。" >&2; exit 2; }
  if mountpoint -q "$src"; then
    echo "$src 已經掛載自 $(findmnt -no SOURCE "$src")，不需要搬移。"; return 0
  fi
  [ -e "$dst" ] && { echo "$dst 已存在，請指定新的目錄。" >&2; exit 1; }
  [ -e "$src.old" ] && { echo "$src.old 已存在，請先確認並移除。" >&2; exit 1; }
  parent=$(dirname "$dst"); mkdir -p "$parent"
  mnt=$(findmnt -no TARGET -T "$parent")
  [ "$mnt" != / ] || { echo "$dst 與 $src 在同一個根分割區，搬移沒有效果。" >&2; exit 1; }
  if [ "$(findmnt -no FSTYPE -T "$parent")" = xfs ]; then
    xfs_info "$mnt" | grep -q 'ftype=1' || { echo "$mnt 是 XFS 但 ftype=0，不能放 overlay 快照。" >&2; exit 1; }
  fi
  before=$(mktemp); after=$(mktemp)
  # shellcheck disable=SC2064
  trap "rm -f '$before' '$after'" EXIT
  docker ps --format '{{.Names}}' | sort > "$before"
  echo "▸ 停止 docker 與 containerd（執行中的容器 $(wc -l < "$before") 個）"
  systemctl stop docker.socket docker containerd
  echo "▸ 複製 $src → $dst"
  mkdir -p "$dst"
  cp -a "$src/." "$dst/"
  local sb db sf df
  sb=$(du -sx --bytes "$src" | cut -f1); db=$(du -sx --bytes "$dst" | cut -f1)
  sf=$(find "$src" -xdev | wc -l); df=$(find "$dst" | wc -l)
  if [ "$sb" != "$db" ] || [ "$sf" != "$df" ]; then
    echo "複製結果不一致（位元組 $sb／$db，檔案 $sf／$df），維持原目錄並重新啟動。" >&2
    systemctl start containerd docker; exit 1
  fi
  mv "$src" "$src.old"
  mkdir "$src"; chmod --reference="$src.old" "$src"
  cp -p /etc/fstab /etc/fstab.pre-containerd
  echo "$dst $src none bind,x-systemd.requires-mounts-for=$mnt 0 0" >> /etc/fstab
  systemctl daemon-reload
  mount "$src"
  echo "▸ 啟動 containerd 與 docker"
  systemctl start containerd docker
  sleep 20
  docker ps --format '{{.Names}}' | sort > "$after"
  if diff -q "$before" "$after" >/dev/null; then
    echo "✓ 完成：容器清單與搬移前相同（$(wc -l < "$after") 個）。確認服務正常後執行 rm -rf $src.old 釋放空間。"
  else
    echo "⚠ 容器清單與搬移前不同："; diff "$before" "$after" || true
  fi
}

do_status() {
  echo "runsc:        $([ -x "$RUNSC" ] && "$RUNSC" --version | head -1 || echo 未安裝)"
  echo "docker 註冊:   $(docker info --format '{{range $k, $v := .Runtimes}}{{$k}} {{end}}' 2>/dev/null)"
  echo "防火牆 FWD:    $(iptables -S CALOUD-ENV-FWD 2>/dev/null | grep -c -- '-A' || true) 條"
  echo "防火牆 IN:     $(iptables -S CALOUD-ENV-IN 2>/dev/null | grep -c -- '-A' || true) 條"
  echo "開機還原:      $(systemctl is-enabled caloud-firewall.service 2>/dev/null || echo 未安裝)"
  echo "建置網路:      $(docker network inspect "$BUILD_NET" --format '{{index .Options "com.docker.network.bridge.name"}}' 2>/dev/null || echo 未建立)"
  echo "BuildKit:     $(docker image inspect --format '{{.Id}}' "$BUILDKIT_IMAGE" >/dev/null 2>&1 && echo 已拉取 || echo 未拉取)"
  echo "agent 服務:    $([ -f "$AGENT_UNIT" ] && { systemctl is-active caloud-agent.service 2>/dev/null || true; } || echo 未安裝)"
  echo "containerd:   $(findmnt -no SOURCE /var/lib/containerd 2>/dev/null || echo "/var/lib/containerd（根分割區）")"
  if command -v nvidia-smi >/dev/null && [ -z "$(gpu_driver)" ]; then
    echo "GPU:          已安裝 NVIDIA 驅動但未載入（需要重新開機）"
  elif command -v nvidia-smi >/dev/null; then
    echo "GPU:          $(nvidia-smi --query-gpu=name,memory.total --format=csv,noheader 2>/dev/null | paste -sd ';') 驅動 $(gpu_driver)"
    echo "nvproxy 支援:  $("$RUNSC" nvproxy list-supported-drivers 2>/dev/null | grep -qx "$(gpu_driver)" && echo 是 || echo 否)"
    echo "nvidia-ctk:   $(command -v nvidia-ctk >/dev/null && echo 已安裝 || echo 未安裝)"
    echo "CDI 規格:     $([ -f "$CDI_SPEC" ] && echo "$CDI_SPEC" || echo 未產生)$(grep -q "\.so\.$(gpu_driver)\"" "$CDI_SPEC" 2>/dev/null || echo "（與驅動不符，請執行 gpu-refresh）")"
  fi
}

AGENT_BIN="" SERVER="" JOIN="" WORK="" DIR="" UPID="" COMMIT="" EXPECT="" UPGRADE="" UPGRADE_SWAPPED="" INSTALL_TMP=""
cmd="${1:-}"; [ $# -gt 0 ] && shift
while [ $# -gt 0 ]; do
  case "$1" in
    --agent) AGENT_BIN="${2:?}"; shift 2 ;;
    --server) SERVER="${2:?}"; shift 2 ;;
    --join) JOIN="${2:?}"; shift 2 ;;
    --work-dir) WORK="${2:?}"; shift 2 ;;
    --dir) DIR="${2:?}"; shift 2 ;;
    --id) UPID="${2:?}"; shift 2 ;;
    --commit) COMMIT="${2:?}"; shift 2 ;;
    --expect) EXPECT="${2:?}"; shift 2 ;;
    *) echo "未知參數：$1" >&2; exit 2 ;;
  esac
done
case "$SERVER" in ""|https://*) ;; *) echo "--server 需以 https:// 開頭。" >&2; exit 2 ;; esac
case "$WORK" in ""|/*) ;; *) echo "--work-dir 需為絕對路徑。" >&2; exit 2 ;; esac
case "$DIR" in ""|/*) ;; *) echo "--dir 需為絕對路徑。" >&2; exit 2 ;; esac
case "$UPID$COMMIT" in *[!a-zA-Z0-9-]*) echo "--id、--commit 只能包含英數字與 -。" >&2; exit 2 ;; esac
case "$EXPECT" in ""|[0-9a-f][0-9a-f]*) ;; *) echo "--expect 需為 SHA-256（hex）。" >&2; exit 2 ;; esac

case "$cmd" in
  install) do_install ;;
  upgrade) do_upgrade ;;
  uninstall) do_uninstall ;;
  status) do_status ;;
  firewall-up) need_root; firewall_up ;;
  firewall-down) need_root; firewall_down ;;
  gpu-refresh) gpu_refresh; [ -f "$AGENT_DROPIN" ] || gpu_dropin ;;
  containerd-dir) do_containerd_dir ;;
  *) echo "用法：$0 install [--server <網址> --join <權杖>] [--agent <執行檔>] [--work-dir <建置目錄>]|upgrade …|status|gpu-refresh|containerd-dir --dir <目錄>|uninstall" >&2; exit 2 ;;
esac
