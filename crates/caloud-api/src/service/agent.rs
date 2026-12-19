//! Info: (20261219 - Luphia) AI Agent 讀取驗證結果（FR-MCP-13，[ADR 0028](../../../../docs/adr/0028-agent-read-keys.md)）。
//!
//! Info: (20261219 - Luphia) 全部唯讀；呼叫端（MCP）已確認可以讀取 `project`。
use super::verify::{self, Verification};
use crate::error::{ApiError, ApiResult};
use crate::AppState;
use caloud_core::agent::VERIFY_STAGES;
use caloud_core::model::Project;
use serde_json::{json, Value};
use std::time::Duration;

fn bad(m: impl Into<String>) -> ApiError {
    ApiError::BadRequest(m.into())
}

/// Info: (20261219 - Luphia) 依規則前綴的修正方向
pub fn hint_for(rule: &str) -> &'static str {
    match rule.split('/').next().unwrap_or_default() {
        "infra" => "請平台管理員核對 Runner 的 Docker 網段占用與保留環境後再驗證，勿強制部署。",
        "secret" => "撤銷並更換這個金鑰或密碼，從程式碼與 git 歷史中移除，改用 Caloud 的秘密變數注入。",
        "vuln" => "把相依套件升級到 detail 標示的修正版本（或更新的版本），更新 lock 檔後重新驗證。",
        "test" => "專案測試失敗：用 get_logs（stage: test）找出失敗的測試與錯誤訊息，在本機重現後修正。",
        "lint" => "lint 未通過：依位置與 detail 修正；用 get_logs（stage: static）看完整輸出。",
        "logs" => "服務執行時的 log 出現錯誤：用 get_logs（stage: logs、start）看前後文，修正啟動或執行時的錯誤。",
        "smoke" => "對外服務沒有正確回應：確認服務監聽的 port、啟動指令與健康狀態；用 get_logs（stage: smoke、start）。",
        "release" => "發布前任務（migration、seed）失敗：用 get_logs（stage: start）看輸出並修正任務。",
        "build" => "建置失敗：用 get_logs（stage: build）看建置輸出並修正 Dockerfile 或相依套件。",
        "analyze" => "設定或解析問題：請專案擁有者在 Caloud 專案頁確認設定。",
        _ => "依 title、detail 與位置修正；需要時用 get_logs 看該階段的輸出。",
    }
}

async fn project(s: &AppState, pid: &str) -> ApiResult<Project> {
    sqlx::query_as("SELECT * FROM projects WHERE id = ?")
        .bind(pid)
        .fetch_optional(&s.db)
        .await?
        .ok_or(ApiError::NotFound)
}

/// Info: (20261219 - Luphia) 屬於這個專案的驗證
async fn run(s: &AppState, pid: &str, vid: &str) -> ApiResult<Verification> {
    let v = verify::get(s, vid).await.map_err(|_| ApiError::NotFound)?;
    (v.project == pid).then_some(v).ok_or(ApiError::NotFound)
}

fn check_prefix(commit: &str) -> ApiResult<String> {
    let c = commit.trim().to_ascii_lowercase();
    if c.len() < 7 || c.len() > 40 || !c.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad("commit 需為 7 到 40 碼的 sha。"));
    }
    Ok(c)
}

/// Info: (20261219 - Luphia) 某個 commit 最近一次驗證（含 PR）
async fn by_commit(s: &AppState, pid: &str, commit: &str) -> ApiResult<Option<Verification>> {
    let c = check_prefix(commit)?;
    Ok(sqlx::query_as(
        "SELECT * FROM verifications WHERE project = ? AND commit_sha LIKE ? || '%' ORDER BY created_at DESC, rowid DESC LIMIT 1",
    )
    .bind(pid)
    .bind(&c)
    .fetch_optional(&s.db)
    .await?)
}

fn summary(v: &Verification) -> Value {
    let stages: Value = serde_json::from_str(&v.stages).unwrap_or(Value::Null);
    let failed: Vec<&str> = VERIFY_STAGES.iter().copied().filter(|st| stages[st] == "failed").collect();
    let mut j = serde_json::to_value(v).unwrap_or_default();
    j["failed_stages"] = json!(failed);
    j
}

