//! Info: (20261219 - Luphia) Admin 把環境遷移到指定的 Runner 節點（FR-OPS-22、FR-OPS-23，[ADR 0048](../../../../docs/adr/0048-admin-migrate.md)、
//! Info: (20261219 - Luphia) [ADR 0049](../../../../docs/adr/0049-stateful-migration.md)）：先預檢（阻擋／警示），有警示時須 Admin 確認；
//! Info: (20261219 - Luphia) 之後帶著 volume 與建置映像遷移：準備 → 預同步 → 凍結 → 最後同步 → 比對 → 啟動 → 切換，切換前任何失敗回到原節點。
use super::admin::{get_node, Node};
use super::deploy::{self, Target};
use super::environments::{self as envs, Environment};
use crate::error::{ApiError, ApiResult};
use crate::{AppState, CurrentUser};
use caloud_core::agent::{built_image_tag, AgentMsg, GpuAssign, ServerMsg, SizedItem, TransferItem, TransferRole, TransferSpec};
use caloud_core::db::audit;
use caloud_core::model::MoveProgress;
use caloud_core::model::Project;
use caloud_core::now;
use caloud_core::placement::assign_gpus_forced;
use caloud_core::subdomain::EnvKind;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Issue {
    pub code: &'static str,
    pub text: String,
}

pub(super) fn issue(code: &'static str, text: impl Into<String>) -> Issue {
    Issue { code, text: text.into() }
}

/// Info: (20261219 - Luphia) 預檢結果（`GET …/migrate`）
#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub env: String,
    pub from: String,
    pub to: String,
    pub blockers: Vec<Issue>,
    pub warnings: Vec<Issue>,
    pub gpus: Vec<GpuAssign>,
    /// Info: (20261219 - Luphia) 原節點上的 volume 與建置映像（ADR 0049）
    pub volumes: Vec<SizedItem>,
    pub images: Vec<SizedItem>,
    pub total_bytes: u64,
    /// Info: (20261219 - Luphia) 是否在服務運作中先預同步（合計 1 GB 以上）
    pub presync: bool,
    /// Info: (20261219 - Luphia) 同網段群組直傳
    pub direct: bool,
    /// Info: (20261219 - Luphia) 估計停機秒數
    pub downtime_secs: u64,
}

/// Info: (20261219 - Luphia) 預檢與執行共用的內容
struct Plan {
    check: Check,
    env: Environment,
    target: Option<(Project, Target, EnvKind)>,
}

pub(super) fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / (1u64 << 30) as f64)
}

/// Info: (20261219 - Luphia) 遷移前預檢；環境或節點不存在回 404
async fn plan(s: &AppState, sub: &str, node_id: &str) -> ApiResult<Plan> {
    let e = envs::get(s, sub).await?;
    let to = get_node(s, node_id).await?;
    let from_name: String = sqlx::query_scalar("SELECT name FROM nodes WHERE id = ?")
        .bind(&e.node)
        .fetch_optional(&s.db)
        .await?
        .unwrap_or_else(|| e.node.clone());
    let mut blockers = Vec::new();
    if super::deploy::bound_tpm(s, sub).await? {
        blockers.push(issue("tpm", "TPM 封存環境不可搬移。"));
    }
    let mut warnings = Vec::new();
    let mut gpus = Vec::new();

    if e.node == to.id {
        blockers.push(issue("same_node", "環境已經在這個節點上。"));
    }
    let kind = match (e.project.as_deref(), EnvKind::parse(&e.kind)) {
        (Some(_), Some(k @ (EnvKind::Production | EnvKind::Staging))) => Some(k),
        _ => {
            blockers.push(issue("kind", "只能遷移專案的 production 或 staging 環境。"));
            None
        }
    };
    if to.owner.is_some() {
        blockers.push(issue("target_owner", "目標是用戶自有設備，只能遷移到平臺節點。"));
    }
    if to.status != "active" || !s.agents.is_connected(&to.id) {
        blockers.push(issue(
            "target_offline",
            format!("目標節點 {} 不在線或沒有啟用（{}）。", to.name, to.status),
        ));
    }
    if !to.specs.isolation || !to.specs.buildkit {
        blockers.push(issue(
            "target_check",
            format!("目標節點 {} 沒有通過自我檢查或沒有建置環境。", to.name),
        ));
    }
    let busy = match e.status.as_str() {
        "paused" | "resuming" => Some("專案已暫停，請先恢復再遷移。"),
        "sleeping" | "waking" => Some("staging 休眠中，請先喚醒再遷移。"),
        "destroying" => Some("環境正在刪除。"),
        _ if deploy::in_progress(&e) => Some("部署進行中，請等這次完成。"),
        _ => None,
    };
    if let Some(b) = busy {
        blockers.push(issue("busy", b));
    }
    if let Some(g) = super::ips::segment_for_env(s, &e.subdomain).await? {
        if to.segment.as_deref() != Some(g.as_str()) {
            blockers.push(issue(
                "segment",
                format!("環境有直連的專屬 IP，只能遷移到網段群組「{g}」的節點；請先解除 IP 或改選同群組的節點。"),
            ));
        }
    }
    if e.node != to.id {
        if let Err(ApiError::Conflict(m)) = envs::free_index(s, &to.id).await {
            blockers.push(issue("subnet", m));
        }
    }

    // Info: (20261219 - Luphia) 以上線的版本與當時的設定重建（同自動搬移，ADR 0039）
    let mut target = None;
    if let (Some(k), Some(pid)) = (kind, e.project.as_deref()) {
        match load_target(s, pid, &e).await {
            Ok((p, t)) => target = Some((p, t, k)),
            Err(m) => blockers.push(issue("config", m)),
        }
    }
    if let Some((_, t, _)) = &target {
        if !t.gpu.is_empty() && !to.specs.gpu_ready {
            blockers.push(issue(
                "target_gpu",
                format!("環境有 GPU 服務，目標節點 {} 的 GPU 沒有就緒。", to.name),
            ));
        } else if !t.gpu.is_empty() {
            let cards = super::gpu::cards(s, &to.id, &to.specs, super::gpu::Exclude::default()).await?;
            match assign_gpus_forced(&cards, &t.gpu) {
                None => blockers.push(issue("target_gpu", format!("目標節點 {} 沒有回報任何 GPU。", to.name))),
                Some((a, over)) => {
                    if over {
                        warnings.push(issue(
                            "gpu_memory",
                            format!(
                                "目標節點沒有一張卡放得下 {}；遷移後會與其他服務共用超額的卡，可能因顯示記憶體不足而失敗。",
                                super::gpu::describe(&t.gpu)
                            ),
                        ));
                    }
                    gpus = a;
                }
            }
        }
        if caloud_orchestrator::policy::requires_tpm(&t.compose).unwrap_or(true) {
            blockers.push(issue("tpm_target", "禁止遷移至 TPM 身分。"));
        }
        if compose_uses_env_file(&t.compose) {
            blockers.push(issue("config", "compose 使用 env_file（儲存庫內的檔案），帶資料遷移目前不支援。"));
        }
        // Info: (20270102 - Luphia) FR-ENV-24、FR-OPS-51 遷移目的地和自動選點使用相同餘裕。
        let capacity = envs::capacity(s, &to.id).await?;
        let candidate = capacity.candidate(&to);
        let free = candidate.allocatable.minus(candidate.allocated);
        if e.node != to.id && !free.fits(t.need) {
            let issues = if capacity.pinned { &mut blockers } else { &mut warnings };
            issues.push(issue(
                "capacity",
                format!(
                    "目標節點的可配置量不足：需要 {}m CPU、{}，剩 {}m、{}；遷移後超額配置。",
                    t.need.cpu_millis,
                    gb(t.need.memory_bytes),
                    free.cpu_millis,
                    gb(free.memory_bytes)
                ),
            ));
        }
    }
    let source_online = s.agents.is_connected(&e.node);
    if !source_online {
        blockers.push(issue("source_offline", format!("原節點 {from_name} 離線，讀不到資料，不能遷移。")));
    }
    if running_migration(s).await?.is_some_and(|m| m != e.subdomain) {
        blockers.push(issue("busy", "已有其他遷移正在進行，同時只能進行一筆。"));
    } else if running_migration(s).await?.is_some() {
        blockers.push(issue("busy", "這個環境正在遷移。"));
    }
    // Info: (20261219 - Luphia) ADR 0049：原節點上的 volume 與建置映像
    let (mut volumes, mut images) = (vec![], vec![]);
    if blockers.is_empty() && source_online {
        match inspect(s, &e.node, &e.subdomain).await {
            Ok((v, i)) => (volumes, images) = (v, i),
            Err(m) => blockers.push(issue("config", format!("無法查詢原節點的資料：{m}"))),
        }
        if let Some((_, t, _)) = &target {
            let commit = e.running_commit.clone().or(e.commit_sha.clone()).unwrap_or_default();
            for svc in built_services(&t.compose) {
                let tag = built_image_tag(&e.subdomain, &svc, &commit);
                if !images.iter().any(|i| i.name == tag) {
                    blockers.push(issue(
                        "config",
                        format!("原節點找不到 `{svc}` 上線版本的映像（{tag}），請先重新部署再遷移。"),
                    ));
                }
            }
            // Info: (20261219 - Luphia) 只搬上線版本用到的映像
            let wanted: Vec<String> = built_services(&t.compose)
                .iter()
                .map(|svc| built_image_tag(&e.subdomain, svc, &commit))
                .collect();
            images.retain(|i| wanted.contains(&i.name));
        }
    }
    let total_bytes: u64 = volumes.iter().chain(&images).map(|x| x.bytes).sum();
    if total_bytes > MAX_BYTES {
        blockers.push(issue(
            "too_large",
            format!("volume 與映像合計 {}，超過單次遷移上限 200 GB。", gb(total_bytes)),
        ));
    }
    if total_bytes > 0 && to.specs.disk_free_bytes < total_bytes / 5 * 6 {
        blockers.push(issue(
            "disk",
            format!(
                "目標節點磁碟剩 {}，需要至少 {}（資料的 1.2 倍）。",
                gb(to.specs.disk_free_bytes),
                gb(total_bytes / 5 * 6)
            ),
        ));
    }
    let from_node = get_node(s, &e.node).await.ok();
    let direct = from_node
        .as_ref()
        .is_some_and(|f| f.segment.is_some() && f.segment == to.segment && f.specs.lan_addr.is_some() && to.specs.lan_addr.is_some());
    let volume_bytes: u64 = volumes.iter().map(|v| v.bytes).sum();
    let presync = volume_bytes >= PRESYNC_MIN;
    let downtime_secs = estimate_downtime(volume_bytes, presync, direct);
    if let Some(note) = unpreserved(s, &target).await {
        warnings.push(issue("unpreserved", note));
    }
    warnings.push(issue(
        "downtime",
        format!(
            "停機約 {}：原節點先停止，資料同步並在新節點啟動期間，網址顯示「服務遷移中」。{}",
            minutes(downtime_secs),
            if direct {
                "同網段群組，節點之間直接傳輸。"
            } else {
                "資料經控制面轉送。"
            }
        ),
    ));
    Ok(Plan {
        check: Check {
            env: e.subdomain.clone(),
            from: e.node.clone(),
            to: to.id.clone(),
            blockers,
            warnings,
            gpus,
            volumes,
            images,
            total_bytes,
            presync,
            direct,
            downtime_secs,
        },
        env: e,
        target,
    })
}

