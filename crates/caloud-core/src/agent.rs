//! Info: (20261219 - Luphia) Runner agent 與控制面之間的協定型別（docs/06 §6，ADR 0011）。
use crate::placement::Resources;
use serde::{Deserialize, Serialize};

/// Info: (20261219 - Luphia) WebSocket 端點
pub const CONNECT_PATH: &str = "/agent/v1/connect";
/// Info: (20261219 - Luphia) 一次性加入權杖前綴
pub const JOIN_PREFIX: &str = "caloud_join_";
/// Info: (20261219 - Luphia) 長期節點權杖前綴
pub const NODE_PREFIX: &str = "caloud_node_";
/// Info: (20261219 - Luphia) 心跳間隔（秒）
pub const HEARTBEAT_SECS: u64 = 15;
/// Info: (20261219 - Luphia) 超過這麼久沒有心跳視為離線（秒）
pub const OFFLINE_AFTER_SECS: i64 = 60;
/// Info: (20261219 - Luphia) 連線後須在此時間內送出 register（秒）
pub const REGISTER_TIMEOUT_SECS: u64 = 10;

/// Info: (20261219 - Luphia) agent 偵測到的節點規格
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeSpecs {
    pub cpu_cores: u32,
    pub arch: String,
    pub memory_bytes: u64,
    pub disk_free_bytes: u64,
    pub os: String,
    pub gvisor: bool,
    pub buildkit: bool,
    /// Info: (20261219 - Luphia) 自我檢查通過：gVisor、防火牆、磁碟、探測環境（FR-OPS-12）
    #[serde(default)]
    pub isolation: bool,
    /// Info: (20261219 - Luphia) 自我檢查未通過的原因
    #[serde(default)]
    pub self_check: Option<String>,
    pub agent_version: String,
    /// Info: (20261219 - Luphia) agent 的建置 commit（ADR 0023）；舊版 agent 沒有
    #[serde(default)]
    pub agent_commit: Option<String>,
    /// Info: (20261219 - Luphia) 偵測到的 NVIDIA GPU（ADR 0022）
    #[serde(default)]
    pub gpus: Vec<GpuInfo>,
    #[serde(default)]
    pub gpu_driver: Option<String>,
    /// Info: (20261219 - Luphia) GPU 自我檢查通過：驅動在 gVisor 支援清單、`runsc-gpu` 已註冊、探測容器看得到 GPU
    #[serde(default)]
    pub gpu_ready: bool,
    /// Info: (20261219 - Luphia) GPU 未就緒的原因（有 GPU 時才有意義）
    #[serde(default)]
    pub gpu_check: Option<String>,
    /// Info: (20261219 - Luphia) 節點在網段內的位址（同網段群組直傳，FR-OPS-23，ADR 0049）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lan_addr: Option<String>,
    /// Info: (20261219 - Luphia) agent 支援的功能（ADR 0051）：`upgrade`
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    /// Info: (20261219 - Luphia) 最近一次遠端更新的結果（ADR 0051）：由 `runner-setup.sh upgrade` 寫在狀態目錄
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upgrade: Option<Box<UpgradeReport>>,
}

/// Info: (20261228 - Luphia) FR-OPS-41 主機端 TPM 封存。
pub const CAP_TPM: &str = "tpm-seal-v1";
// Info: (20261231 - Luphia) FR-ENV-25
pub const CAP_HTTP_SWITCH: &str = "http-switch-v1";
/// Info: (20270102 - Luphia) FR-OPS-51 回報平行槽位的實際清理結果。
pub const CAP_SLOT_CLEANUP: &str = "slot-cleanup-v1";
/// Info: (20261231 - Luphia) FR-ENV-26 背景單例交接。
pub const CAP_SLOT_FOLLOW: &str = "slot-follow-v1";
/// Info: (20270101 - Luphia) FR-ENV-26 入口排空與具名卷單一寫入者。
pub const CAP_SINGLE_WRITER: &str = "single_writer";
/// Info: (20261231 - Luphia) FR-ENV-06 異地備份與空卷還原。
pub const CAP_RECOVERY: &str = "volume-recovery-v1";
/// Info: (20270101 - Luphia) FR-ENV-06 唯讀中繼資料預檢，絕不回退至擷取。
pub const CAP_MEASURE: &str = "volume-measure-v1";

