# ADR 0037：固定 IP 池與分配

- 狀態：Accepted
- 日期：2026-12-08
- 相關需求：FR-OPS-16～19
- 相關：[ADR 0009](0009-system-apps.md)、[ADR 0011](0011-runner-websocket.md)、[ADR 0015](0015-runner-sandbox.md)、[ADR 0016](0016-edge-tls.md)、[ADR 0038](0038-user-domains.md)、[ADR 0039](0039-auto-failover.md)

## 背景

平臺目前只有一個對外 IP：Edge 主機的 `:80`／`:443`。所有網域共用這個 IP，以 Host 或 SNI 分流；資料模型裡沒有「IP」這種資源。

實際上系統可用的固定 IP 不只一個：

- Edge 主機可以向供應商加掛多個公網 IP（一張網卡可綁多個位址）；
- 兩台 Runner 所在的辦公室網段有 211.22.118.145～150 共 6 個固定 IP，目前只用到 3 個。

需要專屬 IP 的情境：

- 系統服務（livekit、TURN、relay）需要自己的 IP 與 port，不想和平臺的 `:443` 共用；
- 根網域只能用 A／AAAA 記錄，用戶或維運者希望指到不會變動、不與他人共用的 IP；
- 對方以 IP 白名單管制，或協定沒有 SNI（資料庫、SSH、自訂 TCP）。

限制：IP 不能用軟體搬到另一個網路。一個 IP 只能出現在「路由得到它的主機」上，所以每個 IP 都有固定的**所在位置**。

## 決策

### 1. IP 是後台資源，記錄所在位置

新增 `ip_addresses`（IP 池）與 `ip_assignments`（分配）。Admin 以上在後台「固定 IP」頁管理（FR-OPS-16）。

| 欄位 | 說明 |
| --- | --- |
| `address` | 對外位址（IPv4 或 IPv6），主鍵 |
| `location` | `edge`，或某個**網段群組**的名稱（例：`office-hinet`） |
| `bind_address` | 主機上實際綁定的位址；雲端一對一 NAT 時與 `address` 不同，否則留空 |
| `usage` | `shared`（共用）或 `dedicated`（專屬） |
| `status` | `ready`／`unreachable`（最近一次檢查的結果） |
| `note` | 備註 |

- 網段群組是節點的屬性（`nodes.segment`，由 Admin 設定）。同一群組的節點在同一個 L2 網段，群組內的 IP 可以掛在任一台上。
- 登記時實際檢查：`edge` 位置由 Edge 試著監聽該位址；網段群組由該群組任一在線節點的 agent 檢查位址屬於本機網段且未被占用。檢查不過不能登記。
- 共用 IP 至少要有一個。介面提示用戶設定 A／AAAA 記錄時，位址由 IP 池取得，不再由 `CALOUD_PUBLIC_ORIGIN` 的解析結果推測。

### 2. 分配對象與規則（FR-OPS-17）

專屬 IP 可分配給三種對象之一：

| 對象 | 效果 |
| --- | --- |
| 系統服務（App） | 該 App 對外的 port 只綁在這個 IP |
| 專案的 production 環境 | 環境的平臺子網域與自訂網域都改指這個 IP |
| 單一網域（Admin 網域或用戶托管網域） | 只有這個網域指到這個 IP |

- 一個 IP 同時只屬於一個對象；一個對象可以有多個 IP（例如 IPv4 與 IPv6 各一）。
- 改派、收回在 5 秒內生效，不重新啟動 Caloud，寫稽核（`ip_assign`、`ip_release`）。
- 網域池設有 Cloudflare 權杖時，Caloud 為取得專屬 IP 的平臺子網域建立單獨的 A／AAAA 記錄（覆蓋 wildcard），收回時刪除。自訂網域的 DNS 由用戶自己修改，介面提示新的位址。
- 分配只限 Admin 以上。用戶看得到自己的專案被分配了哪個 IP，但不能自行取得；自助申請等方案與計量（M8）上線後再評估。

### 3. 兩種送達方式