async fn load_target(s: &AppState, pid: &str, e: &Environment) -> Result<(Project, Target), String> {
    let p: Project = sqlx::query_as("SELECT * FROM projects WHERE id = ?")
        .bind(pid)
        .fetch_optional(&s.db)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("找不到環境所屬的專案。")?;
    let commit = e
        .running_commit
        .clone()
        .or(e.commit_sha.clone())
        .ok_or("環境還沒有部署過任何版本。")?;
    let row = match deploy::analysis_for_commit(s, pid, &commit).await {
        Ok((row, _)) => row,
        Err(_) => deploy::confirmed(s, &p).await.map_err(|e| e.to_string())?,
    };
    let t = deploy::target_for(&p, &row, commit, false).map_err(|e| e.to_string())?;
    Ok((p, t))
}

/// Info: (20261219 - Luphia) 單次遷移上限（ADR 0049）
pub(super) const MAX_BYTES: u64 = 200 * (1 << 30);
/// Info: (20261219 - Luphia) volume 合計達到這個大小才在服務運作中預同步
const PRESYNC_MIN: u64 = 1 << 30;
/// Info: (20261219 - Luphia) 沒有實測值時的傳輸速度估計（位元組／秒）
pub(super) const RELAY_BPS: u64 = 30 * (1 << 20);
const DIRECT_BPS: u64 = 100 * (1 << 20);
/// Info: (20261219 - Luphia) 停止與啟動的估計時間（秒）
const STOP_START_SECS: u64 = 90;

fn minutes(secs: u64) -> String {
    if secs < 90 {
        "1 分鐘".into()
    } else {
        format!("{} 分鐘", secs.div_ceil(60))
    }
}

/// Info: (20261219 - Luphia) 停機估計：有預同步時最後只傳變更（以一成估計），否則傳全部
fn estimate_downtime(volume_bytes: u64, presync: bool, direct: bool) -> u64 {
    let bps = if direct { DIRECT_BPS } else { RELAY_BPS };
    let bytes = if presync { volume_bytes / 10 } else { volume_bytes };
    STOP_START_SECS + bytes / bps
}

fn compose_doc(compose: &str) -> serde_yaml::Value {
    serde_yaml::from_str(compose).unwrap_or(serde_yaml::Value::Null)
}

fn compose_uses_env_file(compose: &str) -> bool {
    compose_doc(compose)["services"]
        .as_mapping()
        .is_some_and(|m| m.values().any(|v| v.get("env_file").is_some()))
}

/// Info: (20261219 - Luphia) 從儲存庫建置的服務（有 `build`）
fn built_services(compose: &str) -> Vec<String> {
    super::strategy::built_services(&compose_doc(compose))
}

/// Info: (20261219 - Luphia) 把建置的服務改成搬過來的映像（不帶 `build`）
fn prebuilt_compose(compose: &str, env_id: &str, commit: &str) -> Result<String, String> {
    let mut doc = compose_doc(compose);
    let services = doc
        .get_mut("services")
        .and_then(serde_yaml::Value::as_mapping_mut)
        .ok_or("compose 沒有 services")?;
    for (k, v) in services.iter_mut() {
        let (Some(name), Some(svc)) = (k.as_str(), v.as_mapping_mut()) else {
            continue;
        };
        if svc.remove("build").is_some() {
            svc.insert("image".into(), built_image_tag(env_id, name, commit).into());
        }
    }
    serde_yaml::to_string(&doc).map_err(|e| e.to_string())
}