/// Info: (20270101 - Luphia) FR-ENV-06 Requires an embedded read-only MDBX reader.
pub const CAP_BORG_CHECKPOINT: &str = "borg-checkpoint-v1";
mod borg;
pub use borg::{BackupCapacity, BorgPlan, BorgPolicy};
/// Info: (20270102 - Luphia) FR-ENV-06 Support for explicit large v2 captures and verifications.
pub const CAP_BORG_CAPACITY: &str = "borg-capacity-v1";
/// Info: (20261219 - Luphia) agent 支援遠端更新（ADR 0051）
pub const CAP_UPGRADE: &str = "upgrade";

/// Info: (20261219 - Luphia) 遠端更新的結果（ADR 0051）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpgradeReport {
    pub id: String,
    /// Info: (20261219 - Luphia) `done` | `failed` | `rolled_back`
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Info: (20261219 - Luphia) 完成時間（Unix 秒）
    #[serde(default)]
    pub at: i64,
}

/// Info: (20261219 - Luphia) 一張 GPU（ADR 0022）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuInfo {
    pub name: String,
    /// Info: (20261219 - Luphia) `nvidia-smi` 回報的總量（MiB）
    pub memory_mb: u64,
}

impl GpuInfo {
    /// Info: (20261219 - Luphia) 排程與顯示用的標稱容量（ADR 0047 §2，見 [`crate::placement::card_capacity_mb`]）
    pub fn capacity_mb(&self) -> u64 {
        crate::placement::card_capacity_mb(self.memory_mb)
    }
}

/// Info: (20261219 - Luphia) 控制面送給 agent 的環境（FR-OPS-13，ADR 0015）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvSpec {
    /// Info: (20261219 - Luphia) 子網域 ID
    pub id: String,
    /// Info: (20261219 - Luphia) `production` | `staging` | `verify`
    pub kind: String,
    /// Info: (20261219 - Luphia) 已通過平臺政策的 compose；有 `source` 時可含 `build`（ADR 0018）
    pub compose: String,
    /// Info: (20261219 - Luphia) 節點內的網段索引（ADR 0015）
    pub subnet_index: u16,
    pub public_service: String,
    /// Info: (20261219 - Luphia) 從原始碼建置（ADR 0018）；None 表示 compose 只用 image
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<EnvSource>,
    /// Info: (20261219 - Luphia) 秘密變數（ADR 0019）：`docker compose up` 時放進行程環境變數；Debug 輸出遮蔽值
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vars: Vec<EnvValue>,
    /// Info: (20261219 - Luphia) 建置與沙箱資源（ADR 0021）；None 時用預設 4 核、8 GB
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<BuildLimits>,
    /// Info: (20261219 - Luphia) 發布前任務（ADR 0021）：以新設定 `docker compose run` 成功後才 `up`
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub release: Vec<ReleaseTask>,
    /// Info: (20261219 - Luphia) 平臺提供的非秘密變數（ADR 0023）：建置的服務同時作為執行期環境變數與 build arg，不遮蔽
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub platform_vars: Vec<PlatformVar>,
    /// Info: (20261219 - Luphia) 各服務的資源上限（ADR 0025）；沒有列出的服務用預設 1 GB、1 核
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub limits: Vec<ServiceLimit>,
    /// Info: (20261219 - Luphia) 部署策略（ADR 0031）：`blue_green` 或 `recreate`；空字串（舊版控制面）＝先停後啟
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub strategy: String,
    /// Info: (20261219 - Luphia) 對外服務的 port：藍綠時探測新 slot（ADR 0031）；0＝不探測
    #[serde(default, skip_serializing_if = "is_zero")]
    pub public_port: u16,
    /// Info: (20261231 - Luphia) FR-ENV-25 Candidate readiness path.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub switch_path: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub switch_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub published_ip: String,
    /// Info: (20261219 - Luphia) GPU 服務分到的卡（FR-ENV-21，ADR 0047）；沒有列出的 GPU 服務掛全部的卡
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gpus: Vec<GpuAssign>,
    /// Info: (20261219 - Luphia) 帶資料遷移（ADR 0049）：沒有 `source`、compose 已改用搬過來的建置映像時，原本從儲存庫建置的服務（注入變數用）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prebuilt: Vec<String>,
}

/// Info: (20261219 - Luphia) 從儲存庫建置的映像標籤（ADR 0018）：`caloud-env/<環境>/<服務>:<commit 前 12 碼>`；控制面與 agent 共用
pub fn built_image_tag(env_id: &str, service: &str, commit: &str) -> String {
    let part: String = service
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let part = part.trim_matches('-');
    let c: String = commit.chars().filter(char::is_ascii_hexdigit).take(12).collect();
    format!(
        "caloud-env/{env_id}/{}:{}",
        if part.is_empty() { "svc" } else { part },
        if c.is_empty() { "latest".into() } else { c }
    )
}

