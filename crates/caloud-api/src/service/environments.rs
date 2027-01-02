//! Info: (20261219 - Luphia) 平臺環境（FR-OPS-13，ADR 0015）：維運者在 Runner 開出、列出、刪除環境。
//!
//! Info: (20261219 - Luphia) 控制面配置子網域 ID、節點與網段索引，經 agent 連線送出 `deploy`／`destroy`；
//! Info: (20261219 - Luphia) agent 以 `env_status` 回報，running 的環境由 Edge 經通道轉發（M4-07）。
use super::admin::{get_node, new_env_id, Node};
use super::gpu::GpuReq;
use crate::error::{ApiError, ApiResult};
use crate::{AppState, CurrentUser};
use caloud_core::agent::{EnvService, EnvSpec, GpuAssign, ServerMsg, STAGES, STRATEGY_BLUE_GREEN};
use caloud_core::db::audit;
use caloud_core::now;
use caloud_core::placement::{assign_gpus, choose_node, Candidate, NodeStatus, Resources, Target};
use caloud_core::subdomain::EnvKind;
use caloud_orchestrator::sandbox::{self, MAX_ALLOC_INDEX};
use caloud_orchestrator::{validate_with, Policy};
use serde::{Deserialize, Serialize};

/// Info: (20261219 - Luphia) 調度時每個服務保留的量（上限見 `sandbox::Limits`：1 核、1 GB；保留量較低，允許適度超賣）
pub const PER_SERVICE: Resources = Resources {
    cpu_millis: 250,
    memory_bytes: 512 * 1024 * 1024,
};

fn bad(msg: impl Into<String>) -> ApiError {
    ApiError::BadRequest(msg.into())
}

#[derive(Debug, Clone, Serialize)]
pub struct Environment {
    pub subdomain: String,
    /// Info: (20261219 - Luphia) 專案的環境（FR-ENV-12）；維運者開的環境為 None
    pub project: Option<String>,
    /// Info: (20261219 - Luphia) 本次部署的目標 commit（ADR 0023）
    pub commit_sha: Option<String>,
    /// Info: (20261219 - Luphia) 健康檢查通過、正在執行的 commit 與上線時間（ADR 0023）
    pub running_commit: Option<String>,
    pub deployed_at: Option<i64>,
    /// Info: (20261219 - Luphia) 部署階段（ADR 0018）
    pub stage: Option<String>,
    pub hostname: String,
    pub kind: String,
    pub node: String,
    pub subnet_index: i64,
    pub status: String,
    pub error: Option<String>,
    pub public_service: String,
    pub public_port: i64,
    pub services: Vec<EnvService>,
    /// Info: (20261219 - Luphia) GPU 服務分到的卡（ADR 0047）
    pub gpus: Vec<GpuAssign>,
    /// Info: (20261219 - Luphia) 所屬專案的名稱（M7-63，後台節點頁）
    pub project_name: Option<String>,
    pub created_by: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(sqlx::FromRow)]
struct Row {
    subdomain: String,
    project: Option<String>,
    commit_sha: Option<String>,
    running_commit: Option<String>,
    deployed_at: Option<i64>,
    stage: Option<String>,
    hostname: String,
    kind: String,
    node: String,
    subnet_index: i64,
    status: String,
    error: Option<String>,
    public_service: String,
    public_port: i64,
    services: String,
    gpus: String,
    project_name: Option<String>,
    created_by: String,
    created_at: i64,
    updated_at: i64,
}

impl From<Row> for Environment {
    fn from(r: Row) -> Self {
        Self {
            services: serde_json::from_str(&r.services).unwrap_or_default(),
            gpus: serde_json::from_str(&r.gpus).unwrap_or_default(),
            project_name: r.project_name,
            subdomain: r.subdomain,
            project: r.project,
            commit_sha: r.commit_sha,
            running_commit: r.running_commit,
            deployed_at: r.deployed_at,
            stage: r.stage,
            hostname: r.hostname,
            kind: r.kind,
            node: r.node,
            subnet_index: r.subnet_index,
            status: r.status,
            error: r.error,
            public_service: r.public_service,
            public_port: r.public_port,
            created_by: r.created_by,
            created_at: r.created_at,
            updated_at: r.updated_at,
        }
    }
}

