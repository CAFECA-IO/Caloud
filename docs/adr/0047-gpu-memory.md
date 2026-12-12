# ADR 0047：GPU 顯示記憶體需求與依卡排程

- 狀態：Accepted
- 日期：2026-12-12
- 相關需求：FR-ENV-21、FR-ENV-13
- 相關：[ADR 0022](0022-gpu.md)（GPU 服務）、[ADR 0025](0025-project-limits.md)（專案資源上限）、[ADR 0031](0031-blue-green.md)（藍綠部署）、[ADR 0048](0048-admin-migrate.md)（Admin 遷移環境）

## 背景

ADR 0022 讓 GPU 服務在 `gpu_ready` 的節點上以 gVisor nvproxy 執行，CDI 裝置一律掛 `caloud.dev/gpu=all`；同一節點的環境分時共用所有 GPU，排程不看顯示記憶體（VRAM）。結果：

- 一張 24 GB 的卡可能被排進兩個各要 16 GB 的模型服務，後啟動的一個 OOM；
- 多卡節點上每個服務都看得到全部的卡，框架預設用第 0 張，其他卡閒置；
- 用戶無從表達「這個服務需要 12 GB」。

## 決策

### 1. 宣告

GPU 服務（ADR 0022 的 `deploy.resources.reservations.devices`）以服務層級的擴充欄位宣告需要的顯示記憶體：

```yaml
services:
  llm:
    image: vllm/vllm-openai
    deploy:
      resources:
        reservations:
          devices: [{ capabilities: [gpu] }]
    x-caloud:
      gpu_memory: 12g
```

- 格式同 `mem_limit`：`12g`、`8192m`、`1.5G`，或位元組數；最少 256 MB；
- Docker Compose 會略過 `x-` 開頭的欄位，同一份 compose 在本機照常可用；
- 沒有宣告的 GPU 服務**獨占一張卡**（以該卡全部顯示記憶體計）；
- 宣告在非 GPU 服務上不生效，解析器提示；
- 格式錯誤時部署、驗證回 `409`。

專案擁有者也可以在專案「設定」分頁的「GPU 顯示記憶體」卡片為每個 GPU 服務填寫（GB）。儲存時寫進確認的 compose（同 volume 修正，ADR 0024），下次部署生效；清空即移除宣告。

### 2. 依卡排程

- 節點回報的 `specs.gpus`（`nvidia-smi` 的順序）就是卡的索引 `0, 1, …`；
- 卡的容量以**標稱容量**計：`nvidia-smi` 回報的總量會扣掉驅動與 ECC 保留的少量記憶體（16 GB 的卡回報 16376 或 16380 MiB、80 GB 的卡回報 81251 MiB）。回報值比上一個整數 GiB 少不到 2% 時以那個整數 GiB 計，否則照回報值（例如 L4 回報 23034 MiB，仍以 22.5 GB 計）。宣告量**等於**卡的容量時放得下（`gpu_memory: 16g` 對 16 GB 的卡），超過才放不下；排程、錯誤訊息與後台節點頁都用這個值（2026-12-13 修訂）；
- 環境記下每個 GPU 服務分到的卡：`environments.gpus`（JSON：`[{service, index, memory_mb}]`）；
- 一張卡的已配置量＝這個節點上所有環境分到這張卡的 `memory_mb` 合計（含驗證環境）；
- 一個服務只用一張卡，不跨卡。

排程時，候選節點除了 ADR 0022 的條件，還要**每個 GPU 服務都放得進某一張卡**：

1. 先放獨占整張卡的服務（只放進還沒有任何配置的卡），再依需求由大到小放其他服務；
2. 每個服務選「放得下且剩餘最少」的卡（best fit），同分取索引小者；
3. 放得進的節點再依 CPU／記憶體照原規則（`choose_node`）挑選。

沒有節點放得下時回 `409`：

- 需求超過所有 GPU 節點最大一張卡：「`llm` 需要 40 GB 顯示記憶體，超過平臺上最大的一張 GPU（24 GB）。請把需求降到 24 GB 以內…」；
- 否則：「沒有足夠 GPU 顯示記憶體的 Runner 節點：…」；
- 兩者（以及重新部署時原節點放不下）都附上宣告方式：在 compose 的服務加上 `x-caloud: { gpu_memory: 12g }`，或在專案「設定」分頁填寫。

既有環境重新部署時留在原節點：重新計算分卡時扣掉自己原本的配置；原節點放不下時回 `409`，請 Admin 遷移（ADR 0048）或降低需求。同一個專案的驗證環境與 production／staging 排程時互不計入對方的配置（同一個應用程式，驗證通常很短），以免單卡節點上每次驗證或驗證後的自動部署都失敗。

### 3. 掛載

- `EnvSpec.gpus`：`[{service, index, memory_mb}]`；
- Runner 的 override 為該服務掛 `caloud.dev/gpu=<index>`（`nvidia-ctk cdi generate` 預設以索引命名），並注入 `CALOUD_GPU_MEMORY_MB`，讓應用程式設定框架的記憶體上限（例如 vLLM `--gpu-memory-utilization`、PyTorch `set_per_process_memory_fraction`）；
- 沒有分卡資訊的服務（舊版控制面）維持 `caloud.dev/gpu=all`；舊版 Runner 忽略 `gpus`，維持掛全部。

### 4. 限制

- **不是硬隔離**：gVisor nvproxy 與 CUDA 都不限制單一行程的顯示記憶體；宣告是排程的承諾，超用的服務仍會擠壓同卡的其他服務。注入 `CALOUD_GPU_MEMORY_MB` 方便應用程式自我節制；
- 驗證的測試沙箱（`verify` 的 `docker run`）維持 `gpu=all`，不在配置量內；
- 藍綠部署：GPU 服務一律先停後啟（ADR 0031 既有規則），不會同時佔兩份；
- 同時發生的兩次排程可能挑中同一張卡（與 CPU／記憶體相同的既有限制），以部署結果與節點頁的配置量提醒。

### 5. 顯示

- 後台「Runner 節點」：每張卡顯示「已配置／總量」與使用中的環境；
- 專案「設定」分頁：GPU 卡片顯示每個服務的需求與目前分到的卡。

## 影響

- 單卡節點上，沒有宣告的 GPU 專案只能有一個（production 或 staging）；需要共用請宣告用量；
- 既有環境的 `gpus` 為空，視為沒有配置；下次部署時才分卡。升級後到每個 GPU 環境重新部署前，配置量會低估。