/// Info: (20261219 - Luphia) 大小已知的 volume 或映像（ADR 0049）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SizedItem {
    pub name: String,
    pub bytes: u64,
}

/// Info: (20261219 - Luphia) 一次傳輸（FR-OPS-23，ADR 0049）：`id` 同時是一次性憑證
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferSpec {
    pub id: String,
    pub env_id: String,
    pub item: TransferItem,
    pub role: TransferRole,
    /// Info: (20261219 - Luphia) 逾時（Unix 秒）：之後不再接受連線
    pub expires_at: i64,
}

/// Info: (20261231 - Luphia) FR-ENV-06 已在 production 執行的服務與預期具名掛載。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupService {
    /// Info: (20261231 - Luphia) Compose 服務名稱。
    pub name: String,
    /// Info: (20261231 - Luphia) 發布後 Runner 回報的映像。
    pub image: String,
    /// Info: (20261231 - Luphia) 由已發布的服務清單核對當前槽位與專案網路。
    pub ip: std::net::Ipv4Addr,
    /// Info: (20261231 - Luphia) 卷別名、容器目標與唯讀旗標。
    pub mounts: Vec<(String, String, bool)>,
}

/// Info: (20261219 - Luphia) 傳什麼
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TransferItem {
    /// Info: (20261219 - Luphia) 具名 volume；`level` 0 為完整快照、1 為上次之後的變更（含刪除）
    Volume { name: String, level: u8 },
    /// Info: (20261219 - Luphia) 從儲存庫建置的映像（`caloud-env/<環境>/…`）
    Image { image: String },
    /// Info: (20261231 - Luphia) FR-ENV-06 唯讀擷取，由執行中的服務反查卷，不開放路徑。
    Backup {
        services: Vec<BackupService>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        borg: Option<Box<BorgPlan>>,
    },
    /// Info: (20270101 - Luphia) FR-ENV-06 僅回傳總計，不傳回路徑或檔案內容。
    MeasureBackup { services: Vec<BackupService> },
    /// Info: (20261231 - Luphia) FR-ENV-06 僅能還原至全新暫存空間，絕無目標卷參數。
    VerifyBackup {
        volumes: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        borg: Option<Box<BorgPlan>>,
    },
}

/// Info: (20261219 - Luphia) 這個節點在傳輸中的角色
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum TransferRole {
    /// Info: (20261219 - Luphia) 經控制面轉送：等 `XFER <id>` stream，送出資料
    Send,
    /// Info: (20261219 - Luphia) 經控制面轉送：等 `XFER <id>` stream，收下資料
    Receive,
    /// Info: (20261219 - Luphia) 同網段直傳：連到接收端（`ip:port`），核對憑證指紋後送出資料
    SendDirect { addr: String, fingerprint: String },
    /// Info: (20261219 - Luphia) 同網段直傳：在 `lan_addr` 開暫時的埠，只接受 `allow_from` 的一次連線
    ReceiveDirect { allow_from: String },
}

impl TransferRole {
    pub fn sends(&self) -> bool {
        matches!(self, Self::Send | Self::SendDirect { .. })
    }
}

/// Info: (20261219 - Luphia) GPU 服務分到的卡（ADR 0047）；`index` 為節點 `specs.gpus` 的順序（即 CDI 裝置名稱）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuAssign {
    pub service: String,
    pub index: u32,
    /// Info: (20261219 - Luphia) 配置的顯示記憶體；沒有宣告的服務為整張卡
    pub memory_mb: u64,
}

/// Info: (20270101 - Luphia) FR-OPS-39 指派卡的整卡讀值，實體容量保留驅動原值。缺值不等同於零。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuSample {
    pub index: u32,
    pub utilization_pct: Option<u32>,
    pub used_mib: Option<u64>,
    pub total_mib: Option<u64>,
}

impl GpuSample {
    // Info: (20270101 - Luphia) FR-OPS-39 不用越界數值推算剩餘顯存。
    pub fn validated(mut self) -> Self {
        self.utilization_pct = self.utilization_pct.filter(|&v| v <= 100);
        self.total_mib = self.total_mib.filter(|&v| v > 0);
        self.used_mib = self.used_mib.filter(|&v| self.total_mib.is_none_or(|total| v <= total));
        self
    }
}

fn is_zero(n: &u16) -> bool {
    *n == 0
}

