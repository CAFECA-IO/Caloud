# ADR 0018：最小部署流程與 Runner 建置沙箱

- 狀態：Accepted
- 日期：2026-11-19
- 相關需求：FR-ENV-12、FR-OPS-04、FR-OPS-06、FR-OPS-11、FR-GH-01

## 背景

專案匯入並確認後（M5），流程就停住了。完整的驗證（M6）與發布（M7）需要好幾輪才能完成，在那之前用戶看不到服務實際跑起來。

這一輪先做最小可用流程：確認 → 建置 → 以 gVisor 啟動 → 健康檢查 → `https://<8 碼>.caloud.tw`。Runner 主機為 cafeca-dev-004，改為長期使用。

docs/07 §3.6 已規定：建置以 rootless BuildKit 執行，不使用主機 Docker 建置；建置可連外網，但封鎖雲端 metadata 與平臺內網。

2026-11-19 在 cafeca-dev-004 實測（Docker 29.4、gVisor 20261116.0、BuildKit v0.35.0）：

- 常駐的 rootless buildkitd 放在 runsc 中執行時，綁定掛載的 unix socket 從主機端連不到（gVisor 不對外暴露沙箱內建立的 socket）。
- 改成每次建置啟動一個 `buildctl-daemonless.sh` 容器（runsc、`--oci-worker-no-process-sandbox`），結果如下：
  - RUN 步驟的 `uname` 顯示 `4.19.0-gvisor`；
  - `apk add` 可連外網；
  - 閘道（主機 SSH）、`169.254.169.254`、區網都連不到；
  - 輸出 `type=docker` tarball 後 `docker load` 成功；
  - 小型映像約 20 秒。
- Docker 內建 DNS 在 gVisor 下不能用（同 ADR 0015），需要掛載 resolv.conf。

## 決策

### 1. 流程（FR-ENV-12）

1. 專案確認後，用戶按「部署」（`POST /api/projects/{id}/deploy`）。若專案是透過 GitHub 安裝匯入，push 到同一分支且新的解析與確認版本相同時，也會自動重新部署。
2. 控制面為專案配置一個 production 環境：8 碼子網域，之後固定不變。節點與網段沿用 M4-10 的選擇與配置。
3. 控制面送出 `Deploy`。EnvSpec 多帶 `source`：儲存庫網址、commit、根目錄、compose 目錄；私有儲存庫另附 git 授權標頭（1 小時的 installation token）。
4. agent 依序執行四個階段：
   - `fetch`：取得原始碼；
   - `build`：建置；
   - `start`：啟動（`docker compose up --wait`）；
   - `health`：健康檢查，由控制面執行。

   每個階段以 `EnvStatus.stage` 回報，輸出以 `EnvLog` 逐行回報。
5. 健康檢查：控制面經通道對對外服務發 `GET /`，60 秒內收到任何 HTTP 回應就算通過，接著路由生效。
6. 重新部署採「先停舊版、再啟新版」（保留 volume），會有短暫中斷；藍綠切換留給 M7-01。每個環境只保留最近 2 個映像。

### 2. 建置沙箱

- **每次建置一個臨時容器**，不常駐 buildkitd：
  ```
  docker run --rm --runtime runsc --network caloud-build
    --cpus 4 --memory 8g --pids-limit 4096
    -v <resolv.conf>:/etc/resolv.conf:ro -v <context>:/ctx:ro -v <out>:/out
    -v caloud-bkcache-<env>:/home/user/.local/share/buildkit
    -e BUILDKITD_FLAGS=--oci-worker-no-process-sandbox
    --entrypoint buildctl-daemonless.sh moby/buildkit@<固定 digest>
    build --frontend dockerfile.v0 --local context=/ctx --local dockerfile=<dir>
    --output type=docker,name=<tag>,dest=/out/image.tar
  ```
- **網路**：`caloud-build` bridge 的介面名稱是 `cldbuild`，符合 `cld+`，因此沿用 ADR 0015 的防火牆：可連外網，封鎖內網、metadata、主機與 TCP 25。網段 `10.239.0.0/24`，在環境用的 `10.240.0.0/12` 之外。
- **隔離**：
  - 不同建置之間：每次建置都是獨立的 gVisor 沙箱，沒有共用的 daemon 或 socket。
  - 快取：只在同一個環境的 volume 內共用，不跨用戶。
- **產出**：`docker load` 成 `caloud-env/<env>/<service>:<commit 前 12 碼>`。compose 改寫為 image 後，交給既有的 sandbox override（runsc、固定 IP）啟動。
- **映像**：`moby/buildkit:v0.35.0-rootless` 以 digest 固定，由 `runner-setup.sh` 預先拉取。

### 3. 權杖與 log