/// Info: (20261219 - Luphia) 解析器提示過、但沒有掛 volume 的持久化目錄：遷移後不會保留
async fn unpreserved(s: &AppState, target: &Option<(Project, Target, EnvKind)>) -> Option<String> {
    let (_, t, _) = target.as_ref()?;
    let result: String = sqlx::query_scalar("SELECT result FROM analyses WHERE id = ?")
        .bind(&t.analysis)
        .fetch_optional(&s.db)
        .await
        .ok()??;
    let a: caloud_analyzer::Analysis = serde_json::from_str(&result).ok()?;
    let dirs: Vec<String> = a
        .findings
        .iter()
        .filter_map(|f| f.volume.as_ref())
        .map(|v| format!("`{}` 的 {}", v.service, v.target))
        .collect();
    (!dirs.is_empty()).then(|| {
        format!(
            "沒有掛 volume 的目錄不會搬過去：{}。需要保留請先在專案設定加上 volume。",
            dirs.join("、")
        )
    })
}

/// Info: (20261219 - Luphia) 正在進行的遷移（同時只能一筆）；回傳環境
pub(super) async fn running_migration(s: &AppState) -> ApiResult<Option<String>> {
    Ok(
        sqlx::query_scalar("SELECT env FROM env_migrations WHERE status = 'running' LIMIT 1")
            .fetch_optional(&s.db)
            .await?,
    )
}

/// Info: (20261219 - Luphia) 送出請求並等 agent 回應（以 `req` 對應）
pub(super) async fn ask(s: &AppState, node: &str, req: &str, msg: ServerMsg, wait: Duration) -> Result<AgentMsg, String> {
    let mut rx = s.agents.subscribe(req);
    s.agents.send(node, msg);
    let r = tokio::time::timeout(wait, rx.recv()).await;
    s.agents.unsubscribe(req);
    match r {
        Ok(Some((_, m))) => Ok(m),
        _ => Err("節點沒有回應（可能是舊版 agent，請更新）。".into()),
    }
}

async fn inspect(s: &AppState, node: &str, env_id: &str) -> Result<(Vec<SizedItem>, Vec<SizedItem>), String> {
    let req = new_id();
    let msg = ServerMsg::Inspect {
        req: req.clone(),
        env_id: env_id.into(),
    };
    match ask(s, node, &req, msg, Duration::from_secs(60)).await? {
        AgentMsg::Inspected { error: Some(e), .. } => Err(e),
        AgentMsg::Inspected { volumes, images, .. } => Ok((volumes, images)),
        _ => Err("回應格式錯誤。".into()),
    }
}

async fn manifest(s: &AppState, node: &str, env_id: &str, volume: &str) -> Result<(u64, u64, String), String> {
    let req = new_id();
    let msg = ServerMsg::Manifest {
        req: req.clone(),
        env_id: env_id.into(),
        volume: volume.into(),
    };
    match ask(s, node, &req, msg, Duration::from_secs(3600)).await? {
        AgentMsg::ManifestDone { error: Some(e), .. } => Err(e),
        AgentMsg::ManifestDone { files, bytes, digest, .. } => Ok((files, bytes, digest)),
        _ => Err("回應格式錯誤。".into()),
    }
}

pub(super) fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Info: (20261219 - Luphia) `GET /api/admin/environments/{subdomain}/migrate?node=`
pub async fn check(s: &AppState, me: &CurrentUser, sub: &str, node: &str) -> ApiResult<Check> {
    me.require_admin()?;
    Ok(plan(s, sub, node).await?.check)
}

#[derive(Debug, Deserialize)]
pub struct MigrateInput {
    pub node: String,
    #[serde(default)]
    pub confirm: bool,
    /// Info: (20261219 - Luphia) 合計小於 1 GB 時仍要預同步（ADR 0049 §2）
    #[serde(default)]
    pub presync: Option<bool>,
}

/// Info: (20261219 - Luphia) 確認時要列出的警示（`downtime` 一律出現，不需要另外確認）
fn needs_confirm(c: &Check) -> Vec<&Issue> {
    c.warnings.iter().filter(|w| w.code != "downtime").collect()
}

/// Info: (20261219 - Luphia) 遷移紀錄
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Migration {
    pub id: String,
    pub env: String,
    pub project: Option<String>,
    pub from_node: String,
    pub to_node: String,
    pub phase: String,
    pub status: String,
    pub direct: bool,
    pub presync: bool,
    pub bytes_total: i64,
    pub bytes_done: i64,
    pub note: Option<String>,
    pub error: Option<String>,
    pub created_by: Option<String>,
    pub started_at: i64,
    pub frozen_at: Option<i64>,
    pub finished_at: Option<i64>,
}

const MIGRATION_COLUMNS: &str = "id, env, project, from_node, to_node, phase, status, direct, presync, bytes_total, bytes_done, note, error, created_by, started_at, frozen_at, finished_at";

async fn get_migration(s: &AppState, id: &str) -> ApiResult<Migration> {
    sqlx::query_as(&format!("SELECT {MIGRATION_COLUMNS} FROM env_migrations WHERE id = ?"))
        .bind(id)
        .fetch_optional(&s.db)
        .await?
        .ok_or(ApiError::NotFound)
}

/// Info: (20261219 - Luphia) `GET /api/admin/environments/{subdomain}/migrations`：最近的遷移（新的在前，最多 20 筆）
pub async fn list(s: &AppState, me: &CurrentUser, sub: &str) -> ApiResult<Vec<Migration>> {
    me.require_admin()?;
    Ok(sqlx::query_as(&format!(
        "SELECT {MIGRATION_COLUMNS} FROM env_migrations WHERE env = ? ORDER BY started_at DESC, rowid DESC LIMIT 20"
    ))
    .bind(sub)
    .fetch_all(&s.db)
    .await?)
}

/// Info: (20261219 - Luphia) 執行中的遷移：ID → 取消旗標
static CANCELS: std::sync::LazyLock<Mutex<HashMap<String, Arc<AtomicBool>>>> = std::sync::LazyLock::new(Default::default);

/// Info: (20261219 - Luphia) `POST /api/admin/migrations/{id}/cancel`：只能在凍結之前取消
pub async fn cancel(s: &AppState, me: &CurrentUser, id: &str) -> ApiResult<Migration> {
    me.require_admin()?;
    let m = get_migration(s, id).await?;
    if m.status != "running" {
        return Err(ApiError::Conflict("這筆遷移已經結束。".into()));
    }
    if m.frozen_at.is_some() {
        return Err(ApiError::Conflict(
            "已經停止原節點的服務，不能取消；遷移會完成或自動回到原節點。".into(),
        ));
    }
    if let Some(flag) = CANCELS.lock().unwrap_or_else(|e| e.into_inner()).get(id) {
        flag.store(true, Ordering::SeqCst);
    }
    audit(
        &s.db,
        Some(&me.0.account),
        "env_migrate_cancel",
        m.project.as_deref(),
        me.audit_detail(Some(&m.env)).as_deref(),
    )
    .await;
    get_migration(s, id).await
}