| | Edge 轉發（`location = edge`） | Runner 直連（`location = <網段群組>`） |
| --- | --- | --- |
| IP 掛在 | Edge 主機 | 環境所在的 Runner 節點 |
| 路徑 | 訪客 → Edge → 通道 → 環境 | 訪客 → Runner（DNAT）→ 環境 |
| 協定 | HTTP、HTTPS、TLS 直通、指定 port 的 TCP | TCP 與 UDP |
| 環境可排在 | 任何節點（含 NAT 後的自有設備） | 只能排在該網段群組的節點 |
| 節點離線搬移 | IP 不動，路由改指新節點 | IP 跟著環境搬到同群組的另一台 |
| 出站來源 IP | Runner 自己的 IP | 可設為這個專屬 IP |
| 里程碑 | 先做（M7-43、M7-44） | 後做（M7-45） |

**Edge 轉發（FR-OPS-18）**

- Caloud 本體改用 `network_mode: host`，`caloud-proxy` 依 IP 池在各位址上監聽，增減 IP 不需要改 compose 檔或重新啟動。
- 專屬 IP 的 `:80`／`:443` 只服務分配對象的網域，其他 Host 回 404；沒有 SNI 的 TLS 連線交給分配對象。
- 另可為專屬 IP 設定 TCP port 轉發表：`對外 port → 服務:port`。Edge 每條連線開一條通道 stream，原封轉送；可選擇在開頭送出 PROXY protocol v2，讓服務取得訪客 IP。
- 不可轉發的 port：25，以及 Caloud 本體使用的 port。UDP 不經通道轉發（通道是 TCP 上的 yamux，延遲與丟包行為不適合 UDP）。

**Runner 直連（FR-OPS-19）**

- agent 把位址加到節點網卡並送出 gratuitous ARP，以 DNAT 把指定的 TCP／UDP port 轉給環境的固定 IP；`CALOUD-ENV-*` 防火牆 chain 只放行轉發表列出的 port。
- 環境的出站流量可以 SNAT 成這個 IP。
- TLS 由服務自己處理（等同直通）；要用平臺憑證的 HTTP 服務應使用 Edge 轉發。
- **自我釋放**：agent 與控制面失聯超過自動搬移的門檻（ADR 0039）時，自行移除這個位址，避免環境搬到另一台之後兩台同時回應同一個 IP。

### 4. 系統服務使用專屬 IP

特權 App 的主機 port（ADR 0009）目前綁在 `0.0.0.0`。分配專屬 IP 後，override 把 port 改綁到該 IP（`<IP>:<port>:<port>`），host 網路的服務則注入 `CALOUD_BIND_IP` 讓服務自行綁定。App 跑在控制面主機上，所以只能用 `edge` 位置的 IP。

### 5. 實作細節補充（2026-12-08，M7-43 第二階段）

**系統服務的主機 port（§4）**

- 綁定的位址是 `bind_address`（一對一 NAT 時），沒有則是 `address`。一個 App 有多個專屬 IP 時，每個對外 port 在每個 IP 上各綁一次。
- 只改寫沒有指定主機位址的 port（`7842:7842/udp` → `203.0.113.9:7842:7842/udp`）；compose 檔已經寫明位址的（`127.0.0.1:9000:9000`）不動。
- host 網路的 service 無法由 Docker 限制位址，所以每個 service 都會取得環境變數 `CALOUD_BIND_IP`（優先 IPv4 的第一個位址）與 `CALOUD_BIND_IPS`（全部，以逗號分隔），由服務自行綁定。
- **在下一次部署時生效**。改綁 port 要重建容器，會中斷服務，所以分配或收回時不自動重新部署；後台標示「重新部署後生效」，由維運者決定時間。`apps.bind_ips` 記錄最近一次成功部署實際套用的位址，用來判斷是否還沒生效。
- 網域規則（專屬 IP 上只服務這個 App 的網域）不需要重新部署，分配後立即生效。

**Cloudflare A／AAAA 記錄（§2）**

