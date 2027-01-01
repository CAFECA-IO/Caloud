# 簽署見證操作手冊（FR-OPS-49、FR-OPS-50）

新建跨站部署使用下節的 HA 流程。本文原有的單機步驟只供單機安裝，兩種方式不能相互替代。

見證機須獨立於驗證席、Runner、資料卷及其備份。使用一份本機持久資料庫。務必隔離管理權限與憑證，只有管理者能在見證機本機執行管理命令。見證機不載入任何 Borg 私鑰。不要將資料庫放入可和簽署主機一起還原的映像、容器或共享檔案系統。

## 單機準備

1. 在獨立的 Linux 主機準備 Python 3.10 以上、SQLite 與具 TLS 1.3 的 OpenSSL。建立不可登入的系統使用者 `caloud-witness`，在 `/usr/local/lib/caloud` 安裝管理者擁有的 `scripts/signing_witness.py` 與 `scripts/witness_protocol.py`。將 `deploy/caloud-signing-witness.service` 安裝至 `/etc/systemd/system`。只允許指定簽署機的來源 IP 存取見證埠。
2. 見證機的 `/etc/caloud-witness` 只允許管理者寫入，服務使用者唯讀。指定 `listen.env`，分兩行寫入 `ADDRESS=內部綁定位址` 與 `PORT=8443`。放入 `server.key`、`server.pem` 與 `clients.pem`。本版代理固定一張專用自簽伺服器憑證，須有 `serverAuth` 用途，SAN 列出代理實際連線的每個 IPv4 位址。`clients.pem` 放入用戶端專用信任根或逐一審核的自簽用戶端公開憑證。保護 TLS 私鑰，僅允許執行身分讀取。
3. 在每台簽署機的管理者專屬目錄產生一組獨立的 TLS 私鑰和用戶端憑證。只交換公開憑證，分別核對 SHA-256 指紋。代理設定目錄含 `address`（見證 IPv4:埠）、`server.pem`（固定見證端憑證）、`client.pem` 及 `client.key`。網路端不可更新這四個檔案。
4. 在見證機建立僅服務使用者可讀寫的 `/var/lib/caloud-witness`。下列 `init` 只在首次建置時執行一次。以管理者核對的環境代號、鏈號、席號及憑證逐席執行 `enroll`，四席都登記後再啟用服務。命令中的變數由管理者事先設定。既有資料庫或遺失資料一律禁止重新初始化。

```sh
witness_admin() {
  sudo -u caloud-witness /usr/bin/python3 -B /usr/local/lib/caloud/signing_witness.py \
    --db /var/lib/caloud-witness/witness.db "$@"
}
witness_admin init
witness_admin enroll "$ENV_ID" "$CLIENT_CERT" "$CHAIN_ID" "$SEAT" 0
systemctl daemon-reload
systemctl enable --now caloud-signing-witness
```

### 隔離演練的憑證範例

在各自的機器與新的空目錄執行。下例有效期一天，只供短期演練。每一席的 `ENV_ID` 應使用不同的 6 至 32 字元小寫英數代號。`WITNESS_IP` 是該席實際連線位址。`SERVER_SAN` 例如 `IP:192.0.2.10,IP:10.0.0.10`。開始前核對變數，禁止覆寫現役憑證。

見證機執行下列步驟。

```sh
umask 077
test ! -e server.key && test ! -e server.pem && \
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
  -days 1 -keyout server.key -out server.pem -subj /CN=caloud-witness \
  -addext "subjectAltName=$SERVER_SAN" -addext extendedKeyUsage=serverAuth \
  -addext basicConstraints=critical,CA:FALSE
openssl x509 -in server.pem -noout -fingerprint -sha256
```

簽署機逐台執行下列步驟。

```sh
umask 077
test ! -e client.key && test ! -e client.pem && test ! -e address && \
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
  -days 1 -keyout client.key -out client.pem -subj "/CN=$ENV_ID" \
  -addext extendedKeyUsage=clientAuth -addext basicConstraints=critical,CA:FALSE && \
printf '%s:8443\n' "$WITNESS_IP" >address
openssl x509 -in client.pem -noout -fingerprint -sha256
```

把每一席的公開憑證分別交給見證管理者，核對指紋後建立 `clients.pem`。登記各席時的 `CLIENT_CERT` 指向該席單獨的公開憑證。把見證機的 `server.pem` 放回每一台代理設定目錄，逐一比對指紋。兩端的 `.key` 均不可離開原機。