/// Info: (20261219 - Luphia) `POST /api/admin/environments/{subdomain}/migrate`：開始帶資料遷移，回傳遷移紀錄（之後在背景進行）
pub async fn migrate(s: &AppState, me: &CurrentUser, sub: &str, input: MigrateInput) -> ApiResult<Migration> {
    me.require_admin()?;
    let Plan { check, env: e, target } = plan(s, sub, &input.node).await?;
    if let Some(b) = check.blockers.first() {
        return Err(ApiError::Conflict(b.text.clone()));
    }
    let confirm = needs_confirm(&check);
    if !confirm.is_empty() && !input.confirm {
        return Err(ApiError::Conflict(format!(
            "遷移有下列風險，需要確認後才能執行：{}",
            confirm.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ")
        )));
    }
    let Some((p, t, kind)) = target else {
        return Err(ApiError::Conflict("找不到可用的設定。".into()));
    };
    let to = get_node(s, &input.node).await?;
    let presync = input.presync.unwrap_or(check.presync);
    let codes: Vec<&str> = confirm.iter().map(|w| w.code).collect();
    let from_name = node_name(s, &e.node).await?;
    let note = format!(
        "{} {from_name} → {}; warnings={}",
        e.hostname,
        to.name,
        if codes.is_empty() { "-".into() } else { codes.join(",") }
    );
    let gpus = check.gpus.clone();
    let start = Start {
        check,
        env: e,
        project: p,
        target: t,
        kind,
        to,
        presync,
        gpus,
        by: Some(me.0.account.clone()),
        from_name,
        audit_detail: me.audit_detail(Some(&note)).unwrap_or(note),
        auto: None,
        then: None,
    };
    launch(s, start).await
}

async fn node_name(s: &AppState, id: &str) -> ApiResult<String> {
    Ok(sqlx::query_scalar("SELECT name FROM nodes WHERE id = ?")
        .bind(id)
        .fetch_optional(&s.db)
        .await?
        .unwrap_or_else(|| id.to_string()))
}

/// Info: (20261219 - Luphia) 遷移完成後接著部署的內容（FR-ENV-24）
struct Then {
    target: Target,
    trigger: String,
}

/// Info: (20261219 - Luphia) 開始一筆遷移需要的內容
struct Start {
    check: Check,
    env: Environment,
    project: Project,
    target: Target,
    kind: EnvKind,
    to: Node,
    presync: bool,
    /// Info: (20261219 - Luphia) 目標節點上的分卡
    gpus: Vec<GpuAssign>,
    by: Option<String>,
    from_name: String,
    /// Info: (20261219 - Luphia) 稽核細節
    audit_detail: String,
    /// Info: (20261219 - Luphia) 自動遷移的原因（FR-ENV-24）；None 為 Admin 遷移
    auto: Option<String>,
    then: Option<Then>,
}

/// Info: (20261219 - Luphia) 寫入遷移紀錄與稽核，在背景開始遷移
async fn launch(s: &AppState, st: Start) -> ApiResult<Migration> {
    let Start {
        check,
        env: e,
        project: p,
        target: t,
        kind,
        to,
        presync,
        gpus,
        by,
        from_name,
        audit_detail,
        auto,
        then,
    } = st;
    super::backup::ensure_idle(s, &e.subdomain).await?;
    super::slot::ensure_idle(&s.db, &e.subdomain).await?;
    let id = new_id();
    sqlx::query(
        "INSERT INTO env_migrations (id, env, project, from_node, to_node, phase, status, direct, presync, volumes, images, bytes_total, created_by, started_at) \
         VALUES (?, ?, ?, ?, ?, 'prepare', 'running', ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&e.subdomain)
    .bind(&p.id)
    .bind(&e.node)
    .bind(&to.id)
    .bind(check.direct)
    .bind(presync)
    .bind(serde_json::to_string(&check.volumes).unwrap_or_default())
    .bind(serde_json::to_string(&check.images).unwrap_or_default())
    .bind(check.total_bytes as i64)
    .bind(&by)
    .bind(now())
    .execute(&s.db)
    .await.map_err(|e| if e.as_database_error().is_some_and(|err| err.message().contains("BACKUP_BUSY")){
        ApiError::Conflict("正在備份或還原查核，請等作業完成。".into())
    } else {e.into()})?;
    audit(&s.db, by.as_deref(), "env_migrate", Some(&p.id), Some(&audit_detail)).await;
    let flag = Arc::new(AtomicBool::new(false));
    CANCELS.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), flag.clone());
    let run = Run {
        s: s.clone(),
        id: id.clone(),
        env: e,
        from_name,
        to,
        project: p,
        kind,
        target: t,
        gpus,
        volumes: check.volumes,
        images: check.images,
        direct: check.direct,
        presync,
        by,
        cancel: flag,
        bps: if check.direct { DIRECT_BPS } else { RELAY_BPS },
        auto,
        then,
    };
    tokio::spawn(run.go());
    get_migration(s, &id).await
}

/// Info: (20261219 - Luphia) FR-ENV-24（ADR 0053）：部署時原節點放不下新的需求（`short`），找一台放得下的節點，
/// Info: (20261219 - Luphia) 先以帶資料遷移把環境搬過去，再部署新的設定。volume 合計 1 GB 以上須擁有者確認（`t.confirm_migration`）。
/// Info: (20261219 - Luphia) 回傳目前的環境（遷移已在背景開始）。
///
/// Info: (20261219 - Luphia) 回傳 boxed future：遷移完成後會再呼叫部署（`Run::deploy_next`），這裡切斷 async 的遞迴型別。
#[allow(clippy::too_many_arguments)]
pub(crate) fn for_deploy<'a>(
    s: &'a AppState,
    p: &'a Project,
    e: &'a Environment,
    t: &'a Target,
    trigger: &'a str,
    by: Option<&'a str>,
    kind: EnvKind,
    short: &'a [deploy::Short],
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ApiResult<Environment>> + Send + 'a>> {
    Box::pin(async move {
        let what = deploy::short_text(short);
        if e.status != "running" {
            return Err(ApiError::Conflict(format!(
                "這個環境所在的 Runner 節點放不下新的需求（{what}），需要遷移到其他節點；但服務目前不是運作中，無法自動遷移。\
                 請先部署上一個可用的版本讓服務恢復運作，或降低需求。"
            )));
        }
        // Info: (20261219 - Luphia) FR-OPS-19：有直連 IP 的環境只能搬到同一個網段群組的節點
        let segment = super::ips::segment_for_env(s, &e.subdomain).await?;
        let gpu = super::gpu::GpuReq {
            needs: t.gpu.clone(),
            exclude: super::gpu::Exclude {
                env: Some(&e.subdomain),
                project: None,
                verify_of: Some(&p.id),
            },
        };
        let placed = match envs::place_skip(s, t.need, None, true, &gpu, segment.as_deref(), Some(&e.node)).await {
            Ok(x) => x,
            Err(ApiError::Conflict(m)) => {
                // Info: (20261219 - Luphia) GPU 不足時說明需求與宣告方式；其餘沿用排程的說明
                let hint = if short.contains(&deploy::Short::Gpu) {
                    format!("需要 {}。{}", super::gpu::describe(&t.gpu), super::gpu::HOW_TO_DECLARE)
                } else {
                    m
                };
                return Err(ApiError::Conflict(format!(
                    "這個環境所在的 Runner 節點放不下新的需求（{what}），平臺上也沒有其他放得下的 Runner 節點。請降低需求，或請 Admin 加入節點。{hint}"
                )));
            }
            Err(e) => return Err(e),
        };
        let Plan { check, env, target } = plan(s, &e.subdomain, &placed.node).await?;
        if let Some(b) = check.blockers.first() {
            return Err(ApiError::Conflict(format!(
                "這個環境所在的 Runner 節點放不下新的需求（{what}），需要遷移到其他節點，但目前不能遷移：{}",
                b.text
            )));
        }
        let Some((mp, mt, _)) = target else {
            return Err(ApiError::Conflict("找不到可用的設定。".into()));
        };
        let to = get_node(s, &placed.node).await?;
        let volume_bytes: u64 = check.volumes.iter().map(|v| v.bytes).sum();
        if volume_bytes >= PRESYNC_MIN && !t.confirm_migration {
            return Err(ApiError::NeedsMigration {
                message: format!(
                    "這個環境所在的 Runner 節點放不下新的需求（{what}），需要先遷移到 {}：資料 {}，停機約 {}，期間網址顯示「服務遷移中」。請在專案頁確認後再部署。",
                    to.name,
                    gb(volume_bytes),
                    minutes(check.downtime_secs)
                ),
                plan: serde_json::json!({
                    "reasons": short.iter().map(|k| k.code()).collect::<Vec<_>>(),
                    "to": to.name,
                    "volume_bytes": volume_bytes,
                    "downtime_secs": check.downtime_secs,
                    "presync": check.presync,
                }),
            });
        }
        let codes: Vec<&str> = short.iter().map(|k| k.code()).collect();
        let from_name = node_name(s, &env.node).await?;
        let audit_detail = format!(
            "{} {from_name} → {}; auto=resources({}); trigger={trigger}",
            env.hostname,
            to.name,
            codes.join(",")
        );
        let mut next = t.clone();
        next.migrated = true;
        let presync = check.presync;
        let sub = env.subdomain.clone();
        let start = Start {
            check,
            env,
            project: mp,
            target: mt,
            kind,
            to,
            presync,
            gpus: placed.gpus,
            by: by.map(str::to_string),
            from_name,
            audit_detail,
            auto: Some(what),
            then: Some(Then {
                target: next,
                trigger: trigger.to_string(),
            }),
        };
        launch(s, start).await?;
        envs::get(s, &sub).await
    })
}

