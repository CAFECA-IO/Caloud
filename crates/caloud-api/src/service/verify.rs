//! Info: (20261219 - Luphia) 驗證與報告（M6，[ADR 0020](../../../../docs/adr/0020-verification.md)）。
//!
//! Info: (20261219 - Luphia) - `start`：配置 verify 環境（16 字元、不進路由），取消同分支的舊執行，送 `Verify` 給 agent；
//! Info: (20261219 - Luphia) - agent 回報階段、問題、log 與結束；控制面負責 `analyze` 與 `report`：去重、判定、與前次比較；
//! Info: (20261219 - Luphia) - 通過且 `deploy_after` 時接著部署；失敗且要求保留時 30 分鐘後銷毀；
//! Info: (20261219 - Luphia) - 背景巡檢：逾時或節點離線判為 error、到期的保留環境、每個專案保留最近 50 次。
use super::deploy;
use super::environments as envs;
use super::projects::owned;
use crate::error::{ApiError, ApiResult};
use crate::{AppState, CurrentUser};
use caloud_core::agent::{EnvSource, EnvSpec, Issue, ReleaseTask, ServerMsg, VerifyCmd, VerifySpec, SEVERITIES, VERIFY_STAGES};
use caloud_core::db::audit;
use caloud_core::model::{AnalysisRow, Project};
use caloud_core::now;
use caloud_core::subdomain::EnvKind;
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::time::Duration;

/// Info: (20261219 - Luphia) 整體逾時（ADR 0020）
pub const RUN_TIMEOUT: i64 = 45 * 60;
/// Info: (20261219 - Luphia) 失敗時保留環境的時間（FR-CI-05）
pub const KEEP_SECS: i64 = 30 * 60;
/// Info: (20261219 - Luphia) 每個專案保留的執行數
pub const KEEP_RUNS: i64 = 50;
/// Info: (20261219 - Luphia) 每次執行保留的 log 行數
const MAX_LOGS: i64 = 2000;
/// Info: (20261219 - Luphia) 報告與專案頁顯示的 log 行數
const SHOW_LOGS: i64 = MAX_LOGS;