## 啟用與檢查

先安裝主機代理。對**全新**簽署環境先執行 `witness`，再核准提交與 Compose 原文摘要。舊版或既有金鑰不得原地重設。只有登記見證的服務單元開放 IPv4，工作容器仍只掛載原本的通訊端。

```sh
sudo scripts/tpm-admin.sh install
sudo scripts/tpm-admin.sh witness "$ENV_ID" "$ABSOLUTE_CONFIG_DIR"
sudo scripts/tpm-admin.sh grant "$ENV_ID" "$COMMIT" "$COMPOSE_SHA256"
```

在簽署機的專用沙箱內封存密碼並產生金鑰。核對公開創世、席號與 BLS 公鑰後，在見證機執行 `witness_admin activate "$ENV_ID" "$GENESIS_HASH" "$BLS_PUBLIC_KEY"`，保存輸出的身分摘要。每次啟動前核對 `witness_admin status "$ENV_ID"` 的 `scope`、`version`、`digest` 和 `retired`。首次啟用的序號與摘要為零。首次簽署後不可把卷或主機紀錄當成新環境。正常重啟保留完整原卷、主機紀錄與同一憑證。不得把憑證複製給其他機器。

在已停止的簽署機上以管理者身分讀取下列兩個公開值，與見證的 `version` 和 `digest` 逐一比對。也要核對 Borg 角色、世代及身分。主機與見證一致後，Borg 仍須以共識狀態檔的原始位元組重新計算 Keccak-256 並通過 W。不要用 SHA-256 或重新格式化的 JSON 代替。

```sh
sudo python3 - "$ENV_ID" <<'PY'
# Info: (20261231 - Luphia) FR-OPS-49 僅讀取已停機的簽署環境。
from pathlib import Path
import re, struct, sys
if not re.fullmatch("[a-z0-9]{6,32}", sys.argv[1]):
    raise SystemExit("invalid environment")
head = (Path("/var/lib/caloud-safety") / sys.argv[1] / "head").read_bytes()
version, digest = struct.unpack(">Q32s", head)
print(version, digest.hex())
PY
```

## 永久遺失與換席

先隔離遺失的原席，撤去網路與排程。由見證機以原始環境代號及先前保存的身分摘要執行 `witness_admin retire "$ENV_ID" "$SCOPE"`。保存輸出的退役證據。相同參數重試只讀回原證據。該筆紀錄一律保留，舊機上線也不得重新授權。原機可達時另執行主機退役。若先前已發出授權，須停止先前的工作程序並核對委員會交接邊界。

在不同 TPM 和新環境建立獨立用戶端憑證。若使用專用信任根，核對新憑證鏈和指紋。若須更新見證機的信任清單，先協調停簽並確認沒有進行中的請求，更新後才重啟服務。重新連線時再次核對各席紀錄。不在執行中的共識回合直接重啟見證。

使用同一席號、世代 1 登記，產生新公鑰。原委員會其餘三席獨立驗證期末證據及退役證據，透過 Borg 的 `bootstrap approve-rotation` 保留並簽署同一提案。核對三席的 `status` 中 `proposal` 相同，再驗證完整交接憑證。使用新環境執行下列命令。提案摘要與憑證檔案的 SHA-256 分開核對。

```sh
witness_admin activate "$NEW_ENV" "$GENESIS_HASH" "$NEW_BLS_PUBLIC_KEY" --proposal "$PROPOSAL_DIGEST"
```

### 核對新席恢復投票

停妥新席時，在見證機記錄下列唯讀查詢結果。重啟新席並等候新一輪後再查一次。只計算不同期別和輪次的投票意圖，重送、提案、逾時和一般狀態寫入都不增加這個數字。見證記錄的是簽署前的授權。另須核對新席與其他節點的共同區塊及狀態根持續前進，舊席回線遭拒，且舊席的退役證據、序號與意圖總數不變。RPC 可用本身不足以證明新席已恢復投票。

```sh
sudo -u caloud-witness /usr/bin/python3 -B - "$NEW_ENV" <<'PY'
# Info: (20261231 - Luphia) FR-OPS-49 排除同一訊息的重送。
import sqlite3, sys
db = sqlite3.connect("file:/var/lib/caloud-witness/witness.db?mode=ro", uri=True)
row = db.execute("""
    SELECT s.seat, s.generation, count(i.round)
    FROM seats s LEFT JOIN intents i ON i.env=s.env AND i.kind=?
    WHERE s.env=? AND s.generation=1 AND s.scope IS NOT NULL AND s.retired IS NULL
    GROUP BY s.env
""", (b"V", sys.argv[1])).fetchone()
if row is None:
    raise SystemExit("replacement is not active")
print(*row)
PY
```

