//! Admin 把環境遷移到指定的 Runner 節點（FR-OPS-22，[ADR 0048](../../../../docs/adr/0048-admin-migrate.md)）：
//! 先預檢（阻擋／警示），有警示時須 Admin 確認；以上線的版本在新節點重建，原節點停止並保留 volume。
use super::admin::{get_node, Node};
use super::deploy::{self, Target};
use super::environments::{self as envs, Environment};
use crate::error::{ApiError, ApiResult};
use crate::{AppState, CurrentUser};
use caloud_core::agent::{GpuAssign, ServerMsg};
use caloud_core::db::audit;
use caloud_core::model::Project;
use caloud_core::now;
use caloud_core::placement::assign_gpus_forced;
use caloud_core::subdomain::EnvKind;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Issue {
    pub code: &'static str,
    pub text: String,
}

fn issue(code: &'static str, text: impl Into<String>) -> Issue {
    Issue { code, text: text.into() }
}

/// 預檢結果（`GET …/migrate`）
#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub env: String,
    pub from: String,
    pub to: String,
    pub blockers: Vec<Issue>,
    pub warnings: Vec<Issue>,
    pub gpus: Vec<GpuAssign>,
}

/// 預檢與執行共用的內容
struct Plan {
    check: Check,
    env: Environment,
    target: Option<(Project, Target, EnvKind)>,
}

fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / (1u64 << 30) as f64)
}