fn conflict(m: impl Into<String>) -> ApiError {
    ApiError::Conflict(m.into())
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Verification {
    pub id: String,
    pub project: String,
    #[serde(skip)]
    pub analysis: String,
    #[serde(rename = "commit")]
    pub commit_sha: String,
    pub branch: String,
    pub trigger: String,
    pub status: String,
    pub stage: Option<String>,
    #[serde(serialize_with = "as_json")]
    pub stages: String,
    #[serde(serialize_with = "as_json")]
    pub counts: String,
    #[serde(skip)]
    pub env: Option<String>,
    #[serde(skip)]
    pub node: Option<String>,
    pub deploy_after: bool,
    pub keep: bool,
    pub keep_until: Option<i64>,
    pub error: Option<String>,
    pub created_by: Option<String>,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    #[serde(skip)]
    pub check_run_id: Option<i64>,
    pub pr_number: Option<i64>,
    pub build_secs: i64,
    /// Info: (20261219 - Luphia) 通過後沒有自動部署的原因（ADR 0024）
    pub deploy_note: Option<String>,
    #[serde(serialize_with = "as_json")]
    pub stage_times: String,
    /// Info: (20261219 - Luphia) 驗證時的設定指紋（ADR 0024）
    #[serde(skip)]
    pub settings: Option<String>,
}

pub(super) fn as_json<S: serde::Serializer>(v: &str, s: S) -> Result<S::Ok, S::Error> {
    serde_json::from_str::<Value>(v).unwrap_or(Value::Null).serialize(s)
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct IssueRow {
    pub fingerprint: String,
    pub severity: String,
    pub stage: String,
    pub rule: String,
    pub title: String,
    pub detail: String,
    pub file: Option<String>,
    pub line: Option<i64>,
    /// Info: (20261219 - Luphia) ADR 0028
    pub snippet: Option<String>,
}

fn finished(status: &str) -> bool {
    matches!(status, "passed" | "failed" | "canceled" | "error")
}

/// Info: (20261219 - Luphia) 指紋：`sha256(stage|rule|file|正規化 title)` 前 16 碼（FR-RPT-01）
pub fn fingerprint(i: &Issue) -> String {
    let title: String = i
        .title
        .chars()
        .map(|c| if c.is_ascii_digit() { '0' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let raw = format!("{}|{}|{}|{}", i.stage, i.rule, i.file.as_deref().unwrap_or_default(), title);
    let d = ring::digest::digest(&ring::digest::SHA256, raw.as_bytes());
    hex::encode(&d.as_ref()[..8])
}

/// Info: (20261219 - Luphia) 有 Blocker 或 High 即失敗
pub fn verdict(counts: &Value) -> &'static str {
    let n = |k: &str| counts[k].as_i64().unwrap_or(0);
    if n("blocker") + n("high") > 0 {
        "failed"
    } else {
        "passed"
    }
}

pub(crate) async fn get(s: &AppState, id: &str) -> ApiResult<Verification> {
    sqlx::query_as("SELECT * FROM verifications WHERE id = ?")
        .bind(id)
        .fetch_optional(&s.db)
        .await?
        .ok_or(ApiError::NotFound)
}

/// Info: (20261219 - Luphia) 驗證的專案必須屬於自己（或 admin+）
async fn owned_run(s: &AppState, me: &CurrentUser, id: &str) -> ApiResult<Verification> {
    let v = get(s, id).await?;
    owned(s, me, &v.project).await?;
    Ok(v)
}

// Info: (20261226 - Luphia) FR-CI-10 最新非 PR 執行才可授權發布，舊指紋及空值不沿用。
pub(crate) async fn passed(s: &AppState, project: &str, commit: &str, settings: &str) -> ApiResult<bool> {
    let latest:Option<(String,Option<String>)>=sqlx::query_as(
        "SELECT status,settings FROM verifications WHERE project=? AND commit_sha=? AND trigger!='pr' ORDER BY created_at DESC,rowid DESC LIMIT 1"
    ).bind(project).bind(commit).fetch_optional(&s.db).await?;
    Ok(!settings.is_empty() && latest.is_some_and(|(status, key)| status == "passed" && key.as_deref() == Some(settings)))
}

/// Info: (20261219 - Luphia) `POST /api/projects/{id}/verify`
pub async fn manual(s: &AppState, me: &CurrentUser, id: &str, keep: bool) -> ApiResult<Verification> {
    let p = owned(s, me, id).await?;
    // Info: (20261229 - Luphia) M9-43：確認的解析是舊版分析器產生的 → 先自動重新解析
    let p = super::projects::refresh_stale(s, &p).await?;
    start(
        s,
        &p,
        "manual",
        false,
        keep,
        Some(&me.0.account),
        &me.audit_detail(None).unwrap_or_default(),
        None,
    )
    .await
}

/// Info: (20261219 - Luphia) 取消進行中的執行（不寫狀態以外的資料；agent 結束時釋放環境）
async fn cancel_run(s: &AppState, v: &Verification, why: &str) -> ApiResult<()> {
    let terminal = sqlx::query_as::<_, Verification>(
        "UPDATE verifications SET status = 'canceled', error = ?, finished_at = ?, keep_until = ? WHERE id = ? AND status IN ('queued', 'running') RETURNING *",
    )
    .bind(why)
    .bind(now())
    .bind(now() + KEEP_SECS)
    .bind(&v.id)
    .fetch_optional(&s.db).await?;
    if let Some(terminal) = terminal {
        notify_github(s, terminal).await;
        if let Some(node) = v.node.as_deref().filter(|n| s.agents.is_connected(n)) {
            s.agents.send(node, ServerMsg::CancelVerify { id: v.id.clone() });
        }
    }
    Ok(())
}

/// Info: (20261226 - Luphia) FR-CI-04：只序列化同專案的 GPU 排程，Runner 的完成通知不需要這把鎖。
async fn gpu_start_guard(project: &str) -> tokio::sync::OwnedMutexGuard<()> {
    use std::{
        collections::HashMap,
        sync::{Arc, LazyLock, Mutex, Weak},
    };
    type Gates = HashMap<String, Weak<tokio::sync::Mutex<()>>>;
    static GATES: LazyLock<Mutex<Gates>> = LazyLock::new(Mutex::default);
    let gate = {
        let mut gates = GATES.lock().unwrap_or_else(|e| e.into_inner());
        gates.retain(|_, v| v.strong_count() > 0);
        let gate = gates.get(project).and_then(Weak::upgrade).unwrap_or_default();
        gates.insert(project.to_owned(), Arc::downgrade(&gate));
        gate
    };
    gate.lock_owned().await
}

/// Info: (20261226 - Luphia) FR-CI-04、FR-ENV-21：取消狀態早於容器清理，配置由 release_env 在 Runner 回覆後釋放。
async fn await_gpu_cleanup(s: &AppState, project: &str, branch: &str) -> ApiResult<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let pending: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM verifications v JOIN environments e ON e.subdomain=v.env
             WHERE v.project=? AND v.branch=? AND v.status='canceled' AND e.kind='verify' AND e.gpus!='[]')",
        )
        .bind(project)
        .bind(branch)
        .fetch_one(&s.db)
        .await?;
        if !pending {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(conflict("上一次驗證的 GPU 資源仍在清理，請稍後重試。"));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Info: (20261219 - Luphia) 開始一次驗證；`via`：稽核來源（`via=web`、`via=github`…）
#[allow(clippy::too_many_arguments)] // Info: (20261219 - Luphia) 觸發來源各自需要的參數；PR 另帶 (number, head)
pub(crate) async fn start(
    s: &AppState,
    p: &Project,
    trigger: &str,
    deploy_after: bool,
    keep: bool,
    actor: Option<&str>,
    via: &str,
    pr: Option<(i64, String)>,
) -> ApiResult<Verification> {
    let mut t = deploy::target(s, p).await.map_err(|e| match e {
        ApiError::Conflict(m) => ApiError::Conflict(m.replace("部署", "驗證")),
        other => other,
    })?;
    if t.pending_changes && pr.is_none() {
        return Err(conflict("請先確認最新解析設定。"));
    }
    // Info: (20261219 - Luphia) ADR 0021：建置分鐘上限
    super::build::check_quota(s, &p.owner).await?;
    let build = super::build::limits(s).await?;
    // Info: (20261219 - Luphia) PR 驗證：以確認的設定驗證 head commit；不部署、不注入用戶變數
    let (branch, git_ref, pr_number) = match &pr {
        Some((n, head)) => {
            t.commit = head.clone();
            t.pending_changes = false;
            (format!("pr/{n}"), Some(format!("refs/pull/{n}/head")), Some(*n))
        }
        None => (
            p.git_ref.clone().or_else(|| p.branch.clone()).unwrap_or_else(|| "HEAD".into()),
            p.git_ref.clone().or_else(|| p.branch.clone()),
            None,
        ),
    };
    let deploy_after = deploy_after && pr.is_none();
    // Info: (20261219 - Luphia) FR-CI-04：同分支的舊執行取消
    let _guard = if t.gpu.is_empty() {
        None
    } else {
        Some(gpu_start_guard(&p.id).await)
    };
    let running: Vec<Verification> =
        sqlx::query_as("SELECT * FROM verifications WHERE project = ? AND branch = ? AND status IN ('queued', 'running')")
            .bind(&p.id)
            .bind(&branch)
            .fetch_all(&s.db)
            .await?;
    if !t.gpu.is_empty() {
        if let Some(v) = running.iter().find(|v| {
            v.commit_sha == t.commit
                && v.analysis == t.analysis
                && v.settings.as_ref() == Some(&t.settings)
                && v.pr_number == pr_number
                && v.keep == keep
                && (!deploy_after || v.deploy_after)
        }) {
            return Ok(v.clone());
        }
    }
    for v in &running {
        cancel_run(s, v, "同分支有新的驗證").await?;
    }

    if !t.gpu.is_empty() {
        await_gpu_cleanup(s, &p.id, &branch).await?;
    }
    // Info: (20261227 - Luphia) FR-CI-04 保留原有排程鎖，只在驗證副本移除選用的 GPU 服務。
    if !t.gpu.is_empty() {
        use caloud_orchestrator::{sandbox, validate_with, Policy};
        let depth = t.compose_dir.split('/').filter(|x| !x.is_empty()).count();
        let v = validate_with(&t.compose, Policy::platform(depth)).map_err(|e| conflict(e.to_string()))?;
        let skip = sandbox::singletons(&v, &t.public_service).map_err(conflict)?;
        if !skip.is_empty() {
            t.compose = sandbox::verification_compose(v, &skip).map_err(conflict)?;
            t.gpu.retain(|g| !skip.contains(&g.service));
            t.limits.retain(|l| !skip.contains(&l.service));
        }
    }
    let need = t.need;
    // Info: (20261219 - Luphia) ADR 0047：驗證略過同專案 production／staging 的 GPU 配置
    // Info: (20261229 - Luphia) FR-OPS-47 只使用已確認設定，指定節點不可用時拒絕改派。
    let production = deploy::production(s, &p.id).await?;
    let current = production.as_ref().map(|e| e.node.as_str());
    let required = deploy::required_runner(s, p, &t.compose, current).await?;
    let preferred = if pr.is_none() { current } else { None };
    let envs::Placed { node, index, gpus } = envs::place_near(
        s,
        need,
        preferred,
        &deploy::envs_gpu(&t.gpu, &p.id, true),
        required.is_some(),
        required.as_deref(),
        true,
    )
    .await?;
    let cache = if pr.is_none() && trigger != "pr" {
        let previous: Option<String> = sqlx::query_scalar(
            "SELECT id FROM verifications WHERE project=? AND node=? AND settings=?
             AND trigger!='pr' AND pr_number IS NULL AND status='passed' ORDER BY finished_at DESC,rowid DESC LIMIT 1",
        )
        .bind(&p.id)
        .bind(&node)
        .bind(&t.settings)
        .fetch_optional(&s.db)
        .await?;
        Some(deploy::build_scope(p, previous))
    } else {
        None
    };
    let (subdomain, hostname) = super::admin::new_env_id(s, EnvKind::Verify).await?;
    let vars = super::vars::for_verify(s, &p.id, &t.compose, pr.is_none()).await?;
    let auth_header = match p.installation_id {
        Some(inst) => {
            let token = crate::github::app::installation_token(s, inst)
                .await
                .map_err(|e| conflict(format!("無法取得 GitHub 授權：{e}")))?;
            Some(crate::github::app::git_auth_header(&token))
        }
        None => None,
    };
    let id = uuid::Uuid::new_v4().to_string();
    let ts = now();
    let mut stages = Map::new();
    for st in VERIFY_STAGES {
        stages.insert(st.into(), "pending".into());
    }
    stages.insert("analyze".into(), "passed".into());
    let owner = actor.map(str::to_string).unwrap_or_else(|| p.owner.clone());
    let mut tx = s.db.begin().await?;
    // Info: (20261219 - Luphia) 驗證環境：不屬於專案（不受 production 唯一限制）、不進路由
    sqlx::query(
        "INSERT INTO environments (subdomain, hostname, kind, node, subnet_index, compose, public_service, public_port, cpu_millis, memory_bytes, \
         status, created_by, created_at, updated_at, commit_sha, gpus, pinned_tpm) VALUES (?, ?, 'verify', ?, ?, ?, ?, ?, ?, ?, 'deploying', ?, ?, ?, ?, ?, ?)",
    )
    .bind(&subdomain)
    .bind(&hostname)
    .bind(&node)
    .bind(index)
    .bind(&t.compose)
    .bind(&t.public_service)
    .bind(t.public_port)
    .bind(need.cpu_millis as i64)
    .bind(need.memory_bytes as i64)
    .bind(&owner)
    .bind(ts)
    .bind(ts)
    .bind(&t.commit)
    .bind(super::gpu::to_json(&gpus))
    .bind(required.is_some())
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO verifications (id, project, analysis, commit_sha, branch, trigger, status, stage, stages, counts, env, node, deploy_after, keep, created_by, created_at, started_at, pr_number, settings, stage_times) \
         VALUES (?, ?, ?, ?, ?, ?, 'running', 'fetch', ?, '{}', ?, ?, ?, ?, ?, ?, ?, ?, ?, json_object('fetch', json_array(?, NULL)))",
    )
    .bind(&id)
    .bind(&p.id)
    .bind(&t.analysis)
    .bind(&t.commit)
    .bind(&branch)
    .bind(trigger)
    .bind(Value::Object(stages).to_string())
    .bind(&subdomain)
    .bind(&node)
    .bind(deploy_after)
    .bind(keep)
    .bind(actor)
    .bind(ts)
    .bind(ts)
    .bind(pr_number)
    .bind(&t.settings)
    .bind(ts)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    envs::refresh_assigned(s, &node).await?;

    let cmd = |c: &caloud_analyzer::VerifyCmd| VerifyCmd {
        image: c.image.clone(),
        setup: c.setup.clone(),
        command: c.command.clone(),
    };
    s.agents.send(
        &node,
        ServerMsg::Verify {
            run: Box::new(VerifySpec {
                id: id.clone(),
                env: EnvSpec {
                    switch_id: String::new(),
                    switch_path: String::new(),
                    published_ip: String::new(),
                    id: subdomain,
                    kind: "verify".into(),
                    compose: t.compose,
                    subnet_index: index as u16,
                    public_service: t.public_service,
                    source: Some(EnvSource {
                        cache,
                        repo_url: p.repo_url.clone(),
                        commit: t.commit.clone(),
                        git_ref,
                        compose_dir: t.compose_dir,
                        auth_header,
                    }),
                    build: Some(build),
                    release: t
                        .verify
                        .release
                        .iter()
                        .map(|r| ReleaseTask {
                            service: r.service.clone(),
                            command: r.command.clone(),
                        })
                        .collect(),
                    platform_vars: deploy::platform_vars(&t.commit, &branch, "verify", &hostname),
                    vars,
                    limits: t.limits.clone(),
                    strategy: String::new(),
                    public_port: 0,
                    gpus,
                    prebuilt: vec![],
                },
                public_port: t.public_port as u16,
                test: t.verify.test.as_ref().map(cmd),
                lint: t.verify.lint.as_ref().map(cmd),
                smoke: if t.verify.smoke.is_empty() {
                    vec!["/".into()]
                } else {
                    t.verify.smoke.clone()
                },
                keep_on_failure: keep,
            }),
        },
    );
    let detail = format!("{via}; {trigger} {} {}", branch, t.commit.chars().take(12).collect::<String>());
    audit(&s.db, actor, "project_verify", Some(&p.id), Some(detail.trim_start_matches("; "))).await;
    let v = get(s, &id).await?;
    // Info: (20261219 - Luphia) ADR 0021：GitHub check run（背景，失敗只記 log）
    if p.installation_id.is_some() {
        let (s2, p2, v2) = (s.clone(), p.clone(), v.clone());
        tokio::spawn(async move {
            if let Some(cid) = crate::github::checks::create(&s2, &p2, &v2).await {
                // Info: (20261231 - Luphia) FR-GH-03 Only the second writer completes the check.
                match sqlx::query_as::<_, Verification>(
                    "UPDATE verifications SET check_run_id = ? WHERE id = ? AND check_run_id IS NULL RETURNING *",
                )
                .bind(cid)
                .bind(&v2.id)
                .fetch_optional(&s2.db)
                .await
                {
                    Ok(Some(mut terminal)) if finished(&terminal.status) => {
                        terminal.pr_number = None;
                        notify_github(&s2, terminal).await;
                    }
                    Err(error) => tracing::warn!(%error, "github check id not saved"),
                    _ => {}
                }
            }
        });
    }
    Ok(v)
}

async fn insert_issue(tx: &mut sqlx::SqliteConnection, run: &str, i: &Issue) -> ApiResult<()> {
    let sev = if SEVERITIES.contains(&i.severity.as_str()) {
        i.severity.as_str()
    } else {
        "low"
    };
    sqlx::query(
        "INSERT OR IGNORE INTO verification_issues (verification, fingerprint, severity, stage, rule, title, detail, file, line, snippet) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(run)
    .bind(fingerprint(i))
    .bind(sev)
    .bind(i.stage.chars().take(20).collect::<String>())
    .bind(i.rule.chars().take(120).collect::<String>())
    .bind(i.title.chars().take(200).collect::<String>())
    .bind(i.detail.chars().take(1000).collect::<String>())
    .bind(i.file.as_ref().map(|f| f.chars().take(300).collect::<String>()))
    .bind(i.line.map(i64::from))
    // Info: (20261219 - Luphia) 秘密外洩的問題不保存片段（ADR 0028）
    .bind(
        i.snippet
            .as_ref()
            .filter(|_| !i.rule.starts_with("secret/"))
            .map(|x| x.chars().take(2048).collect::<String>()),
    )
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// Info: (20261219 - Luphia) agent 的回報只接受該節點上、仍在進行中的執行
async fn active(s: &AppState, node: &str, id: &str) -> Option<Verification> {
    let v = get(s, id).await.ok()?;
    (v.node.as_deref() == Some(node) && v.status == "running").then_some(v)
}

pub(crate) async fn on_stage(s: &AppState, node: &str, id: &str, stage: &str, status: &str) -> ApiResult<()> {
    if !VERIFY_STAGES.contains(&stage) || !["running", "passed", "failed", "skipped"].contains(&status) {
        return Ok(());
    }
    if active(s, node, id).await.is_none() {
        return Ok(());
    }
    // Info: (20261219 - Luphia) ADR 0024：各階段的開始與結束時間（running 記開始；結束時補上開始，略過的階段兩者相同）
    sqlx::query(
        "UPDATE verifications SET stages = json_set(stages, '$.' || ?1, ?2), stage = CASE WHEN ?2 = 'running' THEN ?1 ELSE stage END, \
         stage_times = CASE WHEN ?2 = 'running' THEN json_set(stage_times, '$.' || ?1, json_array(?4, NULL)) \
           ELSE json_set(stage_times, '$.' || ?1, json_array(COALESCE(json_extract(stage_times, '$.' || ?1 || '[0]'), ?4), ?4)) END \
         WHERE id = ?3",
    )
    .bind(stage)
    .bind(status)
    .bind(id)
    .bind(now())
    .execute(&s.db)
    .await?;
    Ok(())
}

pub(crate) async fn on_issue(s: &AppState, node: &str, id: &str, issue: Issue) -> ApiResult<()> {
    if active(s, node, id).await.is_none() {
        return Ok(());
    }
    // Info: (20261226 - Luphia) FR-CI-10 相容尚未更新的 Runner，lint 失敗也阻擋發布。
    let mut issue = issue;
    if issue.rule == "lint/failed" && issue.severity != "blocker" {
        issue.severity = "high".into();
    }
    let mut conn = s.db.acquire().await?;
    insert_issue(&mut conn, id, &issue).await
}

pub(crate) async fn on_log(s: &AppState, node: &str, id: &str, stage: &str, line: &str) -> ApiResult<()> {
    if !VERIFY_STAGES.contains(&stage) || active(s, node, id).await.is_none() {
        return Ok(());
    }
    append_log(&s.db, id, stage, line).await?;
    Ok(())
}

// Info: (20261219 - Luphia) FR-RPT-05：同一交易寫入及裁切，id 跨驗證共用，不能直接減去行數。
async fn append_log(db: &caloud_core::db::Db, id: &str, stage: &str, line: &str) -> Result<(), sqlx::Error> {
    let mut tx = db.begin().await?;
    sqlx::query("INSERT INTO verification_logs (verification, stage, line, at) VALUES (?, ?, ?, ?)")
        .bind(id)
        .bind(stage)
        .bind(line.chars().take(500).collect::<String>())
        .bind(now())
        .execute(&mut *tx)
        .await?;
    // Info: (20261226 - Luphia) FR-CI-11 僅在超出上限時，刪除仍有超過 30 行的階段中最舊的一行。
    sqlx::query(
        "DELETE FROM verification_logs WHERE id = CASE WHEN EXISTS (
        SELECT 1 FROM verification_logs WHERE verification=?1 LIMIT 1 OFFSET ?2
    ) THEN (SELECT MIN(id) FROM verification_logs WHERE verification=?1 GROUP BY stage
        HAVING COUNT(*)>30 ORDER BY MIN(id) LIMIT 1) END",
    )
    .bind(id)
    .bind(MAX_LOGS)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

async fn counts(s: &AppState, id: &str) -> ApiResult<Value> {
    let rows: Vec<(String, i64)> =
        sqlx::query_as("SELECT severity, COUNT(*) FROM verification_issues WHERE verification = ? GROUP BY severity")
            .bind(id)
            .fetch_all(&s.db)
            .await?;
    let mut m = Map::new();
    for sev in SEVERITIES {
        m.insert(sev.into(), rows.iter().find(|(k, _)| k == sev).map(|(_, n)| *n).unwrap_or(0).into());
    }
    Ok(Value::Object(m))
}

// Info: (20261226 - Luphia) FR-CI-10 沒有收到問題並不代表必要階段完成。
fn incomplete(stages: &Value, test: bool) -> Option<&'static str> {
    VERIFY_STAGES
        .into_iter()
        .filter(|k| *k != "report")
        .find(|&k| stages[k] != "passed" && !(k == "test" && !test && stages[k] == "skipped"))
}

/// Info: (20261219 - Luphia) 刪除驗證環境紀錄；`kept` 時保留到期限
async fn release_env(s: &AppState, v: &Verification, kept: bool) -> ApiResult<()> {
    let Some(sub) = &v.env else { return Ok(()) };
    sqlx::query("UPDATE verifications SET keep_until = ? WHERE id = ?")
        .bind(kept.then(|| now() + KEEP_SECS))
        .bind(&v.id)
        .execute(&s.db)
        .await?;
    if kept {
        return Ok(());
    }
    if let Ok(e) = envs::get(s, sub).await {
        envs::remove(s, &e).await?;
    }
    Ok(())
}

pub(crate) async fn on_done(s: &AppState, node: &str, id: &str, error: Option<String>, kept: bool) -> ApiResult<()> {
    let Ok(v) = get(s, id).await else { return Ok(()) };
    if v.node.as_deref() != Some(node) {
        return Ok(());
    }
    if finished(&v.status) {
        // Info: (20261219 - Luphia) 已取消或逾時：只釋放環境
        return release_env(s, &v, kept).await;
    }
    let c = counts(s, id).await?;
    let mut error = error;
    if error.is_none() && verdict(&c) == "passed" {
        let row: AnalysisRow = sqlx::query_as("SELECT * FROM analyses WHERE id=?")
            .bind(&v.analysis)
            .fetch_one(&s.db)
            .await?;
        let a: caloud_analyzer::Analysis = serde_json::from_str(&row.result).map_err(|e| ApiError::Internal(e.into()))?;
        let stages: Value = serde_json::from_str(&v.stages).unwrap_or_default();
        if let Some(stage) = incomplete(&stages, a.verify.test.is_some()) {
            error = Some(format!("必要驗證階段未完成：{stage}"));
        }
    }
    let status = match error.as_deref() {
        Some("已取消") => "canceled",
        Some(_) => "error",
        None => verdict(&c),
    };
    let terminal = sqlx::query_as::<_, Verification>(
        "UPDATE verifications SET status = ?, error = ?, counts = ?, stage = NULL, finished_at = ?, \
         stages = json_set(stages, '$.report', 'passed') WHERE id = ? AND finished_at IS NULL RETURNING *",
    )
    .bind(status)
    .bind(&error)
    .bind(c.to_string())
    .bind(now())
    .bind(id)
    .fetch_optional(&s.db)
    .await?;
    let Some(terminal) = terminal else {
        return release_env(s, &get(s, id).await?, kept).await;
    };
    notify_github(s, terminal).await;
    release_env(s, &v, kept).await?;
    audit(
        &s.db,
        None,
        "verification_done",
        Some(&v.project),
        Some(&format!(
            "via=agent; {status} {} blocker={} high={}",
            v.commit_sha.chars().take(12).collect::<String>(),
            c["blocker"],
            c["high"]
        )),
    )
    .await;
    if status == "passed" && v.deploy_after {
        if let Ok(p) = sqlx::query_as::<_, Project>("SELECT * FROM projects WHERE id = ?")
            .bind(&v.project)
            .fetch_one(&s.db)
            .await
        {
            // Info: (20261219 - Luphia) 確認的設定（設定指紋）在驗證期間沒有變（ADR 0024）
            let now_settings = deploy::confirmed(s, &p).await.ok().as_ref().and_then(deploy::settings_key);
            let ran = v.settings.clone();
            let note = if now_settings.is_none() || now_settings != ran {
                Some("驗證期間設定有變動，未自動部署；可在紀錄中部署這個版本。".to_string())
            } else {
                let via = if v.trigger == "push" { "github" } else { "web" };
                match deploy::deploy_verified(s, &p, &v.commit_sha, via, v.created_by.as_deref()).await {
                    Ok(()) => None,
                    Err(e) => {
                        tracing::warn!(project = %p.id, error = %e, "deploy after verification failed");
                        Some(format!("未自動部署：{e}"))
                    }
                }
            };
            if let Some(n) = note {
                sqlx::query("UPDATE verifications SET deploy_note = ? WHERE id = ?")
                    .bind(n.chars().take(500).collect::<String>())
                    .bind(id)
                    .execute(&s.db)
                    .await?;
            }
        }
    }
    Ok(())
}

/// Info: (20261219 - Luphia) ADR 0021：完成 GitHub check run 與 PR 留言（背景）
async fn notify_github(s: &AppState, v: Verification) {
    if v.check_run_id.is_none() && v.pr_number.is_none() {
        return;
    }
    let id = &v.id;
    let Ok(p) = sqlx::query_as::<_, Project>("SELECT * FROM projects WHERE id = ?")
        .bind(&v.project)
        .fetch_one(&s.db)
        .await
    else {
        return;
    };
    if p.installation_id.is_none() {
        return;
    }
    let list: Vec<Value> = issues(s, id)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter_map(|i| serde_json::to_value(i).ok())
        .collect();
    let s2 = s.clone();
    tokio::spawn(async move { crate::github::checks::complete(&s2, &p, &v, &list).await });
}

/// Info: (20261219 - Luphia) `GET /api/projects/{id}/verifications`
pub async fn list(s: &AppState, me: &CurrentUser, project: &str) -> ApiResult<Vec<Verification>> {
    owned(s, me, project).await?;
    Ok(
        sqlx::query_as("SELECT * FROM verifications WHERE project = ? ORDER BY created_at DESC, rowid DESC LIMIT ?")
            .bind(project)
            .bind(KEEP_RUNS)
            .fetch_all(&s.db)
            .await?,
    )
}

/// Info: (20261219 - Luphia) 專案頁：最近一次與目標 commit 是否已通過
pub(crate) async fn summary(s: &AppState, p: &Project) -> ApiResult<Value> {
    let latest: Option<Verification> =
        sqlx::query_as("SELECT * FROM verifications WHERE project = ? ORDER BY created_at DESC, rowid DESC LIMIT 1")
            .bind(&p.id)
            .fetch_optional(&s.db)
            .await?;
    let verified = match deploy::target(s, p).await {
        Ok(t) if !t.pending_changes => passed(s, &p.id, &t.commit, &t.settings).await?,
        _ => false,
    };
    // Info: (20261219 - Luphia) ADR 0024：最近 3 次已結束驗證的平均耗時（預估剩餘時間）
    let avg: Option<f64> = sqlx::query_scalar(
        "SELECT AVG(finished_at - started_at) FROM (SELECT finished_at, started_at FROM verifications \
         WHERE project = ? AND status IN ('passed', 'failed') AND trigger != 'pr' AND started_at IS NOT NULL AND finished_at IS NOT NULL \
         ORDER BY created_at DESC, rowid DESC LIMIT 3)",
    )
    .bind(&p.id)
    .fetch_one(&s.db)
    .await?;
    Ok(json!({ "latest": latest, "verified": verified, "avg_secs": avg.map(|x| x.round() as i64) }))
}

async fn issues(s: &AppState, id: &str) -> ApiResult<Vec<IssueRow>> {
    Ok(sqlx::query_as(
        "SELECT fingerprint, severity, stage, rule, title, detail, file, line, snippet FROM verification_issues WHERE verification = ? \
         ORDER BY CASE severity WHEN 'blocker' THEN 0 WHEN 'high' THEN 1 WHEN 'medium' THEN 2 ELSE 3 END, id",
    )
    .bind(id)
    .fetch_all(&s.db)
    .await?)
}

/// Info: (20261219 - Luphia) 同分支上一次完成的執行（FR-RPT-02）
async fn previous(s: &AppState, v: &Verification) -> ApiResult<Option<String>> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM verifications WHERE project = ? AND branch = ? AND status IN ('passed', 'failed') AND created_at <= ? AND id != ? \
         ORDER BY created_at DESC, rowid DESC LIMIT 1",
    )
    .bind(&v.project)
    .bind(&v.branch)
    .bind(v.created_at)
    .bind(&v.id)
    .fetch_optional(&s.db)
    .await?)
}

