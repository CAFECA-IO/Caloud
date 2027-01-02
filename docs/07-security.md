# 07 安全規範

> 版本 0.1 · 狀態：Accepted · 相關：[01 需求 NFR-SEC](01-requirements.md#3-非功能需求nfr)、[02 架構](02-architecture.md)

## 1. 威脅模型

| 資產 | 威脅 | 對策 | 需求 |
| --- | --- | --- | --- |
| 主機（docker.sock = root） | 惡意 compose 逃逸至主機 | §3 compose 政策；建議 rootless Docker／userns-remap | FR-APP-02 |
| Super Admin 權限 | 部署後被他人搶先登入 | 部署後立即登入；`CALOUD_BOOTSTRAP_ACCOUNT` | FR-AUTH-03、FR-AUTH-08 |
| 登入 | 重放簽章、仿冒網站轉用簽章 | nonce 一次性＋5 分鐘；驗證 `message.domain` 完全相同；EIP-712 綁定 chainId 與帳戶 | FR-AUTH-01、FR-AUTH-02 |
| Session | 竊取 cookie、CSRF | HttpOnly、SameSite=Strict、Secure；DB 只存雜湊；M2 檢查 Origin | FR-AUTH-05 |
| 特權 App | 經由 build、host 網路或主機連接埠影響主機 | 只限 Admin；仍禁止 privileged、主機路徑掛載等（§3.5）；建立與修改寫入稽核 | FR-APP-16 |
| TLS 直通 | 直通網域的流量 Caloud 無法檢視 | 只轉發已驗證網域；SNI 不符或未綁定即關閉連線 | FR-DOM-09 |
| 網域 | 綁定不屬於自己的網域並簽發憑證 | DNS TXT 驗證後才進路由與申請憑證；DoH 端點只能由維運者以 `CALOUD_DOH_URL` 設定 | FR-DOM-02、FR-DOM-05 |
| 用戶托管網域（[ADR 0038](adr/0038-user-domains.md)） | 托管不屬於自己的網域；占住別人的網域或其上下層；DNS 記錄還留著但網域已釋出，被他人接管；指到別人的專案；以釣魚網域濫用平臺 | TXT 驗證通過才進路由與申請憑證；全站唯一並檢查上下層；不接受公共後綴、平臺網域池與主控台網域；每日重驗，失效 7 天停止路由、再 30 天釋出，7 天未驗證自動釋出；只能指到網域擁有者自己的專案；封鎖清單同時擋建立與路由；用戶停用即停止路由；數量上限 | FR-DOM-11～14 |
| 用戶網域憑證 | 以大量未指向的主機名稱耗盡 ACME 的失敗次數上限 | DNS 已指到 Edge 才申請；手動檢查 DNS 每個主機名稱 10 秒一次；主機名稱數量上限 | FR-DOM-12、FR-DOM-13 |
| 申請平臺子網域（[ADR 0043](adr/0043-platform-subdomain-claims.md)） | 以官方網域的子網域釣魚（`login-xxx.caloud.tw`）；搶占短名稱；申請別人環境正在使用的子網域 | caloud.tw 在 Public Suffix List，用戶之間不能互設 cookie；保留字（相等、`-` 分段相等、包含 6 字元以上的保留字如 caloud、cafeca）即拒絕；封鎖清單同時擋申請與路由；依字數分等級，短名稱預設配額為 0；與 `domains`、`environments` 全站唯一，環境 ID 產生器也避開已申請的名稱；Admin 可移除；申請與釋放寫稽核 | FR-DOM-16、FR-DOM-17 |
| 轉接容器與 PROXY protocol（[ADR 0040](adr/0040-edge-ip-relay.md)） | 偽造 PROXY 標頭冒充訪客 IP 或目的 IP，繞過專屬 IP 的網域限制或污染稽核 | 內部 port 只對主機本機發布；本體只接受來自本機與容器預設閘道的連線，同一個 Docker 網路上的容器來源不在其中；標頭不合法、逾時（5 秒）即關閉；對外的 `:80`／`:443` 不解析 PROXY 標頭 | FR-OPS-16、FR-OPS-18 |
| 固定 IP 池（[ADR 0037](adr/0037-ip-pool.md)） | 專屬 IP 被其他租戶的網域借用；對象刪除後 IP 仍指向舊服務 | 專屬 IP 上只服務分配對象的網域，其他 Host 回 404；對象不存在時不服務任何網域；分配只限 Admin，變更寫稽核；Cloudflare 記錄只在 IP 檢查通過後建立，收回時先刪記錄，刪不掉就不收回，避免網域指向已不服務它的 IP；沒有 SNI 的連線只在專屬 IP 上交給分配對象，共用 IP 上一律關閉 | FR-OPS-17、FR-OPS-18 |
| Runner 直連的 IP（[ADR 0042](adr/0042-runner-direct-ip.md)） | agent 改動主機網卡與 nat 表時搶走主機自己的位址、把主機的服務（sshd）露在專屬 IP 上；環境搬走後兩台節點同時回應同一個 IP；其他環境借用這個 IP 的入站或出站 | 位址已在網卡上而不是 agent 加的就拒絕；規則只放在 `CALOUD-IP-*` chain；送到專屬 IP、沒有列在轉發表的 port 一律丟棄；放行規則限定經過 DNAT 且不是從環境介面進來的連線；出站 SNAT 只比對該環境的網段；agent 失聯超過搬移門檻自行釋放，早於控制面開始搬移；清單只由控制面依分配產生，agent 回報的狀態只能更新自己群組的 IP | FR-OPS-19 |
| TCP port 轉發（[ADR 0041](adr/0041-ip-port-forwards.md)） | 把內部服務（資料庫等）直接開到公網；借用轉發寄信或搶占平臺自己的 port；轉接容器的查詢被外部冒用 | 只有 Admin 能設定，變更寫稽核；只能指到該 IP 分配對象自己的 service；25、80、443 與 Caloud 本體的 port 不可轉發；轉接容器只在指定的專屬 IP 與 port 上監聽；查詢以目的位址 `127.0.0.1:0` 的 PROXY 標頭識別，標頭只接受可信來源，訪客連線的目的位址不可能是這個值；服務的存取控制（密碼、來源限制）由服務自己負責，介面在設定時提示 | FR-OPS-18 |
| 自動搬移（[ADR 0039](adr/0039-auto-failover.md)） | 短暫斷線被當成故障，同一個服務在兩個節點同時執行；控制面網路異常時把所有服務搬走；有資料的服務以空資料上線；被入侵的節點謊報殘留環境 | 離線超過門檻才搬移、30 分鐘內同一環境只處理一次；離線節點超過半數即暫停；Edge 只把流量送到資料庫記錄的節點，原節點重新連線時先停止清單以外的環境；有 volume 的專案預設不自動搬移；`orphans` 只記錄在回報節點自己名下，刪除指令只送給該節點 | FR-OPS-20、FR-OPS-21、FR-ENV-18 |
| 租戶隔離 | App 互相存取、搶占名稱 | 每 App 獨立 project 與 default 網路；禁止 `container_name`、`ports` | FR-APP-07 |
| 管理介面 | XSS | 前端所有動態值經 `esc()`；不使用 `eval`／inline 事件屬性 | FR-UI-04 |
| 資源 | 單一 App 耗盡主機 | 預設 `mem_limit: 1g`、`pids_limit: 512`；M3 配額 | FR-APP-12 |
| 純靜態網站的檔案（FR-AN-14） | 原始碼、設定檔或 `.env`、`.git` 被當成網頁公開 | 只把網站資料夾複製進 nginx 映像，並刪除以 `.` 開頭的檔案與資料夾；網站資料夾為根目錄時，說明文件提醒其他檔案也會公開，建議放在 `public/` | FR-AN-14 |
| API 權杖 | 外洩後被冒用 | 只顯示一次、DB 存雜湊、預設 90 天到期、可撤銷、記錄最後使用時間；權限為建立時勾選的範圍（預設只有 `caloud:read`）與使用者角色的交集，角色變化即時生效 | FR-MCP-02、FR-MCP-03、FR-MCP-09 |
| MCP OAuth 授權碼（[ADR 0046](adr/0046-mcp-oauth.md)） | 被攔截後換取 token | 一律 PKCE S256；授權碼 10 分鐘、只能用一次並綁定用戶端與回呼網址；重複使用即撤銷整個授權 | FR-MCP-14 |
| MCP OAuth 回呼網址 | 竄改 `redirect_uri` 把授權碼送到攻擊者 | 必須完全符合 CIMD 的 `redirect_uris`（loopback 只忽略埠號）；`client_id` 或 `redirect_uri` 無效時不轉址 | FR-MCP-14 |
| MCP OAuth 用戶端識別（CIMD） | 抓取 `client_id` 網址時被用來打內網（SSRF）；假冒知名用戶端名稱 | 只抓 `https`、拒絕私有／迴路／鏈路本機位址、不跟隨轉址、3 秒逾時、16 KB 上限；授權頁標示名稱未經驗證並顯示回呼主機；不開放動態註冊 | FR-MCP-14 |
| MCP OAuth token | 外洩後被冒用 | access token 1 小時、只在 `/mcp` 有效、DB 存雜湊；refresh token 每次輪替，舊 token 重放即撤銷整個授權；授權 30 天未使用失效；使用者可在「連接 AI 助理」頁撤銷 | FR-MCP-14、FR-MCP-15 |
| MCP OAuth 授權頁 | 點擊劫持、跨站送出授權、授權頁注入 | 伺服器輸出、不含 JavaScript；`frame-ancestors 'none'`、`form-action` 限本站與回呼 origin；表單需 session、一次性 CSRF 值與來源檢查（`Origin`，為 `null` 時看 `Sec-Fetch-Site`）；登入後的 `next` 只接受站內 `/oauth/authorize` | FR-MCP-14 |
| MCP 端點 | 瀏覽器跨站呼叫、DNS rebinding | `/mcp` 只接受 Bearer、不接受 cookie；`Origin` 不符即拒絕 | FR-MCP-03 |
| MCP 工具 | AI 助手誤刪資源 | 刪除類工具標示 `destructiveHint` 並要求 `confirm: true`；所有操作寫入稽核並標示 `via=mcp` | FR-MCP-05、FR-MCP-07 |
| 內部資訊 | 錯誤訊息洩漏 | 500 固定訊息，細節只寫 log | NFR-SEC-03 |
| 平臺網域（[ADR 0010](adr/0010-platform.md)） | 用戶頁面讀寫主控台 cookie；用戶之間互設 cookie；釣魚利用官方信譽 | 用戶環境只在 `*.caloud.tw` 與用戶自己的網域；主控台在 `caloud.cafeca.io`；caloud.tw 加入 Public Suffix List；封鎖清單立即停用 | FR-OPS-03 |
| 子網域 ID | 猜到或撞到別人的網址 | CSPRNG 產生；排除使用中、保留字、封鎖清單；production ID 刪除後保留才釋出；子網域不當作存取控制 | FR-ENV-07 |
| Runner 加入 | 冒充節點接收用戶工作與秘密 | 加入權杖一次性、最長 1 小時、只存雜湊；節點權杖只存雜湊、移除節點即失效；第一則訊息不是有效 `register` 即關閉 | FR-OPS-04 |
| Runner 回報 | 節點竄改其他節點狀態 | 連線綁定單一節點，心跳只更新自己的那一列；agent 回報的數值只用於調度，不作權限判斷 | FR-OPS-04 |
| Runner 通道 | 冒充節點接收流量；經通道打控制面內網 | 只接受有效節點權杖；只有控制面能開 stream；agent 只連 `CONNECT` 指定位址並拒絕 metadata 與控制面主機 | FR-OPS-09 |
| 網段占用（FR-CI-08） | 誤改其他節點或運作中的網路 | 僅接受連線所屬節點的快照和改配，只能重試尚未啟動的新環境，保留自檢索引。銷毀只操作原 Compose 專案，禁止全域清理與刪除占用來源。 |
| 容器 log（`LOGS`） | 讀到其他環境或主機上的容器 log；log 中的秘密外流 | 只有控制面能開 stream；agent 驗證環境 ID 與服務名稱格式，只以 compose 專案標籤篩選該環境的容器，不接受容器 ID 或任意 docker 參數；API 只給專案擁有者與 Admin 以上；控制面不留存 log。log 內容由應用程式輸出，平臺不遮蔽，請勿在 log 印出秘密 | FR-APP-19 |
| 專案監控（FR-OPS-39） | 跨專案數據混用 | 只由控制面指定已分配環境及 GPU，Runner 驗證 ID 並依 compose 標籤取容器。只傳已指派卡的整卡顯存數值與忙碌率，控制面逐卡核對索引和範圍並移除其他欄位，不揭露其他專案的名稱、程序或分配明細。Edge 不保存路徑、標頭、IP 來源或請求內容。歷史紀錄須同時限制專案與執行 ID。 |
| 單次復原 | 誤啟動持久服務或舊版本 | FR-OPS-40。Admin 明示授權綁定環境、擁有者和版本。僅非正常退出的無掛載對外容器，重新核對容器 ID、依賴、冷卻與環境鎖。拒絕未知狀態。 | FR-OPS-40 |
| 匯入公開儲存庫 | 以網址夾帶帳密或非 https 協定讀取內網；git hook、symlink、LFS 在取得時執行或讀取主機資料；超大儲存庫塞滿磁碟 | 只接受 `https://` 且不可帶帳密；git 以 `protocol.allow=never`＋`protocol.https.allow=always`、`core.symlinks=false`、`core.hooksPath=/dev/null`、`GIT_LFS_SKIP_SMUDGE=1` 執行，不提示帳密；淺層取得、逾時 120 秒；checkout 後超過 1 GB 即刪除並回錯誤；每位用戶最多 20 個專案 | FR-GH-04、FR-AN-10 |
| 服務解析 | 惡意儲存庫以 symlink 讀主機檔案、以超大或大量檔案拖垮控制面、讓解析執行程式碼 | 不跟隨 symlink、只讀根目錄內的檔案；單檔 1 MB、最多 5,000 個檔案；略過 `node_modules`、`.git`、`target`、`dist`、`.next`、`vendor`；只讀不執行；產出仍須通過 §3.6 | FR-AN-01、FR-AN-05 |
| 用戶自有設備 | 被入侵的設備取得其他用戶的工作或內網 | 只派送擁有者的工作與秘密；通道只轉發擁有者的網域，不提供反向進平臺內網的路徑 | FR-DEV-02、FR-OPS-08 |
| 遷移 agent | 冒用遷移權杖上傳偽造資料；在舊主機取得過多權限 | 遷移權杖一次性、只綁定單一遷移、過期作廢；agent 只連出；資料庫只需唯讀帳號；寫入凍結指令由用戶自行設定 | FR-MIG-03 |
| 遷移快照 | 資料庫與檔案（含個資）在傳輸或保存時外洩 | TLS 傳輸；平臺端加密保存；只供該專案的遷移環境還原；遷移完成或取消後依保留期刪除 | FR-MIG-03、FR-MIG-05 |
| 自訂網域憑證委派 | 委派的 `_acme-challenge` 被用來替他人簽發憑證 | 委派目標名稱含隨機值且只綁定該網域；只在網域 TXT 驗證通過後申請 | FR-MIG-02 |
| hosts 預覽 | 預覽影響其他用戶或被當作正式站 | 只有改 hosts 的那台電腦會連到 Caloud；遷移環境的寫入會在最後同步時被舊站資料覆蓋，驗收清單提示不要在預覽中做正式交易 | FR-MIG-07 |
| 執行用戶程式碼 | 容器逃逸、打內網或 metadata | 控制面與 Runner 分機；gVisor（runsc）；每個環境獨立 `cld<索引>` bridge 與固定網段；防火牆 `CALOUD-ENV-FWD` 丟棄往 10/8、172.16/12、192.168/16、169.254/16、100.64/10 與 TCP 25 的轉送，`CALOUD-ENV-IN` 丟棄環境連往 Runner 主機本身的封包（[ADR 0015](adr/0015-runner-sandbox.md)）；agent 收到的 compose 再以平臺政策檢查一次，且 M4 不接受 `build` | FR-OPS-11 |
| Runner 自我檢查 | 未設定隔離的主機接到用戶環境 | 啟動時檢查 runsc、防火牆 chain、磁碟，並以兩個探測環境實際驗證；未通過的節點不被調度平臺環境 | FR-OPS-12 |
| 建置用戶程式碼 | Dockerfile 的 RUN 步驟打主機、內網或其他用戶的建置 | 每次建置一個 gVisor 臨時容器，不共用 daemon；`cldbuild` 網路套用環境防火牆；正式、預備及 PR 快取以環境分開，受信任分支驗證依 ADR 0057 以專案分開；資源上限（ADR 0018） | FR-ENV-12、FR-OPS-11 |
| 驗證產物（FR-CI-09） | 快取污染與映像替換 | 依 [ADR 0057](adr/0057-verified-images.md) 分隔租戶、專案、PR、正式及測試快取。僅控制面可指定授權執行，重算輸入，核對映像 ID，秘密值不得明文保存於索引或紀錄。 | FR-CI-09 |
| GPU 環境（[ADR 0022](adr/0022-gpu.md)） | 經 GPU 驅動逃逸到主機；環境之間互相窺探或擠爆顯示記憶體 | 只有宣告 GPU 的服務用 `runsc-gpu`（gVisor nvproxy，只放行支援清單內的驅動 ioctl，只開 compute、utility 能力，只暴露 `/dev/nvidiactl`、`/dev/nvidia-uvm`、`/dev/nvidia#`）；驅動須在 gVisor 支援清單內且保持更新；自我檢查未通過不調度。已知殘餘風險：驅動漏洞不受 gVisor 保護、DMA 不驗證；依宣告分卡（ADR 0047），每個服務只掛分到的那張卡，但同卡的服務之間顯示記憶體不硬性隔離；所有 member 可用，M8 改依方案 | FR-ENV-13、FR-OPS-12 |
| Runner 主機設定 | 設定腳本破壞主機上其他服務 | `runner-setup.sh` 只新增 Caloud 自己的 chain、檔案與 daemon.json 的 `runtimes.runsc`（有 GPU 時另加 `runtimes.runsc-gpu`、`/etc/cdi/caloud-gpu.json`，並安裝 NVIDIA 官方簽章的 nvidia-container-toolkit），預設 runtime 不變，以 reload 生效不重啟容器；`uninstall` 完整移除 | FR-OPS-11 |
| Edge TLS 與憑證（[ADR 0016](adr/0016-edge-tls.md)） | 替他人網域簽發憑證；終結錯誤網域的流量 | HTTP-01 只對 TXT 驗證通過、非直通且綁定運作中 App 的網域申請；DNS-01 只對設有權杖的網域池根網域；SNI 沒有直通設定也沒有憑證即關閉連線；wildcard 只配對一層 | FR-DOM-05、FR-OPS-10 |
| GitHub webhook（[ADR 0017](adr/0017-github-app-public-console.md)） | 偽造事件觸發大量解析；重放 | HMAC-SHA256 驗簽（常數時間比較）、delivery 去重、本體 5 MB 上限、每 IP 速率限制 | FR-GH-02 |
| GitHub 安裝綁定 | 以他人的 `installation_id` 冒領安裝，讀取他人私有儲存庫 | 安裝時一次性 OAuth，確認安裝屬於該 GitHub 使用者；state 一次性、綁 session、10 分鐘；已綁定他人的安裝回錯誤 | FR-GH-01 |
| 主控台對外 | 跨站請求偽造、點擊劫持、暴力嘗試 | session cookie `SameSite=Strict`；寫入 API 檢查 `Origin`；CSP、`X-Frame-Options: DENY`、HSTS；登入與寫入 API 速率限制；`X-Forwarded-For` 只信任來自 Edge 的請求 | NFR-SEC-01 |
| Cloudflare 權杖 | 資料庫或備份外洩後被用來改 DNS | 以主金鑰加密保存（AAD 綁定網域池），只回傳末 4 碼；設定時先經 Cloudflare 驗證；建議權杖只給該 zone 的 DNS 編輯並限制來源 IP | FR-OPS-03、FR-OPS-14 |

## 2. 權限矩陣

| 操作 | super_admin | admin | member | pending | disabled |
| --- | --- | --- | --- | --- | --- |
| 登入、查看自己 | ✓ | ✓ | ✓ | ✓ | ✗ |
| 建立 App／網域 | ✓ | ✓ | ✓ | ✗ | ✗ |
| 管理自己的 App／網域 | ✓ | ✓ | ✓ | ✗ | ✗ |
| 管理他人的 App／網域 | ✓ | ✓ | ✗ | ✗ | ✗ |
| 查看使用者列表 | ✓ | ✓ | ✗ | ✗ | ✗ |
| 設定 member／pending／disabled | ✓ | ✓（對象非 admin） | ✗ | ✗ | ✗ |
| 授予／撤銷 admin | ✓ | ✗ | ✗ | ✗ | ✗ |
| 變更 super_admin、變更自己 | ✗ | ✗ | ✗ | ✗ | ✗ |
| 建立／撤銷自己的 API 權杖 | ✓ | ✓ | ✓ | ✗ | ✗ |
| 匯入專案、管理自己的專案 | ✓ | ✓ | ✓ | ✗ | ✗ |
| 管理他人的專案 | ✓ | ✓ | ✗ | ✗ | ✗ |
| 托管網域、把主機名稱指到自己的專案（ADR 0038） | ✓ | ✓ | ✓ | ✗ | ✗ |
| 管理他人的托管網域、設定托管網域上限 | ✓ | ✓ | ✗ | ✗ | ✗ |
| 申請平臺子網域（依等級配額，ADR 0043） | ✓ | ✓ | ✓ | ✗ | ✗ |
| 設定平臺子網域等級與用戶配額 | ✓ | ✓ | ✗ | ✗ | ✗ |
| 後台：網域資源、Runner 節點、加入權杖 | ✓ | ✓ | ✗ | ✗ | ✗ |
| 把環境遷移到指定節點（預檢後確認，ADR 0048） | ✓ | ✓ | ✗ | ✗ | ✗ |
| 部署時原節點放不下而由系統代為遷移（不能指定節點；volume 合計 1 GB 以上須確認，ADR 0053） | ✓ | ✓ | ✓ | ✗ | ✗ |
| 把系統服務的 volume 交給專案、清空專案的 volume（專案須暫停；清空需 `confirm`，ADR 0054） | ✓ | ✓ | ✗ | ✗ | ✗ |
| 設定自己專案的 GPU 顯示記憶體需求（ADR 0047） | ✓ | ✓ | ✓ | ✗ | ✗ |
| 以 API 權杖使用 MCP | 同上方各列 | 同上方各列 | 同上方各列 | ✗（權杖失效） | ✗（權杖失效） |

實作：`Role::can_deploy()`、`Role::is_admin()`、`CurrentUser::can_manage(owner)`。

## 3. compose 政策

由 `caloud-orchestrator::policy::validate` 實作。本節為**正式規則清單**；`scripts/check-docs.sh` 會確認程式中每個禁用鍵都列在這裡。修改規則需同時更新本節與測試。

### 3.1 service 層禁用鍵（FORBIDDEN_KEYS）

| 鍵 | 原因 |
| --- | --- |
| `privileged` | 取得主機全部權限 |
| `cap_add` | 增加 Linux capability |
| `devices` | 存取主機裝置 |
| `device_cgroup_rules` | 存取主機裝置 |
| `security_opt` | 可關閉 seccomp／AppArmor |
| `userns_mode` | 可關閉 user namespace 隔離 |
| `cgroup_parent` | 脫離資源控制 |
| `container_name` | 與其他租戶撞名；由 Caloud 命名 |
| `ports` | 對外流量一律經 Caloud 代理；避免 port 衝突 |
| `build` | 不在主機上建置映像（讀取主機檔案） |
| `extends` | 會讀取主機上的其他檔案 |
| `env_file` | 會讀取主機檔案 |
| `sysctls` | 修改核心參數 |
| `volumes_from` | 掛載其他（可能是其他租戶的）容器 volume |

### 3.2 service 層 namespace 鍵（NAMESPACE_KEYS）

以下鍵**不可出現**（不論值為 `host` 或 `container:<x>`）：

| 鍵 | 原因 |
| --- | --- |
| `network_mode` | 共用主機或其他容器網路 |
| `pid` | 看見主機或其他容器的程序 |
| `ipc` | 共用記憶體 |
| `uts` | 共用主機名稱 namespace |
| `cgroup` | 共用 cgroup namespace |

### 3.3 其他規則

| 規則 | 說明 |
| --- | --- |
| 必須有 `image` | 每個 service 都要指定映像 |
| 只允許具名 volume 與 tmpfs | 短語法 `來源:目標` 中來源以 `/`、`.`、`~` 開頭視為 bind mount 而拒絕；長語法 `type` 須為 `volume` 或 `tmpfs` |
| 先展開 YAML 合併鍵 | 檢查前先套用 `<<: *anchor`，避免禁用鍵藏在 anchor（如 `x-*` 擴充欄位）中；寫出的 compose 也是展開後的結果 |
| 不可使用 YAML tag | `!reset`、`!override` 等 tag 會改變值的型別而繞過檢查；Caloud 自己的 override 檔不受此限 |
| 檢查欄位不可含 `$` | volume 來源與 `type`、namespace 鍵的值、`build` 的 `context`／`dockerfile`、`env_file` 路徑不可使用 `${VAR}` 變數替換，避免經 App env 或主機環境變數改寫成主機路徑或 `host` |
| 頂層 `volumes` | 不可有 `driver_opts`（可綁主機路徑）、`external` |
| 頂層 `networks` | 不可有 `external` |
| 頂層 `secrets`／`configs` | 不可使用 `file` |
| 頂層 `include` | 禁止 |

### 3.4 Caloud 自動加入的設定（override）

| 設定 | 值 |
| --- | --- |
| networks | `default` ＋ `caloud-edge`（alias `caloud-<id12>-<service>`） |
| labels | `io.caloud.app`、`io.caloud.project` |
| `mem_limit` | `1g` |
| `pids_limit` | `512` |
| `restart` | `unless-stopped` |

### 3.5 特權 App 政策

控制面主機只執行 Admin 建立的 App（系統服務）；用戶的服務一律是專案，在 Runner 以 gVisor 隔離執行（[ADR 0033](adr/0033-system-services.md)）。

特權 App（FR-APP-16，[ADR 0009](adr/0009-system-apps.md)）只有 Admin 以上可以建立或啟用，用於部署需要主機網路的基礎服務（例如 LiveKit、iroh-relay）。特權 App 套用以下例外，**§3.1～3.3 其餘規則仍然適用**。

#### 允許的鍵（PRIVILEGED_ALLOWED）

| 鍵 | 條件 |
| --- | --- |
| `build` | 只能是 Git 來源 App；`context`、`dockerfile` 必須是相對路徑且不超出儲存庫根目錄；不可使用 `additional_contexts`、`secrets`、`ssh` |
| `network_mode` | 只能是 `host` |
| `ports` | 可發布 TCP／UDP；Caloud 保留的主機連接埠（80、443、API 埠）會被移除 |
| `env_file` | 必須是相對路徑且不超出儲存庫根目錄 |
| `tmpfs` | 允許 |

#### 仍然禁止

`privileged`、`cap_add`、`devices`、`device_cgroup_rules`、`security_opt`、`userns_mode`、`cgroup_parent`、`container_name`、`extends`、`sysctls`、`volumes_from`、`pid`／`ipc`／`uts`／`cgroup` namespace、主機路徑掛載（含 docker.sock）、頂層 `include` 與 external volume／network。

#### Caloud 對特權 App 的 override 差異

| 設定 | 一般 App | 特權 App |
| --- | --- | --- |
| `mem_limit`、`pids_limit` | 1g、512 | 不設（由 Admin 負責） |
| `restart` | 未設定時補 `unless-stopped` | 同左（已設定的 `restart` 一律保留，例如一次性的初始化 service 用 `"no"`） |
| networks | `default`＋edge | host 網路 service 不加入；其他同一般 App |
| `ports` | 禁止 | 以 `!override` 移除保留連接埠後保留其餘 |

#### Git 來源

- 只接受 `https://` 網址，不接受帳密、`file://`、`ssh://`；ref 只能是分支、標籤或 commit（`[A-Za-z0-9._/-]`）。
- 以淺層 clone 取得，部署前完整重新取得指定 ref，不保留上一次的工作目錄修改。
- 建置在主機的 Docker 上執行；建置過程可存取網路，因此只開放給 Admin。

### 3.6 平臺 App 政策

平臺用戶的專案（M5 起，FR-AN-05，實作：`Policy::platform`、`prepare_platform`）都從 Git 建置，介於一般 App 與特權 App 之間：允許 build，但不給任何主機層級的能力。容器一律以 gVisor 執行（FR-OPS-11）。

| 鍵 | 一般 App（§3.1～3.3） | 平臺 App | 特權 App（§3.5） |
| --- | --- | --- | --- |
| `build` | 禁止 | 允許；`context`、`dockerfile` 不超出儲存庫（或專案子目錄所在的儲存庫）；不可用 `additional_contexts`、`secrets`、`ssh` | 允許（同左） |
| `env_file` | 禁止 | 不讀檔：解析時把變數名稱列入盤點，值改由平臺秘密變數注入 | 允許儲存庫內路徑 |
| `ports` | 禁止 | 解析時移除，對外一律經 Edge 路由 | 允許（保留埠除外） |
| `network_mode`、`pid`、`ipc`、`uts`、`cgroup` | 禁止 | 禁止 | 只允許 `network_mode: host` |
| 主機路徑掛載、`docker.sock` | 禁止 | 禁止；需要持久化的路徑改為具名 volume（FR-AN-07） | 禁止 |
| `profiles` | 允許 | 允許；`profiles` 中的一次性 service（例如 `migrate`）可指定為發布前任務（FR-ENV-08） | 允許 |
| `deploy.resources.reservations.devices`（GPU） | 禁止 | 只允許 `capabilities: [gpu]`（`driver` 只能是 `nvidia`）；改以 CDI 裝置掛入分到的卡 `caloud.dev/gpu=<index>`（沒有分卡資訊時 `all`），以 `runsc-gpu` 執行（ADR 0022、ADR 0047）；服務層級的 `x-caloud.gpu_memory` 只供排程，不傳給 Docker | 禁止 |
| 資源上限 | 1g、512 pids | 每個服務預設 1 GB、1 核、512 pids；compose 的 `mem_limit`／`cpus`（或 `deploy.resources.limits`）在 Admin 設定的專案合計上限內採用，override 寫入並移除原本的 `deploy.resources.limits`（ADR 0025）；建置資源另計（FR-CI-06） | 不設 |

建置在 Runner 上以 rootless BuildKit 執行，不使用主機 Docker 的建置；建置可連外網但封鎖雲端 metadata 與平臺內網。實作（[ADR 0018](adr/0018-minimal-deploy.md)）：每次建置一個 gVisor（runsc）臨時容器（`buildctl-daemonless.sh`），以 `seccomp=unconfined` 讓 rootless BuildKit 能在沙箱內建立 user namespace（隔離邊界仍是 gVisor，執行期環境維持預設 seccomp，ADR 0018 補充），接在介面名稱 `cldbuild` 的網路上而受 ADR 0015 防火牆規則管控；限 4 CPU、8 GB、4096 pids；快取只在同一環境的 volume 內共用。

PR 驗證（[ADR 0021](adr/0021-checks-quota-release.md)）的程式碼可能來自 fork，不注入任何秘密變數。GitHub App 只要求必要的權限：Contents（read）、Metadata（read）、Checks（write）、Pull requests（write）、Deployments（write，[ADR 0023](adr/0023-versions.md)）。

版本資訊（ADR 0023）：`GET /api/version` 與 `X-Caloud-Build` 只揭露短 commit 與建置時間，不含路徑或設定；專案的 `X-Caloud-Commit` 預設開啟，可依專案關閉；`CALOUD_COMMIT` 等平臺變數不是秘密，不做遮蔽。

驗證（[ADR 0020](adr/0020-verification.md)）的專案測試、lint 與漏洞掃描同樣在 gVisor（runsc）臨時容器中執行，接在 `caloud-build` 網路（可連外網，封鎖內網、metadata 與主機），限 4 CPU、8 GB、4096 pids，逾時 15 分鐘；測試沙箱不注入任何秘密變數。osv-scanner 映像以 digest 固定。秘密外洩掃描在 agent 內以規則比對，回報只含規則、位置與遮蔽後的片段（前 4 與後 4 字元）。

系統服務的 volume 交給專案（[ADR 0054](adr/0054-app-volume-handover.md)，FR-OPS-30）：

- **送出端是控制面**：在主機上以輔助容器讀取來源（`--network none`、來源 volume 唯讀掛載、不記 log），映像以 `CALOUD_HELPER_IMAGE` 指定 digest。只接受 compose 標籤屬於該系統服務專案（`caloud-<id 前 12 碼>`）的 volume，名稱只接受英數與 `_`、`-`、`.`，不經 shell 組字串。
- **接收端沿用 agent 的檢查**（下方帶資料遷移）：只寫入 `caloud-env-<環境>_*`，每次傳輸的 `id` 是一次性憑證。
- **不覆寫**：目標 volume 已有資料時擋下；清空是另一個需要 `confirm` 的操作，且專案必須暫停。
- **完整性**：兩端的位元組數、資料流 SHA-256 與檔案清單摘要都一致才算完成；失敗時清空這次寫入的目標，來源不動。

帶資料遷移（[ADR 0049](adr/0049-stateful-migration.md)，FR-OPS-23）的資料傳輸：

- **授權**：每次傳輸由控制面以 `transfer` 登記，`id`（≥ 128 位元隨機 hex）同時是一次性憑證、有逾時；agent 只接受 `caloud-env-<環境>_*` 且 compose 標籤相符的 volume、`caloud-env/<環境>/<服務>:<標籤>` 的映像，不接受任意路徑或其他映像；`docker load` 載入的標籤與預期不同時移除並視為失敗。
- **輔助容器**：tar 與清單在一次性容器中執行（`--network none`、只掛這個 volume，送出端唯讀、不記 log），映像由 `runner-setup.sh` 拉取後以 digest 固定（`CALOUD_HELPER_IMAGE`）；agent 不直接讀寫 Docker 的資料目錄。
- **經控制面轉送**：走既有的 TLS 通道（`XFER <id>` stream），控制面只轉送、不落地。
- **同網段直傳**：接收端只在網段位址開一個暫時的埠，只接受 `allow_from` 的連線、只接受一次、10 分鐘逾時；TLS 1.3，自簽憑證的指紋經控制面交給送出端核對（不依賴網段內的信任），送出端再出示 `id`；`INPUT` 暫時放行規則加註 `caloud-xfer-*`，結束即移除。
- **完整性**：兩端各算資料流 SHA-256 與檔案清單摘要，由控制面比對，不一致不切換。

## 4. 機密處理

| 項目 | 規則 |
| --- | --- |
| session token | 256 bit，`new_token()` 產生；DB 存 keccak256 雜湊 |
| 專案唯讀金鑰 | `cld_ro_` ＋ 256 bit，`new_token()` 產生；DB 只存 keccak256 雜湊與前 12 字元；只在建立時回傳一次；只能經 MCP 讀取所屬專案的驗證結果，不能寫入或部署；有效期 1–365 天、可撤銷（ADR 0028） |
| 跨裝置 QR 登入 | relay id 22 字元亂數；以 HttpOnly、SameSite=Strict 的 `caloud_relay` cookie（DB 只存雜湊）綁定發起的瀏覽器，只有它能輪詢取得 session；10 分鐘、nonce 一次性；回傳在輪詢時才驗簽；他人提供的 QR 由錢包顯示網域並警告，登入頁也提示只掃自己剛打開的 QR（ADR 0030） |
| Staging（ADR 0032） | 變數沿用 production 的值（介面標示「沿用 production」，需要時覆寫，例如測試用 API 金鑰）；資料庫密碼各自產生；休眠中的喚醒頁不含環境、專案或版本資訊，同一主機名稱 30 秒內只觸發一次喚醒；MCP 的 `deploy_staging` 只給個人權杖、只能部署通過驗證的版本 |
| API 權杖 | `cld_` ＋ 256 bit，`new_token()` 產生；DB 存 keccak256 雜湊與前 8 字元（供辨識）；只在建立時回傳一次 |
| nonce | 128 bit，`new_nonce()` 產生 |
| Runner 加入權杖 | `caloud_join_` ＋ 256 bit；一次性、最長 1 小時；DB 只存 keccak256 雜湊 |
| Runner 節點權杖 | `caloud_node_` ＋ 256 bit；DB 只存 keccak256 雜湊；agent 端檔案權限 0600 |
| 子網域 ID | `new_subdomain_id()` 以 CSPRNG 產生 |
| log | 不記錄 token、cookie、完整簽章、compose 中的環境變數值 |
| 設定檔 | `.env` 不進版控（`.gitignore`）；只提交 `.env.example` |
| App 環境變數 | 存在資料庫（M7 改為以主金鑰加密，FR-APP-11）；API 與 MCP 只回傳變數名稱，不回傳值；稽核不記錄值 |
| 專案秘密變數 | 以主金鑰加密存於 `project_vars`（AAD `project_var:<專案>:<環境>:<名稱>`）；只寫不讀，API 只回名稱與末 4 碼提示（值 ≥ 12 字元時）；在 `deploy` 訊息中送給 agent，agent 只放在記憶體、以行程環境變數交給 `docker compose`，不寫檔；agent 送出的 log 與錯誤把值遮蔽為 `***`；建置時變數（build args）會寫進映像，UI 標示且不建議放秘密；平臺產生的資料庫密碼不可修改（ADR 0019、FR-ENV-05） |
| 主金鑰 `CALOUD_MASTER_KEY` | 32 bytes 的 base64，只從環境變數讀取；不寫入資料庫、日誌、API 回應或 `Config` 的 Debug 輸出；正式機另存一份離線備份，遺失時已加密的祕密需重新設定（FR-OPS-14） |
| 加密的祕密 | `caloud_core::secret`：ChaCha20-Poly1305、隨機 nonce，格式 `v1:<base64(nonce‖密文)>`，AAD 為「用途:主鍵」 |
| Cloudflare 權杖 | 加密存於 `domain_pools.cloudflare_token_enc`；只在簽發時解開，用完即丟；稽核只記錄「已設定／已清除」 |
| GitHub App 機密 | client secret、私鑰、webhook secret 以主金鑰加密存於 `github_app`（AAD `github_app:<欄位>`）；API 只回末 4 碼；稽核只記錄「已更新」（FR-GH-05） |
| 部署訊息中的權杖 | 私有儲存庫的 installation token 在 `deploy` 訊息中送給 agent | 只經已驗證的節點連線傳送；agent 只放在記憶體並以 `GIT_CONFIG_*` 帶給 git；Debug 輸出遮蔽；1 小時到期（ADR 0018） |
| GitHub 權杖 | user token 只在安裝回呼時使用一次；installation token 只在記憶體快取至過期前 5 分鐘；git 以 `http.extraHeader` 帶入，不進網址、`.git/config` 與 log（FR-GH-01） |
| ACME 帳號金鑰與憑證私鑰 | `<data_dir>/acme/`、`<data_dir>/certs/` 下的檔案權限 0600；不經 API 輸出 |

## 5. 安全相關變更的審查要求

觸及以下任一項的 PR 需**兩位**審查者，其中一位熟悉本文件：

- `caloud-auth` 全部
- `caloud-orchestrator::policy`
- `caloud-api::auth`、`service.rs`、`tokens.rs`、`mcp.rs`、`admin.rs`、`agent.rs` 中的權限與驗證
- `caloud-runner` 的權杖保存與連線
- `caloud-core::secret`、`caloud-proxy::tls`、`caloud-api::certs`
- `caloud-api::github`、`caloud-api::guard`
- `deploy/`、`Dockerfile`
- 本文件

### FR-CI-12 快取與估時

只對受信任專案保存建置與測試快取。回收不跟隨符號連結，不改變 PR 隔離及映像晉升權限；舊版 Cargo 驗證不得以失敗觸發未鎖定重試。 見 [ADR 0061](adr/0061-cache-lifecycle.md)。

### 獨立 GPU 節點交接

FR-ENV-21：僅允許非入口、非建置、無其他服務依賴的 GPU 映像服務以 x-caloud.gpu_singleton: true 選擇單例模式。驗證移除此服務，測試不得因此獲得 GPU。不得跳過建置或入口驗證。

FR-CI-12：固定基底允許從已核對的前置階段複製。OSV 掃描保留所有外部依賴，根鎖檔僅對明確本機套件區分來源，無法證明時保留告警。

FR-OPS-19：直連位址回報必須在寫入時仍分配給該節點的環境，且符合節點群組。收回後延遲到達的回報不得覆寫 pending。

FR-OPS-46：EIP 只匹配預設介面現有私址，限 UDP 4720 和指定環境服務，拒絕額外 SNAT、接管位址和整址 INPUT DROP。來源由安全群組限其他三席 EIP。閘道不共享簽署權或對外 UDP 映射。

## TPM 封存（FR-OPS-41）

禁止透傳 devices、任意 TPM 命令或自訂 socket。x-caloud-tpm 僅接受 required，單服務、固定映像、正式環境與主機管理者預先核准的部署才能使用唯讀掛載的專用 socket。建置、驗證和發布前任務不得取得它。撤銷需關閉服務及停止已解封的程序。

### FR-OPS-42 TPM 發布預檢
映像名稱必須為常值，摘要為 64 位小寫十六進位 SHA-256。拒絕必填插值，保留平台提供的可選變數。TPM 卷不得指定跨環境名稱。舊版單服務草稿銷毀時只使用環境內的靜態資源名稱，不執行草稿。驗證銷毀失敗列為 blocker 並保留重試資訊。

### FR-OPS-43 授權就緒與失效環境
TPM 代理通過自檢、套用 socket 權限並開始監聽後才通知 systemd 就緒。啟動上限 30 秒。更新既有主機須同步安裝代理與服務單元。
驗證環境失去驗證紀錄、無專案且已靜置 30 分鐘，僅向在線原節點要求清理。未收到銷毀確認不得釋放網段或容量，逾時可重試。

### FR-OPS-44 TPM HTTP 模式
僅 TPM 專案可在 Compose 頂層指定 `x-caloud-http`。選 `private` 時檢查內部 /live，排除平台與自訂網域。選 `ready` 時部署須先取得 /ready 的 HTTP 200。兩者即使停用一般探測也須檢查。解析摘要標出內部探測或就緒條件。持續監控沿用對應路徑和 200 條件。未設定沿用原規則。此設定不建立或授權任何連接埠轉發。

### FR-OPS-45 TPM 指定節點
管理者擁有的 TPM 專案可使用 Compose 頂層 `x-caloud-runner` 指定節點 UUID。發布仍須滿足平台節點、隔離、容量、TPM 和主機授權條件。指定的節點不符原環境、離線或容量不足均拒絕發布。FR-OPS-47 驗證使用已確認設定的指定節點（含 PR），套用相同管理者、容量與節點檢查，不得改派。驗證容器仍不得取得 TPM、正式密碼或長效拉取憑證。

### FR-OPS-48 主機互斥與拉取
主機核准只涵蓋固定 GHCR 摘要、來源庫、提交與設定。只允許 Docker 拉取子程序使用主機管理的短效唯讀設定。不得轉交工作容器或輸出原始錯誤中的憑證。主機 TPM 獨占身分須由核心提供，禁止工作負載自行指定。失去實體 TPM 時不可自動改派或複製原金鑰。

FR-OPS-48 的核准路徑為 /run/caloud-pull/ID/config.json。ID 為來源庫 URL、40 碼提交、控制面 Compose 原文及完整映像參照依序用 NUL 分隔後的 SHA-256 小寫十六進位。目錄由主機管理員掌握，設定檔限 root 讀寫，使用限定該套件的 Docker credential helper 或短期唯讀憑證。到期由主機供應者更新，完成後移除。無設定時沿用既有公開映像與本機快取流程。設定存在時限定核准摘要，強制拉取並核對，失敗禁止改用快取。

FR-OPS-48 新環境首次授權時在 /var/lib/caloud-safety/ENV/head 建立 32 位元組零值。既有環境不可自動重設。L 加 32 位元組挑戰要求獨占，H 加前後兩個 32 位元組共識狀態摘要要求核對並同步落盤。狀態不一致時停止，禁止以回滾資料覆蓋主機紀錄。只防止獨立資料卷回滾，主機與資料卷共同回滾仍須外部見證。

管理者可在停妥舊環境後執行 scripts/tpm-admin.sh retire ENV COMMIT COMPOSE_SHA256。這會在主機永久標記舊環境，禁止重授權並停止代理，保留密文與安全紀錄。主機離線時必須先在主機外隔離並封鎖排程，單機退役紀錄不能代替鏈上撤銷或防止舊系統碟回滾。

FR-OPS-48 固定摘要的主機拉取設定可用 --token-stdin 經標準輸入接收套件限定的短效唯讀 RegistryToken。只可寫入主機 /run 的 root 專屬目錄。以設定檔修改時間起算，本機接受期限最多 300 秒，時間倒退、授權過期、格式不符均拒絕。此限制不會撤銷上游權杖。不得使用長效登入憑證。拒絕將憑證寫入命令引數及工作負載。更新核准設定前先驗證新內容，使用原子替換。

FR-OPS-28　臨時轉送程序從本機 node.json 讀取原控制面與權杖，禁止從命令列替換目的控制面。不執行排程、恢復、日誌、統計或資料搬移。一般主通道保留原權限。節點撤銷時同時關閉臨時通道。

### FR-OPS-49 簽署狀態與永久退役

- 每個簽署環境須在產生金鑰前安裝專用憑證。只有管理者可在見證機本機建立資料庫、註冊環境、固定創世與公鑰、確認交接及永久退役。線上介面以用戶端憑證 DER 的 SHA-256 綁定單一環境。代理只信任指定見證伺服器，禁止向容器提供憑證、管理權或可替換的見證網址。
- 預備席可封存及解封以產生公開資料，必須由管理者啟用才可核對共識及簽署。見證環境採獨立密文識別與 40 位元組主機紀錄，禁止使用 H。原有 H 只供未啟用見證的相容用途。禁止把既有金鑰與非空卷自動轉成零狀態。
- 見證服務在同一筆資料庫交易內核對序號、前後摘要、席位世代、簽署意圖與退役狀態。同一席位、期別、輪次和訊息種類只准重送相同內容。隨機揭露按區塊高度核對，與共識輪次分開。逾時後不可再核准該輪的新投票或提案。拒絕舊輪、舊期、未授權世代、回退至零及更改換席選擇。不同世代不可共用公鑰或憑證。主機序號不同時，即使摘要曾回到相同值也拒絕。
- 三席同意同一次換席後，見證以共同核准的舊期作為界線。新席及已投換席票的存活席只可在新席啟用後為後續期別簽署。缺少任一核准紀錄時，新席維持停簽。
- 簽署方必須在私鑰運算前核對 J 或 R，送出訊息前另同步本機與 W。任何一步失敗須拒簽或扣留訊息。見證先提交、主機未寫妥時維持停機，禁止自動採信遠端摘要並跳過本機狀態。主機退役不代替獨立見證的退役紀錄。
- 見證必須獨立部署，只允許各簽署主機連線。見證磁碟不得跟著簽署機還原。切勿從舊資料庫啟動第二個可寫服務。主機回線須重新檢查授權，離線期間不得快取核准。適用範圍與限制見 [ADR 0066](adr/0066-signing-witness.md)。

## 異地還原與交接（FR-ENV-06、FR-ENV-26）

- 管理員確認目的地、分權與版本控管，禁止任意轉址、內網位址或混用寫入、讀取、刪除憑證。復原鑰與平台主金鑰分離，備份內容需另行加密。專案不得指定遠端位置、映像、卷、腳本或切換環境。只允許有權限的瀏覽器工作階段。變更及失敗須記錄稽核。
- 核對執行版本、環境與卷歸屬。來源只讀且停用自動填入卷內容。隔離還原的工作容器無網路、無原卷、無 Docker socket、不得執行封存內容。只接受受限的目錄與一般檔案，拒絕路徑穿越、特殊檔案、連結、重複項目與超額內容。失敗不得寫入成功紀錄。不可搬移 TPM 狀態或重啟驗證者。
- `x-caloud.follow_slot: true` 限非入口、非建置、非 GPU、依賴切換服務的背景映像單例。不得與 GPU 豁免共用，固定服務不能仍指向移動中的 IP。檢查 depends_on、links、環境值、啟動指令及健康檢查。禁止依賴交接中的背景服務來啟動候選入口。舊節點無法安全交接時保留線上版本，禁止降級為自動停機。

單一 Runner 同時只處理一個備份或還原查核，預設保留 1 CPU 與 2,560 MiB，作業逾時或完成後由日誌交易釋放。控制面最多同時串流兩個作業。專案改版、搬移、暫停與刪除不得和該環境的擷取交錯。確認儲存位置時綁定復原鑰，識別不符時禁止寫入、覆蓋設定與清理舊備份。主金鑰和復原鑰不得經由系統服務的 Compose 插值帶入容器。

建立復原點以平台主鑰封存精確索引，還原驗證使用獨立復原鑰簽封該索引的摘要、檔案清單摘要、擷取與驗證時間、專案、環境、擁有者、節點與版本。顯示成功紀錄前必須核對回執，不能單憑資料庫狀態字串判斷。只有公開的回執摘要可交給瀏覽器。兩把保護鑰由同一控制面使用，沒有第三方公證或跨管理域隔離。

交接時必須比對固定服務本身及其引用的頂層卷、設定、機密和網路定義。命令或健康檢查提到自身名稱不構成跨服務相依。明示依賴自己或形成循環時仍須拒絕。控制面在交接前比對線上服務與候選服務的順序及固定設定，Runner 再對照槽位檔案與已發布入口的確切 IP。藍綠上線的發布前任務不得透過 Compose 的隱含相依啟動另一個服務。

主動取消、傳輸中斷或還原逾時時，Runner 必須結束該次驗證。只可依唯一作業識別、完整容器 ID、用途標籤與固定映像回收該次助手。清理不得依名稱前綴批次刪除或操作來源容器。助手設有執行期限，原卷與所有復原點始終保留。擷取前後必須確認服務運行，已定義健康探針時必須通過。

### FR-ENV-06 首次備份的信任邊界

- `CALOUD_BACKUP_ACCESS` 未設定時關閉資料擷取、讀回、清理與一般預檢。明確指定 `off` 或空值時完全禁止新增作業。限定模式由外部控制面部署設定釘選來源及目的地，不接受專案、表單或 Agent 擴大授權。限定模式只可初次設定已核准目的地，不能輪替平台既有憑證。排程不得在限定模式啟動。舊工作不得沿用不同授權。額度由 SQLite 條件原子保留，確認失敗也不再自動擷取或重驗。
- `CALOUD_BACKUP_KEY_FILE` 與直接金鑰互斥。檔案須在建置目錄之外，由控制面唯讀取得，限單一普通檔、擁有者讀取，拒絕連結、開放權限、內容不合或與主金鑰相同。部署後不在診斷、日誌、命令列或子程序暴露內容。此規則不開放專案 Compose 使用主機掛載或機密。
- [ADR 0072](adr/0072-admin-preflight.md) 只允許未設定 `CALOUD_BACKUP_ACCESS` 的平台管理員在近期登入的網站上，確認指定 production 的一筆純量測。不得以擁有者身分、API 金鑰、MCP、排程或上一筆工作代行。每筆作業都要重新授權。核對用途、請求識別、發起人、成功部署識別、版本及伺服器計算的來源指紋，量測前後重驗。既有外部授權優先，禁止網站重設或擴大範圍。
- 容量預檢使用與擷取相同的來源歸屬及隔離限制。只讀中繼資料，禁止傳回路徑或原始檔案。預檢不要求或探測 S3，失敗不降級成備份。資料仍在寫入時不可承諾業務一致性。

### FR-ENV-06 短期角色

工作負載身分和三角色設定只有控制面可讀。按 ADR 0069 核對部署信任條件，拒絕不符的目標、過期或跨用途的回應。只允許區域 HTTPS，禁止轉址、代理、私網、環境憑證回退與自動重送。委派權杖、STS 回應、授權標頭、檔案及版本內容不得納入日誌、錯誤、備份資料庫或 Agent 訊息。限定初始化前須先原子保留一次額度，未知結果不再送出。


### 活躍鏈跨卷檢查點

FR-ENV-06 的備份政策僅接受控制面綁定的專案、站台、創世與歷史區塊。固定二進位必須來自 Agent 的建置輸入，擷取與還原分別核對，拒絕降級。原卷一律唯讀，內建讀取器僅操作無網路容器內副本，不得跟隨連結或使用租戶提供的程式。

### FR-ENV-26 共用卷交接政策

依 [ADR 0071](adr/0071-single-writer.md)，`x-caloud.single_writer` 只接受布林值。僅允許一個建置的 HTTP 入口單例啟用。交接限同一節點、同一入口、明確的本機具名卷、相同服務及卷拓撲。相依背景服務依序交接。不得同時運行新舊寫入者。禁止 always 重啟、共用寫入、外部卷、卷別名、發布前任務及未受控的直連。無法辨識既有寫入者、節點能力或路由狀態時保留原版。切換憑部署識別和節點歸屬核對，排隊前不消耗 HTTP 主體，逾時或目標變更不可重播。

FR-ENV-26 寫入者正常退出碼限 0 或 143，OOM 一律拒絕。僅限 ADR 0071 所列首次交接的休眠單例能在兩次唯讀查核後接受 137。實際容器已退出、原實例仍在且無其他可寫掛載的要求不變。


FR-ENV-26 僅限 production 單一寫入者的建置入口，允許 [ADR 0071](adr/0071-single-writer.md) 定義的固定格式非正式環境前置區塊。平台變數、環境種類和命令格式均須可核對。其餘命令及其他相依檢查照常，禁止執行腳本以猜測相依性。

### FR-OPS-50 跨站簽署見證

獨立部署的兩個見證站使用不同的伺服器金鑰、憑證及主機。應用只能經原本的代理通道呼叫，使用逐環境的 mTLS 憑證。固定兩站 IP、SAN 及指紋。換證前排空舊端、記錄授權、驗前後身分及封存識別。已撤銷憑證及退役環境永久拒絕。HA 不得從離線快照、卡住的唯讀副本或單站資料授權。每次回應前驗外部最新狀態，變更須原子核對任期及前一提交，結果不明必須停簽。無法隔離舊站時禁止接管。同站服務與管理命令須共用本機互斥，取得後重新強讀最新提交，再以完整前序作外部條件寫入。逾時、競爭或結果不明時停止，禁止重送。管理權限、日誌保留及邊界依 ADR 0073。

FR-OPS-50　故障紀錄僅可列預定義的錯誤分類、讀寫種類及嘗試次數，禁止輸出原始例外、請求、憑證、授權或資料。僅外部強一致唯讀查詢在明確的暫時性服務錯誤或連線中斷、仍在處理時限內時可再讀一次。無法核對、拒絕存取、業務規則拒絕或任何寫入一律不得重試。代理不會重送請求。

FR-OPS-50　只有原機完整卷仍保有唯一後繼安全檔且最後一個 W 已提交時，才允許以獨立雙人核准的回條補齊缺失的一步。先撤銷本機執行授權並確認容器與代理均已退出，再由見證核對操作識別、授權憑證、舊新摘要及兩筆獨立覆核紀錄。代理須同時持有原發送前的待確認紀錄，且由目前寫入站以逐次挑戰核對。不得以本機檔案或管理輸入指定目標版本。原應用重啟仍核對落盤狀態。其他情況一律停簽，J、R 與多步落後需另案裁決。

### FR-OPS-51 固定節點驗證

固定 TPM 正式環境不得以略過驗證、改派節點或扣除其他租戶配置解決容量不足。排程必須在寫入時重新核對，拒絕同主機同時存在兩份固定驗證。驗證仍不得存取 TPM、正式卷或正式身分。換版只記錄舊槽與並行服務的資源數量，不複製工作內容、身分或環境變數。

FR-OPS-51 僅接受現行已驗證連線上同一節點、環境、部署與確定結果的回收回執。過期、跨節點、尚未決定路由及相反結果均不得動用預留。Runner 僅在環境狀態目錄以原子替換保存一份部署編號與結果，查詢只用驗過的環境 ID 尋址。暫態錯誤、連線結束與時間經過均不能證明資源已釋出。清理後以 Compose 專案標籤查詢所有容器（含已停止），A 槽只允許單份經設定核對的固定服務，B 槽必須清空。無標籤、未知服務與重複服務都保留額度。

FR-OPS-51 缺回執的唯讀重查只適用於已確認發布的新版本，須持有原機環境鎖、比對切換 ID、槽位、網段、入口服務、實際發布位址及兩份 Compose 的服務清單，核實非現役槽已清除。不得推定遭拒候選已回復，不重做刪除，不用時間代替容器盤點。資料不完整或互相矛盾就繼續保留配置。

### FR-ENV-06 備份專用公開驗章資料

- 明確設定 `CALOUD_BACKUP_PUBLIC_JWK_FILE` 才啟用。僅接受受保護的單一普通檔，限 RSA 3072 位元、公用指數 65537 和三個必要公開欄位。拒絕其他欄位、私鑰、對稱鑰、連結及寬鬆權限。網址取自規範化的 HTTPS `CALOUD_PUBLIC_ORIGIN`，不可由請求主機或轉送標頭決定。控制面專用掛載和相關環境變數不得傳給系統服務、建置或 Runner。
- 本機發行者模式固定 RS256、金鑰指紋、發行者、單一 `sts.amazonaws.com` 受眾及該鑰的專用主體。簽發時間不可在未來，有效期最多 600 秒。發行金鑰僅由主機端持有，與復原鑰和主鑰分開。不得用開站登入金鑰、訪客權杖或 CI 身分替代。
- 公開文件可先在不開放儲存的範圍部署。啟用儲存時須核對三組角色及來源。拒絕跨帳戶或不同路徑的 STS 提供者。原網址、TLS、路由與有權部署該控制面的人員都在 IAM 信任邊界內。停用或回收網域前，先撤銷 AWS 信任並處理未到期工作階段。

### FR-ENV-06 活躍鏈擴容

依 [ADR 0074](adr/0074-borg-backup-capacity.md) 僅受保護的控制面檔案可擴大指定計畫。記憶體額度與可用資源須同時符合，原工作、平台工作者、封存和驗證容器均核對上限。拒絕未授權提額和還原降級。預檢不配置大容量暫存區。