/// Info: (20261219 - Luphia) `get_project_status`
pub async fn status(s: &AppState, pid: &str) -> ApiResult<Value> {
    let p = project(s, pid).await?;
    let sub: Option<String> = sqlx::query_scalar("SELECT subdomain FROM environments WHERE project = ? AND kind = 'production'")
        .bind(pid)
        .fetch_optional(&s.db)
        .await?;
    let env = match sub {
        Some(sub) => super::environments::get(s, &sub).await.ok(),
        None => None,
    };
    let latest: Option<(String, String)> =
        sqlx::query_as("SELECT commit_sha, git_ref FROM analyses WHERE project = ? ORDER BY created_at DESC, rowid DESC LIMIT 1")
            .bind(pid)
            .fetch_optional(&s.db)
            .await?;
    let last_run: Option<Verification> =
        sqlx::query_as("SELECT * FROM verifications WHERE project = ? AND trigger != 'pr' ORDER BY created_at DESC, rowid DESC LIMIT 1")
            .bind(pid)
            .fetch_optional(&s.db)
            .await?;
    let plan: Option<Value> = match &p.confirmed_analysis {
        Some(a) => sqlx::query_scalar::<_, String>("SELECT result FROM analyses WHERE id = ?")
            .bind(a)
            .fetch_optional(&s.db)
            .await?
            .and_then(|r| serde_json::from_str::<Value>(&r).ok())
            .map(|r| r["verify"].clone()),
        None => None,
    };
    // Info: (20261219 - Luphia) ADR 0045：網址為主要網址
    let staging = match super::staging::staging(s, pid).await? {
        Some(e) => {
            let host = super::primary::public_host(s, &e.subdomain, &e.hostname).await?;
            Some(json!({ "url": format!("https://{host}"), "status": e.status, "commit": e.running_commit.or(e.commit_sha) }))
        }
        None => None,
    };
    let url = match env.as_ref() {
        Some(e) => Some(format!(
            "https://{}",
            super::primary::public_host(s, &e.subdomain, &e.hostname).await?
        )),
        None => None,
    };
    Ok(json!({
        "project": { "name": p.name, "repo": p.repo_full_name.clone().unwrap_or(p.repo_url.clone()), "root": p.root },
        "branch": p.git_ref.clone().or(p.branch.clone()),
        "running_commit": env.as_ref().and_then(|e| e.running_commit.clone()),
        "deployed_at": env.as_ref().and_then(|e| e.deployed_at),
        "environment_status": env.as_ref().map(|e| e.status.clone()),
        "url": url,
        "branch_commit": latest.map(|(c, _)| c),
        "latest_verification": last_run.as_ref().map(summary),
        "verify_plan": plan,
        "staging": staging,
    }))
}

/// Info: (20261219 - Luphia) `list_verifications`
pub async fn list(s: &AppState, pid: &str, commit: Option<&str>, branch: Option<&str>, limit: Option<i64>) -> ApiResult<Value> {
    let limit = limit.unwrap_or(10).clamp(1, 50);
    let commit = commit.map(check_prefix).transpose()?;
    let rows: Vec<Verification> = sqlx::query_as(
        "SELECT * FROM verifications WHERE project = ? AND (?2 IS NULL OR commit_sha LIKE ?2 || '%') AND (?3 IS NULL OR branch = ?3) \
         ORDER BY created_at DESC, rowid DESC LIMIT ?4",
    )
    .bind(pid)
    .bind(commit)
    .bind(branch)
    .bind(limit)
    .fetch_all(&s.db)
    .await?;
    Ok(json!({ "verifications": rows.iter().map(summary).collect::<Vec<_>>() }))
}

/// Info: (20261219 - Luphia) `get_verification`
pub async fn get(s: &AppState, pid: &str, vid: Option<&str>, commit: Option<&str>) -> ApiResult<Value> {
    let v = match (vid, commit) {
        (Some(id), _) => run(s, pid, id).await?,
        (None, Some(c)) => by_commit(s, pid, c).await?.ok_or_else(|| {
            ApiError::Conflict("這個 commit 還沒有驗證；push 後通常幾十秒內開始，可用 wait_for_verification 等待。".into())
        })?,
        (None, None) => sqlx::query_as("SELECT * FROM verifications WHERE project = ? ORDER BY created_at DESC, rowid DESC LIMIT 1")
            .bind(pid)
            .fetch_optional(&s.db)
            .await?
            .ok_or_else(|| ApiError::Conflict("這個專案還沒有任何驗證。".into()))?,
    };
    let d = verify::detail_of(s, v.clone()).await?;
    let count = |k: &str| {
        d["issues"]
            .as_array()
            .map(|a| a.iter().filter(|i| i["change"] == k).count())
            .unwrap_or(0)
    };
    Ok(json!({
        "verification": summary(&v),
        "compare": { "previous": d["previous"], "new": count("new"), "existing": count("existing"), "fixed": d["fixed"].as_array().map(Vec::len).unwrap_or(0) },
    }))
}