目前支援首次換席。上線前應另行規劃憑證更新、容量、可用性與見證自身災難復原。若見證資料庫、主機或卷任一狀態不符，立即停止簽署並封存三方紀錄。禁止複製遠端序號修補本機、回復舊資料庫上線或停用見證繼續簽署。無法證明最新狀態時，依鏈治理程序處理。見 [ADR 0066](adr/0066-signing-witness.md) 與[通訊規格](06-api-spec.md)。

## 跨站部署與接管（FR-OPS-50）

適用於全新且獨立的部署。見 [ADR 0073](adr/0073-witness-ha.md)。既有簽署紀錄不可由建立空表、匯入舊快照或更改部署代號取代。切勿讓兩種單元同時監聽。使用下文的 `witness_ha` 取代單機管理命令並沿用原有的登記、封存、啟用及退役順序。

1. 準備兩個獨立主機和管理域。各自在原機建立伺服器憑證，交換公開資料並依照前文固定來源、IP 及憑證。兩端的 `clients.pem` 包含所有授權用戶端公開憑證，只有見證登記且未撤銷的指紋可以操作。私鑰永不跨機。在代理端額外準備 `standby-address` 及 `standby.pem`。首次 `tpm-admin.sh witness` 自動保存原始公開憑證 `binding.pem`。禁止修改該檔。
2. 建立專用 DynamoDB 全域表，字串 `pk` 為分割區鍵、字串 `sk` 為排序鍵，東京、首爾、大阪各一份完整複本。啟用 MRSC 強一致、加密、刪除保護與異地備份。不得使用 TTL 或其他清理操作。等待三區全部 ACTIVE。以管理身分獨立查核各區 TableId、TableArn、區域與複寫狀態。見證主機使用短效機器身分，僅能對當區該表 DescribeTable、GetItem、Query 及 PutItem。以 `dynamodb:LeadingKeys` 限制資料存取至該部署識別。禁止工作負載、Runner 及備份帳戶取得此權限。應另行稽核表管理與寫入權限。
3. 在兩機安裝受審核的 `signing_witness.py`、`witness_store.py`、`witness_protocol.py`、`witness_ha.py` 至 `/usr/local/lib/caloud`。使用 Python 3.12 以上與支援 MRSC 的 boto3，在 `/opt/caloud-witness` 安裝隔離虛擬環境。參考測試版本 boto3 1.45.11。安裝 `deploy/caloud-signing-witness-ha.service`。暫存區使用加密磁碟，預留完整事件及一次性投影容量。
4. 在 `/etc/caloud-witness/storage.json` 設置下列結構。站點順序固定，先主後備。主機間只有 `region` 不同。各 `sites` 值為公開憑證 DER 的 SHA-256 小寫十六進位字串。部署識別為新產生的 32 碼小寫十六進位字串。占位符不可直接部署。

```json
{
  "region": "ap-northeast-1",
  "account": "<AWS account ID>",
  "table": "<dedicated MRSC table>",
  "deployment": "<deployment ID>",
  "table_ids": {
    "ap-northeast-1": "<Tokyo TableId>",
    "ap-northeast-2": "<Seoul TableId>",
    "ap-northeast-3": "<Osaka TableId>"
  },
  "sites": ["<Tokyo certificate SHA-256>", "<Seoul certificate SHA-256>"]
}
```

```sh
witness_ha() {
  sudo -u caloud-witness /opt/caloud-witness/bin/python3 -B /usr/local/lib/caloud/witness_ha.py \
    --config /etc/caloud-witness "$@"
}
```

僅首站執行一次 `witness_ha init`，確認結果後逐席 `enroll`。啟用兩端服務並核實兩端 `tip` 與每席 `status` 相同。在封存後、啟動簽署前逐席 `activate`。背景追讀不授權。代理必須逐次取得權威確認。服務初次啟動和本機管理命令均完整重驗事件，容量驗收應包含長期事件量下的冷啟動、讀寫費及查核時間。

### 單站故障