const COLUMNS: &str = "subdomain, project, commit_sha, running_commit, deployed_at, stage, hostname, kind, node, subnet_index, status, error, public_service, public_port, services, gpus, \
     (SELECT name FROM projects WHERE projects.id = environments.project) AS project_name, created_by, created_at, updated_at";

pub(crate) async fn get(s: &AppState, subdomain: &str) -> ApiResult<Environment> {
    let row: Option<Row> = sqlx::query_as(&format!("SELECT {COLUMNS} FROM environments WHERE subdomain = ?"))
        .bind(subdomain)
        .fetch_optional(&s.db)
        .await?;
    Ok(row.ok_or(ApiError::NotFound)?.into())
}

pub async fn list(s: &AppState, me: &CurrentUser) -> ApiResult<Vec<Environment>> {
    me.require_admin()?;
    let rows: Vec<Row> = sqlx::query_as(&format!("SELECT {COLUMNS} FROM environments ORDER BY created_at DESC"))
        .fetch_all(&s.db)
        .await?;
    Ok(rows.into_iter().map(Into::into).collect())
}

#[derive(Debug, Deserialize)]
pub struct EnvInput {
    pub kind: String,
    pub compose_yaml: String,
    pub public_service: String,
    pub public_port: i64,
    pub node_id: Option<String>,
}

/// Info: (20261219 - Luphia) 重新計算節點的已配置量（環境合計）
pub(crate) async fn refresh_assigned(s: &AppState, node: &str) -> ApiResult<()> {
    // Info: (20261231 - Luphia) FR-ENV-06 重算時保留執行中的備份工作容器預算。
    sqlx::query(
        "WITH reserved AS (SELECT COUNT(*) AS workers, COALESCE(SUM(reserved_bytes),0) AS worker_mem FROM backup_jobs WHERE node=?1 AND finished_at IS NULL)
         UPDATE nodes SET assigned_cpu = (SELECT COALESCE(SUM(cpu_millis), 0) FROM environments WHERE node = ?1) + (SELECT workers*1000 FROM reserved),
         assigned_mem = (SELECT COALESCE(SUM(memory_bytes), 0) FROM environments WHERE node = ?1) + (SELECT worker_mem FROM reserved) WHERE id = ?1",
    )
    .bind(node)
    .execute(&s.db)
    .await?;
    Ok(())
}

// Info: (20270102 - Luphia) FR-OPS-51、FR-ENV-24 新舊環境共用同一份即時占用與保留額度。
#[derive(sqlx::FromRow)]
pub(super) struct Capacity {
    node: String,
    used_cpu: i64,
    used_mem: i64,
    reserve_cpu: i64,
    reserve_mem: i64,
    pub pinned: bool,
}

impl Capacity {
    pub(super) fn candidate(&self, n: &Node) -> Candidate {
        Candidate {
            id: n.id.clone(),
            owner: n.owner.clone(),
            status: NodeStatus::parse(&n.status).unwrap_or(NodeStatus::Offline),
            allocatable: n.allocatable.minus(Resources {
                cpu_millis: self.reserve_cpu.max(0) as u64,
                memory_bytes: self.reserve_mem.max(0) as u64,
            }),
            allocated: Resources {
                cpu_millis: n.allocated.cpu_millis.max(self.used_cpu.max(0) as u64),
                memory_bytes: n.allocated.memory_bytes.max(self.used_mem.max(0) as u64),
            },
        }
    }
}

pub(super) async fn capacity(s: &AppState, node: &str) -> ApiResult<Capacity> {
    Ok(sqlx::query_as("SELECT * FROM placement_capacity WHERE node=?")
        .bind(node)
        .fetch_one(&s.db)
        .await?)
}