/// Info: (20261219 - Luphia) 一筆進行中的遷移
struct Run {
    s: AppState,
    id: String,
    env: Environment,
    from_name: String,
    to: Node,
    project: Project,
    kind: EnvKind,
    target: Target,
    gpus: Vec<GpuAssign>,
    volumes: Vec<SizedItem>,
    images: Vec<SizedItem>,
    direct: bool,
    presync: bool,
    by: Option<String>,
    cancel: Arc<AtomicBool>,
    /// Info: (20261219 - Luphia) 實測（或估計）的傳輸速度
    bps: u64,
    /// Info: (20261219 - Luphia) 自動遷移的原因（FR-ENV-24）；None 為 Admin 遷移
    auto: Option<String>,
    /// Info: (20261219 - Luphia) 遷移完成後接著部署（FR-ENV-24）
    then: Option<Then>,
}

/// Info: (20261219 - Luphia) 凍結前的環境欄位（回退用）
#[derive(Debug, Serialize, Deserialize)]
struct Snapshot {
    node: String,
    subnet_index: i64,
    status: String,
    public_ip: Option<String>,
    services: String,
    running_commit: Option<String>,
    gpus: String,
}

/// Info: (20261219 - Luphia) 失敗發生在哪一段：決定要回退多少
enum Failed {
    /// Info: (20261219 - Luphia) 凍結之前：原節點的服務沒有動過
    BeforeFreeze(String),
    /// Info: (20261219 - Luphia) 已凍結、還沒改到目標節點
    Frozen(String),
    /// Info: (20261219 - Luphia) 已在目標節點部署
    Started(String),
}

impl Run {
    async fn go(self) {
        let r = self.steps().await;
        let id = self.id.clone();
        match r {
            Ok(()) => self.deploy_next().await,
            Err(f) => self.fail(f).await,
        }
        CANCELS.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    }

    /// Info: (20261219 - Luphia) 遷移的稱呼（log 用）
    fn title(&self) -> String {
        match &self.auto {
            Some(what) => format!("自動遷移（原節點放不下新的需求：{what}）"),
            None => "Admin 遷移".into(),
        }
    }

    /// Info: (20261219 - Luphia) FR-ENV-24：遷移完成後，在新節點部署新的設定
    async fn deploy_next(&self) {
        let Some(th) = &self.then else { return };
        let r = deploy::start_target_kind(
            &self.s,
            &self.project,
            th.target.clone(),
            &th.trigger,
            self.by.as_deref(),
            self.kind,
        )
        .await;
        // Info: (20261219 - Luphia) 部署會清掉先前的 log：遷移的說明補在這次部署的開頭
        match r {
            Ok(_) => {
                self.log(&format!(
                    "原節點 {} 放不下新的需求（{}），已遷移到 {}，開始部署新的設定",
                    self.from_name,
                    self.auto.as_deref().unwrap_or_default(),
                    self.to.name
                ))
                .await
            }
            Err(e) => {
                let m = e.public_message();
                tracing::warn!(env = %self.env.subdomain, migration = %self.id, error = %m, "deploy after migration not started");
                self.log(&format!("已遷移到 {}，但新的設定沒有開始部署：{m}", self.to.name)).await;
                let _ = sqlx::query("UPDATE env_migrations SET note = ? WHERE id = ?")
                    .bind(
                        format!("遷移完成，但新的設定沒有開始部署：{m}")
                            .chars()
                            .take(500)
                            .collect::<String>(),
                    )
                    .bind(&self.id)
                    .execute(&self.s.db)
                    .await;
            }
        }
    }

    async fn phase(&self, phase: &str) {
        let _ = sqlx::query("UPDATE env_migrations SET phase = ? WHERE id = ?")
            .bind(phase)
            .bind(&self.id)
            .execute(&self.s.db)
            .await;
    }

