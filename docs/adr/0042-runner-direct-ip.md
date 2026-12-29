# ADR 0042：Runner 直連的專屬 IP（實作）

- 狀態：Accepted
- 日期：2026-12-09
- 相關需求：FR-OPS-19
- 相關：[ADR 0037](0037-ip-pool.md)（實作其「Runner 直連」）、[ADR 0039](0039-auto-failover.md)、[ADR 0041](0041-ip-port-forwards.md)、[ADR 0015](0015-runner-sandbox.md)

## 背景

ADR 0037 決定專屬 IP 有兩種送達方式。Edge 轉發（M7-43、M7-44）已完成；這份 ADR 記錄 Runner 直連的做法：IP 掛在環境所在的 Runner 節點上，流量不經 Edge，可以用 UDP，環境的出站流量也可以用這個 IP。

Runner 節點在辦公室網段，同一個網段有多個固定 IP，可以掛在任一台節點上。agent 以 root 執行，已經在管理 `CALOUD-ENV-*` 防火牆 chain。

## 決策

### 1. 網段群組

- `nodes.segment`：節點所屬的網段群組名稱（1–32 字元的小寫英數與 `-`），由 Admin 在「Runner 節點」頁設定。同一群組的節點必須在同一個 L2 網段。
- 登記 IP 時 `location` 可以是 `edge` 或一個已有節點的群組名稱。直連 IP 只支援 IPv4，不使用 `bind_address`。
- 節點所在的群組有 IP 分配給它上面的環境時，不能改群組。

### 2. 分配

- 直連 IP 只能分配給**專案的 production 環境**，而且分配當下環境必須在該群組的節點上。系統服務跑在控制面主機，只能用 Edge 的 IP；單一網域是 HTTP 的概念，直連不處理 HTTP。
- 分配時可以開啟「出站也用這個 IP」（`ip_assignments.egress`）。
- 平臺子網域與自訂網域的 DNS **不會**因為直連 IP 而改變，HTTP／HTTPS 仍經 Edge（要平臺憑證的服務應使用 Edge）。直連 IP 上要開哪些 port，全部由轉發表決定。

### 3. 轉發表

沿用 `ip_forwards`（ADR 0041），加上 `protocol`（`tcp`／`udp`）：

| | Edge 的 IP | 直連的 IP |
| --- | --- | --- |
| 協定 | 只有 TCP | TCP、UDP |
| 不可轉發 | 25、80、443、Caloud 本體的 port | 25 |
| PROXY protocol | 可選 | 不適用（DNAT 保留訪客 IP，服務直接看得到） |
| 監聽狀態 | 轉接容器回報 | 看 IP 本身的狀態（節點回報） |

### 4. agent 以宣告式清單同步

控制面送 `ips` 訊息給節點：這個節點**應該有**的完整清單（位址、環境網段、是否出站、每筆轉發的協定、port 與目標）。agent 把主機狀態調整成與清單一致，重複套用結果相同。

- 送出時機：agent 連線後、分配或轉發表變更後、路由重新載入時（環境部署完成、藍綠切換、搬移後服務 IP 會變）。只送給有設定群組的節點；舊版 agent 會忽略不認得的訊息。
- agent 做的事：
  1. 位址：`ip addr add <IP>/32 dev <對外介面>`，並送 gratuitous ARP（有 `arping` 時）。對外介面是預設路由的介面。
  2. 入站：nat 表 `CALOUD-IP-DNAT`（掛在 PREROUTING）把 `<IP>:<port>` 轉到環境中服務的固定 IP；filter 表 `CALOUD-IP-FWD`（掛在 DOCKER-USER）只放行這些經過 DNAT、而且不是從環境介面進來的連線。
  3. 其他 port：filter 表 `CALOUD-IP-IN`（掛在 INPUT）丟棄所有送到這個 IP、沒有被轉發的封包（ICMP echo 除外）。主機自己的服務（sshd 等）不會出現在專屬 IP 上。
  4. 出站：nat 表 `CALOUD-IP-SNAT`（掛在 POSTROUTING 最前面）把環境網段往外的流量改成這個 IP。
- **不接管主機原有的位址**：位址已經在網卡上、又不是 agent 自己加的，就拒絕並回報錯誤。agent 把自己加過的位址記在狀態檔，只移除自己加的。
- agent 回報每個位址的結果（`ip_status`），後台顯示「可用」或錯誤原因。

### 5. 失聯自我釋放

agent 與控制面失聯超過 `release_after_secs`（控制面隨清單送出，等於自動搬移的門檻）時，移除自己加的位址與全部 `CALOUD-IP-*` 規則。自動搬移在「離線判定 60 秒＋門檻」之後才開始，這段時間差不能證明舊節點已釋放位址。刪除指令失敗時須確認位址已不存在，否則保留紀錄供下次重試。重新連線後依控制面的清單重建。

agent 重新啟動後，在收到清單之前維持現狀；一直連不上則同樣在逾時後釋放。

### 6. 調度

有直連 IP 的環境搬移時（手動搬移、排空、自動搬移）只選同群組的節點；群組內沒有可用節點時等待，處理方式與容量不足相同。IP 跟著環境：搬移完成後控制面把清單送給新節點。

## 考慮過的方案

| 方案 | 優點 | 缺點 |
| --- | --- | --- |
| **宣告式清單＋agent 自行對齊（採用）** | 斷線、重啟、主機重開機後都能收斂；控制面不必追蹤每一步是否成功 | 每次變更都整組重建規則（規則數量很少，可接受） |
| 逐一下指令（加位址、加規則、刪規則） | 訊息小 | 任何一步漏掉就長期不一致，要另外做對帳 |
| keepalived／VRRP 管理浮動 IP | 成熟、切換快 | 每台節點多一個常駐程式與設定；IP 該在哪一台其實由調度決定，兩套決策會打架 |
| macvlan／ipvlan 把 IP 直接給容器 | 不需要 NAT | 與 gVisor 沙箱及現有的環境網段、防火牆 chain 不相容 |

## 影響與風險

- 這是第一個由 agent 修改主機網卡位址與 nat 表的功能。規則只放在 `CALOUD-IP-*` chain，不動 Docker 與既有 `CALOUD-ENV-*` 的規則；移除功能時清空這四條 chain 即可。
- 節點需要 `ip`、`iptables`；`arping` 有的話會用。
- 開發環境沒有真實的節點網卡可測，測試以替身指令驗證 agent 下的指令。**正式使用前要在一台節點上以一個 IP 實測**（預定 211.22.118.147）：入站 TCP／UDP、出站 IP、移除後主機狀態復原、失聯後自我釋放。
- docs/01：FR-OPS-19 不變。docs/02：`nodes.segment`、`ip_assignments.egress`、`ip_forwards.protocol`、`ip_addresses.error`。docs/06：節點群組 API、`ips`／`ip_status` 訊息。docs/07：威脅模型。