/// Info: (20261219 - Luphia) 平臺節點中通過自我檢查者（FR-OPS-12）；可限定節點；`build` 時另需建置環境（ADR 0018）
async fn candidates(s: &AppState, only: Option<&str>, build: bool, gpu: bool, segment: Option<&str>) -> ApiResult<Vec<(Candidate, Node)>> {
    // Info: (20270101 - Luphia) FR-OPS-51 一般工作不能占用固定主機為下次驗證預留的容量。
    let rows: Vec<Capacity> = sqlx::query_as(
        "SELECT c.* FROM placement_capacity c
         JOIN nodes n ON n.id=c.node WHERE n.owner IS NULL ORDER BY n.id",
    )
    .fetch_all(&s.db)
    .await?;
    let mut out = Vec::new();
    for capacity in rows {
        if only.is_some_and(|o| o != capacity.node) {
            continue;
        }
        let n = get_node(s, &capacity.node).await?;
        // Info: (20261219 - Luphia) FR-OPS-19：有直連 IP 的環境只能排在同一個網段群組
        if segment.is_some_and(|g| n.segment.as_deref() != Some(g)) {
            continue;
        }
        if !n.specs.isolation || (build && !n.specs.buildkit) || (gpu && !n.specs.gpu_ready) || !s.agents.is_connected(&n.id) {
            continue;
        }
        // Info: (20261219 - Luphia) ADR 0051：更新中的節點不接新工作
        if super::upgrade::upgrading(s, &n.id).await? {
            continue;
        }
        out.push((capacity.candidate(&n), n));
    }
    Ok(out)
}

/// Info: (20261219 - Luphia) 調度保留量
pub(crate) fn need_for(services: usize) -> Resources {
    let n = services as u64;
    Resources {
        cpu_millis: PER_SERVICE.cpu_millis * n,
        memory_bytes: PER_SERVICE.memory_bytes * n,
    }
}

/// Info: (20261219 - Luphia) 排程結果：節點、網段索引、GPU 服務分到的卡（ADR 0047）
#[derive(Debug, Clone)]
pub(crate) struct Placed {
    pub node: String,
    pub index: i64,
    pub gpus: Vec<GpuAssign>,
}

/// Info: (20261219 - Luphia) 選節點並配置網段索引（M4-10）；有 GPU 服務時只選 GPU 就緒、每個服務都放得進某一張卡的節點（ADR 0022、0047）
pub(crate) async fn place(s: &AppState, need: Resources, only: Option<&str>, build: bool, gpu: &GpuReq<'_>) -> ApiResult<Placed> {
    place_in(s, need, only, build, gpu, None).await
}

// Info: (20261231 - Luphia) FR-OPS-48
fn tpm_shortfall(need: Resources, free: Resources) -> String {
    format!(
        "指定 TPM 節點容量不足。需要 CPU {} m、記憶體 {} MiB，可用 CPU {} m、記憶體 {} MiB。原服務保留，請調整驗證資源或增加容量。",
        need.cpu_millis,
        need.memory_bytes.div_ceil(1 << 20),
        free.cpu_millis,
        free.memory_bytes >> 20
    )
}

#[test]
fn pinned_capacity_reason() {
    let resource = |cpu_millis| Resources {
        cpu_millis,
        memory_bytes: 1 << 30,
    };
    let msg = tpm_shortfall(resource(750), resource(1800).minus(resource(1250)));
    assert!(msg.contains("750 m") && msg.contains("550 m") && msg.contains("1024 MiB"));
}

/// Info: (20261220 - Luphia) FR-CI-09 節點親和性不放寬容量、隔離或 GPU 條件。
pub(crate) async fn place_near(
    s: &AppState,
    need: Resources,
    preferred: Option<&str>,
    gpu: &GpuReq<'_>,
    tpm: bool,
    required: Option<&str>,
    verification: bool,
) -> ApiResult<Placed> {
    // Info: (20261228 - Luphia) FR-OPS-41
    if tpm {
        let mut nodes = candidates(s, required, true, false, None).await?;
        nodes.sort_by_key(|(c, _)| Some(c.id.as_str()) != preferred);
        for (mut c, n) in nodes {
            if n.specs.capabilities.iter().any(|v| v == caloud_core::agent::CAP_TPM) {
                // Info: (20261231 - Luphia) FR-OPS-48 Preserve the pinned node's actual rejection.
                if required.is_some() {
                    // Info: (20270101 - Luphia) FR-OPS-51 只有指定節點的驗證可動用保留額度。
                    if verification {
                        c.allocatable = n.allocatable;
                    }
                    let free = c.allocatable.minus(c.allocated);
                    if !free.fits(need) {
                        return Err(ApiError::Conflict(tpm_shortfall(need, free)));
                    }
                    return select_available(s, vec![(c, n)], need, true, gpu, None).await;
                }
                match place(s, need, Some(&c.id), true, gpu).await {
                    Err(ApiError::Conflict(_)) => continue,
                    result => return result,
                }
            }
        }
        return Err(ApiError::Conflict("沒有具備 TPM 封存能力且容量足夠的節點。".into()));
    }
    if let Some(node) = preferred {
        match place(s, need, Some(node), true, gpu).await {
            Err(ApiError::Conflict(_)) => {}
            other => return other,
        }
    }
    place(s, need, None, true, gpu).await
}