/// 遷移前預檢；環境或節點不存在回 404
async fn plan(s: &AppState, sub: &str, node_id: &str) -> ApiResult<Plan> {
    let e = envs::get(s, sub).await?;
    let to = get_node(s, node_id).await?;
    let from_name: String = sqlx::query_scalar("SELECT name FROM nodes WHERE id = ?")
        .bind(&e.node)
        .fetch_optional(&s.db)
        .await?
        .unwrap_or_else(|| e.node.clone());
    let mut blockers = Vec::new();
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

    // 以上線的版本與當時的設定重建（同自動搬移，ADR 0039）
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
        if super::failover::has_volumes(&t.compose) {
            warnings.push(issue(
                "volume_data",
                "compose 有 volume：資料不會搬移，新節點以空的 volume 啟動；原節點的 volume 保留 7 天。",
            ));
        }
        if !capacity_ok(&to, &e, t) {
            let free = to.allocatable.minus(to.allocated);
            warnings.push(issue(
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
    if !s.agents.is_connected(&e.node) {
        warnings.push(issue(
            "source_offline",
            format!("原節點 {from_name} 離線，無法通知它停止；它重新連線時會停止這個環境並保留 volume。"),
        ));
    }
    warnings.push(issue("downtime", "原節點先停止，新節點建置並啟動期間網址回「服務搬移中」。"));
    Ok(Plan {
        check: Check {
            env: e.subdomain.clone(),
            from: e.node.clone(),
            to: to.id.clone(),
            blockers,
            warnings,
            gpus,
        },
        env: e,
        target,
    })
}

fn capacity_ok(to: &Node, e: &Environment, t: &Target) -> bool {
    e.node == to.id || to.allocatable.minus(to.allocated).fits(t.need)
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

/// `GET /api/admin/environments/{subdomain}/migrate?node=`
pub async fn check(s: &AppState, me: &CurrentUser, sub: &str, node: &str) -> ApiResult<Check> {
    me.require_admin()?;
    Ok(plan(s, sub, node).await?.check)
}

#[derive(Debug, Deserialize)]
pub struct MigrateInput {
    pub node: String,
    #[serde(default)]
    pub confirm: bool,
}

/// 確認時要列出的警示（`downtime` 一律出現，不需要另外確認）
fn needs_confirm(c: &Check) -> Vec<&Issue> {
    c.warnings.iter().filter(|w| w.code != "downtime").collect()
}

/// `POST /api/admin/environments/{subdomain}/migrate`
pub async fn migrate(s: &AppState, me: &CurrentUser, sub: &str, input: MigrateInput) -> ApiResult<Environment> {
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
    let from_name: String = sqlx::query_scalar("SELECT name FROM nodes WHERE id = ?")
        .bind(&e.node)
        .fetch_optional(&s.db)
        .await?
        .unwrap_or_else(|| e.node.clone());
    let public_ip: Option<String> = sqlx::query_scalar("SELECT public_ip FROM environments WHERE subdomain = ?")
        .bind(&e.subdomain)
        .fetch_one(&s.db)
        .await?;
    let index = envs::free_index(s, &to.id).await?;
    let ts = now();
    sqlx::query(
        "UPDATE environments SET node = ?, subnet_index = ?, status = 'deploying', stage = NULL, error = NULL, public_ip = NULL, \
         services = '[]', running_commit = NULL, moving = 1, gpus = ?, updated_at = ? WHERE subdomain = ?",
    )
    .bind(&to.id)
    .bind(index)
    .bind(super::gpu::to_json(&check.gpus))
    .bind(ts)
    .bind(&e.subdomain)
    .execute(&s.db)
    .await?;
    let env = match deploy::start_target_kind(s, &p, t, "migrate", Some(&me.0.account), kind).await {
        Ok(env) => env,
        Err(err) => {
            // 新節點沒有開始部署：回到原節點，原本的容器沒有動過
            sqlx::query(
                "UPDATE environments SET node = ?, subnet_index = ?, status = ?, stage = ?, error = ?, public_ip = ?, services = ?, \
                 running_commit = ?, moving = 0, moving_progress = NULL, gpus = ?, updated_at = ? WHERE subdomain = ?",
            )
            .bind(&e.node)
            .bind(e.subnet_index)
            .bind(&e.status)
            .bind(&e.stage)
            .bind(&e.error)
            .bind(&public_ip)
            .bind(serde_json::to_string(&e.services).unwrap_or_else(|_| "[]".into()))
            .bind(&e.running_commit)
            .bind(super::gpu::to_json(&e.gpus))
            .bind(now())
            .bind(&e.subdomain)
            .execute(&s.db)
            .await?;
            envs::refresh_assigned(s, &to.id).await?;
            envs::refresh_assigned(s, &e.node).await?;
            return Err(err);
        }
    };
    // 原節點：停止（保留 volume）並標為殘留環境；舊版 agent 只處理 stop（ADR 0048 §3）
    if s.agents.is_connected(&e.node) {
        s.agents.send(
            &e.node,
            ServerMsg::Stop {
                env_id: e.subdomain.clone(),
            },
        );
        s.agents.send(
            &e.node,
            ServerMsg::Release {
                env_id: e.subdomain.clone(),
            },
        );
    }
    envs::refresh_assigned(s, &e.node).await?;
    envs::refresh_assigned(s, &to.id).await?;
    let line = format!("Admin 遷移：{from_name} → {}；volume 資料不會搬移", to.name);
    sqlx::query("INSERT INTO deploy_logs (env, stage, line, at) VALUES (?, 'fetch', ?, ?)")
        .bind(&e.subdomain)
        .bind(&line)
        .bind(ts)
        .execute(&s.db)
        .await?;
    envs::reload_routes(s).await;
    for n in [&e.node, &to.id] {
        if let Err(err) = super::ips::push_node(s, n).await {
            tracing::warn!(node = %n, error = %err, "dedicated IP push failed");
        }
    }
    tracing::warn!(env = %e.subdomain, from = %e.node, to = %to.id, "environment migrated by admin");
    let codes: Vec<&str> = confirm.iter().map(|w| w.code).collect();
    audit(
        &s.db,
        Some(&me.0.account),
        "env_migrate",
        Some(&p.id),
        me.audit_detail(Some(&format!(
            "{} {from_name} → {}; warnings={}",
            e.hostname,
            to.name,
            if codes.is_empty() { "-".into() } else { codes.join(",") }
        )))
        .as_deref(),
    )
    .await;
    Ok(env)
}