/// Info: (20261219 - Luphia) `GET /api/verifications/{id}`
pub async fn detail(s: &AppState, me: &CurrentUser, id: &str) -> ApiResult<Value> {
    let v = owned_run(s, me, id).await?;
    detail_of(s, v).await
}

/// Info: (20261219 - Luphia) 一次驗證的詳細資料（呼叫端已確認權限；ADR 0028 的 MCP 工具共用）
pub(crate) async fn detail_of(s: &AppState, v: Verification) -> ApiResult<Value> {
    let id = v.id.clone();
    let id = id.as_str();
    let cur = issues(s, id).await?;
    let prev = previous(s, &v).await?;
    let before: Vec<IssueRow> = match &prev {
        Some(p) => issues(s, p).await?,
        None => vec![],
    };
    let old: HashSet<&str> = before.iter().map(|i| i.fingerprint.as_str()).collect();
    let now_fp: HashSet<&str> = cur.iter().map(|i| i.fingerprint.as_str()).collect();
    let tagged: Vec<Value> = cur
        .iter()
        .map(|i| {
            let mut j = serde_json::to_value(i).unwrap_or_default();
            j["change"] = if prev.is_none() || !old.contains(i.fingerprint.as_str()) {
                "new"
            } else {
                "existing"
            }
            .into();
            j
        })
        .collect();
    let fixed: Vec<&IssueRow> = if finished(&v.status) {
        before.iter().filter(|i| !now_fp.contains(i.fingerprint.as_str())).collect()
    } else {
        vec![]
    };
    let mut logs: Vec<(i64, String, String, i64)> =
        sqlx::query_as("SELECT id, stage, line, at FROM verification_logs WHERE verification = ? ORDER BY id DESC LIMIT ?")
            .bind(id)
            .bind(SHOW_LOGS)
            .fetch_all(&s.db)
            .await?;
    logs.reverse();
    Ok(json!({
        "verification": v,
        "issues": tagged,
        "fixed": fixed,
        "previous": prev,
        "logs": logs.into_iter().map(|(id, stage, line, at)| json!({ "id": id, "stage": stage, "line": line, "at": at })).collect::<Vec<_>>(),
    }))
}