/// Info: (20261219 - Luphia) 部署策略（ADR 0031）
pub const STRATEGY_BLUE_GREEN: &str = "blue_green";
pub const STRATEGY_RECREATE: &str = "recreate";

/// Info: (20261219 - Luphia) 服務的資源上限（ADR 0025）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceLimit {
    pub service: String,
    pub memory_mb: u64,
    /// Info: (20261219 - Luphia) 千分之一核
    pub cpu_millis: u64,
}

/// Info: (20261219 - Luphia) 平臺變數（`CALOUD_COMMIT` 等，ADR 0023）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformVar {
    pub name: String,
    pub value: String,
}

/// Info: (20261219 - Luphia) 建置資源（FR-CI-06）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildLimits {
    pub cpus: u32,
    pub memory_mb: u32,
}

impl Default for BuildLimits {
    fn default() -> Self {
        Self { cpus: 4, memory_mb: 8192 }
    }
}

impl BuildLimits {
    /// Info: (20261229 - Luphia) 建置與測試容器的 CPU 不超過節點的 CPU 數（M9-38）：Docker 拒絕比主機多的 `--cpus`，
    /// 後台設定的 CPU 是上限，CPU 較少的節點用它全部的 CPU
    pub fn fit(self, host_cpus: u32) -> Self {
        Self {
            cpus: self.cpus.min(host_cpus).max(1),
            ..self
        }
    }
}

/// Info: (20261219 - Luphia) 發布前任務（FR-ENV-08）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseTask {
    pub service: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

/// Info: (20261219 - Luphia) 一個秘密變數；`user` 為用戶變數（注入從儲存庫建置的服務），否則為平臺產生（只供 compose 內插）
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvValue {
    pub name: String,
    pub value: String,
    #[serde(default)]
    pub user: bool,
}

impl std::fmt::Debug for EnvValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnvValue")
            .field("name", &self.name)
            .field("value", &"***")
            .field("user", &self.user)
            .finish()
    }
}

/// Info: (20261219 - Luphia) 原始碼位置；`auth_header` 只在記憶體使用，Debug 輸出遮蔽（ADR 0018）
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvSource {
    /// Info: (20261220 - Luphia) FR-CI-09 控制面授權，PR 或舊協定不提供。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<BuildCache>,
    pub repo_url: String,
    /// Info: (20261219 - Luphia) 40 字元 commit
    pub commit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_ref: Option<String>,
    /// Info: (20261219 - Luphia) compose 所在目錄（儲存庫相對）；build context 以此為基準
    #[serde(default)]
    pub compose_dir: String,
    /// Info: (20261219 - Luphia) git 的 `http.extraHeader`（私有儲存庫）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_header: Option<String>,
}

/// Info: (20261220 - Luphia) FR-CI-09 專案隔離範圍及同節點可讀的已通過驗證。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildCache {
    pub scope: String,
    pub run: Option<String>,
}

impl std::fmt::Debug for EnvSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnvSource")
            .field("repo_url", &self.repo_url)
            .field("commit", &self.commit)
            .field("git_ref", &self.git_ref)
            .field("compose_dir", &self.compose_dir)
            .field("auth_header", &self.auth_header.as_ref().map(|_| "***"))
            .finish()
    }
}

/// Info: (20261219 - Luphia) 部署階段（ADR 0018）
pub const STAGES: [&str; 5] = ["fetch", "build", "release", "start", "health"];

/// Info: (20261219 - Luphia) 環境中服務的固定 IP
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvService {
    pub name: String,
    pub ip: String,
    /// Info: (20261219 - Luphia) `up` 之後容器實際的映像（ADR 0023）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
}

/// Info: (20261219 - Luphia) 容器 log 查詢的行數上限（`LOGS`，docs/06 §6.1）
pub const LOGS_MAX_TAIL: u32 = 5000;

/// Info: (20261219 - Luphia) 容器 log 查詢：通道 stream 的第一行 `LOGS <環境> <服務|*> <行數> <起始 Unix 秒|0>`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogsRequest {
    pub env_id: String,
    /// Info: (20261219 - Luphia) None：環境的全部容器
    pub service: Option<String>,
    pub tail: u32,
    /// Info: (20261219 - Luphia) 只取這個時間（Unix 秒）之後的 log
    pub since: Option<i64>,
}