    async fn log(&self, line: &str) {
        let _ = sqlx::query("INSERT INTO deploy_logs (env, stage, line, at) VALUES (?, 'fetch', ?, ?)")
            .bind(&self.env.subdomain)
            .bind(line)
            .bind(now())
            .execute(&self.s.db)
            .await;
        tracing::info!(env = %self.env.subdomain, migration = %self.id, "{line}");
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// Info: (20261219 - Luphia) 遷移中頁的進度（ADR 0049 §6）
    async fn progress(&self, stage: u8, percent: u64, remaining_bytes: u64) {
        let eta = now() + (remaining_bytes / self.bps.max(1)) as i64 + if stage < 2 { 60 } else { 30 };
        let p = MoveProgress {
            stage,
            percent: percent.min(100) as u8,
            eta_at: eta,
        };
        let _ = sqlx::query("UPDATE environments SET moving_progress = ? WHERE subdomain = ? AND moving = 1")
            .bind(serde_json::to_string(&p).unwrap_or_default())
            .bind(&self.env.subdomain)
            .execute(&self.s.db)
            .await;
        envs::reload_routes(&self.s).await;
    }

    async fn steps(&self) -> Result<(), Failed> {
        let s = &self.s;
        let sub = self.env.subdomain.clone();
        let commit = self.env.running_commit.clone().or(self.env.commit_sha.clone()).unwrap_or_default();
        // Info: (20261219 - Luphia) 1. 準備：建置的映像
        self.log(&format!(
            "{}：{} → {}（{}）",
            self.title(),
            self.from_name,
            self.to.name,
            if self.direct { "同網段直傳" } else { "經控制面轉送" }
        ))
        .await;
        for img in &self.images {
            if self.cancelled() {
                return Err(Failed::BeforeFreeze("已取消。".into()));
            }
            self.transfer(TransferItem::Image { image: img.name.clone() }, None)
                .await
                .map_err(|e| Failed::BeforeFreeze(format!("傳送映像 {} 失敗：{e}", img.name)))?;
        }
        // Info: (20261219 - Luphia) 2. 預同步（服務照常運作）
        let mut synced_level0 = false;
        if self.presync && !self.volumes.is_empty() {
            self.phase("presync").await;
            let started = std::time::Instant::now();
            let mut bytes = 0u64;
            for v in &self.volumes {
                if self.cancelled() {
                    return Err(Failed::BeforeFreeze("已取消。".into()));
                }
                bytes += self
                    .transfer(
                        TransferItem::Volume {
                            name: v.name.clone(),
                            level: 0,
                        },
                        None,
                    )
                    .await
                    .map_err(|e| Failed::BeforeFreeze(format!("預同步 {} 失敗：{e}", v.name)))?;
            }
            synced_level0 = true;
            let secs = started.elapsed().as_secs().max(1);
            if bytes > 64 << 20 {
                // Info: (20261219 - Luphia) 以實測速度估計停機中的剩餘時間
                let _ = sqlx::query("UPDATE env_migrations SET note = ? WHERE id = ?")
                    .bind(format!("預同步 {}，{} 秒", gb(bytes), secs))
                    .bind(&self.id)
                    .execute(&s.db)
                    .await;
            }
            self.log(&format!("預同步完成：{}", gb(bytes))).await;
        }
        if self.cancelled() {
            return Err(Failed::BeforeFreeze("已取消。".into()));
        }
        // Info: (20261219 - Luphia) 3. 凍結：遷移中頁、停止原節點
        let snap: Snapshot = {
            let row: (String, i64, String, Option<String>, String, Option<String>, String) = sqlx::query_as(
                "SELECT node, subnet_index, status, public_ip, services, running_commit, gpus FROM environments WHERE subdomain = ?",
            )
            .bind(&sub)
            .fetch_one(&s.db)
            .await
            .map_err(|e| Failed::BeforeFreeze(e.to_string()))?;
            Snapshot {
                node: row.0,
                subnet_index: row.1,
                status: row.2,
                public_ip: row.3,
                services: row.4,
                running_commit: row.5,
                gpus: row.6,
            }
        };
        if snap.status != "running" || snap.node != self.env.node {
            return Err(Failed::BeforeFreeze(
                "環境在遷移期間有變動（部署、暫停或已搬走），已停止遷移。".into(),
            ));
        }
        let ts = now();
        sqlx::query("UPDATE env_migrations SET phase = 'freeze', frozen_at = ?, snapshot = ? WHERE id = ?")
            .bind(ts)
            .bind(serde_json::to_string(&snap).unwrap_or_default())
            .bind(&self.id)
            .execute(&s.db)
            .await
            .map_err(|e| Failed::BeforeFreeze(e.to_string()))?;
        sqlx::query(
            "UPDATE environments SET moving = 1, status = 'deploying', stage = NULL, error = NULL, updated_at = ? WHERE subdomain = ?",
        )
        .bind(ts)
        .bind(&sub)
        .execute(&s.db)
        .await
        .map_err(|e| Failed::Frozen(e.to_string()))?;
        let volume_bytes: u64 = self.volumes.iter().map(|v| v.bytes).sum();
        self.progress(0, 0, if synced_level0 { volume_bytes / 10 } else { volume_bytes })
            .await;
        self.log("停止原節點的服務").await;
        let key = format!("env:{sub}@{}", snap.node);
        let mut rx = s.agents.subscribe(&key);
        s.agents.send(&snap.node, ServerMsg::Stop { env_id: sub.clone() });
        let stopped = tokio::time::timeout(Duration::from_secs(300), async {
            while let Some((_, m)) = rx.recv().await {
                if let AgentMsg::EnvStatus { status, error, .. } = m {
                    return match status.as_str() {
                        "paused" => Ok(()),
                        _ => Err(error.unwrap_or_else(|| "停止失敗".into())),
                    };
                }
            }
            Err("原節點中斷連線".into())
        })
        .await;
        s.agents.unsubscribe(&key);
        match stopped {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(Failed::Frozen(format!("原節點停止服務失敗：{e}"))),
            Err(_) => return Err(Failed::Frozen("原節點停止服務逾時。".into())),
        }
        // Info: (20261219 - Luphia) 4. 最後同步
        self.phase("sync").await;
        let level = u8::from(synced_level0);
        let n = self.volumes.len().max(1) as u64;
        for (i, v) in self.volumes.iter().enumerate() {
            let left: u64 = self.volumes[i..]
                .iter()
                .map(|x| if synced_level0 { x.bytes / 10 } else { x.bytes })
                .sum();
            self.progress(1, i as u64 * 100 / n, left).await;
            self.transfer(
                TransferItem::Volume {
                    name: v.name.clone(),
                    level,
                },
                Some((i as u64, n)),
            )
            .await
            .map_err(|e| Failed::Frozen(format!("同步 {} 失敗：{e}", v.name)))?;
        }
        // Info: (20261219 - Luphia) 5. 比對
        self.phase("verify").await;
        for v in &self.volumes {
            let (a, b) = tokio::join!(manifest(s, &snap.node, &sub, &v.name), manifest(s, &self.to.id, &sub, &v.name));
            let a = a.map_err(|e| Failed::Frozen(format!("原節點的 {} 清單：{e}", v.name)))?;
            let b = b.map_err(|e| Failed::Frozen(format!("目標節點的 {} 清單：{e}", v.name)))?;
            if a != b {
                return Err(Failed::Frozen(format!(
                    "{} 比對不一致（原節點 {} 個檔案、{}；目標 {} 個檔案、{}）。",
                    v.name,
                    a.0,
                    gb(a.1),
                    b.0,
                    gb(b.1)
                )));
            }
            self.log(&format!("{} 比對一致：{} 個檔案、{}", v.name, a.0, gb(a.1))).await;
        }
        // Info: (20261219 - Luphia) 6. 在目標節點啟動
        self.phase("start").await;
        let index = envs::free_index(s, &self.to.id).await.map_err(|e| Failed::Frozen(e.to_string()))?;
        sqlx::query(
            "UPDATE environments SET node = ?, subnet_index = ?, public_ip = NULL, services = '[]', running_commit = NULL, gpus = ?, updated_at = ? WHERE subdomain = ?",
        )
        .bind(&self.to.id)
        .bind(index)
        .bind(super::gpu::to_json(&self.gpus))
        .bind(now())
        .bind(&sub)
        .execute(&s.db)
        .await
        .map_err(|e| Failed::Frozen(e.to_string()))?;
        envs::refresh_assigned(s, &snap.node)
            .await
            .map_err(|e| Failed::Started(e.to_string()))?;
        self.progress(2, 100, 0).await;
        let mut t = self.target.clone();
        t.compose = prebuilt_compose(&t.compose, &sub, &commit).map_err(Failed::Started)?;
        t.prebuilt = built_services(&self.target.compose);
        t.migrate = true;
        t.gpu = vec![];
        deploy::start_target_kind(s, &self.project, t, "migrate", self.by.as_deref(), self.kind)
            .await
            .map_err(|e| Failed::Started(format!("無法在目標節點部署：{e}")))?;
        // Info: (20261219 - Luphia) 部署會清掉先前的 log：補一行摘要
        let vb: u64 = self.volumes.iter().map(|v| v.bytes).sum();
        self.log(&format!(
            "{}：{} → {}；{} 個 volume（{}）與 {} 個建置映像已同步並比對一致，在新節點啟動中",
            self.title(),
            self.from_name,
            self.to.name,
            self.volumes.len(),
            gb(vb),
            self.images.len()
        ))
        .await;
        let deadline = std::time::Instant::now() + Duration::from_secs(1800);
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let e = envs::get(s, &sub).await.map_err(|e| Failed::Started(e.to_string()))?;
            if e.status == "running" && e.stage.as_deref() == Some("done") {
                break;
            }
            if e.status == "failed" {
                return Err(Failed::Started(format!("目標節點啟動失敗：{}", e.error.unwrap_or_default())));
            }
            if std::time::Instant::now() > deadline {
                return Err(Failed::Started("目標節點啟動逾時。".into()));
            }
        }
        // Info: (20261219 - Luphia) 7. 切換完成：原節點標為殘留（保留 7 天）
        if s.agents.is_connected(&snap.node) {
            s.agents.send(&snap.node, ServerMsg::Release { env_id: sub.clone() });
        }
        for node in [&snap.node, &self.to.id] {
            let _ = super::ips::push_node(s, node).await;
        }
        envs::reload_routes(s).await;
        sqlx::query("UPDATE env_migrations SET phase = 'done', status = 'done', finished_at = ? WHERE id = ?")
            .bind(now())
            .bind(&self.id)
            .execute(&s.db)
            .await
            .map_err(|e| Failed::Started(e.to_string()))?;
        self.log(&format!("遷移完成：{} → {}", self.from_name, self.to.name)).await;
        audit(
            &s.db,
            self.by.as_deref(),
            "env_migrate_done",
            Some(&self.project.id),
            Some(&format!("{} → {}", sub, self.to.name)),
        )
        .await;
        Ok(())
    }

