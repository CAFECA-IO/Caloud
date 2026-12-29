# ADR 0063：AWS EIP 與既有 ENI 私址

- 狀態：Accepted
- 日期：2026-12-29
- 需求：FR-OPS-46，補充 ADR 0042

EC2 收到的是已經過 AWS 位址轉換的封包。沿用 ip_addresses.bind_address 選擇此模式，每個區域設定獨立的節點群組，部署固定在 EIP 所在主機。管理者先核對 EC2 關聯與安全群組，再登記專屬 EIP、私址並分配 production 環境。映射不搬動 EIP，換機須先撤銷及核對新關聯。

含私址時使用 mapped_ips 全量訊息，先升級 Runner 再分配。只從預設介面接受 UDP 4720，核對 DNAT 原目的與服務位址。回應走 conntrack 及 AWS NAT。保留 Docker 正常出站。規則的持久化與自動釋放獨立於位址所有權。ready 表示規則套用，不證明外部可達。

四個驗證席逐對測 QUIC，東京與首爾另設獨立無簽署權閘道，透過 Edge 分別驗證就緒與切換，不另開主機埠。禁止在共用 ENI 上以整址丟棄規則阻斷管理通道。傳統直連與 Edge 的 NAT 行為不變。

## 唯讀閘道選擇

為 gw-a 和 gw-b 建立兩個獨立專案，指定不同 Runner，各自使用 `x-caloud-tpm: required`、`x-caloud-http: ready` 及獨立 HTTPS 主機名稱。不要把 8080 綁定至主機。驗證席改用 `x-caloud-http: private`。以已獨立核對的 pin 檔執行下列指令，兩個參數順序為 gw-a、gw-b。

```sh
python3 scripts/select_gateway.py --pin "$PIN" "$GW_A" "$GW_B"
```

僅選取新的唯讀請求入口，不改 DNS、不轉送權杖或重播交易。以系統信任庫驗證兩個獨立 HTTPS 來源，不跟隨重新導向。檢查 /ready 的角色、鏈別、創世雜湊、時間及高度，再經 /rpc 的 eth_getBlockByNumber 核對共同高度。偏好較高者，同高度優先 gw-a。失聯或未就緒可降級至一個閘道，回報警告。鏈別、角色、共同區塊或狀態根衝突時不輸出網址，結束碼為 1。單一可用時仍須外部觀測者獨立核對。

## 2026-12-29 隔離驗證

以正式四台 Runner 的現有 EIP 與安全群組測試，未變更 AWS 入站。將 Rust 產出的規則套用在臨時獨立鏈，使用 aioquic 1.2.0 與拋棄式憑證。四區雙向 12 條路徑均完成 QUIC 握手及隨機資料回讀，僅測傳輸，未驗證憑證信任。兩個私有 HTTP 測試端點的 /ready 可讀，/submit 不提供寫入。輪流停止東京、首爾，另一端可讀，恢復後再次通過 12 條路徑。已回收臨時資源。控制面到 agent 的映射另以 WebSocket 和替身系統指令驗證。正式部署後仍需透過新版控制面驗收實際 Borg 的兩個 HTTPS 閘道與發行鎖。本次未啟動 Borg 主網。

## FR-OPS-47 持續選路

在選路指令加上 `--watch 5`，每輪輸出 JSON 行。呼叫端只將新唯讀請求送往 target，收到 null 或監看中斷時停止送出。單次程序保留最近選出的確定高度與狀態，候選落後時暫不選取，歷史分歧時撤回。重啟須重新核對外部觀測者。此工具不修改 DNS。
