# 簽署見證操作手冊（FR-OPS-49）

見證機須獨立於驗證席、Runner、資料卷及其備份。使用一份本機持久資料庫。務必隔離管理權限與憑證，只有管理者能在見證機本機執行管理命令。見證機不載入任何 Borg 私鑰。不要將資料庫放入可和簽署主機一起還原的映像、容器或共享檔案系統。

## 準備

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