/// Info: (20261219 - Luphia) 同 [`place`]；`segment` 有值時只選這個網段群組的節點（FR-OPS-19，ADR 0042）
pub(crate) async fn place_in(
    s: &AppState,
    need: Resources,
    only: Option<&str>,
    build: bool,
    gpu: &GpuReq<'_>,
    segment: Option<&str>,
) -> ApiResult<Placed> {
    place_skip(s, need, only, build, gpu, segment, None).await
}

/// Info: (20261219 - Luphia) 同 [`place_in`]；`skip` 有值時不選這個節點（FR-ENV-24：原節點放不下，找其他節點）
pub(crate) async fn place_skip(
    s: &AppState,
    need: Resources,
    only: Option<&str>,
    build: bool,
    gpu: &GpuReq<'_>,
    segment: Option<&str>,
    skip: Option<&str>,
) -> ApiResult<Placed> {
    let mut all = candidates(s, only, build, gpu.any(), segment).await?;
    all.retain(|(c, _)| skip != Some(c.id.as_str()));
    select_available(s, all, need, build, gpu, segment).await
}

async fn select_available(
    s: &AppState,
    all: Vec<(Candidate, Node)>,
    need: Resources,
    build: bool,
    gpu: &GpuReq<'_>,
    segment: Option<&str>,
) -> ApiResult<Placed> {
    // Info: (20261219 - Luphia) ADR 0047：每個 GPU 服務都要放得進某一張卡
    let mut fits: Vec<(Candidate, Vec<GpuAssign>)> = Vec::new();
    for (c, n) in &all {
        if !gpu.any() {
            fits.push((c.clone(), vec![]));
            continue;
        }
        let cards = super::gpu::cards(s, &n.id, &n.specs, gpu.exclude).await?;
        if let Some(a) = assign_gpus(&cards, &gpu.needs) {
            fits.push((c.clone(), a));
        }
    }
    if gpu.any() && !all.is_empty() && fits.is_empty() {
        let largest = all.iter().flat_map(|(_, n)| n.specs.gpus.iter().map(|g| g.capacity_mb())).max();
        return Err(ApiError::Conflict(super::gpu::no_fit(&gpu.needs, largest)));
    }
    let mut nodes: Vec<Candidate> = fits.iter().map(|(c, _)| c.clone()).collect();
    loop {
        let node = choose_node(&nodes, need, Target::Platform)
        .ok_or_else(|| {
            ApiError::Conflict(if let Some(g) = segment {
                format!("網段群組「{g}」沒有可用的 Runner 節點：這個環境有直連的專屬 IP，只能排在同一個群組中在線、通過自我檢查且容量足夠的節點。")
            } else if gpu.any() {
                "沒有可用 GPU 的 Runner 節點：需要在線、通過自我檢查（含 GPU 檢查）、顯示記憶體與容量足夠的平臺節點。".into()
            } else if build {
                "沒有可用的 Runner 節點：需要在線、通過自我檢查、已安裝建置環境且容量足夠的平臺節點。".into()
            } else {
                "沒有可用的 Runner 節點：需要在線、通過自我檢查且容量足夠的平臺節點。".into()
            })
        })?
        .id
        .clone();
        match free_index(s, &node).await {
            Ok(index) => {
                let gpus = fits.into_iter().find(|(c, _)| c.id == node).map(|(_, a)| a).unwrap_or_default();
                return Ok(Placed { node, index, gpus });
            }
            Err(ApiError::Conflict(_)) if nodes.len() > 1 => nodes.retain(|c| c.id != node),
            Err(e) => return Err(e),
        }
    }
}

/// Info: (20261219 - Luphia) 節點上第一個未使用的環境網段索引
pub(crate) async fn free_index(s: &AppState, node: &str) -> ApiResult<i64> {
    available_index(s, node, &[]).await
}