/// Info: (20261219 - Luphia) compose 服務名稱：英數與 `._-`，1–64 字元
pub fn valid_service_name(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

impl LogsRequest {
    pub fn line(&self) -> String {
        format!(
            "LOGS {} {} {} {}",
            self.env_id,
            self.service.as_deref().unwrap_or("*"),
            self.tail,
            self.since.unwrap_or(0)
        )
    }

    pub fn parse(line: &str) -> Result<Self, String> {
        let rest = line.strip_prefix("LOGS ").ok_or("expected LOGS")?;
        let f: Vec<&str> = rest.split(' ').collect();
        let [env, svc, tail, since] = f[..] else {
            return Err("bad LOGS request".into());
        };
        if !valid_env_id(env) {
            return Err("bad environment".into());
        }
        let service = match svc {
            "*" => None,
            s if valid_service_name(s) => Some(s.to_string()),
            _ => return Err("bad service".into()),
        };
        let tail: u32 = tail.parse().map_err(|_| "bad tail")?;
        let since: i64 = since.parse().map_err(|_| "bad since")?;
        if tail == 0 || tail > LOGS_MAX_TAIL || since < 0 {
            return Err("bad LOGS request".into());
        }
        Ok(Self {
            env_id: env.into(),
            service,
            tail,
            since: (since > 0).then_some(since),
        })
    }
}

/// Info: (20261219 - Luphia) 環境中的一個容器（`LOGS` 的回應）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerInfo {
    pub service: String,
    pub name: String,
    /// Info: (20261219 - Luphia) docker 的狀態：`running` | `restarting` | `exited` | `created` | `paused` | `dead`
    pub state: String,
    /// Info: (20261219 - Luphia) 自動重新啟動的次數
    pub restarts: u32,
    /// Info: (20261219 - Luphia) 最近一次結束碼（執行中為 0）
    pub exit_code: i64,
    /// Info: (20261219 - Luphia) 最近一次因記憶體不足被終止
    pub oom_killed: bool,
    /// Info: (20261219 - Luphia) 這次啟動的時間（Unix 毫秒）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
}

/// Info: (20261219 - Luphia) 一行容器 log
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogLine {
    pub service: String,
    /// Info: (20261219 - Luphia) 時間（Unix 毫秒，docker 記錄的時間）
    pub at: i64,
    /// Info: (20261219 - Luphia) 來自 stderr
    #[serde(default)]
    pub stderr: bool,
    pub line: String,
}

/// Info: (20261219 - Luphia) `LOGS` 的回應：容器清單與依時間排序的 log
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerLogs {
    pub containers: Vec<ContainerInfo>,
    pub lines: Vec<LogLine>,
    /// Info: (20261219 - Luphia) 超過行數或大小上限，較早的 log 沒有回傳
    #[serde(default)]
    pub truncated: bool,
}

/// Info: (20261219 - Luphia) docker 的 RFC 3339 時間（`--timestamps`、`StartedAt`）→ Unix 毫秒
pub fn docker_time_ms(s: &str) -> Option<i64> {
    let t = time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).ok()?;
    (t.year() > 1970).then_some((t.unix_timestamp_nanos() / 1_000_000) as i64)
}