const SEV_ORDER: [&str; 4] = ["low", "medium", "high", "blocker"];

/// Info: (20261219 - Luphia) `get_issues`
pub async fn issues(
    s: &AppState,
    pid: &str,
    vid: &str,
    min_severity: Option<&str>,
    stage: Option<&str>,
    change: Option<&str>,
) -> ApiResult<Value> {
    let min = match min_severity {
        Some(m) => SEV_ORDER
            .iter()
            .position(|x| *x == m)
            .ok_or_else(|| bad("min_severity 需為 low、medium、high、blocker。"))?,
        None => 0,
    };
    let v = run(s, pid, vid).await?;
    let d = verify::detail_of(s, v).await?;
    let keep = |i: &Value| {
        SEV_ORDER.iter().position(|x| i["severity"] == *x).unwrap_or(0) >= min
            && stage.is_none_or(|st| i["stage"] == st)
            && change.is_none_or(|c| i["change"] == c)
    };
    let list: Vec<Value> = d["issues"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| keep(i))
        .map(|i| {
            let mut i = i.clone();
            i["hint"] = hint_for(i["rule"].as_str().unwrap_or_default()).into();
            i
        })
        .collect();
    Ok(json!({ "issues": list, "fixed": d["fixed"] }))
}

/// Info: (20261219 - Luphia) `get_logs`
pub async fn logs(s: &AppState, pid: &str, vid: &str, stage: Option<&str>, contains: Option<&str>, tail: Option<i64>) -> ApiResult<Value> {
    run(s, pid, vid).await?;
    let tail = tail.unwrap_or(200).clamp(1, 2000);
    let mut rows: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT stage, line, at FROM verification_logs WHERE verification = ?1 AND (?2 IS NULL OR stage = ?2) \
         AND (?3 IS NULL OR instr(line, ?3) > 0) ORDER BY id DESC LIMIT ?4",
    )
    .bind(vid)
    .bind(stage)
    .bind(contains)
    .bind(tail)
    .fetch_all(&s.db)
    .await?;
    rows.reverse();
    Ok(json!({ "logs": rows.into_iter().map(|(stage, line, at)| json!({ "stage": stage, "line": line, "at": at })).collect::<Vec<_>>() }))
}

/// Info: (20261219 - Luphia) `wait_for_verification`：等這個 commit 的驗證結束（最多 55 秒）
pub async fn wait(s: &AppState, pid: &str, commit: &str, timeout_secs: Option<i64>) -> ApiResult<Value> {
    check_prefix(commit)?;
    let timeout = timeout_secs.unwrap_or(30).clamp(1, 55);
    let until = tokio::time::Instant::now() + Duration::from_secs(timeout as u64);
    loop {
        let v = by_commit(s, pid, commit).await?;
        if let Some(v) = &v {
            if !matches!(v.status.as_str(), "queued" | "running") {
                return Ok(json!({ "done": true, "verification": summary(v), "hint": "用 get_issues 查看問題與已修正的項目。" }));
            }
        }
        if tokio::time::Instant::now() >= until {
            return Ok(json!({
                "done": false,
                "verification": v.as_ref().map(summary),
                "hint": if v.is_some() { "驗證仍在進行，請再呼叫一次 wait_for_verification。" } else { "還沒有這個 commit 的驗證：確認已 push 到專案追蹤的分支（或開了 PR），稍後再呼叫一次。" },
            }));
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Info: (20261219 - Luphia) `get_report`
pub async fn report(s: &AppState, pid: &str, vid: &str) -> ApiResult<Value> {
    let v = run(s, pid, vid).await?;
    Ok(json!({ "markdown": verify::report_md_of(s, v).await? }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_by_rule() {
        assert!(hint_for("secret/aws-access-key").contains("撤銷"));
        assert!(hint_for("vuln/GHSA-xxxx").contains("升級"));
        assert!(hint_for("test/failed").contains("stage: test"));
        assert!(hint_for("whatever").contains("get_logs"));
        assert!(check_prefix("abc").is_err() && check_prefix("ABCDEF1").is_ok() && check_prefix("zzzzzzz").is_err());
    }
}