- 只處理「分配給 production 環境」而且環境的平臺子網域屬於設有 Cloudflare 權杖的網域池。記錄為 `<子網域>.<池>`、不經 Cloudflare 代理、TTL 300 秒，覆蓋 wildcard。
- **IP 檢查通過（`ready`）才建立記錄**。把網域指到還連不到的 IP 會讓網站中斷；還沒通過時狀態為「等待檢查」，按「檢查」通過後自動補建。
- 收回或改派時先刪除記錄，刪除失敗就不收回並回報原因：記錄留著而 IP 已不服務這個網域，網站會變成 404。記錄已經不存在（例如已手動刪除）視為成功。
- 建立失敗不影響分配本身：狀態記為失敗並顯示原因，按「檢查」會再試一次。
- 以「名稱＋類型＋內容」找記錄，不另外保存記錄 ID；同名但內容不同的記錄（維運者自己加的）不動。
- 狀態存在 `ip_assignments.dns_status`：`none`（不需要）｜`pending`（等待檢查）｜`ok`｜`error`，原因在 `dns_error`。

**沒有 SNI 的 TLS（§3）**

- 連到專屬 IP 的 TLS 連線沒有 SNI 時，當作連到分配對象的**主要網域**：環境是平臺子網域，單一網域是該網域，系統服務是最早綁定的網域。
- 主要網域設為 TLS 直通時整條連線轉給服務；否則用主要網域的憑證終結 TLS。用戶端看到的憑證是主要網域的憑證，以 IP 驗證憑證的用戶端仍會失敗，這是預期行為。
- 終結 TLS 之後仍依 HTTP 的 Host 標頭路由與篩選；Host 不是分配對象的網域（例如直接填 IP）時回 404。這項功能主要給直通的非 HTTP 協定使用。
- 共用 IP 上沒有 SNI 的連線維持關閉。

## 考慮過的方案

| 方案 | 優點 | 缺點 |
| --- | --- | --- |
| **IP 池＋兩種送達方式（採用）** | Edge 轉發重用現有通道，NAT 後的節點也能有專屬入站 IP；直連補上 UDP 與出站 | 兩套路徑要維護；直連受網段限制 |
| 只做 Edge 轉發 | 最簡單 | 沒有 UDP、出站 IP 不固定；辦公室網段的 IP 用不到 |
| WireGuard overlay，Edge 一對一 NAT 到任意節點 | 任何節點都有完整的專屬 IP | ADR 0011 已因安裝門檻否決；所有流量繞經 Edge |
| IPv6 前綴，每個環境一個位址 | 數量不受限 | 訪客端仍多為 IPv4；Runner 網段目前沒有 IPv6 |
| 自帶 IP（BGP） | 完全自主 | 需要 ASN 與 /24，目前規模不划算 |

## 影響

- docs/01：FR-OPS-16～19；§1.2 範圍加入「專屬 IP 的 TCP port 轉發」。
- docs/02：資料模型新增 `ip_addresses`、`ip_assignments`、`nodes.segment`；部署拓樸改為 host 網路。
- docs/06：`/api/admin/ips*`；Agent 協定新增 IP 檢查、綁定、釋放訊息。
- docs/07：威脅模型補充（專屬 IP 的信譽與濫用、port 轉發白名單、直連模式的防火牆規則）。
- 部署：Edge 改 host 網路是一次有停機的變更（約數十秒），要另排時間；`caloud-edge` 網路上的 App 改由主機路由連線。
- 已確認的範圍（2026-12-08）：
  1. Edge：先只登記現有的 1 個 IP 作為共用 IP；需要專屬 IP 時再向供應商加掛。`bind_address` 讓一對一 NAT 與直接綁定都能表示。M7-43 開工前要確認供應商，以及主機網卡上是公網 IP 還是私有 IP。
  2. 辦公室網段：先交給 Caloud 1 個 IP（預定 211.22.118.147）作為 Runner 直連的試點，其餘保留。
  3. 用戶自助取得專屬 IP 不列入，維持只有 Admin 能分配；M8 方案上線、IP 池有實際用量後再評估是否列為加購。