/// Info: (20261219 - Luphia) 環境 ID：小寫英數，6–32 字元（也作為目錄名稱）
pub fn valid_env_id(id: &str) -> bool {
    (6..=32).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// Info: (20261219 - Luphia) agent → 控制面
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentMsg {
    /// Info: (20270102 - Luphia) FR-OPS-51 成功移除舊槽或已確認候選沒有占用。
    SlotCleaned {
        env_id: String,
        switch_id: String,
        published: bool,
    },
    // Info: (20270101 - Luphia) FR-ENV-26
    WriterDrain {
        env_id: String,
        switch_id: String,
    },
    WriterRestored {
        env_id: String,
        switch_id: String,
    },
    // Info: (20261219 - Luphia) FR-CI-08：只回報與 Caloud 池重疊的索引。
    NetworkUsage {
        occupied: Vec<u16>,
    },
    SubnetConflict {
        env_id: String,
        attempted: Vec<u16>,
        occupied: Vec<u16>,
    },
    Register {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        join_token: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        node_token: Option<String>,
        name: String,
        specs: NodeSpecs,
    },
    Heartbeat {
        used: Resources,
    },
    /// Info: (20261219 - Luphia) 套用 `ips` 清單後每個位址的結果（FR-OPS-19，ADR 0042）
    IpStatus {
        ips: Vec<IpReport>,
    },
    /// Info: (20261219 - Luphia) 帶資料遷移（FR-OPS-23，ADR 0049）：直傳的接收端已開始監聽
    TransferListening {
        id: String,
        /// Info: (20261219 - Luphia) `ip:port`
        addr: String,
        /// Info: (20261219 - Luphia) 這次傳輸的自簽憑證 SHA-256（hex）
        fingerprint: String,
    },
    /// Info: (20261219 - Luphia) 傳輸進度（約每 2 秒）
    TransferProgress {
        id: String,
        bytes: u64,
    },
    /// Info: (20261219 - Luphia) 傳輸結束：位元組數與資料流的 SHA-256；`error` 有值表示失敗
    TransferDone {
        id: String,
        bytes: u64,
        sha256: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Info: (20261219 - Luphia) 環境的 volume 與建置映像（`inspect` 的回應）
    Inspected {
        req: String,
        env_id: String,
        volumes: Vec<SizedItem>,
        images: Vec<SizedItem>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Info: (20261219 - Luphia) volume 的檔案清單摘要（`manifest` 的回應）
    ManifestDone {
        req: String,
        volume: String,
        files: u64,
        bytes: u64,
        /// Info: (20261219 - Luphia) 排序後清單（類型、權限、擁有者、大小、修改時間、路徑、連結目標、內容 SHA-256）的 SHA-256
        digest: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Info: (20261219 - Luphia) 遠端更新已啟動或無法啟動（ADR 0051）：`status` 為 `started` | `failed`
    UpgradeStatus {
        id: String,
        status: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Info: (20261219 - Luphia) 節點上被停下的殘留環境（FR-OPS-21，ADR 0039）
    Orphans {
        envs: Vec<Orphan>,
    },
    /// Info: (20261219 - Luphia) 部署進度與結果：`deploying`（附 stage）| `running` | `failed` | `destroyed`
    EnvStatus {
        env_id: String,
        status: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stage: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        #[serde(default)]
        services: Vec<EnvService>,
    },
    /// Info: (20261219 - Luphia) 部署輸出，逐行（ADR 0018）
    EnvLog {
        env_id: String,
        stage: String,
        line: String,
    },
    /// Info: (20261219 - Luphia) 驗證階段（ADR 0020）
    VerifyStage {
        id: String,
        stage: String,
        status: String,
    },
    VerifyIssue {
        id: String,
        issue: Issue,
    },
    VerifyLog {
        id: String,
        stage: String,
        line: String,
    },
    /// Info: (20261219 - Luphia) 建置與沙箱的累計秒數（ADR 0021）：`kind` 為 `deploy`（`id` 為環境）或 `verify`（`id` 為驗證）
    BuildUsage {
        kind: String,
        id: String,
        secs: u64,
    },
    VerifyDone {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        /// Info: (20261219 - Luphia) 環境保留未銷毀（FR-CI-05）
        #[serde(default)]
        kept: bool,
    },
}

/// Info: (20261219 - Luphia) 驗證的十個階段（ADR 0020）
pub const VERIFY_STAGES: [&str; 10] = [
    "fetch", "analyze", "build", "static", "start", "test", "smoke", "logs", "report", "destroy",
];

/// Info: (20261219 - Luphia) 問題等級（FR-RPT-01）
pub const SEVERITIES: [&str; 4] = ["blocker", "high", "medium", "low"];

/// Info: (20261219 - Luphia) 驗證發現的問題
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Issue {
    /// Info: (20261219 - Luphia) `blocker` | `high` | `medium` | `low`
    pub severity: String,
    pub stage: String,
    /// Info: (20261219 - Luphia) 例：`secret/aws-access-key`、`vuln/GHSA-…`、`test/failed`
    pub rule: String,
    pub title: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// Info: (20261219 - Luphia) 問題所在行前後的程式碼（附行號、秘密已遮蔽，ADR 0028）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
}

/// Info: (20261219 - Luphia) 在 gVisor 測試沙箱中執行的指令（ADR 0020）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyCmd {
    pub image: String,
    #[serde(default)]
    pub setup: String,
    pub command: String,
}

/// Info: (20261219 - Luphia) 一次驗證（ADR 0020）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifySpec {
    pub id: String,
    /// Info: (20261219 - Luphia) kind `verify`，帶 source 與 vars
    pub env: EnvSpec,
    pub public_port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test: Option<VerifyCmd>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lint: Option<VerifyCmd>,
    #[serde(default)]
    pub smoke: Vec<String>,
    #[serde(default)]
    pub keep_on_failure: bool,
}

/// Info: (20261219 - Luphia) 掛在節點上的一個直連 IP（ADR 0042）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeIp {
    /// Info: (20261219 - Luphia) IPv4 位址
    pub address: String,
    /// Info: (20261229 - Luphia) FR-OPS-46 已由 AWS 設定在 ENI 的私址，不由 agent 管理。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bind_address: Option<String>,
    pub env_id: String,
    /// Info: (20261219 - Luphia) 有值時，這個網段往外的流量改用這個 IP（出站 SNAT）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress_subnet: Option<String>,
    #[serde(default)]
    pub ports: Vec<IpPort>,
}

/// Info: (20261219 - Luphia) 直連 IP 的一筆轉發：`<IP>:<port>` → 環境中服務的固定 IP
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpPort {
    /// Info: (20261219 - Luphia) `tcp` | `udp`
    pub protocol: String,
    pub port: u16,
    pub target_ip: String,
    pub target_port: u16,
}

/// Info: (20261219 - Luphia) agent 套用一個直連 IP 的結果
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpReport {
    pub address: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Info: (20261219 - Luphia) 殘留環境：已不屬於這個節點、被 agent 停下的環境（ADR 0039）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Orphan {
    pub env_id: String,
    /// Info: (20261219 - Luphia) 停止時間（Unix 秒）
    pub stopped_at: i64,
}

/// Info: (20261219 - Luphia) 殘留環境的 volume 保留時間（秒）
pub const ORPHAN_TTL_SECS: i64 = 7 * 86_400;

/// Info: (20270102 - Luphia) FR-OPS-51 僅附上已發布入口的身分，供舊工作升級後唯讀比對。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SlotAudit {
    pub subnet_index: u16,
    pub service: String,
    pub ip: std::net::Ipv4Addr,
}

/// Info: (20261219 - Luphia) 控制面 → agent
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMsg {
    // Info: (20261219 - Luphia) FR-CI-08：控制面寫入成功後才允許 agent 使用新索引。
    SubnetAssigned {
        env_id: String,
        previous: u16,
        index: Option<u16>,
    },
    Ack {
        node_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        node_token: Option<String>,
        status: String,
        heartbeat_secs: u64,
        /// Info: (20261219 - Luphia) 這個節點應該有的環境；agent 停止清單以外的環境（FR-OPS-21，ADR 0039）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        envs: Option<Vec<String>>,
    },
    Status {
        status: String,
    },
    /// Info: (20261229 - Luphia) FR-OPS-46 含 AWS ENI 映射的直連 IP 完整清單。
    MappedIps {
        release_after_secs: u64,
        ips: Vec<NodeIp>,
    },
    /// Info: (20261219 - Luphia) 這個節點應該有的直連 IP 完整清單（FR-OPS-19，ADR 0042）
    Ips {
        /// Info: (20261219 - Luphia) 與控制面失聯超過這麼久就自行移除位址與規則（秒）
        release_after_secs: u64,
        ips: Vec<NodeIp>,
    },
    Error {
        message: String,
    },
    /// Info: (20270102 - Luphia) FR-OPS-51 僅查詢同一部署的清理回執，禁止重做清理。
    SlotStatus {
        env_id: String,
        switch_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        audit: Option<SlotAudit>,
    },
    // Info: (20261231 - Luphia) FR-ENV-25
    WriterDrained {
        switch_id: String,
        ok: bool,
    },
    RouteRejected {
        switch_id: String,
    },
    RoutePublished {
        switch_id: String,
    },
    Deploy {
        env: Box<EnvSpec>,
    },
    Destroy {
        env_id: String,
    },
    /// Info: (20261219 - Luphia) 環境已遷移到其他節點：停止並標為殘留環境（保留 volume，FR-OPS-22，ADR 0048）
    Release {
        env_id: String,
    },
    /// Info: (20261219 - Luphia) 帶資料遷移（FR-OPS-23，ADR 0049）：登記一次傳輸；之後由 `XFER <id>` stream 或直傳執行
    Transfer {
        spec: Box<TransferSpec>,
    },
    /// Info: (20261219 - Luphia) 取消尚未完成的傳輸
    CancelTransfer {
        id: String,
    },
    /// Info: (20261219 - Luphia) 查詢環境的 volume 與建置映像大小
    Inspect {
        req: String,
        env_id: String,
    },
    /// Info: (20261219 - Luphia) 計算 volume 的檔案清單摘要
    Manifest {
        req: String,
        env_id: String,
        volume: String,
    },
    /// Info: (20261219 - Luphia) 暫停：停止容器，保留容器與 volume（ADR 0026）
    Stop {
        env_id: String,
    },
    /// Info: (20261219 - Luphia) 恢復：以原容器啟動
    Start {
        env_id: String,
    },
    Verify {
        run: Box<VerifySpec>,
    },
    CancelVerify {
        id: String,
    },
    /// Info: (20261219 - Luphia) 遠端更新（ADR 0051）：下載控制面的 `runner-setup.sh` 與 agent，核對雜湊後交給 `runner-setup.sh upgrade`
    Upgrade {
        id: String,
        /// Info: (20261219 - Luphia) 控制面的建置 commit；新 agent 重新連線時應回報這個值
        commit: String,
        script_sha256: String,
        agent_sha256: String,
    },
}

/// Info: (20261219 - Luphia) 節點名稱：1–63 字元，`a-z0-9-`，不以 `-` 開頭結尾（與主機名稱相同）
pub fn valid_node_name(name: &str) -> bool {
    (1..=63).contains(&name.len())
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    // Info: (20261219 - Luphia) FR-APP-19：容器 log 查詢的請求行
    #[test]
    fn build_limits_fit_host_cpus() {
        let l = BuildLimits { cpus: 4, memory_mb: 8192 };
        assert_eq!(l.fit(2), BuildLimits { cpus: 2, memory_mb: 8192 });
        assert_eq!(l.fit(8), l);
        assert_eq!(l.fit(0).cpus, 1);
        assert_eq!(BuildLimits { cpus: 0, memory_mb: 1024 }.fit(4).cpus, 1);
    }

    #[test]
    fn logs_request_round_trips_and_rejects_bad_input() {
        let r = LogsRequest {
            env_id: "k2m9xq7a".into(),
            service: Some("web".into()),
            tail: 500,
            since: Some(1_796_000_000),
        };
        assert_eq!(r.line(), "LOGS k2m9xq7a web 500 1796000000");
        assert_eq!(LogsRequest::parse(&r.line()), Ok(r));
        let all = LogsRequest::parse("LOGS k2m9xq7a * 200 0").unwrap();
        assert_eq!((all.service, all.since), (None, None));
        for bad in [
            "LOGS k2m9xq7a web 0 0",
            "LOGS k2m9xq7a web 5001 0",
            "LOGS ../etc web 10 0",
            "LOGS k2m9xq7a w;b 10 0",
            "LOGS k2m9xq7a web 10",
            "CONNECT a:1",
            "LOGS k2m9xq7a web 10 -1",
        ] {
            assert!(LogsRequest::parse(bad).is_err(), "{bad}");
        }
        assert_eq!(docker_time_ms("2026-12-18T06:02:01.123456789Z"), Some(1_797_573_721_123));
        assert_eq!(docker_time_ms("0001-01-01T00:00:00Z"), None);
        assert_eq!(docker_time_ms("nope"), None);
    }

    // Info: (20261219 - Luphia) FR-OPS-04
    #[test]
    fn messages_use_tagged_json() {
        let m: AgentMsg = serde_json::from_str(r#"{"type":"heartbeat","used":{"cpu_millis":5,"memory_bytes":7}}"#).unwrap();
        assert!(matches!(m, AgentMsg::Heartbeat { used } if used.cpu_millis == 5));
        let ack = ServerMsg::Ack {
            node_id: "n".into(),
            node_token: None,
            status: "active".into(),
            heartbeat_secs: 15,
            envs: None,
        };
        let s = serde_json::to_string(&ack).unwrap();
        assert_eq!(s, r#"{"type":"ack","node_id":"n","status":"active","heartbeat_secs":15}"#);
        assert!(valid_node_name("runner-tky-01"));
        // Info: (20261219 - Luphia) ADR 0018：權杖不出現在 Debug；舊訊息沒有 source 仍可解析
        let src = EnvSource {
            cache: None,
            repo_url: "https://github.com/a/b".into(),
            commit: "c".repeat(40),
            git_ref: None,
            compose_dir: String::new(),
            auth_header: Some("Authorization: Basic c2VjcmV0".into()),
        };
        assert!(!format!("{src:?}").contains("c2VjcmV0"));
        let d: ServerMsg = serde_json::from_str(
            r#"{"type":"deploy","env":{"id":"abcdefgh","kind":"verify","compose":"services: {}","subnet_index":1,"public_service":"web"}}"#,
        )
        .unwrap();
        assert!(matches!(d, ServerMsg::Deploy { env } if env.source.is_none()));
        assert!(!valid_node_name("-x"));
        assert!(!valid_node_name("Runner"));
    }
}