    /// Info: (20261219 - Luphia) 傳一項資料；volume 回傳位元組數。同網段時先試直傳，失敗改走控制面轉送（level 1 改為 level 0）
    async fn transfer(&self, item: TransferItem, slot: Option<(u64, u64)>) -> Result<u64, String> {
        if self.direct {
            match self.transfer_once(item.clone(), true, slot).await {
                Ok(b) => return Ok(b),
                Err(e) => {
                    self.log(&format!("直傳失敗，改走控制面轉送：{e}")).await;
                }
            }
        }
        let item = match item {
            TransferItem::Volume { name, .. } if self.direct => TransferItem::Volume { name, level: 0 },
            other => other,
        };
        self.transfer_once(item, false, slot).await
    }

    async fn transfer_once(&self, item: TransferItem, direct: bool, slot: Option<(u64, u64)>) -> Result<u64, String> {
        let s = &self.s;
        let id = new_id();
        let from = self.env.node.clone();
        let to = self.to.id.clone();
        let size = match &item {
            TransferItem::Volume { name, .. } => self.volumes.iter().find(|v| &v.name == name).map_or(0, |v| v.bytes),
            TransferItem::Image { image } => self.images.iter().find(|v| &v.name == image).map_or(0, |v| v.bytes),
            TransferItem::Backup { .. } | TransferItem::MeasureBackup { .. } | TransferItem::VerifyBackup { .. } => {
                return Err("備份不能使用搬移接收端".into())
            }
        };
        let spec = |role: TransferRole| TransferSpec {
            id: id.clone(),
            env_id: self.env.subdomain.clone(),
            item: item.clone(),
            role,
            expires_at: now() + 600,
        };
        let mut rx = s.agents.subscribe(&id);
        let relay = if direct {
            let allow = get_node(s, &from)
                .await
                .ok()
                .and_then(|n| n.specs.lan_addr)
                .ok_or("原節點沒有網段位址。")?;
            s.agents.send(
                &to,
                ServerMsg::Transfer {
                    spec: Box::new(spec(TransferRole::ReceiveDirect { allow_from: allow })),
                },
            );
            let listening = tokio::time::timeout(Duration::from_secs(30), async {
                while let Some((_, m)) = rx.recv().await {
                    match m {
                        AgentMsg::TransferListening { addr, fingerprint, .. } => return Ok((addr, fingerprint)),
                        AgentMsg::TransferDone { error, .. } => return Err(error.unwrap_or_default()),
                        _ => {}
                    }
                }
                Err("中斷".to_string())
            })
            .await;
            let (addr, fingerprint) = match listening {
                Ok(Ok(x)) => x,
                Ok(Err(e)) => {
                    s.agents.unsubscribe(&id);
                    return Err(e);
                }
                Err(_) => {
                    s.agents.send(&to, ServerMsg::CancelTransfer { id: id.clone() });
                    s.agents.unsubscribe(&id);
                    return Err("接收端沒有開始監聽。".into());
                }
            };
            s.agents.send(
                &from,
                ServerMsg::Transfer {
                    spec: Box::new(spec(TransferRole::SendDirect { addr, fingerprint })),
                },
            );
            None
        } else {
            s.agents.send(
                &to,
                ServerMsg::Transfer {
                    spec: Box::new(spec(TransferRole::Receive)),
                },
            );
            s.agents.send(
                &from,
                ServerMsg::Transfer {
                    spec: Box::new(spec(TransferRole::Send)),
                },
            );
            // Info: (20261219 - Luphia) 兩端登記後才接得上：ERR 時稍候重試
            let open = |node: String| {
                let s = s.clone();
                let id = id.clone();
                async move {
                    for _ in 0..50 {
                        match s.tunnels.open_transfer(&node, &id).await {
                            Ok(st) => return Ok(st),
                            Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
                        }
                    }
                    Err(format!("無法開啟到 {node} 的資料流"))
                }
            };
            let (a, b) = tokio::join!(open(from.clone()), open(to.clone()));
            match (a, b) {
                (Ok(mut a), Ok(b)) => Some(tokio::spawn(async move {
                    // Info: (20261219 - Luphia) 寫入端只寫不讀：要處理接收端的 window update，否則送完一個視窗（256 KiB）就停住
                    let mut b = caloud_core::tunnel::WriteOnly(b);
                    let r = tokio::io::copy(&mut a, &mut b).await;
                    let _ = tokio::io::AsyncWriteExt::shutdown(&mut b).await;
                    r
                })),
                _ => {
                    for n in [&from, &to] {
                        s.agents.send(n, ServerMsg::CancelTransfer { id: id.clone() });
                    }
                    s.agents.unsubscribe(&id);
                    return Err("無法開啟資料流。".into());
                }
            }
        };
        // Info: (20261219 - Luphia) 等兩端結束；5 分鐘沒有進度視為中斷
        let mut results: HashMap<String, (u64, String, Option<String>)> = HashMap::new();
        let outcome = loop {
            match tokio::time::timeout(Duration::from_secs(300), rx.recv()).await {
                Ok(Some((node, AgentMsg::TransferDone { bytes, sha256, error, .. }))) => {
                    results.insert(node, (bytes, sha256, error));
                    if results.len() == 2 {
                        break Ok(());
                    }
                }
                Ok(Some((_, AgentMsg::TransferProgress { bytes, .. }))) => {
                    let _ = sqlx::query("UPDATE env_migrations SET bytes_done = ? WHERE id = ?")
                        .bind(bytes as i64)
                        .bind(&self.id)
                        .execute(&s.db)
                        .await;
                    if let (Some((i, n)), true) = (slot, size > 0) {
                        let frac = (bytes.min(size) * 100 / size).min(99);
                        self.progress(1, (i * 100 + frac) / n, size.saturating_sub(bytes)).await;
                    }
                }
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => break Err("傳輸沒有進度，已中斷。".to_string()),
            }
            if self.cancelled() && slot.is_none() {
                break Err("已取消。".into());
            }
        };
        s.agents.unsubscribe(&id);
        if let Some(h) = relay {
            if outcome.is_err() {
                h.abort();
            }
        }
        if outcome.is_err() {
            for n in [&from, &to] {
                s.agents.send(n, ServerMsg::CancelTransfer { id: id.clone() });
            }
        }
        outcome?;
        let a = results.get(&from).cloned().unwrap_or_default();
        let b = results.get(&to).cloned().unwrap_or_default();
        if let Some(e) = a.2.or(b.2) {
            return Err(e);
        }
        if a.0 != b.0 || a.1 != b.1 {
            return Err(format!("兩端資料不一致（送出 {} 位元組、收到 {} 位元組）。", a.0, b.0));
        }
        Ok(a.0)
    }