/// Info: (20261219 - Luphia) `POST /api/verifications/{id}/cancel`
pub async fn cancel(s: &AppState, me: &CurrentUser, id: &str) -> ApiResult<()> {
    let v = owned_run(s, me, id).await?;
    if finished(&v.status) {
        return Err(conflict("這次驗證已經結束。"));
    }
    cancel_run(s, &v, "使用者取消").await?;
    audit(
        &s.db,
        Some(&me.0.account),
        "verification_cancel",
        Some(&v.project),
        me.audit_detail(Some(id)).as_deref(),
    )
    .await;
    Ok(())
}

/// Info: (20261219 - Luphia) Markdown 報告（FR-RPT-03）
pub async fn report_md(s: &AppState, me: &CurrentUser, id: &str) -> ApiResult<String> {
    let v = owned_run(s, me, id).await?;
    report_md_of(s, v).await
}

/// Info: (20261219 - Luphia) Markdown 報告（呼叫端已確認權限）
pub(crate) async fn report_md_of(s: &AppState, v: Verification) -> ApiResult<String> {
    let d = detail_of(s, v).await?;
    let v = &d["verification"];
    let name: String = sqlx::query_scalar("SELECT name FROM projects WHERE id = ?")
        .bind(v["project"].as_str().unwrap_or_default())
        .fetch_one(&s.db)
        .await?;
    let mut md = format!(
        "# 驗證報告：{name}\n\n- 結果：**{}**\n- Commit：`{}`（{}）\n- 觸發：{}\n- 問題：Blocker {}、High {}、Medium {}、Low {}\n",
        v["status"].as_str().unwrap_or_default(),
        v["commit"].as_str().unwrap_or_default(),
        v["branch"].as_str().unwrap_or_default(),
        v["trigger"].as_str().unwrap_or_default(),
        v["counts"]["blocker"],
        v["counts"]["high"],
        v["counts"]["medium"],
        v["counts"]["low"],
    );
    if let Some(e) = v["error"].as_str() {
        md.push_str(&format!("- 錯誤：{e}\n"));
    }
    md.push_str("\n## 階段\n\n| 階段 | 狀態 |\n| --- | --- |\n");
    for st in VERIFY_STAGES {
        md.push_str(&format!("| {st} | {} |\n", v["stages"][st].as_str().unwrap_or("pending")));
    }
    md.push_str("\n## 問題\n\n");
    let list = d["issues"].as_array().cloned().unwrap_or_default();
    if list.is_empty() {
        md.push_str("沒有發現問題。\n");
    } else {
        md.push_str("| 等級 | 變化 | 階段 | 問題 | 位置 |\n| --- | --- | --- | --- | --- |\n");
        let cell = |x: &str| x.replace('|', "\\|").replace('\n', " ");
        for i in &list {
            let loc = match (i["file"].as_str(), i["line"].as_i64()) {
                (Some(f), Some(l)) => format!("`{f}:{l}`"),
                (Some(f), None) => format!("`{f}`"),
                _ => String::new(),
            };
            md.push_str(&format!(
                "| {} | {} | {} | {}{} | {} |\n",
                i["severity"].as_str().unwrap_or_default(),
                if i["change"] == "new" { "新增" } else { "仍存在" },
                i["stage"].as_str().unwrap_or_default(),
                cell(i["title"].as_str().unwrap_or_default()),
                match i["detail"].as_str() {
                    Some(d) if !d.is_empty() => format!("<br>{}", cell(d)),
                    _ => String::new(),
                },
                loc
            ));
        }
    }
    let fixed = d["fixed"].as_array().cloned().unwrap_or_default();
    if !fixed.is_empty() {
        md.push_str("\n## 已修正（相對前次）\n\n");
        for i in fixed {
            md.push_str(&format!(
                "- {}：{}\n",
                i["severity"].as_str().unwrap_or_default(),
                i["title"].as_str().unwrap_or_default()
            ));
        }
    }
    Ok(md)
}