- installation token 只在 `Deploy` 訊息與 agent 的記憶體中。git 以 `GIT_CONFIG_*` 環境變數帶入（同 ADR 0017），不寫檔、不進 log；`EnvSource` 的 Debug 輸出遮蔽此欄位。
- log 每行最多 500 字、每個階段最多 2000 行；控制面每個環境保留最近 2000 行（`deploy_logs`）。

### 4. Runner 主機（cafeca-dev-004）

- `runner-setup.sh install` 新增以下項目，`uninstall` 一併移除：
  - 建立 `caloud-build` 網路；
  - 拉取 buildkit 映像；
  - 安裝 `caloud-agent.service`（systemd；以節點權杖檔重連）。
- 新增後台「Runner 節點」頁（原 M8-03 的一部分，提前為 M4-11）：列出節點、建立加入權杖、排空與啟用。

### 建置快取上限與磁碟檢查（2026-12-05 補充）

事件：cafeca-dev-004 磁碟用到 90%。每個環境的建置快取 volume（`caloud-bkcache-<環境>`）沒有上限，各累積 17–21 GB；另外 runner agent 在驗證建置中重新啟動，留下 17 GB 的孤兒快取。之後 Unimatrix 的 inference（pytorch 映像約 8 GB）建置時，`apt-get` 回報「You don't have enough free space」。因此：

- **快取上限**：每次部署建置完成後，以同一個 BuildKit 映像在 gVisor 中執行 `buildctl prune --keep-storage 10240`，每個環境的快取保留最多 10 GB。驗證環境結束時整個銷毀，不另外整理。
- **建置前檢查磁碟**：每個服務建置前，檢查建置目錄與 Docker 資料目錄的可用空間。少於 15 GB 時直接失敗並說明「Runner 磁碟空間不足：剩 N GB」，不再讓建置跑到一半才由 apt 等工具報錯。
- **建置工作目錄**：agent 可用 `--work-dir`（或 `CALOUD_AGENT_WORK_DIR`）把建置目錄（原始碼、匯出的 image.tar）與建置快取放到較大的磁碟，例如 cafeca-dev-004 的 `/workspace/caloud`（獨立分割區，216 GB 可用；根磁碟只剩 41 GB）。
  - 目錄權限 0700 root：主機上的其他使用者看不到建置內容。gVisor 的 gofer 以 root 存取，不受影響。
  - 快取改用 `<工作目錄>/bkcache/<環境>` 目錄（擁有者 uid 1000，給 rootless BuildKit 使用），取代 `caloud-bkcache-*` volume。改用後，agent 啟動時移除舊的 volume。
  - Docker 資料目錄（映像、App 的 volume）不動，因為主機上還有 livekit、ollama 等其他服務。
  - 安裝時以 `runner-setup.sh install --work-dir <目錄>` 設定。
- **清除中斷的驗證**：驗證開始時在建置目錄放標記，結束時移除。agent 啟動時，有標記的驗證環境一律銷毀，因為控制面已把中斷的驗證記為錯誤，不會繼續。沒有環境目錄、也沒有建置目錄的 `caloud-bkcache-*` volume 與 `caloud-env/<環境>/*` 映像，一併移除。

**補充（2026-12-13，containerd 資料目錄）**：cafeca-dev-004 的根分割區（79 GB）用到 100%，可用 0。Docker 29 預設使用 containerd 映像儲存區（`io.containerd.snapshotter.v1`），映像與 `docker build` 的建置快取放在 `/var/lib/containerd`，不在 Docker 資料目錄（`/var/lib/docker` 是獨立的 320 GB 分割區，只放 volume 等）；其中 31.7 GB 是在 Runner 上建置控制面映像留下的建置快取，另有 Unimatrix 兩個版本的映像各約 14.7 GB。因此：

- **containerd 資料目錄搬到大磁碟**：`runner-setup.sh containerd-dir --dir <目錄>` 停止 docker 與 containerd、以 `cp -a` 複製（保留 xattr 與硬連結，比對位元組數與檔案數）、原目錄改名為 `.old`、在 `/etc/fstab` 加 bind mount（`x-systemd.requires-mounts-for` 指向目標分割區）後啟動，比對前後的容器清單；確認無誤後再手動刪除 `.old`。XFS 需 `ftype=1`。停機時間約等於複製時間，容器依 restart 原則自動回來。
- 不納入 `install`：`install` 承諾不重啟既有容器，搬移必須停止 Docker，所以另立指令、由維運者選時間執行。
- 2026-12-13 已在兩台 Runner 執行，目錄為 `/workspace/containerd`：cafeca-dev-004 搬 33.6 GB、停機 38 秒；cafeca-dev-003 搬 26.1 GB、停機 35 秒。根分割區都降到 20%。
- 在 Runner 上建置控制面映像後，以 `docker builder prune` 清除建置快取。