    /// Info: (20261219 - Luphia) 回退：凍結後讓原節點恢復服務；已在目標節點部署時清除目標上的環境
    async fn fail(&self, f: Failed) {
        let s = &self.s;
        let sub = &self.env.subdomain;
        let (msg, frozen, started) = match f {
            Failed::BeforeFreeze(m) => (m, false, false),
            Failed::Frozen(m) => (m, true, false),
            Failed::Started(m) => (m, true, true),
        };
        let cancelled = !frozen && self.cancelled();
        tracing::warn!(env = %sub, migration = %self.id, error = %msg, "migration failed");
        self.log(&format!("遷移{}：{msg}", if cancelled { "已取消" } else { "失敗" })).await;
        if frozen {
            let snap: Option<Snapshot> = sqlx::query_scalar::<_, Option<String>>("SELECT snapshot FROM env_migrations WHERE id = ?")
                .bind(&self.id)
                .fetch_one(&s.db)
                .await
                .ok()
                .flatten()
                .and_then(|j| serde_json::from_str(&j).ok());
            if let Some(snap) = snap {
                restore(s, sub, &snap, "resuming", None).await;
                if started && s.agents.is_connected(&self.to.id) {
                    s.agents.send(&self.to.id, ServerMsg::Destroy { env_id: sub.clone() });
                }
                s.agents.send(&snap.node, ServerMsg::Start { env_id: sub.clone() });
                let _ = envs::refresh_assigned(s, &self.to.id).await;
                let _ = envs::refresh_assigned(s, &snap.node).await;
                envs::reload_routes(s).await;
                self.log(&format!("已回到原節點 {}", self.from_name)).await;
            }
        }
        let _ = sqlx::query("UPDATE env_migrations SET status = ?, error = ?, finished_at = ? WHERE id = ?")
            .bind(if cancelled { "canceled" } else { "failed" })
            .bind(&msg)
            .bind(now())
            .bind(&self.id)
            .execute(&s.db)
            .await;
        audit(
            &s.db,
            self.by.as_deref(),
            if cancelled { "env_migrate_canceled" } else { "env_migrate_failed" },
            Some(&self.project.id),
            Some(&format!("{sub}: {msg}")),
        )
        .await;
    }
}

/// Info: (20261219 - Luphia) 把環境還原成凍結前的節點與欄位
async fn restore(s: &AppState, sub: &str, snap: &Snapshot, status: &str, error: Option<&str>) {
    let _ = sqlx::query(
        "UPDATE environments SET node = ?, subnet_index = ?, status = ?, stage = 'done', error = ?, public_ip = ?, services = ?, running_commit = ?, \
         gpus = ?, moving = 0, moving_progress = NULL, updated_at = ? WHERE subdomain = ?",
    )
    .bind(&snap.node)
    .bind(snap.subnet_index)
    .bind(status)
    .bind(error)
    .bind(&snap.public_ip)
    .bind(&snap.services)
    .bind(&snap.running_commit)
    .bind(&snap.gpus)
    .bind(now())
    .bind(sub)
    .execute(&s.db)
    .await;
}

/// Info: (20261219 - Luphia) 控制面啟動時：上次沒有結束的遷移視為失敗；已凍結的環境回到原節點並標為暫停（容器已停止，按「恢復」即可啟動）
pub async fn recover(s: &AppState) {
    let rows: Vec<(String, String, Option<String>)> =
        sqlx::query_as("SELECT id, env, snapshot FROM env_migrations WHERE status = 'running'")
            .fetch_all(&s.db)
            .await
            .unwrap_or_default();
    for (id, env, snap) in rows {
        let msg = "控制面重啟，遷移中斷。";
        if let Some(snap) = snap.and_then(|j| serde_json::from_str::<Snapshot>(&j).ok()) {
            restore(
                s,
                &env,
                &snap,
                "paused",
                Some("遷移因控制面重啟中斷：服務在原節點上已停止，按「恢復」即可重新啟動。"),
            )
            .await;
        }
        let _ = sqlx::query("UPDATE env_migrations SET status = 'failed', error = ?, finished_at = ? WHERE id = ?")
            .bind(msg)
            .bind(now())
            .bind(&id)
            .execute(&s.db)
            .await;
        tracing::warn!(%env, migration = %id, "interrupted migration marked failed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Info: (20261219 - Luphia) FR-OPS-23：建置的服務改用搬過來的映像，其他不變
    #[test]
    fn rewrites_built_services_to_images() {
        let c = "services:\n  web:\n    build: .\n    expose: [3000]\n  db:\n    image: postgres:17\n";
        let out = prebuilt_compose(c, "k2m9xq7a", "98b705d0123456789").unwrap();
        let d: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        assert_eq!(d["services"]["web"]["image"], "caloud-env/k2m9xq7a/web:98b705d01234");
        assert!(d["services"]["web"].get("build").is_none());
        assert_eq!(d["services"]["db"]["image"], "postgres:17");
        assert_eq!(built_services(c), vec!["web"]);
        assert!(compose_uses_env_file("services:\n  web:\n    image: x\n    env_file: .env\n"));
        assert!(!compose_uses_env_file(c));
    }

    // Info: (20261219 - Luphia) FR-OPS-23：停機估計
    #[test]
    fn estimates_downtime() {
        assert_eq!(estimate_downtime(0, false, false), STOP_START_SECS);
        let ten_gb = 10 * (1u64 << 30);
        assert!(estimate_downtime(ten_gb, true, false) < estimate_downtime(ten_gb, false, false));
        assert!(estimate_downtime(ten_gb, false, true) < estimate_downtime(ten_gb, false, false));
        assert_eq!(minutes(30), "1 分鐘");
        assert_eq!(minutes(400), "7 分鐘");
    }
}
