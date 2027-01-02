# Caloud

**自架的容器托管平台。** 用 CAFECA 身分登入網頁，有兩種上線方式：

- **專案**：匯入 GitHub 儲存庫。Caloud 會自動解析要怎麼建置與執行，在隔離的環境中驗證；通過後建置並部署到 Runner 節點，開出 HTTPS 網址。之後 push 就會自動驗證與更新，PR 也會收到驗證結果。
- **系統服務（App，Admin 專用）**：上傳一份 docker compose 檔，立即在 Caloud 主機上啟動，再把網域轉發過去。適合平臺自己的元件與內部工具。

也可以讓 Claude 等 AI 助手透過 MCP 代為操作。

以 Rust 開發，控制面是**單一執行檔**，同時提供管理介面、REST API、MCP 端點與反向代理（Edge）；Runner 節點執行 `caloud-agent`，以 gVisor 隔離用戶的程式。

![Caloud 系統架構](docs/images/architecture.svg)

---

## 目錄

- [適合誰](#適合誰)
- [功能](#功能)
- [運作原理](#運作原理)
- [部署](#部署)
- [操作](#操作)
- [GPU 支援](#gpu-支援)
- [設定](#設定)
- [疑難排解](#疑難排解)
- [專案結構與開發](#專案結構與開發)
- [目前限制與路線圖](#目前限制與路線圖)

## 適合誰

- 團隊的服務都放在 GitHub，想要**推上去就驗證、通過就上線**，不必自己寫 Dockerfile、CI 與部署腳本。
- 有一台 Docker 主機，想讓團隊成員**自助部署**內部工具（Metabase、Grafana、部落格、API 服務…），又不想給每個人 SSH 與 root 權限。
- 想用 **CAFECA 身分**統一登入，不另外管理帳號密碼。
- 想讓 **AI 助手**直接幫忙部署、查 log、設定網域。

## 功能

| 功能 | 說明 | 狀態 |
| --- | --- | --- |
| 匯入 GitHub 儲存庫 | 公開儲存庫貼網址即可；私有儲存庫經 Caloud GitHub App 授權；支援 monorepo 子目錄 | ✅ |
| 自動解析 | 依序採用 `.caloud/compose.yml`、compose、Dockerfile、語言範本（Node、Python、Go、Rust）、純靜態網站（見[純靜態網站](#純靜態網站)）；每項判斷附信心度與依據（檔案與行號），可編輯 | ✅ |
| 驗證與報告 | 在隔離環境中建置、秘密外洩掃描、相依套件漏洞、lint、專案測試、煙霧測試、log 檢查；與前次比較；報告可下載 | ✅ |
| 部署到 Runner | gVisor 隔離的 BuildKit 建置、gVisor 執行；健康檢查通過後開出 `https://<8 碼>.<網域池>`；未通過驗證不部署 | ✅ |
| 藍綠發布與回滾 | 入口就緒後才交接流量，可讓單例背景服務[跟隨新槽位](docs/volume-backups.md#背景服務跟隨無中斷部署)。失敗保留舊版 | ✅ |
| [Production 具名卷備份](docs/volume-backups.md) | 限定來源、短期角色、隔離還原、活躍鏈共同檢查點與單一寫入者交接 | M8-04、M9-47 本機驗證 |
| Staging | 隨選部署的測試環境（12 碼網址），變數沿用 production、可覆寫；閒置休眠、有人開啟時自動喚醒 | ✅ |
| 暫停與恢復 | 暫停時容器停止、資料與網址保留；恢復不需重新建置 | ✅ |
| GitHub 整合 | push 自動驗證並更新部署；PR 驗證、Checks 與 PR 留言 | ✅ |
| 秘密變數 | 依環境加密保存、只寫不讀、log 遮蔽；資料庫密碼與 `${CALOUD_GEN_*}` 自動產生，任何變數都能一鍵產生隨機值（見[自動產生秘密值](#自動產生秘密值)） | ✅ |
| 發布前任務 | migration、seed 在切換前執行，失敗保留舊版 | ✅ |
| 建置資源與配額 | 後台設定建置 CPU、記憶體與每月建置分鐘 | ✅ |
| GPU 服務 | 從 GitHub 匯入的專案可使用 NVIDIA GPU，在 gVisor 中以 nvproxy 執行；依宣告的顯示記憶體分配到放得下的卡（見 [GPU 支援](#gpu-支援)） | ✅ |
| Runner 節點 | 一次性權杖加入、自我檢查（隔離、防火牆、GPU）、依容量與顯示記憶體調度、排空 | ✅ |
| 服務遷移 | Admin 把環境連同 volume 資料與上線的映像搬到指定 Runner：預檢、預同步、短暫停機、兩端逐檔比對後才切換，失敗自動退回原節點；停機期間訪客看到「服務遷移中」頁（見[服務在 Runner 之間遷移](#服務在-runner-之間遷移)） | ✅ |
| CAFECA 登入 | Passkey 簽署，後端以公開 RPC 驗證；不需 API key、不需向 CAFECA 註冊 | ✅ |
| 第一位登入者即 Super Admin | 部署後第一個登入的人自動取得最高權限；之後的人預設「待核准」 | ✅ |
| 切換帳號與 QR 登入 | 側欄「切換帳號」；用手機上的其他 CAFECA 身分掃 QR code 登入這台電腦 | ✅ |
| 用戶網域 | 「我的網域」托管自己的網域（TXT 驗證一次，子網域免驗證），把網域或子網域指到專案的環境與服務；DNS 指向後自動申請憑證 | ✅ |
| 申請 caloud.tw 子網域 | 沒有網域也能申請 `<名稱>.caloud.tw`：免驗證、免設定 DNS；依名稱字數分等級，數量由後台控制 | ✅ |
| 容器 log 檢視器 | 專案頁「Logs」分頁與系統服務抽屜：逐一查看每個容器的 log 或依時間合併；等級篩選、搜尋標示、即時跟隨、JSON 拆欄位、堆疊追蹤收合、容器重啟分隔線與原因、複製與下載（見[查看容器 log](#查看容器-log)） | ✅ |
| 訪客狀態頁 | 服務暫停（503）、服務遷移中（503，附進度）、服務異常（502）、找不到服務（404）時，瀏覽器看到附插圖的說明頁；API 用戶端維持純文字 | ✅ |
| 系統服務（App，Admin） | 上傳 compose：安全檢查 → 加入隔離網路 → `docker compose up`；網域 TXT 驗證後轉發到 service:port | ✅ |
| 管理介面 | 總覽、專案、我的網域、連接 AI 助理；Admin 另有系統服務、網域、使用者、Runner 節點、HTTPS 憑證、固定 IP；淺色／深色 | ✅ |
| MCP 介面 | AI 助手經 `POST /mcp` 操作（Claude 以 OAuth 授權、其他用戶端以個人權杖，都有範圍）：專案驗證結果、staging 部署、我的網域；Admin 另有系統服務、網域與使用者，共 32 個工具 | ✅ |
| AI Agent 修正迴圈 | 專案唯讀金鑰讓 Claude Code 等讀取驗證問題、程式碼片段與 log，修正後 push 自動重新驗證 | ✅ |
| 稽核紀錄 | 登入、部署、網域、角色、權杖變更皆有紀錄，標示來源（網頁／MCP） | ✅ |
| HTTPS 自動憑證 | Let's Encrypt：網域池 wildcard（Cloudflare DNS-01）與已驗證網域（HTTP-01），`:80` 轉 HTTPS | ✅ |
| WebSocket 轉發 | WebSocket 與 HTTP Upgrade；回應以串流轉發（SSE 可用） | ✅ |
| 固定 IP、port 轉發、節點離線自動搬移 | 已實作，尚未在正式環境啟用（M7-43～46） | 🚧 |
| 專案匯入與 production 部署的 MCP 工具、用戶自有設備、外部網站遷入 Caloud | | M7 規劃中 |
| log 串流（SSE，目前每 3 秒更新）、使用者配額、方案與計費 | | M3、M8 規劃中 |

## 運作原理

### 1. 登入：Sign in with CAFECA

CAFECA 身分是一個鏈上的智能合約帳戶，由使用者裝置上的 Passkey 控制。Caloud 不保存任何密碼：

![Sign in with CAFECA 登入流程](docs/images/signin-flow.svg)

- **防重放**：nonce 由 Caloud 產生，5 分鐘內有效且只能用一次。
- **防仿冒網站**：使用者簽署的訊息包含 Caloud 的網域，換到別的網站使用會驗證失敗。
- **不信任任何第三方**：Caloud 自己計算 EIP-712 雜湊，直接向公開 RPC 呼叫使用者身分合約的 `isValidSignature` 驗證。
- **使用者 ID** 就是身分合約地址，換裝置或恢復帳戶後都不變。
- **第一位登入者**：建立使用者時以單一 SQL 陳述式判斷「資料庫是否還沒有任何使用者」，兩人同時登入也只會有一位成為 Super Admin（[ADR 0004](docs/adr/0004-first-login-super-admin.md)）。

### 2. 系統服務（App）部署與流量轉發

系統服務只給 Admin 使用（[ADR 0033](docs/adr/0033-system-services.md)）；一般使用者部署的是下一節的「專案」。

![App 部署與流量轉發](docs/images/deploy-flow.svg)

- **一個 App ＝ 一個 compose project**，名稱為 `caloud-<id 前 12 碼>`，App 之間網路互相隔離。
- **安全檢查**：Caloud 需要存取 docker.sock（等同主機 root），所以會拒絕可能逃逸到主機的設定，例如 `ports`、`privileged`、`cap_add`、`network_mode: host`、主機路徑掛載、`build`、`env_file`。完整清單見[安全規範 §3](docs/07-security.md#3-compose-政策)。
- **override**：Caloud 替每個 service 加上 `caloud-edge` 網路與 alias `caloud-<id>-<service>`、記憶體與程序數上限、`restart: unless-stopped`。容器不對主機開 port，只能經由 Caloud 的反向代理被存取。
- **熱更新路由**：只有「網域已驗證、已綁定、App 運作中」才進入路由表；任何變更後立即重新載入，不中斷進行中的連線。

### 3. 專案：從儲存庫到上線

控制面（Caloud）負責解析、排程與對外流量，用戶的程式只在 **Runner 節點**上執行。Runner 主動以 WebSocket 連回控制面，不需要對外開 port。

1. **匯入**：取得指定分支的最新 commit。私有儲存庫使用 GitHub App 的 installation token，權杖只經環境變數交給 git。
2. **解析**：產生平臺用的 compose，並列出以下判斷，每項附信心度與依據：
   - 服務、對外服務與 port；
   - 附加資料庫；
   - 環境變數與持久化目錄；
   - 需要的系統套件；
   - 測試指令與發布前任務。

   低信心的項目要在確認頁勾選。只讀不執行（[ADR 0014](docs/adr/0014-analyzer-crate.md)）。
3. **驗證**：每次一個用完即銷毀的驗證環境，依序執行 10 個階段：
   - 取得；
   - 解析；
   - 建置；
   - 靜態檢查：秘密外洩、相依套件漏洞、lint；
   - 啟動；
   - 專案測試；
   - 煙霧測試；
   - log 檢查；
   - 彙整；
   - 銷毀。

   有 Blocker 或 High 問題即未通過（[ADR 0020](docs/adr/0020-verification.md)）。
4. **部署**：依序經過取得原始碼、建置、發布前任務、啟動、健康檢查。
   - 建置：每次在 gVisor 中跑一個臨時 BuildKit，不共用 Docker daemon；
   - 啟動：每個環境有自己的網段與 bridge，防火牆擋下內網、雲端 metadata 與 Runner 主機本身（[ADR 0015](docs/adr/0015-runner-sandbox.md)、[ADR 0018](docs/adr/0018-minimal-deploy.md)）。
5. **對外**：Edge 終結 TLS，經 Runner 主動建立的通道把流量送進環境。

### 4. 網域驗證

![網域設定四步驟](docs/images/domain-flow.svg)

必須先證明你擁有網域（TXT 紀錄）才能讓它轉發流量，避免有人綁定別人的網域。用戶托管的網域驗證一次即涵蓋所有子網域；從平臺網域申請的子網域（例如 `<名稱>.caloud.tw`）由平臺的萬用字元 DNS 與憑證涵蓋，不需要驗證。

### 5. MCP：讓 AI 助手操作 Caloud

![MCP 介面運作方式](docs/images/mcp-flow.svg)

- MCP 以 OAuth 2.1 授權：Claude 等用戶端開啟 Caloud 授權頁，在瀏覽器以 CAFECA 登入後按「允許」，取得有範圍的短效 token；不支援 OAuth 的用戶端改用在網頁建立的**個人權杖**（[ADR 0046](docs/adr/0046-mcp-oauth.md)，取代 [ADR 0008](docs/adr/0008-mcp-interface.md) 的身分部分）。
- 權杖代表你本人，權限永遠等於你**目前**的角色；被改為待核准或停用時立即失效。
- MCP 與網頁共用同一個服務層，權限、compose 安全檢查、錯誤訊息完全一致。

## 部署

### 需求

| 項目 | 版本 |
| --- | --- |
| Linux 主機（控制面） | 可對外提供 80 與 443 port |
| Runner 節點（部署專案才需要） | x86_64 Linux、Docker、iptables、python3；可與控制面同機，建議分機 |
| Docker Engine | 24 以上 |
| Docker Compose plugin | 2.20 以上（需要 `--wait`） |
| 網域 | 每個要托管的網域都要能設定 A 與 TXT 紀錄 |

### 用 Docker Compose 部署（建議）

```bash
git clone <此 repo> caloud && cd caloud
cp deploy/.env.example deploy/.env      # 依下方說明修改
export CALOUD_COMMIT=$(git rev-parse --short HEAD) CALOUD_BUILT_AT=$(date -u +%FT%TZ)   # 建置識別（選填）
docker compose -f deploy/docker-compose.yml up -d --build
docker compose -f deploy/docker-compose.yml logs -f caloud
```

`deploy/docker-compose.yml` 會：

- 對外開放 `80`（轉 HTTPS 與 ACME 驗證）與 `443`（管理介面、App 與專案網址；TLS 終結或 SNI 直通）
- 管理介面另在 `8080` **只綁定主機的 127.0.0.1**，供 SSH 通道備用
- 掛載 `/var/run/docker.sock`，並把資料存在 `caloud-data` volume（SQLite、compose 檔）
- 建立 `caloud-edge` 網路，Caloud 與所有 App 容器都會加入

### 連到管理介面

CAFECA 簽章會綁定管理介面的網址，所以 `CALOUD_PUBLIC_ORIGIN` 必須**和瀏覽器網址列完全相同**；CAFECA 只接受 `https://` 或本機的 `http://localhost`。MCP 的 OAuth 授權也綁定這個網址（[ADR 0046](docs/adr/0046-mcp-oauth.md)）：改變後，Claude 等用戶端的既有授權全部失效，需要重新連線。

建議直接以網域對外（[ADR 0017](docs/adr/0017-github-app-public-console.md)）：

1. 把網域的 A 紀錄指向主機。
2. 在 `deploy/.env` 設定以下兩項，然後重啟：

   ```bash
   CALOUD_PUBLIC_ORIGIN=https://caloud.example.com
   CALOUD_ACME_EMAIL=ops@example.com
   ```

Caloud 會用 HTTP-01 自動申請憑證，Edge 把這個網域轉給管理介面。CAFECA 簽章綁定 origin，改成網域後，經 SSH 通道以 localhost 登入就會失效。

還沒有網域時，可以先用 SSH 通道：

```bash
# deploy/.env
CALOUD_PUBLIC_ORIGIN=http://localhost:8080

# 你的電腦
ssh -L 8080:localhost:8080 <主機>
# 瀏覽器開啟 http://localhost:8080
```

### 第一次登入

> [!IMPORTANT]
> 部署完成後**立即**登入。第一個登入的人會成為 Super Admin，且無法轉移。

1. 開啟管理介面 →「以 CAFECA 登入」→ 在 CAFECA 錢包確認並以 Passkey 簽署。
2. 你現在是 Super Admin。之後登入的人會出現在「使用者」頁等待核准。

### 準備部署專案（Admin）

部署專案還需要下列設定，都在管理介面完成：

| 步驟 | 位置 | 說明 |
| --- | --- | --- |
| 1. 主金鑰 | `deploy/.env` 的 `CALOUD_MASTER_KEY` | 加密秘密變數、Cloudflare 權杖與 GitHub App 機密；用 `openssl rand -base64 32` 產生並離線備份 |
| 2. 網域池 | 「HTTPS 憑證」→「新增網域池」 | 環境網址的根網域（例如 `caloud.example.com`），用途選 production、staging、verify。<br>DNS 加一筆 `*.<根網域>` 的 A 紀錄指向主機。<br>設定 Cloudflare 權杖後以 DNS-01 申請 wildcard 憑證 |
| 3. Runner 節點 | 「Runner 節點」→「加入節點」 | 在 Runner 主機（Ubuntu 22.04 以上或 Debian，x86_64）執行畫面上的指令：`curl -fsSL <管理介面網址>/runner-setup.sh -o runner-setup.sh && sudo bash runner-setup.sh install --server <管理介面網址> --join <權杖>`。<br>權杖只顯示一次，60 分鐘內有效。<br>腳本與 agent 都從控制面下載，與控制面同一版本。缺少的基本套件、Docker Engine（Docker 官方套件庫）與 NVIDIA 驅動（gVisor 支援的最新 server-open 分支）會自動安裝，不升級既有套件；剛裝驅動時需重新開機，開機後自動完成 GPU 設定。<br>接著安裝 gVisor、環境防火牆、建置環境與 agent 服務；以 reload 生效，不重啟主機上既有的容器。<br>更新 agent：「Runner 節點」頁的「更新 agent」或「全部更新」，預設每天 03:00（UTC+8）自動更新；2026-12-14 以前安裝的 agent 要先在主機上執行一次 `sudo /usr/local/lib/caloud/runner-setup.sh install --server <管理介面網址>`。<br>根磁碟較小時，加上 `--work-dir <較大磁碟上的目錄>`，建置目錄與建置快取會放在那裡。映像（containerd）預設在根磁碟，可另外執行 `sudo scripts/runner-setup.sh containerd-dir --dir <較大磁碟上的目錄>` 搬過去（會停止 Docker，主機上的容器暫停數十秒）。<br>節點通過自我檢查後才會接工作 |
| 4. 開放申請子網域（選填） | 「網域」→「開放申請子網域」→「開放新網域」 | 依步驟選網域池（或已驗證的主網域）、設定 DNS、確認開放後，用戶可在「我的網域」申請 `<名稱>.<網域池>`；同頁設定依字數的等級、預設配額與個別用戶的上限 |
| 5. GitHub App（私有儲存庫才需要） | 「GitHub App」 | 在 GitHub 建立 App，把畫面上的 Callback URL 與 Webhook URL 填入；再把 App ID、Client ID、Client secret、Webhook secret、私鑰填回 Caloud，見下方說明 |

GitHub App 的設定：

- **權限**：Contents（Read-only）、Metadata（Read-only）、Checks（Read & write）、Pull requests（Read & write）、Deployments（Read & write）。
- **事件**：Push、Create、Pull request。
- **安裝時要求用戶授權**：勾選「Request user authorization (OAuth) during installation」。

之後變更權限，要在各安裝（組織的 Settings → GitHub Apps）接受新權限才會生效。

### 備份與升級

若缺少現成的工作負載身分提供者，可由控制面主機獨立簽發與輪替短期身分，讓原 HTTPS 入口只提供[兩份公開驗章資料](docs/adr/0075-backup-identity.md)。預設停用，簽署私鑰留在主機，儲存權限另行設定。

**備份專案資料**　新版預設關閉備份。平台管理員先核對 production 部署來源指紋，可單獨開放「預檢容量」，不必建立儲存桶或提供復原鑰。實際備份需另行授權。首次模式只允許指定部署向指定版本化儲存桶擷取一份，從異地讀回驗證後可再重驗一次。控制面專屬檔案載入獨立復原鑰。台北 S3 可使用三個按需續期的 STS 角色，身分提供者須持續輪替來源權杖。CAFECA 雙節點另須核對原站、稽核與歷史區塊，缺少受信任設定或檢查能力時停止擷取。升級前請確認既有排程、金鑰及[啟用步驟與限制](docs/volume-backups.md)。

**保護控制面**　另行保管控制面資料庫、平台主金鑰與復原鑰。只有 S3 物件無法復原受保護的版本索引。

| 工作 | 做法 |
| --- | --- |
| 備份 | 備份 `caloud-data` volume（`caloud.db`、`apps/`、憑證）與主金鑰；App 自己的資料在各自的具名 volume。系統服務與控制面不在專案卷備份的範圍內 |
| 升級 | `git pull` 後，帶上 `CALOUD_COMMIT`（同上）執行 `docker compose -f deploy/docker-compose.yml up -d --build`；資料庫 migration 於啟動時自動執行。<br>用 `curl https://<管理介面>/api/version` 或側欄底部的版本確認是否已是新版；開著的分頁會提示重新整理 |
| 重啟 | Caloud 重啟不影響已運行的容器；路由表會在啟動時從資料庫載入；Runner 的 agent 會自動重連 |
| 更新 Runner | 在「Runner 節點」選「更新 agent」或等候平台自動更新。平台會等待進行中的備份及寫入者交接結束，更新後自動檢查能力與重連狀態 |

### 本機開發執行

```bash
# 需要 Rust 1.82+ 與 Docker
export CALOUD_PUBLIC_ORIGIN=http://localhost:8080
export CALOUD_HTTP_LISTEN=0.0.0.0:8000     # 不需 root 權限
cargo run -p caloud
# 管理介面 http://localhost:8080、元件總覽 http://localhost:8080/styleguide
```

## 操作

> [!TIP]
> 給一般使用者看的操作說明也發布在 **[caloud.tw/guide](https://caloud.tw/guide)**（原始檔 `deploy/site/guide.html`，以 `sh deploy/site/compose.sh` 產生 `caloud-tw-site` 的 compose 後更新）。

### 核准使用者

「使用者」頁會列出所有登入過的人，待核准者排在最前面，側欄也會顯示人數。把角色改為 **Member** 即可讓對方部署。

| 角色 | 可以做什麼 |
| --- | --- |
| Super Admin | 全部，包括授予／撤銷 Admin。全站唯一，不可變更 |
| Admin | 管理所有人的專案與網域，核准或停用使用者；管理系統服務（App）、Runner 節點、網域池、固定 IP、GitHub App 與建置資源；設定子網域等級與配額；可強制部署未通過驗證的版本（留稽核） |
| Member | 管理自己的專案、我的網域（托管網域、申請的 caloud.tw 子網域）與 AI 助理的授權、權杖 |
| 待核准 | 只能看到「等待核准」畫面 |
| 已停用 | 立即登出，AI 助理的授權與權杖失效 |

### 匯入專案

1. 「專案」→「匯入專案」，二擇一：
   - **GitHub 儲存庫**（含私有）：先連結 GitHub，再從清單選擇（[ADR 0027](docs/adr/0027-shared-installations.md)）。
     - 所有已連結帳號的儲存庫一起列出，可依名稱或說明搜尋（符合的字會標示）、依帳號、私有／公開篩選、隱藏已匯入，並依最近更新或名稱排序。每列顯示說明、預設分支、最近更新，已匯入的標示「已匯入」。
     - 組織已安裝 Caloud App：按「連結已安裝的組織」，以自己的 GitHub 帳號授權。只會列出你在 GitHub 有權限的儲存庫；權限變更後按清單底部的「重新整理權限」。
     - 找不到儲存庫：按「調整 Caloud App 可存取的儲存庫」，或「安裝到其他帳號或組織」。
   - **公開儲存庫**：直接貼上 `https://github.com/<owner>/<repo>`。
2. 選好儲存庫後展開「匯入設定」，都可以留空：
   - 分支，預設為儲存庫的預設分支；
   - 根目錄，monorepo 指定子目錄，例如 `apps/web`；
   - 專案名稱，預設為儲存庫名稱。同一個儲存庫已經匯入過時會提醒並附上既有專案的連結。
3. 按「匯入並解析」。幾秒到數十秒後顯示解析結果。

每位使用者最多 20 個專案，checkout 後的儲存庫上限 1 GB。

### 確認解析結果

解析結果頁有三張表：

| 區塊 | 內容 |
| --- | --- |
| 偵測到的服務 | 每個服務的類型（App、資料庫、快取、附加服務）、port；選擇**對外服務**（Edge 路由到它）。宣告 GPU 的服務顯示「GPU」徽章 |
| 判斷與依據 | 每項判斷的信心度（高／中／低）與依據檔案、行號；**低信心**的項目要勾選「我已確認」 |
| 環境變數 | 平臺自動提供（`PORT`、`DATABASE_URL`…）、平臺產生（資料庫密碼）、需要你提供的變數；標示「建置時」寫入前端的變數 |

產生的 compose 可以直接編輯，例如改映像版本、加 volume、宣告 GPU。確認後才能驗證與部署。

不想讓 Caloud 猜測時，在儲存庫放 `.caloud/compose.yml`，Caloud 會直接採用（仍須通過[平臺政策](docs/07-security.md#36-平臺-app-政策)）。

之後儲存庫的設定改變時，重新解析的結果需要再確認一次。在確認之前，部署沿用已確認的版本。

### 純靜態網站

只有 HTML、CSS、JavaScript、圖片等檔案，不需要建置或伺服器程式的網站，Caloud 會以 nginx 直接提供（port 80，FR-AN-14）。

**判斷條件**：專案根目錄（預設是儲存庫根目錄）沒有 compose 檔、Dockerfile，也沒有 `package.json`、`Cargo.toml`、`go.mod`、`pyproject.toml`、`requirements.txt`，而且找得到 `index.html`。

只為了跑測試或工具而放的 `package.json` 不影響判斷：沒有 `start`、`build`、`serve`、`dev` 指令，沒有 Express、Next.js、Vite 等伺服器或建置套件，`main`（預設 `index.js`）與 `server.js` 也不存在時，仍視為純靜態網站，`npm test` 照常在驗證時執行。要啟動 Node 服務，請在 `package.json` 加上 `start` 指令。

**網站資料夾**：依序找第一個有 `index.html` 的位置：

| 順序 | 位置 | 發布的內容 |
| --- | --- | --- |
| 1 | 專案根目錄的 `index.html` | 整個專案根目錄（README 等其他檔案也會公開） |
| 2 | `public/` | 只有 `public/` |
| 3 | `site/` | 只有 `site/` |
| 4 | `www/` | 只有 `www/` |
| 5 | `dist/` | 只有 `dist/` |
| 6 | `build/` | 只有 `build/` |
| 7 | `docs/` | 只有 `docs/` |

- 建議把網站檔案放在 `public/`，儲存庫其他檔案（README、設定檔）就不會公開。
- 有多個資料夾都有 `index.html` 時採用順序最前面的，解析結果會列出其他候選，需要你確認。
- **指定網站資料夾**：網站放在其他位置（例如 `web/site/`），或儲存庫根目錄另有 `package.json` 等檔案時，把專案的**根目錄**設為網站資料夾。匯入時在「匯入設定」填寫，或之後在專案「設定」→「專案設定」修改；改變後會重新解析。
- 都找不到時，解析結果會建議含 `index.html` 的子目錄。

**檔案規範**：

- 首頁是網站資料夾頂層的 `index.html`；子資料夾的 `index.html` 對應 `/路徑/`，例如 `about/index.html` 是 `/about/`。網址 `/about` 會自動轉到 `/about/`。
- 檔名或資料夾名以 `.` 開頭的（例如 `.env`、`.git`、`.caloud`）**不會發布**。
- `404.html`（放在網站資料夾頂層）：找不到頁面時顯示，狀態碼 404。
- `200.html`（放在網站資料夾頂層）：單頁應用（SPA）用。找不到的路徑回傳 `200.html`、狀態碼 200，讓前端路由處理；同時有 `404.html` 時以 `200.html` 為準。通常把 `index.html` 複製一份為 `200.html` 即可。
- Caloud **不會執行建置**。需要 `npm run build` 的網站，請把建置結果提交到 `dist/` 等資料夾並把根目錄設在不含 `package.json` 的位置，或保留 `package.json` 讓 Caloud 以 Node 範本建置。
- 網址區分大小寫；檔名請避免空白與中文以免網址難以輸入。
- 需要自訂 nginx 設定（轉址規則、快取標頭）時，自備 Dockerfile 或 `.caloud/compose.yml`。

### 環境變數（秘密變數）

在專案頁的「環境變數」表填值，production 與 staging 分開設定（[ADR 0019](docs/adr/0019-project-vars.md)）：

- **只寫不讀**：以主金鑰加密保存，畫面只顯示末 4 碼，log 與報告自動遮蔽。
- **只注入你建置的服務**：不會注入資料庫等現成映像；建置時變數會以 build arg 帶入。
- **不寫入檔案**：值只經行程環境變數交給 `docker compose`，不寫入 compose 或任何檔案。
- **資料庫密碼**：第一次部署時自動產生，不可修改。
- **生效時機**：修改後專案頁會提示，**重新部署**才生效。
- **PR 驗證不注入任何變數**：PR 的程式碼可能來自 fork。

#### 自動產生秘密值

`JWT_SECRET`、`SESSION_SECRET`、`ENCRYPTION_KEY` 這類「隨機就好」的秘密，不必自己產生再貼上，有兩種做法（[ADR 0044](docs/adr/0044-generated-secrets.md)）：

**1. 在 compose 寫 `${CALOUD_GEN_<名稱>}`：每個環境自動產生**

```yaml
# .caloud/compose.yml（或儲存庫的 compose）
services:
  web:
    environment:
      JWT_SECRET: ${CALOUD_GEN_JWT_SECRET}
      SESSION_SECRET: ${CALOUD_GEN_SESSION_SECRET}
```

- 第一次部署時，Caloud 為每個引用到的 `CALOUD_GEN_*` 產生 32 字元的英數亂數，加密保存。之後每次部署都沿用同一個值。
- production 與 staging 各自產生不同的值；驗證環境每次都產生新的值，不保存。
- 部署前，「環境變數」分頁會先列出這些變數，標示「首次部署時產生」。
- 一般的「更新」與「清除」改不到這些值。要換新值，按「重新產生」：舊值會被取代，用舊值簽發的 session 或加密內容可能失效，重新部署後生效。
- `CALOUD_DB_PASSWORD` 是同一套機制，但**不能**重新產生：資料庫以它初始化，改了就登不進去。

**2. 在專案頁按「產生隨機值」：不必改 compose**

- 在「環境變數」分頁設定或新增變數時，打開「產生隨機值」，可以選長度（16～128 字元，預設 32）。
- 產生的值和手動輸入的一樣，存成你的秘密變數：只顯示末 4 碼，之後可以更新或清除，staging 會沿用 production 的值。
- API：`POST /api/projects/{id}/vars/generate`，body 為 `{ "env", "name", "length" }`。

**注意**

- 值只寫不讀，產生後**不會顯示**。外部系統也需要同一個值時（例如另一個服務要驗證同一把 JWT），請自己產生後用一般方式設定。
- 第三方給的金鑰（例如 `STRIPE_SECRET_KEY`）不能用隨機值。Caloud 不會依名稱自動產生。

### 驗證與報告

按驗證卡片的「驗證」，或直接部署時自動先驗證（[ADR 0020](docs/adr/0020-verification.md)）：

- **階段**：取得、解析、建置、靜態檢查、啟動、測試、煙霧測試、日誌、彙整、銷毀，畫面即時更新。
- **靜態檢查**：
  - 秘密外洩，例如 AWS 金鑰、私鑰；
  - 相依套件漏洞，以 osv-scanner 檢查；
  - lint。
- **專案測試**：測試指令與 lint 依專案偵測，也可在 `.caloud/verify.yml` 指定，在 gVisor 沙箱中執行。
- **其他階段**：
  - 煙霧測試：對外服務回 5xx 或沒有回應時列為問題；
  - 日誌：檢查致命錯誤與重啟。
- **判定**：問題分 Blocker、High、Medium、Low，**有 Blocker 或 High 即未通過**。
- **報告**：報告頁列出每個問題的檔案與行號，並與前一次比較，標出新增與已修正的問題。可下載 Markdown 與 JSON。
- **保留環境**：勾選「失敗時保留環境 30 分鐘」，可以在失敗後檢查環境。
- **新的執行會取消舊的**：同一分支有新的驗證時，舊的會被取消。

### 部署專案

按「部署」。版本已通過驗證時直接部署，否則顯示「驗證並部署」，先驗證、通過後才部署。

部署依序經過：

1. **取得原始碼**；
2. **建置**：gVisor BuildKit；
3. **發布前任務**：migration、seed；
4. **啟動**；
5. **健康檢查**：對外服務在時限內回應。

畫面顯示目前階段與 log。完成後開出 `https://<8 碼>.<網域池>`。

- **失敗不影響線上版本**：取得、建置或發布前任務失敗時，正在執行的舊版不受影響。
- **發布前任務**：來源依序為 `.caloud/verify.yml` 的 `release`、compose 中帶 `profiles` 的 migrate／seed 服務、Prisma migrations。這些任務以新設定執行，成功後才啟動新版。
- **強制部署**：Admin 可以跳過驗證，會留下稽核紀錄。
- **建置配額**：建置與驗證沙箱使用的 CPU、記憶體由 Admin 在「Runner 節點」頁的「建置資源」設定。每月建置分鐘依專案擁有者計算，用完時驗證與部署會回錯誤；專案頁顯示本月用量。
- **暫停專案**（[ADR 0026](docs/adr/0026-project-pause.md)）：在專案頁「更多」選擇「暫停專案」。
  - 容器停止，網址回「此服務暫停中」（503）；
  - volume 資料、網址與節點上的資源都保留；
  - 暫停期間不部署，push 只驗證；
  - 「恢復專案」以原容器重新啟動，不重新建置。
- **服務的記憶體與 CPU**（[ADR 0025](docs/adr/0025-project-limits.md)）：
  - 預設每個服務 1 GB、1 核；
  - 需要更多時，由 Admin 在專案「設定」分頁的「資源」卡設定專案合計上限；
  - 再於 compose 為服務宣告用量（例：`mem_limit: 15g`、`cpus: 4`），沒有宣告的服務以 1 GB、1 核計入；
  - 合計超過上限時，確認與部署會回錯誤；
  - 驗證環境使用相同的上限。

- **確認線上版本**（[ADR 0023](docs/adr/0023-versions.md)）：
  - 專案頁分開顯示「執行中」與「正在部署」的版本。執行中的版本只在健康檢查通過後更新；部署失敗時，會標出仍在執行哪一版。
  - 專案頁也顯示分支最新的 commit 與它的驗證狀態，並以容器實際的映像核對版本。
  - 「部署紀錄」列出最近 20 次部署的版本、來源與結果。
  - 網站回應帶 `X-Caloud-Commit`（前 7 碼），用 `curl -sI https://<網址>` 就能確認；不想公開時可在專案頁關閉。
  - 以 GitHub App 匯入的專案，部署狀態會同步到 GitHub 的 Deployments（environment `production`）。
- **App 可讀的版本資訊**：
  - 從儲存庫建置的服務會拿到 `CALOUD_COMMIT`、`CALOUD_COMMIT_SHORT`、`CALOUD_BRANCH`、`CALOUD_ENV`、`CALOUD_DEPLOYED_AT`，以及主要網址 `CALOUD_HOST`、`CALOUD_ORIGIN`（例：`https://shop.example.com`），同時作為執行期環境變數與 build arg；
  - 前端要把版本寫進建置結果時，在 Dockerfile 宣告 `ARG CALOUD_COMMIT`。

```yaml
# .caloud/verify.yml（選填）
test:
  command: npm test
  setup: npm ci                 # 選填；image 也可指定
lint:
  command: npm run lint
smoke: [/, /health]             # 煙霧測試的路徑
release:
  - service: migrate            # compose 中帶 profiles 的一次性服務
  - service: web
    command: npx prisma migrate deploy
```

### 背景服務與無中斷部署

當背景單例依賴建置入口並需要跟隨新版本時，可在該背景服務明確設定 `x-caloud: {follow_slot: true}`。平台先探測候選入口，再交接單例，保留固定服務。請先核對[適用條件及五服務交接範例](docs/volume-backups.md#背景服務跟隨無中斷部署)。

若入口須寫入同一組具名卷，在符合[單一寫入者交接](docs/volume-backups.md#共用可寫卷的單一寫入者交接)條件後，才在該建置服務加上 `x-caloud: {single_writer: true}`。控制面排空舊請求，Runner 先確認交出寫入權，再啟動候選版。新請求有界等待，超時或滿載可回 503。無法確認卷已釋放時不啟動第二個寫入者。固定服務、入口與不可逆的資料遷移均須事先核對。

### 查看容器 log

專案頁的「Logs」分頁（有 staging 時可切換環境）；系統服務在抽屜的「Logs」分頁，容器改為一排分頁（[FR-APP-19](docs/01-requirements.md)）。

- **左側容器清單**：狀態（運作中、重啟中、已停止）、啟動時間、重啟次數、已載入的 log 中的錯誤數。最上面的「全部容器」依時間合併，每個容器的名稱用不同顏色；最下面可看「最近一次部署輸出」。
- **每行**拆成時間、等級、內容：ERROR 整行淡紅底、WARN 黃字；JSON log 會把 `level`、`msg` 之外的欄位以 `key=value` 顯示；堆疊追蹤（`Traceback`、縮排的 `at …`）收合在錯誤行下方。
- **找問題**：搜尋會標示符合的字，可跳上一筆／下一筆；等級切換「警告以上」「錯誤」；時間範圍可選最近 1,000 行、15 分鐘、1 小時、24 小時，「載入更早的 log」最多到 5,000 行。
- **即時**：每 3 秒取一次新的 log；往上捲時暫停跟隨，並出現「↓ N 行新 log」。
- **容器重啟**：在這次啟動前後插入分隔線；反覆重啟或已停止時上方會說明原因（例如結束碼 137：記憶體不足），並連到資源設定。
- **複製、下載**：目前顯示（已套用篩選）的 log。

log 來自容器本身（`docker logs`），平臺不另外保存；容器被重建（重新部署）後，舊容器的 log 就看不到了。log 內容不會遮蔽，請不要在程式中印出秘密。

### 訪客看到的狀態頁

服務無法提供時，Edge 回應附插圖的說明頁（[M7-52](docs/03-development-plan.md)），整頁自含、跟隨系統深淺色，不顯示專案或擁有者的資訊：

| 狀態頁 | 狀態碼 | 何時出現 |
| --- | --- | --- |
| 這個服務暫停中 | 503（`Retry-After: 3600`） | 專案暫停中 |
| 服務正在搬到新的主機 | 503（`Retry-After: 15`，頁面 15 秒自動重新整理） | 環境正在遷移或節點離線自動搬移中；有估計時間時顯示目前階段、進度條與「預計約 N 分鐘」，搬完後直接看到網站 |
| 服務暫時無法回應 | 502（`Retry-After: 30`，頁面 30 秒自動重試） | Edge 連不到服務，例如正在重啟或已當機。服務自己回的 502 會原樣轉給訪客 |
| 找不到這個服務 | 404 | 網址沒有指到運作中的服務 |

只有瀏覽器（`Accept` 含 `text/html`）會看到說明頁；API 與 curl 收到相同狀態碼的純文字。

### 服務在 Runner 之間遷移

Admin 可以把環境搬到另一台 Runner 節點，例如節點要維護、換硬體或 GPU 不夠時（[ADR 0049](docs/adr/0049-stateful-migration.md)）。遷移完整保留服務狀態：

| 會保留 | 不會保留 |
| --- | --- |
| 具名 volume 的資料（逐檔比對）、上線的映像（不重新建置）、compose、變數與自動產生的秘密值、GPU 宣告、網址、自訂網域、專屬 IP | 容器可寫層、`tmpfs`、記憶體中的狀態。需要保存的目錄請掛 volume；預檢會列出解析器提示過、但沒有掛 volume 的目錄 |

**流程**：

1. **預檢**：列出每個 volume 與映像的大小、傳輸方式（同網段群組直傳，否則經控制面轉送）與估計停機時間。原節點離線、遷移進行中、volume 合計超過 200 GB、目標節點磁碟不足（需 1.2 倍）等情況不能遷移；CPU／記憶體或顯示記憶體不足時列出警示，確認後才執行。
2. **預同步**：服務照常運作，先複製一次完整資料。volume 合計小於 1 GB 時預設略過，直接停機複製；可以在對話框切換。
3. **停機**：網址改顯示「服務遷移中」頁，原節點正常停止容器（資料庫照 `stop_grace_period` 關閉）。
4. **最後同步與比對**：只傳預同步之後的變更，兩端逐檔比對大小、權限與 SHA-256，不一致就不切換。
5. **在新節點啟動**：健康檢查通過後切換網址，停機結束。原節點的容器與 volume 保留 7 天。

**操作（Admin）**：「Runner 節點」頁選節點 →「環境」表的「遷移」→ 選目標節點、看預檢 →「開始遷移」。進度抽屜顯示六個階段、已傳資料量與停機時間，每 2 秒更新；關掉抽屜不會中斷，之後可在環境表按「查看進度」。**停機之前可以取消**。完成後 7 天內，環境表會出現「回到 <原節點>」，以同樣流程搬回去（資料以當下為準）。

**失敗時**：停機前失敗，服務完全不受影響；停機後失敗（傳輸、比對、啟動任一步），清掉目標節點上的環境，原節點重新啟動，網址恢復，停機到此為止。控制面在遷移中重啟時，進行中的遷移標為失敗；已停機的環境回到原節點、標為暫停，在專案頁按「恢復」即可。

**Runner 主機的準備**：以目前版本的 `sudo scripts/runner-setup.sh install` 安裝或更新 agent，腳本會拉取遷移用的輔助容器映像（`debian:bookworm-slim`，以 digest 固定為 `CALOUD_HELPER_IMAGE`）。同網段群組直傳時，目標節點會暫時在 `INPUT` 鏈加一條放行規則（註記 `caloud-xfer-…`），傳完即移除；節點有多張網卡時，可在 agent 的環境檔設定 `CALOUD_LAN_ADDR` 指定網段位址。

**專案擁有者看到的**：專案「概況」顯示「服務遷移中」與已停機時間，完成或失敗時也會提示（7 天內）；部署紀錄多一筆「遷移」。畫面不會顯示節點資訊，擁有者不能自行遷移。

### GitHub 自動化

以 GitHub App 匯入的專案（[ADR 0021](docs/adr/0021-checks-quota-release.md)）：

| 事件 | Caloud 的動作 |
| --- | --- |
| push 到專案分支 | 重新解析並驗證；專案已部署且驗證通過時，自動更新 production |
| 開啟 PR，或 PR 有新的 commit（base 為專案分支） | 以已確認的設定驗證 PR 的 head：不部署、不注入秘密變數；在 PR 留一則摘要留言，之後的結果更新同一則 |
| 任何驗證 | 在該 commit 建立「Caloud 驗證」Check（✓／✗），Details 連到報告 |

### 我的網域（專案的網址）

專案部署後有 `https://<8 碼>.<網域池>` 網址。想用好記的網址時，在側欄「我的網域」二擇一（[ADR 0038](docs/adr/0038-user-domains.md)、[ADR 0043](docs/adr/0043-platform-subdomain-claims.md)）：

- **托管自己的網域**：按「托管網域」輸入 `example.com`，到 DNS 服務商新增畫面上的 TXT 紀錄後按「驗證」。驗證一次，底下的子網域都不必再驗證。
- **申請 caloud.tw 子網域**：按「申請 caloud.tw 子網域」輸入名稱，畫面即時顯示能否申請、屬於哪個等級與剩餘配額。申請後不需要驗證，也不需要設定 DNS 或憑證。

接著在網域下「新增主機名稱」（網域本身，也就是根網域，例如 `example.com`；或 `api.example.com`、`api.<名稱>.caloud.tw` 等），選擇要指到的專案、環境（production／staging）、服務與 port：

- 自己的網域依畫面設定 DNS：子網域用 CNAME 指向環境的平臺網址，根網域用 A／AAAA。DNS 指到 Caloud 後自動申請 HTTPS 憑證，HTTP 轉 HTTPS。
- 改指向不必重新驗證或重新部署，約 1 秒內生效。
- **自訂網域成為主要網址**（[ADR 0045](docs/adr/0045-primary-host.md)）：主機名稱驗證通過、DNS 指到 Caloud 後，專案頁、MCP 與 GitHub Deployments 改顯示它，不再顯示平臺分配的網址（平臺網址仍可連線，CNAME 指向它）。同一個環境有多個時，最早指向的為主，可在專案頁「設為主要」。主要網址改變時，Caloud 會把這個環境的秘密變數中含有舊網址的值（例如 `NEXT_PUBLIC_SITE_URL`）改成新網址，並提示重新部署；程式也可以直接讀 `CALOUD_ORIGIN`。
- 數量上限：每位用戶的托管網域數、每個網域的主機名稱數，以及子網域各等級的配額，由 Admin 在「網域」頁設定（預設托管 5 個、每個 20 個主機名稱、子網域只開放 5 字以上 1 個）。
- 子網域名稱為一層的小寫英數與 `-`；等於保留字、以 `-` 分隔的某一段等於保留字，或包含 6 字元以上保留字的名稱不能申請。
- 托管的網域每天重新檢查 TXT：連續 7 天找不到就停止轉發，再 30 天後釋出。

Admin 在「網域」頁的「開放申請子網域」按「開放新網域」，依步驟（選網域 → 設定 DNS → 確認開放）開放後，用戶才看得到申請按鈕；卡片列出開放中的網域、已申請數與 DNS 狀態，關閉開關只停止新的申請。網域池之外，已驗證的系統服務網域也能開放申請（只限主網域，例如 `example.com`；子網域與平臺網域不能開放）：先在 DNS 新增萬用字元紀錄 `*.<網域>` 指向平臺（用 Cloudflare 的話要設成 DNS only，不能開橘色雲朵代理），平臺檢查通過才會開放；這類名稱的憑證以 HTTP-01 個別申請。

### 部署系統服務（App，Admin）

系統服務直接在 Caloud 主機上以 Docker 執行，適合平臺元件與現成映像的內部工具。一般使用者需要從原始碼建置、驗證或 GPU 時，請用專案。

1. 「Apps」→「新增 App」，選擇或貼上 compose 檔，按「建立並部署」。
2. 列表上的狀態會從「部署中」變為「運作中」或「失敗」。點一下列可開啟詳細：容器狀態、compose 編輯、Logs。

compose 範例：

```yaml
services:
  web:
    image: ghost:5-alpine
    environment:
      url: http://blog.example.com
    volumes:
      - content:/var/lib/ghost/content
volumes:
  content: {}
```

> [!NOTE]
> 不要寫 `ports`：對外流量一律經由網域轉發。需要設定檔時請用 `environment` 或建置好的映像，不可掛載主機路徑。

### 把系統服務的資料交給專案（Admin）

系統服務要改成專案時，volume 裡的資料可以複製過去（[ADR 0054](docs/adr/0054-app-volume-handover.md)）。只複製資料，compose、映像與網域要另外處理；來源不會刪除。

1. 在 `deploy/.env` 設定 `CALOUD_HELPER_IMAGE`（例如 `debian@sha256:…`），在控制面主機上先 `docker pull` 這個映像，然後重新啟動 Caloud。
2. 匯入專案，compose 裡宣告要接收資料的具名 volume，部署一次，然後**暫停**專案。
3. **停止**系統服務。
4. 「系統服務」→ 點開該服務 →「交給專案」分頁：選專案、把每個 volume 對到專案的 volume（名稱可以不同），按「預檢」。
5. 專案第一次部署時，服務通常已經在 volume 裡寫了初始資料；預檢會擋下並提供「清空專案的 volume」。確定不需要後清空，再預檢一次。
6. 按「開始搬遷」。資料經控制面傳到專案所在的節點，兩端逐檔比對一致才算完成；失敗時目標會被清空，來源不動。
7. 完成後恢復專案，確認服務正常，再自行刪除系統服務（刪除時才會一併處理來源的 volume）。

傳輸速度受控制面與節點之間的頻寬限制，合計上限 200 GB；期間系統服務與專案都是停止的。

### 系統服務的網域（Admin）

專案的網址請用上方的「我的網域」。以下是把網域轉發到系統服務：

1. 「網域」→「新增網域」，輸入 `blog.example.com`。
2. 依畫面到你的 DNS 服務商新增兩筆紀錄（可一鍵複製）：
   - `A  blog.example.com → Caloud 主機 IP`
   - `TXT  _caloud-challenge.blog.example.com = caloud-…`
3. 按「驗證」（DNS 生效可能需要幾分鐘）。
4. 選擇 App、service 與容器內 port（上例為 `web`、`2368`）→「套用」。開啟 `http://blog.example.com` 即可看到服務。

### 使用 MCP（AI 助手）

完整步驟在介面的「連接 AI 助理」頁。

- **Claude（網頁、桌面、手機）**：在 Claude「設定 › 連接器」新增自訂連接器，名稱填「Caloud MCP」，網址填 `https://<管理介面網址>/mcp`。Claude 會開啟 Caloud 授權頁，以 CAFECA 登入並確認範圍後按「允許」即可（OAuth，[ADR 0046](docs/adr/0046-mcp-oauth.md)）。
- **Claude Code**：

  ```bash
  claude mcp add --transport http caloud https://<管理介面網址>/mcp
  ```

  再在 Claude Code 輸入 `/mcp` 選擇 caloud 完成驗證，瀏覽器會開啟同一個授權頁。
- **其他用戶端、CI、腳本**：在「連接 AI 助理」頁建立權杖並勾選範圍（**權杖只顯示一次**），以 `Authorization: Bearer cld_…` 連線；畫面提供 `.mcp.json` 範例。

接著直接對 AI 助手下指令，例如「查看這個專案最新的驗證問題」「申請 aquamind.caloud.tw 並指到我的專案」。

授權與權杖都有範圍：`caloud:read`（讀取，必選）、`caloud:deploy`（部署與設定）、`caloud:delete`（刪除）、`caloud:admin`（使用者管理，Admin 以上）。授權 30 天沒有使用會自動失效；範圍功能之前建立的權杖擁有全部範圍。

助理代表你本人，工具依你授權的範圍與**目前**的角色列出：

| 範圍 | 工具 | 誰可以用 |
| --- | --- | --- |
| 身分 | `whoami` | 所有人 |
| 專案驗證結果 | `get_project_status`、`list_verifications`、`get_verification`、`get_issues`、`get_logs`、`get_report`、`wait_for_verification` | 專案擁有者；也可用專案唯讀金鑰（[ADR 0028](docs/adr/0028-agent-read-keys.md)） |
| Staging | `deploy_staging` | 專案擁有者 |
| 我的網域 | `list_my_domains`、`host_domain`、`verify_my_domain`、`claim_domain`、`set_domain_host`、`remove_domain_host`、`release_domain` | Member 以上 |
| 系統服務 | `list_apps`、`get_app`、`get_app_logs`、`create_app`、`create_git_app`、`update_app`、`deploy_app`、`stop_app`、`delete_app` | Admin 以上 |
| 系統服務的網域 | `list_domains`、`create_domain`、`verify_domain`、`bind_domain`、`delete_domain` | Admin 以上 |
| 使用者 | `list_users`、`set_user_role` | Admin 以上 |

刪除類工具需要 `confirm: true`。**專案唯讀金鑰**在專案頁建立，只能讀取該專案的驗證結果，適合交給 Claude Code 等 AI Agent 讀問題、修正、push 後等待重新驗證。專案匯入與 production 部署的工具在 M7-07 規劃中。完整規格見 [API 規格 §5](docs/06-api-spec.md#5-mcp-介面)。不再使用的授權與權杖請在「連接 AI 助理」頁撤銷。

## GPU 支援

從 GitHub 匯入的**專案**可以使用 NVIDIA GPU：例如模型推論、影像與影片處理、向量運算。設計與風險見 [ADR 0022](docs/adr/0022-gpu.md)。

### 目前狀況

| 項目 | 狀況 |
| --- | --- |
| 可用的 GPU 節點 | `cafeca-dev-004`：1 張 NVIDIA GeForce RTX 4060 Ti 16 GB，驅動 580.178.04 |
| 執行方式 | gVisor（`runsc --nvproxy`）隔離；每個 GPU 服務分到一張卡，以 CDI 裝置 `caloud.dev/gpu=<編號>` 只掛那一張（[ADR 0047](docs/adr/0047-gpu-memory.md)）；已實測 CUDA 範例在 gVisor 中通過 |
| 誰可以用 | 所有 Member（之後依方案開放） |
| 適用範圍 | production、staging、驗證環境，以及驗證的測試與 lint 沙箱 |
| 不支援 | 上傳 compose 建立的 App、建置過程（Dockerfile 的 `RUN`）、漏洞掃描；graphics 與 video 能力（Vulkan、OpenGL、NVENC／NVDEC） |

GPU 是否就緒，可在「Runner 節點」頁的自我檢查欄查看：顯示「GPU 就緒」，或「GPU 未就緒」加上原因。

### 如何使用

在 compose 中，替需要 GPU 的服務加上宣告：

```yaml
services:
  infer:
    build: .
    expose: [8000]
    deploy:
      resources:
        reservations:
          devices:
            - capabilities: [gpu]
    x-caloud:
      gpu_memory: 12g   # 需要的顯示記憶體；不寫＝獨占一張卡
```

`x-caloud.gpu_memory` 的寫法同 `mem_limit`（`12g`、`8192m`），最少 256 MB；Docker Compose 會略過 `x-` 開頭的欄位，同一份 compose 在本機照常可用。也可以在專案「設定」分頁的「GPU 顯示記憶體」卡片填寫（GB），下次部署生效。

排程時，每個 GPU 服務會分到一張**放得下**的卡（同一張卡的已配置量加上需求不超過總量；剛好等於也可以，卡的總量以標稱容量計，例如 16 GB 的卡就算 16 GB，不受 `nvidia-smi` 少回報的幾 MB 影響），只掛那一張，並注入 `CALOUD_GPU_MEMORY_MB`（配到的 MB 數）。沒有宣告的服務獨占一張卡。沒有節點放得下時，部署回「沒有足夠 GPU 顯示記憶體的 Runner 節點」；需求大於平臺上最大的一張卡時會直接說明。

已上線的專案提高需求後，如果環境所在的節點放不下、其他節點放得下，部署時會先把服務連同資料遷移到放得下的節點，再套用新的設定（[ADR 0053](docs/adr/0053-migrate-on-insufficient-node.md)；CPU 與記憶體的需求增加時也一樣）。volume 合計不到 1 GB 時直接遷移；1 GB 以上時，專案頁會先顯示目標節點、資料大小與預估停機時間，確認後才遷移。遷移期間網址顯示「服務遷移中」，失敗時自動回到原節點。專案設定頁會顯示每個服務目前分到哪個節點的哪一張卡。

儲存庫沒有 compose，只有 Dockerfile 或語言範本時，解析器偵測到下列訊號會自動加上宣告：

- CUDA 基底映像：`nvidia/cuda`、`nvcr.io/nvidia/…`、含 `cuda` 的 `pytorch/pytorch`、含 `gpu` 的 `tensorflow/tensorflow`；
- GPU 套件：`onnxruntime-gpu`、`onnxruntime-node-gpu`、`@tensorflow/tfjs-node-gpu`、`cupy-cuda*`。

自動加上的宣告列為**低信心**，確認頁需要勾選；不需要 GPU 時，編輯 compose 刪掉即可。宣告 GPU 的服務在確認頁會顯示「GPU」徽章。

### 使用規範

1. **只能用標準宣告。**
   - `devices` 每一項都必須是 `capabilities: [gpu]`，`driver` 只能是 `nvidia`。
   - `count`、`device_ids`、`options` 會被忽略：由平臺分卡，一個服務只用一張卡。
   - 不可使用 `devices:`（主機裝置）、`runtime`、`privileged`。
2. **宣告是排程的約定，不是硬性隔離。** 有宣告用量的服務可能和其他服務共用同一張卡；用超過宣告值時，會擠到同一張卡上的其他服務。請做到：
   - **依 `CALOUD_GPU_MEMORY_MB` 限制自己的用量**：例如 vLLM 的 `--gpu-memory-utilization`、PyTorch 的 `torch.cuda.set_per_process_memory_fraction()`、TensorFlow 的 memory growth，或推論伺服器的顯示記憶體上限設定。
   - **能處理 CUDA OOM**：失敗時回錯誤或重試，不要讓整個服務崩潰。
   - **閒置時釋放顯示記憶體**：不要預先佔滿整張卡。
3. **只開放 compute 與 utility 能力**：CUDA、cuDNN、`nvidia-smi` 可以用；圖形 API 與硬體影音編解碼不能用。
4. **映像**：
   - 使用 CUDA **runtime** 映像，不要用 devel；CUDA 映像通常有數 GB，Runner 磁碟有限；
   - 映像的 CUDA 版本不可高於節點驅動支援的版本，驅動版本見「Runner 節點」頁。
5. **建置時沒有 GPU**：Dockerfile 的 `RUN` 不能執行需要 GPU 的步驟（例如模型量化、驗證 CUDA）。這些步驟請改在服務啟動時，或在發布前任務中執行。
6. **其他資源上限不變**：CPU、記憶體、pids 與一般服務相同，GPU 不會讓服務多拿到主機記憶體。
7. **安全責任**：
   - nvproxy 會把驅動呼叫交給主機核心，GPU 驅動的漏洞可能影響主機；
   - 不要部署來源不明的 CUDA 程式或映像；
   - 平臺會保持驅動與 gVisor 更新。

### 管理者

- **啟用 GPU**：Runner 主機執行 `sudo scripts/runner-setup.sh install`。偵測到 NVIDIA GPU 時，腳本會：
  1. 沒有驅動時，安裝 gVisor 支援的最新 Ubuntu `server-open` 驅動並提示重新開機；開機後 agent 啟動前自動完成以下步驟；
  2. 安裝 NVIDIA 官方的 nvidia-container-toolkit；
  3. 產生 `/etc/cdi/caloud-gpu.json`；
  4. 註冊 Docker runtime `runsc-gpu`；
  5. 以 reload 生效，不重啟既有容器。
- **前提**：驅動版本必須在 `runsc nvproxy list-supported-drivers` 中，否則略過 GPU 設定。
- **更新驅動後**：`sudo /usr/local/lib/caloud/runner-setup.sh gpu-refresh` 重新產生 CDI 規格（開機與重新啟動 caloud-agent 時也會自動執行）。
- **顯示記憶體配置**：「Runner 節點」頁列出每張卡的已配置量與使用中的環境服務。驗證環境與同專案的 production／staging 互不計入。
- **遷移環境**：GPU 環境也能連同資料遷移；目標節點 GPU 未就緒時不能遷移，顯示記憶體不足時列出警示，確認後才執行。流程見[服務在 Runner 之間遷移](#服務在-runner-之間遷移)。
- **查看狀態**：`sudo scripts/runner-setup.sh status` 列出 GPU、nvproxy 支援、nvidia-ctk 與 CDI 規格；`caloud-agent --self-check` 會輸出 `gpu_ready` 與原因。

## 設定

所有設定皆為環境變數（前綴 `CALOUD_`），範例見 `deploy/.env.example`。

| 變數 | 預設 | 說明 |
| --- | --- | --- |
| `PUBLIC_ORIGIN` | `http://localhost:8080` | 管理介面 origin，**必須與網址列完全相同** |
| `API_LISTEN` | `0.0.0.0:8080` | 管理介面、REST API、MCP |
| `HTTP_LISTEN` | `0.0.0.0:80` | 反向代理 HTTP |
| `HTTPS_LISTEN` | `0.0.0.0:443` | 反向代理 HTTPS（SNI 直通或終結 TLS） |
| `RELAY_HTTP_ADDR` / `RELAY_TLS_ADDR` | — | 轉接容器連進來的內部 HTTP／TLS 監聽位址（連線以 PROXY protocol 開頭，ADR 0040）；`deploy/docker-compose.yml` 已設為 `:8081`／`:8444`，未設定時不開啟 |
| `RELAY_TCP_ADDR` | — | 轉接容器連進來的內部 TCP 轉發監聽位址（專屬 IP 的 port 轉發，ADR 0041）；`deploy/docker-compose.yml` 已設為 `:8445`，未設定時不開啟 |
| `RELAY_LISTEN_HTTP` / `RELAY_LISTEN_TLS` | `0.0.0.0:80` / `0.0.0.0:443` | 只用於 `caloud relay`：轉接容器對外監聽的位址（compose 預設改為 `:8880`／`:8843` 供驗證） |
| `RELAY_HTTP_TARGET` / `RELAY_TLS_TARGET` | `127.0.0.1:8081` / `127.0.0.1:8444` | 只用於 `caloud relay`：本體的內部 port |
| `RELAY_TCP_TARGET` | `127.0.0.1:8445` | 只用於 `caloud relay`：本體的內部 TCP 轉發 port；轉接容器每 3 秒向它取得要監聽的位址 |
| `CAFECA_WALLET` | `https://cafeca.io` | CAFECA 錢包網址（讀取 `/.well-known/cafeca-configuration`） |
| `CAFECA_RPC` | — | 覆寫 RPC，建議使用自架或付費節點 |
| `CAFECA_RPC_FALLBACKS` | — | 備用 RPC 端點，以逗號分隔；主要的 RPC 回 HTTP 錯誤、逾時或回應無法解析時依序改用 |
| `DATA_DIR` | `./data`（容器內 `/data`） | SQLite、compose 檔、憑證 |
| `EDGE_NETWORK` | `caloud-edge` | 被代理容器加入的 docker 網路 |
| `DEFAULT_ROLE` | `pending` | 第一位以外的新使用者角色（`pending` 或 `member`） |
| `ACME_EMAIL` / `ACME_STAGING` | — / `false` | Let's Encrypt 聯絡信箱（未設定時不申請憑證）／改用 staging |
| `MASTER_KEY` | — | 祕密加密主金鑰（32 bytes base64，`openssl rand -base64 32`）；設定 Cloudflare 權杖前必須設定，遺失後需重新設定權杖 |
| `CLOUDFLARE_API` | `https://api.cloudflare.com/client/v4` | Cloudflare API 端點（測試用） |
| `ACME_DIRECTORY` / `ACME_CA_FILE` | — | 覆寫 ACME directory 與其 CA（測試用 Pebble 等） |
| `GITHUB_API` / `GITHUB_WEB` | `https://api.github.com` / `https://github.com` | GitHub API 與網站網址（測試用替身）；GitHub App 憑證在後台設定（ADR 0017） |
| `DOCKER_BIN` | `docker` | docker CLI 路徑 |
| `HELPER_IMAGE` | — | 控制面主機上的輔助映像（建議以 digest 指定，例如 `debian@sha256:…`，並先在主機 `docker pull`）；把系統服務的 volume 交給專案時用（ADR 0054），未設定時不提供這個功能 |
| `DOH_URL` | `https://cloudflare-dns.com/dns-query` | 網域 TXT 驗證使用的 DNS-over-HTTPS 端點（JSON API） |
| `GIT_BIN` | `git` | git CLI 路徑（Git 來源 App、專案匯入） |
| `DEPLOY_HEALTH_SECS` | `60` | 專案部署健康檢查的等待秒數 |
| `APP_DEPLOY_TIMEOUT_SECS` | `1800` | 系統服務（App）部署的總時限，包含拉取映像與建置（ADR 0036） |
| `RUST_LOG` | `info,caloud=debug` | log 層級 |

## 疑難排解

| 狀況 | 原因與處理 |
| --- | --- |
| 登入時顯示「網域不符」 | `CALOUD_PUBLIC_ORIGIN` 與瀏覽器網址列不同（含 port、http／https），修正後重啟 |
| 登入彈出視窗被擋 | 允許此網站的彈出視窗後再按一次 |
| 「nonce 無效或已過期」 | 登入視窗停留超過 5 分鐘，重新按「以 CAFECA 登入」 |
| 純靜態網站的子頁顯示 404，或沒有被當成靜態網站 | 網站資料夾不在[約定位置](#純靜態網站)，或專案根目錄有 `package.json` 等檔案；把專案的根目錄設為網站資料夾後重新解析。單頁應用請加上 `200.html` |
| 建立 App 回「不允許使用 `ports`」等 | compose 含被禁止的設定，依訊息移除；對外流量改用網域綁定 |
| 解析顯示「預設的進入點 `index.js` 也不存在」阻擋項 | Node 專案沒有 `start` 指令，也找不到 `main`（預設 `index.js`）。在 `package.json` 加上 `start` 指令（例如 `"start": "node server.js"`）或設定 `main`；若是純靜態網站，移除伺服器相關設定並把網頁放在[約定位置](#純靜態網站)。也可以編輯 compose 修正啟動指令後再確認 |
| App 狀態為「失敗」 | 在 App 詳細的 Logs 或錯誤訊息查看原因，常見為映像名稱錯誤或拉取失敗 |
| 網域驗證找不到 TXT | DNS 尚未生效，或紀錄名稱少了 `_caloud-challenge.` 前綴；用 `dig TXT _caloud-challenge.<網域>` 確認 |
| 網址顯示「找不到這個服務」（404） | 網域未驗證、沒有指到環境或系統服務，或服務不是運作中；剛設定的網域可能要幾分鐘生效 |
| 網址顯示「服務暫時無法回應」（502） | 指定的 port 不是容器實際監聽的 port，或服務尚未就緒、已當機；看專案頁的服務狀態與 log |
| 主機名稱一直「等待 DNS」 | DNS 尚未生效，按「重新檢查」；使用 Cloudflare 時請設為「僅 DNS」（灰色雲），經代理的紀錄不會申請憑證 |
| 申請 caloud.tw 子網域時不能申請 | 名稱已被使用、含保留字、該字數的等級沒有開放或配額已用完；請 Admin 在「網域」頁調整等級或你的配額 |
| 匯入私有儲存庫解析失敗「Repository not found」 | GitHub App 缺 **Contents（Read-only）** 權限、儲存庫不在安裝的授權範圍，或變更權限後組織尚未接受；修正後按「重新解析」 |
| push 或 PR 沒有觸發驗證 | GitHub App 的「Subscribe to events」沒有勾選 Push 或 Pull request；在 App 設定的 Advanced → Recent Deliveries 可看到事件與回應。PR 的 base 必須是專案分支 |
| commit 上沒有出現「Caloud 驗證」Check | 只有以 GitHub App 匯入的專案會回寫；App 需要 Checks（Read & write）權限，且安裝已接受 |
| 部署或驗證回「沒有可用的 Runner 節點」 | 沒有在線、通過自我檢查且容量足夠的節點：到「Runner 節點」頁看自我檢查的原因，或以 `caloud-agent --self-check` 在節點上檢查 |
| 驗證或部署回「本月建置分鐘已用完」 | 達到「建置資源」設定的每月上限；請 Admin 調整，或等下個月（UTC 月初重算） |
| 驗證未通過 | 打開報告看 Blocker 與 High 問題的檔案與行號；建置失敗看「建置」階段的 log |
| 部署停在「發布前任務」失敗 | migration 或 seed 執行失敗，舊版仍在執行；看部署 log 修正後重新部署 |
| 改了環境變數但服務沒變 | 秘密變數要重新部署才生效 |
| `${CALOUD_GEN_…}` 在容器裡是空的 | 名稱要全大寫英數與底線（`CALOUD_GEN_` 之後至少 1 字元）；確認的 compose 有引用它才會在部署時產生。驗證環境每次產生新的值 |
| 遷移的預檢不能開始 | 依預檢的原因處理：原節點離線（等它回來）、volume 合計超過 200 GB、目標節點磁碟不足、環境正在部署或遷移中 |
| 遷移失敗 | 進度抽屜與稽核紀錄有失敗的階段與原因；服務已自動回到原節點。比對失敗通常是目標節點磁碟或檔案系統問題 |
| MCP 回 401 | 權杖錯誤、已撤銷、已過期，或使用者被改為待核准／停用 |
| 部署 GPU 專案回「超過平臺上最大的一張 GPU」 | `x-caloud.gpu_memory` 大於平臺上最大一張卡。降到不超過卡的容量即可（剛好等於也可以，例如 16 GB 的卡宣告 `16g`），或請 Admin 加入更大的 GPU 節點 |
| 部署回「需要先遷移到…請在專案頁確認後再部署」 | 環境所在的節點放不下新的需求，而且資料在 1 GB 以上，遷移會停機一段時間。在專案頁按「部署」，看過目標節點、資料大小與預估停機時間後確認；push 觸發的自動部署不會代為確認 |
| 部署回「平臺上也沒有其他放得下的 Runner 節點」 | 原節點與其他節點都放不下新的需求：降低需求，或請 Admin 加入節點 |
| 部署 GPU 專案回「沒有足夠 GPU 顯示記憶體的 Runner 節點」 | 每張卡剩餘的顯示記憶體都放不下：降低 `x-caloud.gpu_memory`，或請 Admin 在「Runner 節點」頁查看各卡的已配置量 |
| 部署 GPU 專案回「沒有可用 GPU 的 Runner 節點」 | 沒有 GPU 自我檢查通過的節點：到「Runner 節點」頁看「GPU 未就緒」的原因，常見為驅動更新後未重新執行 `runner-setup.sh install` |
| GPU 服務出現 `CUDA out of memory` | 顯示記憶體由同一張卡上的環境共用；限制自己的用量，並在 OOM 時重試 |
| 容器內 `cudaGetDeviceCount` 失敗或版本不符 | 映像的 CUDA 版本高於節點驅動支援的版本，請改用較舊的 CUDA runtime 映像 |

## 專案結構與開發

```
crates/
  caloud/               執行檔進入點
  caloud-core/          設定、SQLite、資料模型、migrations
  caloud-auth/          Sign in with CAFECA 驗證
  caloud-orchestrator/  compose 安全政策、環境沙箱 override、docker compose 與 git 執行
  caloud-proxy/         Edge：反向代理、TLS 終結與 SNI 直通、Runner 通道、訪客狀態頁
  caloud-analyzer/      儲存庫解析器（只讀不執行）
  caloud-runner/        caloud-agent：Runner 節點的自我檢查、建置、部署、驗證
  caloud-api/           服務層、REST API、MCP、GitHub App、內嵌網頁
web/                    管理介面（index.html）、元件總覽（styleguide.html）、Design System（ds/）
deploy/                 Caloud 本體的 docker compose 與 .env 範例；site/ 是 caloud.tw 形象頁與使用手冊
docs/                   規格文件（唯一規格來源）與圖示原始碼（docs/images/src/）
scripts/check-docs.sh   文件遵循檢查
scripts/runner-setup.sh Runner 主機設定（gVisor、環境防火牆、建置環境、GPU、agent 服務）
```

本專案**文件先行、按圖施工**：先修改 [docs/](docs/README.md)，再寫程式，兩者放在同一個 PR。開始前請讀 [AGENTS.md](AGENTS.md) 與 [CONTRIBUTING.md](CONTRIBUTING.md)。

```bash
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test                    # 含 API 整合測試（模擬錢包、DNS、GitHub、docker 與 Runner）
scripts/check-docs.sh         # 程式與文件一致性檢查
docs/images/src/build.sh      # 重新產生 README 圖示
```

| 文件 | 內容 |
| --- | --- |
| [01 需求規格](docs/01-requirements.md) | 功能與非功能需求、驗收條件 |
| [02 系統架構](docs/02-architecture.md) | 元件、流程、資料模型 |
| [03 開發計劃](docs/03-development-plan.md) | 里程碑與工作項目 |
| [04 設計語言](docs/04-design-language.md) | Design Token、文案、無障礙 |
| [05 通用元件](docs/05-components.md) | 前端元件與後端共用模組 |
| [06 API 規格](docs/06-api-spec.md) | REST 與 MCP |
| [07 安全規範](docs/07-security.md) | 威脅模型、權限矩陣、compose 政策 |
| [08 開發規範](docs/08-coding-standards.md) | 程式風格、測試、Git |
| [adr/](docs/adr/) | 架構決策紀錄（GPU：[0022](docs/adr/0022-gpu.md)） |

## 目前限制與路線圖

**專案**：
- M8-04 預設驗證檔案還原。CAFECA 專用鏈另支援持續出塊時的雙節點共同檢查點、合約和收據核對。其他活躍資料庫仍需個別協調。有 volume 的專案在節點離線時不會自動接管（M7-47）。帶資料的遷移仍需要原節點在線，且只有 Admin 能啟動。
- 固定 IP、專屬 IP 的 port 轉發與節點離線自動搬移已實作，尚未在正式環境啟用（M7-43～46）。
- 用戶網域尚不支援萬用字元主機名稱（`*.example.com`），停止轉發時也還沒有主動通知（M7-50）。
- 常駐 worker 與排程任務（M7-09）尚未支援；容器 log 每 3 秒更新一次，SSE 串流（M3-02）尚未支援，log 也不在平臺留存（只能看到容器目前保有的 log）。

**系統服務（App）與控制面**：
- 系統服務在控制面主機上以 Docker 執行（不經 gVisor）。docker.sock 等同主機 root，compose 安全檢查是第一道防線；系統服務只給 Admin，正式環境建議再搭配 rootless Docker 或 userns-remap。
- 每個系統服務的服務記憶體固定 1 GB、512 pids，尚不能個別調整。
- 系統服務的 compose 與 `.env` 以明文保存在控制面；密碼請改用專案的秘密變數。

**其他**：
- 不支援私有映像庫的憑證：映像需公開，或改用專案從原始碼建置。
- MCP 尚未涵蓋專案匯入與 production 部署（M7-07）。
- 方案、計費與使用者配額在 M8 規劃中。

完整計劃見[開發計劃](docs/03-development-plan.md)。