async fn available_index(s: &AppState, node: &str, skip: &[u16]) -> ApiResult<i64> {
    let occupied = s.agents.occupied_subnets(node);
    let used: Vec<i64> = sqlx::query_scalar("SELECT subnet_index FROM environments WHERE node = ? ORDER BY subnet_index")
        .bind(node)
        .fetch_all(&s.db)
        .await?;
    (0..=i64::from(MAX_ALLOC_INDEX))
        .find(|i| used.binary_search(i).is_err() && occupied.binary_search(&(*i as u16)).is_err() && !skip.contains(&(*i as u16)))
        .ok_or_else(|| ApiError::Conflict("這個節點的環境網段已用完。".into()))
}

// Info: (20261219 - Luphia) FR-CI-08：只改派同節點尚未上線的環境，舊回應或並行占用不會覆寫原配置。
pub(crate) async fn reassign(s: &AppState, node: &str, env_id: &str, attempted: &[u16]) -> ApiResult<Option<u16>> {
    if !(1..=2).contains(&attempted.len()) || attempted.iter().any(|&i| i > MAX_ALLOC_INDEX) {
        return Ok(None);
    }
    let previous = attempted[attempted.len() - 1];
    let index = available_index(s, node, attempted).await?;
    let n = sqlx::query(
        "UPDATE OR IGNORE environments SET subnet_index = ?, updated_at = ?
        WHERE node = ? AND subdomain = ? AND subnet_index = ?
        AND status = 'deploying' AND running_commit IS NULL AND public_ip IS NULL AND services = '[]'
        AND (kind != 'verify' OR EXISTS (SELECT 1 FROM verifications
            WHERE env = environments.subdomain AND node = environments.node AND status = 'running'))",
    )
    .bind(index)
    .bind(now())
    .bind(node)
    .bind(env_id)
    .bind(i64::from(previous))
    .execute(&s.db)
    .await?
    .rows_affected();
    Ok((n == 1).then_some(index as u16))
}

/// Info: (20261219 - Luphia) FR-OPS-13：開出環境
pub async fn create(s: &AppState, me: &CurrentUser, input: EnvInput) -> ApiResult<Environment> {
    me.require_admin()?;
    let kind = EnvKind::parse(&input.kind).ok_or_else(|| bad("kind 需為 production、staging 或 verify。"))?;
    if input.compose_yaml.len() > 256 * 1024 {
        return Err(bad("compose 過長（上限 256 KB）。"));
    }
    if caloud_orchestrator::policy::requires_tpm(&input.compose_yaml).map_err(|e| bad(e.to_string()))? {
        return Err(bad("TPM 限已核准的正式專案。"));
    }
    let compose = validate_with(&input.compose_yaml, Policy::platform(0)).map_err(|e| bad(e.to_string()))?;
    sandbox::check_image_only(&compose).map_err(bad)?;
    if !compose.services.contains(&input.public_service) {
        return Err(bad(format!("compose 中沒有服務 `{}`。", input.public_service)));
    }
    if !(1..=65535).contains(&input.public_port) {
        return Err(bad("public_port 需介於 1 到 65535。"));
    }
    let need = need_for(compose.services.len());
    let gpu = GpuReq {
        needs: super::gpu::needs(&compose).map_err(bad)?,
        ..GpuReq::default()
    };
    let Placed { node, index, gpus } = place(s, need, input.node_id.as_deref(), false, &gpu).await?;
    let (subdomain, hostname) = new_env_id(s, kind).await?;
    let t = now();
    sqlx::query(
        "INSERT INTO environments (subdomain, hostname, kind, node, subnet_index, compose, public_service, public_port, cpu_millis, memory_bytes, status, created_by, created_at, updated_at, gpus, pinned_tpm) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'deploying', ?, ?, ?, ?, 0)",
    )
    .bind(&subdomain)
    .bind(&hostname)
    .bind(kind.as_str())
    .bind(&node)
    .bind(index)
    .bind(&input.compose_yaml)
    .bind(&input.public_service)
    .bind(input.public_port)
    .bind(need.cpu_millis as i64)
    .bind(need.memory_bytes as i64)
    .bind(&me.0.account)
    .bind(t)
    .bind(t)
    .bind(super::gpu::to_json(&gpus))
    .execute(&s.db)
    .await?;
    refresh_assigned(s, &node).await?;
    s.agents.send(
        &node,
        ServerMsg::Deploy {
            env: Box::new(EnvSpec {
                switch_id: String::new(),
                switch_path: String::new(),
                published_ip: String::new(),
                id: subdomain.clone(),
                kind: kind.as_str().into(),
                compose: input.compose_yaml.clone(),
                subnet_index: index as u16,
                public_service: input.public_service.clone(),
                source: None,
                build: None,
                release: vec![],
                vars: vec![],
                platform_vars: vec![],
                limits: vec![],
                strategy: String::new(),
                public_port: 0,
                gpus,
                prebuilt: vec![],
            }),
        },
    );
    audit(
        &s.db,
        Some(&me.0.account),
        "env_create",
        Some(&subdomain),
        me.audit_detail(Some(&hostname)).as_deref(),
    )
    .await;
    get(s, &subdomain).await
}