**補充（2026-12-06，Docker 29.10）**：兩台 Runner 重灌為 Ubuntu 26.04 與 Docker 29.10 後，建置容器中的 rootlesskit 建立 user namespace 失敗（`fork/exec /proc/self/exe: operation not permitted`），所有建置都失敗。原因是 Docker 預設的 seccomp 設定檔不允許 `CLONE_NEWUSER`，而且 runsc 會在沙箱內套用這份設定檔；加上 `apparmor=unconfined` 無效。

因此建置與整理快取的臨時容器改加 `--security-opt seccomp=unconfined`。隔離邊界仍是 gVisor：容器內的系統呼叫由 gVisor 的 Sentry 處理，Sentry 本身受 runsc 對主機的 seccomp 限制，並不會因此直接開放主機的系統呼叫。執行期的環境容器維持預設的 seccomp。

**補充（2026-12-13，從控制面遠端安裝）**：加入新 Runner（211.22.118.147，全新的 Ubuntu 26.04，沒有 Docker 與 NVIDIA 驅動）時，原本的指令需要先取得 repo，且腳本要求主機已有 Docker。改為：

- 控制面提供與自己同一版本的安裝腳本與 agent，都不需登入：
  - `GET /runner-setup.sh`：編譯時內嵌的 `scripts/runner-setup.sh`；
  - `GET /runner/caloud-agent`：控制面映像內的 `caloud-agent`（與 `caloud` 同目錄，可用 `CALOUD_AGENT_BINARY` 指定），回應帶 `X-Caloud-Agent-Sha256`。
- 「加入節點」的指令改為 `curl -fsSL <控制面>/runner-setup.sh -o runner-setup.sh && sudo bash runner-setup.sh install --server <控制面> --join <權杖>`。先存成檔案，因為腳本會把自己裝到 `/usr/local/lib/caloud/`；以管線執行時改從 `--server` 下載。
- `install` 帶 `--server` 而沒有 `--agent` 時，從控制面下載 agent，核對 SHA-256 與 ELF 標頭後安裝。重新執行 `install --server <控制面>` 即可把 agent 更新到控制面的版本，並沿用既有的 `--work-dir`。
- `install` 先檢查相依套件，缺少才安裝，不升級既有套件（升級 Docker 會重啟主機上所有容器）。版本取套件庫當下的最新穩定版：
  - 基本套件：`ca-certificates`、`curl`、`gnupg`、`iptables`、`python3`、`pciutils`；
  - Docker Engine：Docker 官方 apt 套件庫（`docker-ce`、`containerd.io`、buildx 與 compose 外掛），以其簽章金鑰驗證；只支援 Ubuntu 與 Debian，套件庫尚未提供該版本代號時停止並說明。2026-12-13 時為 Docker 29.10；
  - NVIDIA 驅動（ADR 0022）：`lspci` 偵測到 NVIDIA 顯示卡但沒有驅動時，從 Ubuntu 套件庫挑選 gVisor nvproxy 支援的最新 `server-open` 分支（以 `runsc nvproxy list-supported-drivers` 比對候選版本），安裝無圖形介面的 `nvidia-headless-*`。優先使用 Canonical 簽章的預先建置模組（`linux-modules-nvidia-*`，Secure Boot 可用），沒有時用 DKMS。2026-12-13 時為 R620（LTS）620.70.06，gVisor 20261130.0 支援；
  - 驅動要重新開機才會載入。安裝程序照常完成（agent 先以無 GPU 上線），並裝上 agent 啟動前的 `gpu-refresh`：開機後偵測到驅動、而 `runsc-gpu` 尚未註冊時，補做 nvidia-container-toolkit、CDI 規格與 `runsc-gpu` 設定。
- gVisor 維持固定版本與 SHA-256（20261130.0，2026-12-13 為最新版）。

## 考慮過的方案

| 方案 | 優點 | 缺點 |
| --- | --- | --- |
| 主機 Docker 直接 `docker build` | 最簡單、有快取 | 建置以 runc 執行，可連主機與內網，違反 07 §3.6 |
| 常駐 rootless buildkitd（runsc） | 快取共用、啟動快 | socket 從主機連不到；no-process-sandbox 下各建置可讀彼此的狀態目錄 |
| 常駐 buildkitd（runc）＋ TCP | 可用 | RUN 步驟能連到 daemon API，跨租戶風險 |
| **每次建置一個 gVisor 臨時容器（採用）** | 建置之間完全隔離；沿用環境防火牆 | 每次多數秒啟動；快取限同一環境 |

## 影響

- 協定：`EnvSpec.source`、`AgentMsg::EnvLog`、`EnvStatus.stage`，皆為選用欄位，舊 agent 相容。
- 資料表：`environments` 新增 `project`、`commit_sha`、`stage`；新增 `deploy_logs`。
- `caloud-runner` 使用 `caloud_orchestrator::git` 取得原始碼（ADR 0012 已允許 runner 依賴 orchestrator）。