1. 凍結換版和新啟動，停止所有簽署工作負載並核實已停。不確定有無提交時保全雙端紀錄。確認原站隔離且不能再寫入，保存隔離事件的原始證據。無法證明隔離、最新狀態或多數時持續停簽。
2. 在備站執行 `witness_ha tip` 與每席 `witness_ha status "$ENV_ID"`。核對原站最後成功紀錄、任期、世代、退役資料、回條及本機狀態。從核對紀錄讀取 `hash`。備站執行 `witness_ha promote "$EXPECTED_HASH" "$FENCE_EVIDENCE_SHA256"`。必須比對任期恰好加一且寫入者切換。若前序已變，停止並重新調查。
3. 保留原站隔離直到確認舊任期無法取得授權。重啟代理，逐席確認代理可重新解封、有效 QUIC 同儕、已確定區塊與狀態根。舊站復線只能先當備站。再次切換須重新隔離、核對並明示接管，重新啟動曾使用較早任期的服務。記錄故障、唯一站點恢復和再次確認兩塊的時間。

### 隔離驗證

撤銷雲端權限後，應確認原服務已經停止且無法自行重啟，再以原站執行身分驗證寫入確實遭拒，並由兩站核對相同的末端紀錄。單獨查閱 IAM 設定或在另一個程序測得拒絕，不能證明原程序已經失去存取權。隔離失敗就保持停簽。不得用固定等待秒數代替隔離證據。

僅在隔離演練中模擬兩站失去外部儲存。針對測試見證服務本身中斷連線，確認兩端阻擋計數都在增加。分兩輪驗證全部四席無法取得授權，復線後核對事件序號、摘要、授權意圖與各席檢查點均未改變。測試結束必須撤銷臨時規則並逐項檢查。不要中斷主機管理連線或其他服務。

### 拒絕與暫時性錯誤

遇到拒絕請依時間比對代理、站點與儲存紀錄。分類 `policy` 表示身分、請求或狀態檢查失敗，`store` 表示儲存服務無法核對或條件寫入失敗，`local` 表示本機投影、檔案或連線失敗。紀錄只包含固定錯誤分類。強一致查詢遇瞬間服務失敗時，可在同站 250 ms 內開始第二次讀取。此機制不適用存取拒絕、寫入或已送出的代理請求。發生待確認狀態必須依下節處理。

### 換證與中斷對帳

同站服務和本機管理指令必須使用同一份管理者保護的本機普通檔案 `storage.json`。不要使用符號連結、不同的副本或網路檔案系統。服務運行時不得替換它。若管理操作遇到鎖逾時或條件寫入遭拒，保持目標席停用。核對兩站的已提交鏈、憑證與回條，未提交分支不可用來判斷授權。結果有疑義時先排空並對帳，不自動重新提交。

在同一主機新建另一組用戶端金鑰，兩站先加入新公開憑證並重新載入。停止目標容器並 `revoke`，核對沒有待確認紀錄。執行 `witness_ha rotate "$ENV_ID" "$OLD_CERT_SHA256" "$NEW_PUBLIC_CERT" "$EVIDENCE_SHA256"`，再於原機執行 `tpm-admin.sh rotate-witness "$ENV_ID" "$NEW_CLIENT_DIR"`。若中斷，依目前的 `status` 及保全的同一份新憑證完成本機安裝，禁止回退指紋。確認舊證拒絕，兩端移除舊公開憑證，重新核准原始版本並實測解封。更換伺服器身分不適用此命令。

遇到 `pending`、未獲回覆或本機落盤錯誤立即停用該席。執行 `witness_ha audit "$ENV_ID" "$VERSION"`。比對原始請求識別、雙方憑證、版號、前後摘要及實際卷。僅限已提交且仍是最新一步的 W，在兩位獨立審核者確認原始材料及卷一致後，可執行下列操作。兩個審核摘要指向外部核准原件，不能替代身分核驗。

```sh
witness_ha approve-checkpoint "$ENV_ID" "$REQUEST_ID" "$CHECKPOINT_DIGEST" "$FIRST_REVIEW_SHA" "$SECOND_REVIEW_SHA"
sudo scripts/tpm-admin.sh confirm-checkpoint "$ENV_ID" "$REQUEST_ID"
```

第二步只在原機、已停用且撤銷的代理執行。再次核對後才可手動恢復授權。J、R、查無記錄、版本跳躍、摘要錯誤或未核准均不得補送。無法修復時維持隔離並依治理處理。