/// Info: (20261219 - Luphia) FR-OPS-13：刪除環境；節點在線時請 agent 清除，否則直接移除紀錄
pub async fn delete(s: &AppState, me: &CurrentUser, subdomain: &str) -> ApiResult<()> {
    me.require_admin()?;
    let env = get(s, subdomain).await?;
    destroy(s, &env).await?;
    audit(
        &s.db,
        Some(&me.0.account),
        "env_delete",
        Some(subdomain),
        me.audit_detail(Some(&env.hostname)).as_deref(),
    )
    .await;
    Ok(())
}

/// Info: (20261219 - Luphia) 請 agent 清除環境；節點離線時直接移除紀錄。專案關聯一併解除（專案可隨即刪除）
pub(crate) async fn destroy(s: &AppState, env: &Environment) -> ApiResult<()> {
    super::backup::ensure_idle(s, &env.subdomain).await?;
    if s.agents.is_connected(&env.node) {
        request_destroy(s, env).await?;
    } else {
        remove(s, env).await?;
    }
    reload_routes(s).await;
    Ok(())
}

// Info: (20261219 - Luphia) FR-CI-08：驗證清理即使恰好斷線也不能直接釋放網段。
pub(crate) async fn request_destroy(s: &AppState, env: &Environment) -> ApiResult<()> {
    let changed = sqlx::query(
        "UPDATE environments SET status = 'destroying', project = NULL, updated_at = ? WHERE subdomain = ?
        AND writer_previous IS NULL AND writer_hold IS NULL
        AND NOT EXISTS(SELECT 1 FROM backup_jobs WHERE env=environments.subdomain AND finished_at IS NULL)",
    )
    .bind(now())
    .bind(&env.subdomain)
    .execute(&s.db)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(ApiError::Conflict("環境已變更或正在備份。".into()));
    }
    s.agents.send(
        &env.node,
        ServerMsg::Destroy {
            env_id: env.subdomain.clone(),
        },
    );
    Ok(())
}

pub(crate) async fn remove(s: &AppState, env: &Environment) -> ApiResult<()> {
    sqlx::query("DELETE FROM deploy_logs WHERE env = ?")
        .bind(&env.subdomain)
        .execute(&s.db)
        .await?;
    sqlx::query("DELETE FROM environments WHERE subdomain = ?")
        .bind(&env.subdomain)
        .execute(&s.db)
        .await?;
    refresh_assigned(s, &env.node).await
}

pub(crate) async fn reload_routes(s: &AppState) {
    if let Err(e) = s.routes.reload(&s.db).await {
        tracing::error!(error = %e, "route reload failed");
    }
    // Info: (20261219 - Luphia) ADR 0042：服務 IP 或環境所在節點改變後，直連 IP 的清單跟著更新
    super::ips::push_nodes(s).await;
}