/// Info: (20261219 - Luphia) 背景巡檢（每分鐘）
pub fn spawn_sweeper(s: AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        loop {
            tick.tick().await;
            if let Err(e) = sweep(&s).await {
                tracing::warn!(error = %e, "verification sweep failed");
            }
        }
    });
}

// Info: (20261229 - Luphia) FR-OPS-43 專案刪除可能連帶移除驗證紀錄。
const ORPHANS: &str = "SELECT subdomain, node FROM environments e
    WHERE kind = 'verify' AND project IS NULL AND updated_at < ?
    AND NOT EXISTS (SELECT 1 FROM verifications v WHERE v.env = e.subdomain)";

/// Info: (20261219 - Luphia) 逾時或節點離線 → error；到期的保留環境 → destroy；每個專案保留最近 50 次
pub async fn sweep(s: &AppState) -> ApiResult<()> {
    let t = now();
    let running: Vec<Verification> = sqlx::query_as("SELECT * FROM verifications WHERE status IN ('queued', 'running')")
        .fetch_all(&s.db)
        .await?;
    for v in running {
        let offline = v.node.as_deref().is_some_and(|n| !s.agents.is_connected(n));
        let late = t - v.started_at.unwrap_or(v.created_at) > RUN_TIMEOUT;
        if offline || late {
            let why = if offline { "Runner 節點離線" } else { "驗證逾時" };
            let terminal = sqlx::query_as::<_, Verification>("UPDATE verifications SET status = 'error', error = ?, finished_at = ?, keep_until = ?, stage = NULL WHERE id = ? AND status IN ('queued','running') RETURNING *")
                .bind(why).bind(t).bind(t + KEEP_SECS).bind(&v.id).fetch_optional(&s.db).await?;
            let Some(terminal) = terminal else {
                continue;
            };
            notify_github(s, terminal).await;
            if let Some(node) = v.node.as_deref().filter(|n| s.agents.is_connected(n)) {
                s.agents.send(node, ServerMsg::CancelVerify { id: v.id.clone() });
            }
        }
    }
    let orphans: Vec<(String, String)> = sqlx::query_as(ORPHANS).bind(t - KEEP_SECS).fetch_all(&s.db).await?;
    for (sub, node) in orphans {
        if s.agents.is_connected(&node) {
            let env = envs::get(s, &sub).await?;
            if env.kind == "verify" && env.project.is_none() && env.node == node {
                envs::request_destroy(s, &env).await?;
            }
        }
    }
    let expired: Vec<Verification> = sqlx::query_as("SELECT * FROM verifications WHERE keep_until IS NOT NULL AND keep_until < ?")
        .bind(t)
        .fetch_all(&s.db)
        .await?;
    for v in expired {
        // Info: (20261219 - Luphia) FR-CI-08：離線延後，重試前核對節點與環境類型，直到確認清理才解除保留。
        if let Some(sub) = &v.env {
            match envs::get(s, sub).await {
                Ok(e) if e.kind == "verify" && Some(&e.node) == v.node.as_ref() => {
                    if s.agents.is_connected(&e.node) {
                        envs::request_destroy(s, &e).await?;
                        release_env(s, &v, true).await?;
                    }
                    continue;
                }
                Ok(_) | Err(ApiError::NotFound) => {}
                Err(e) => return Err(e),
            }
        }
        sqlx::query("UPDATE verifications SET keep_until = NULL WHERE id = ?")
            .bind(&v.id)
            .execute(&s.db)
            .await?;
    }
    sqlx::query(
        "DELETE FROM verifications WHERE id IN (SELECT id FROM (SELECT id, ROW_NUMBER() OVER (PARTITION BY project ORDER BY created_at DESC, rowid DESC) AS n \
         FROM verifications) WHERE n > ?) AND status NOT IN ('queued', 'running') AND keep_until IS NULL",
    )
    .bind(KEEP_RUNS)
    .execute(&s.db)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Info: (20261229 - Luphia) FR-OPS-43
    #[tokio::test]
    async fn only_stale_unreferenced_verifications_are_reclaimed() {
        let db = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE environments(subdomain, node, kind, project, updated_at);
            CREATE TABLE verifications(env);
            INSERT INTO verifications VALUES ('kept'),(NULL);
            INSERT INTO environments VALUES ('old','a','verify',NULL,1),('new','b','verify',NULL,2),
            ('kept','a','verify',NULL,1),('prod','a','production',NULL,1),('linked','a','verify','p',1);",
        )
        .execute(&db)
        .await
        .unwrap();
        let rows: Vec<(String, String)> = sqlx::query_as(ORPHANS).bind(2).fetch_all(&db).await.unwrap();
        assert_eq!(rows, vec![("old".into(), "a".into())]);
    }

    // Info: (20261219 - Luphia) FR-RPT-05：不同驗證交錯寫入，最後一筆啟動錯誤仍可讀取。
    #[tokio::test]
    async fn rolling_logs_are_isolated() {
        let db = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE verification_logs(id INTEGER PRIMARY KEY, verification TEXT, stage TEXT, line TEXT, at INTEGER)")
            .execute(&db)
            .await
            .unwrap();
        sqlx::query("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<2000) INSERT INTO verification_logs(verification,line) SELECT 'v',i FROM n").execute(&db).await.unwrap();
        append_log(&db, "other", "build", "keep").await.unwrap();
        append_log(&db, "v", "start", "network error").await.unwrap();
        let rows: Vec<String> = sqlx::query_scalar("SELECT line FROM verification_logs WHERE verification='v' ORDER BY id")
            .fetch_all(&db)
            .await
            .unwrap();
        assert_eq!(rows.len(), 2000);
        assert_eq!(rows[0], "2");
        assert_eq!(rows[1999], "network error");
        sqlx::query("UPDATE verification_logs SET stage='fetch' WHERE verification='v' AND line='2'")
            .execute(&db)
            .await
            .unwrap();
        append_log(&db, "v", "test", "summary").await.unwrap();
        let oldest: String = sqlx::query_scalar("SELECT line FROM verification_logs WHERE verification='v' ORDER BY id LIMIT 1")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(oldest, "2");
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT line FROM verification_logs WHERE verification='other'")
                .fetch_one(&db)
                .await
                .unwrap(),
            "keep"
        );
    }

    // Info: (20261219 - Luphia) FR-RPT-01
    // Info: (20261226 - Luphia) FR-CI-10 僅未設定測試時允許略過。
    #[test]
    fn required_stages() {
        let mut stages = json!({"analyze":"passed","fetch":"passed","build":"passed","static":"passed","start":"passed","test":"skipped","smoke":"passed","logs":"passed","destroy":"passed"});
        assert_eq!(incomplete(&stages, true), Some("test"));
        assert_eq!(incomplete(&stages, false), None);
        stages["static"] = "pending".into();
        assert_eq!(incomplete(&stages, false), Some("static"));
    }
    #[test]
    fn fingerprints_and_verdict() {
        let i = |title: &str, file: Option<&str>| Issue {
            severity: "high".into(),
            stage: "logs".into(),
            rule: "logs/restart".into(),
            title: title.into(),
            detail: "x".into(),
            file: file.map(str::to_string),
            line: Some(3),
            snippet: None,
        };
        assert_eq!(
            fingerprint(&i("`web-1` 重啟了 2 次", None)),
            fingerprint(&i("`web-1` 重啟了 5 次", None))
        );
        assert_ne!(fingerprint(&i("a", Some("x.ts"))), fingerprint(&i("a", Some("y.ts"))));
        assert_eq!(fingerprint(&i("a", None)).len(), 16);
        assert_eq!(verdict(&json!({"blocker": 0, "high": 0, "medium": 3})), "passed");
        assert_eq!(verdict(&json!({"blocker": 1})), "failed");
        assert_eq!(verdict(&json!({"high": 2})), "failed");
    }
}