/// Info: (20261219 - Luphia) agent 回報（只接受該節點上的環境）
pub(crate) async fn report(
    s: &AppState,
    node: &str,
    env_id: &str,
    status: &str,
    stage: Option<String>,
    error: Option<String>,
    services: Vec<EnvService>,
) -> ApiResult<()> {
    // Info: (20261219 - Luphia) ADR 0049：遷移中等待原節點停止的回應，不更新環境狀態
    let key = format!("env:{env_id}@{node}");
    if s.agents.deliver(
        &key,
        node,
        caloud_core::agent::AgentMsg::EnvStatus {
            env_id: env_id.into(),
            status: status.into(),
            stage: stage.clone(),
            error: error.clone(),
            services: services.clone(),
        },
    ) {
        return Ok(());
    }
    let env = match get(s, env_id).await {
        Ok(e) if e.node == node => e,
        _ => {
            tracing::warn!(%node, %env_id, "status for unknown environment");
            return Ok(());
        }
    };
    let t = now();
    match (status, stage.as_deref()) {
        // Info: (20261219 - Luphia) ADR 0026：暫停、恢復
        ("paused", _) => {
            sqlx::query("UPDATE environments SET error = NULL, updated_at = ? WHERE subdomain = ? AND status IN ('paused', 'sleeping')")
                .bind(t)
                .bind(env_id)
                .execute(&s.db)
                .await?;
        }
        ("resumed", _) => {
            sqlx::query(
                "UPDATE environments SET status = 'running', error = NULL, updated_at = ?1, last_request_at = ?1 WHERE subdomain = ?2 AND status IN ('resuming', 'waking')",
            )
            .bind(t)
            .bind(env_id)
            .execute(&s.db)
            .await?;
        }
        ("failed", Some(st @ ("pause" | "resume"))) => {
            let err: String = error.unwrap_or_else(|| "操作失敗".into()).chars().take(2000).collect();
            // Info: (20261219 - Luphia) 暫停失敗：仍在執行；恢復失敗：維持暫停
            // Info: (20261219 - Luphia) staging 休眠、喚醒（ADR 0032）同理
            let pairs: &[(&str, &str)] = if st == "pause" {
                &[("paused", "running"), ("sleeping", "running")]
            } else {
                &[("resuming", "paused"), ("waking", "sleeping")]
            };
            for (from, to) in pairs {
                sqlx::query("UPDATE environments SET status = ?, error = ?, updated_at = ? WHERE subdomain = ? AND status = ?")
                    .bind(to)
                    .bind(format!("{}失敗：{err}", if st == "pause" { "暫停" } else { "恢復" }))
                    .bind(t)
                    .bind(env_id)
                    .bind(from)
                    .execute(&s.db)
                    .await?;
            }
        }
        _ => report_deploy(s, &env, env_id, status, stage, error, services, t).await?,
    }
    reload_routes(s).await;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn report_deploy(
    s: &AppState,
    env: &Environment,
    env_id: &str,
    status: &str,
    stage: Option<String>,
    error: Option<String>,
    services: Vec<EnvService>,
    t: i64,
) -> ApiResult<()> {
    match status {
        "destroyed" => remove(s, env).await?,
        // Info: (20261219 - Luphia) ADR 0018：階段變更；先停後啟進入 start 時舊版停止，路由暫時移除；
        // Info: (20261219 - Luphia) 藍綠（ADR 0031）時舊版持續服務，維持 running
        "deploying" => {
            let Some(stage) = stage.filter(|x| STAGES.contains(&x.as_str())) else {
                return Ok(());
            };
            let blue_green = deploy_strategy(s, env_id).await? == STRATEGY_BLUE_GREEN;
            sqlx::query(
                "UPDATE environments SET stage = ?1, status = CASE WHEN ?1 = 'start' AND NOT ?4 THEN 'deploying' ELSE status END, updated_at = ?2 \
                 WHERE subdomain = ?3 AND status IN ('deploying', 'running') AND error IS NULL",
            )
            .bind(&stage)
            .bind(t)
            .bind(env_id)
            .bind(blue_green)
            .execute(&s.db)
            .await?;
            if stage != "start" {
                return Ok(());
            }
        }
        "running" => {
            let ip = services.iter().find(|x| x.name == env.public_service).map(|x| x.ip.clone());
            let svc = serde_json::to_string(&services).unwrap_or_else(|_| "[]".into());
            // Info: (20261219 - Luphia) 專案的環境先做健康檢查，通過後才 running（ADR 0018）；支援切換確認的藍綠槽先暫存候選入口（FR-ENV-25）
            let checked = env.project.is_some();
            let blue_green = checked && env.status == "running" && deploy_strategy(s, env_id).await? == STRATEGY_BLUE_GREEN;
            // Info: (20270101 - Luphia) FR-ENV-26 以原子更新回傳該次核准查核的編號，不能讓延遲任務套用到另一槽。
            let accepted = sqlx::query_scalar::<_, Option<String>>(
                "UPDATE environments SET status = ?1, stage = CASE WHEN project IS NULL THEN stage ELSE 'health' END, error = NULL, \
                 candidate_ip = CASE WHEN switch_id IS NOT NULL THEN ?2 END, candidate_services = CASE WHEN switch_id IS NOT NULL THEN ?3 END, \
                 public_ip = CASE WHEN switch_id IS NULL THEN ?2 ELSE public_ip END, services = CASE WHEN switch_id IS NULL THEN ?3 ELSE services END, \
                 updated_at = ?4 WHERE subdomain = ?5 AND (status = 'deploying' OR (status = 'running' AND stage = 'start')) AND (writer_previous IS NULL OR writer_hold=switch_id) RETURNING switch_id",
            )
            .bind(if checked && !blue_green { "deploying" } else { "running" })
            .bind(&ip)
            .bind(svc)
            .bind(t)
            .bind(env_id)
            .fetch_optional(&s.db)
            .await?;
            if let (true, Some(switch_id), Some(ip)) = (checked, accepted, ip) {
                super::deploy::spawn_health(s.clone(), env.clone(), format!("{ip}:{}", env.public_port), switch_id);
            }
        }
        _ => {
            let err: String = error.unwrap_or_else(|| "部署失敗".into()).chars().take(2000).collect();
            // Info: (20261219 - Luphia) 取得原始碼、建置、發布前任務失敗時，舊版仍在執行（ADR 0018）；藍綠的 start 失敗也是（ADR 0031）
            let keep = env.status == "running" && matches!(stage.as_deref(), Some("fetch" | "build" | "release" | "start"));
            if let Err(e) = super::writer::restored(s, &env.node, env_id, "").await {
                tracing::warn!(error=%e, "cannot restore previous deployment settings");
            }
            sqlx::query(
                "UPDATE environments SET status = ?, stage = COALESCE(?, stage), error = ?, updated_at = ?,
              slot_published=CASE WHEN slot_cleanup=switch_id THEN 0 ELSE slot_published END WHERE subdomain = ?",
            )
            .bind(if keep { "running" } else { "failed" })
            .bind(&stage)
            .bind(&err)
            .bind(t)
            .bind(env_id)
            .execute(&s.db)
            .await?;
            // Info: (20261219 - Luphia) ADR 0023：部署紀錄與 GitHub Deployments
            if env.project.is_some() {
                super::deploy::finish(s, env_id, false, stage.as_deref().or(env.stage.as_deref()), Some(&err), keep).await;
            }
        }
    }
    Ok(())
}

/// Info: (20261219 - Luphia) 環境進行中部署的策略（ADR 0031）；沒有紀錄時為空字串
async fn deploy_strategy(s: &AppState, env_id: &str) -> ApiResult<String> {
    Ok(sqlx::query_scalar::<_, Option<String>>(
        "SELECT strategy FROM deployments WHERE env = ? AND status = 'in_progress' ORDER BY created_at DESC, rowid DESC LIMIT 1",
    )
    .bind(env_id)
    .fetch_optional(&s.db)
    .await?
    .flatten()
    .unwrap_or_default())
}

/// Info: (20261219 - Luphia) 部署 log（ADR 0018 §3）：只接受該節點上的環境；每個環境保留最近 2000 行
pub(crate) async fn add_log(s: &AppState, node: Option<&str>, env_id: &str, stage: &str, line: &str) -> ApiResult<()> {
    if !STAGES.contains(&stage) {
        return Ok(());
    }
    let owner: Option<String> = sqlx::query_scalar("SELECT node FROM environments WHERE subdomain = ?")
        .bind(env_id)
        .fetch_optional(&s.db)
        .await?;
    if owner.is_none() || node.is_some_and(|n| owner.as_deref() != Some(n)) {
        return Ok(());
    }
    let line: String = line.chars().take(500).collect();
    sqlx::query("INSERT INTO deploy_logs (env, stage, line, at) VALUES (?, ?, ?, ?)")
        .bind(env_id)
        .bind(stage)
        .bind(line)
        .bind(now())
        .execute(&s.db)
        .await?;
    // Info: (20261220 - Luphia) FR-CI-09 不以全域行號取餘數，避免交錯部署使單一環境無法清理。
    sqlx::query(
        "DELETE FROM deploy_logs WHERE env = ?1 AND id <= (SELECT id FROM deploy_logs WHERE env = ?1 ORDER BY id DESC LIMIT 1 OFFSET 2000)",
    )
    .bind(env_id)
    .execute(&s.db)
    .await?;
    Ok(())
}
