//! Info: (20261219 - Luphia) 部署策略（FR-ENV-10，[ADR 0031](../../../../docs/adr/0031-blue-green.md)）：
//! Info: (20261219 - Luphia) 預設藍綠；符合條件時改用先停後啟，並說明原因。
use super::deploy::Target;
use super::environments::Environment;
use crate::error::ApiResult;
use crate::AppState;
use caloud_analyzer::Analysis;
use caloud_core::agent::{STRATEGY_BLUE_GREEN, STRATEGY_RECREATE};
use caloud_core::model::Project;
use caloud_orchestrator::handoff::{self, fixed_dependencies};
use serde::Serialize;
use serde_yaml::Value;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Strategy {
    pub mode: &'static str,
    /// Info: (20261219 - Luphia) 改用先停後啟的原因（藍綠時為空）
    pub reasons: Vec<String>,
}

impl Strategy {
    pub fn reason_text(&self) -> Option<String> {
        (!self.reasons.is_empty()).then(|| self.reasons.join("；"))
    }
}

/// Info: (20261219 - Luphia) compose 中由儲存庫建置的服務（有 `build`）
pub fn built_services(compose: &Value) -> Vec<String> {
    compose["services"]
        .as_mapping()
        .map(|m| {
            m.iter()
                .filter(|(_, v)| v.get("build").is_some())
                .filter_map(|(k, _)| k.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

// Info: (20270102 - Luphia) FR-OPS-51 使用相同服務清單預檢和預留新槽。
pub(super) fn parallel_budget(t: &Target, built: &[String]) -> (i64, i64) {
    built.iter().fold((0i64, 0i64), |(c, m), b| {
        let l = t.limits.iter().find(|l| &l.service == b);
        (
            c + l.map_or(1000, |l| l.cpu_millis as i64),
            m + l.map_or(1024, |l| l.memory_mb as i64) * 1024 * 1024,
        )
    })
}

/// Info: (20261219 - Luphia) 依專案設定、環境與這次的部署目標決定策略
pub(crate) async fn decide(s: &AppState, p: &Project, env: Option<&Environment>, t: &Target) -> ApiResult<Strategy> {
    let mut reasons = Vec::new();
    let recreate = |reasons: Vec<String>| Strategy {
        mode: STRATEGY_RECREATE,
        reasons,
    };
    if p.deploy_strategy == STRATEGY_RECREATE {
        return Ok(recreate(vec!["專案設定為一律先停後啟".into()]));
    }
    match env {
        None => return Ok(recreate(vec!["第一次部署".into()])),
        Some(e) if e.status != "running" || e.running_commit.is_none() => return Ok(recreate(vec!["環境目前不是運作中".into()])),
        _ => {}
    }
    let depth = t.compose_dir.split('/').filter(|x| !x.is_empty()).count();
    let v = caloud_orchestrator::validate_with(&t.compose, caloud_orchestrator::Policy::platform(depth))
        .map_err(|e| crate::error::ApiError::Conflict(e.to_string()))?;
    let built = built_services(&v.doc);
    let writer = handoff::single_writer(&v, &built, &t.public_service).map_err(crate::error::ApiError::Conflict)?;
    if built.is_empty() {
        return Ok(recreate(vec!["沒有從儲存庫建置的服務".into()]));
    }
    if let Some(g) = v.gpu_services.iter().find(|g| built.contains(*g)) {
        reasons.push(format!("`{g}` 使用 GPU，兩個版本同時執行會搶顯示記憶體"));
    }
    // Info: (20261219 - Luphia) 以檔案保存資料（SQLite、.data 等）：兩版同時寫入會衝突
    let result: Option<String> = sqlx::query_scalar("SELECT result FROM analyses WHERE id = ?")
        .bind(&t.analysis)
        .fetch_optional(&s.db)
        .await?;
    if let Some(a) = result
        .filter(|_| writer.is_none())
        .and_then(|r| serde_json::from_str::<Analysis>(&r).ok())
    {
        if let Some(v) = a
            .findings
            .iter()
            .filter_map(|f| f.volume.as_ref())
            .find(|v| built.contains(&v.service))
        {
            reasons.push(format!(
                "`{}` 把資料寫在本機目錄 `{}`，兩個版本同時寫入可能衝突",
                v.service, v.target
            ));
        }
    }
    // Info: (20261227 - Luphia) FR-ENV-10 單例會在入口探測成功後搬到新槽位，舊版 Runner 維持先停後啟。
    let mut moving = built.clone();
    let solo = caloud_orchestrator::sandbox::singletons(&v, &t.public_service).map_err(crate::error::ApiError::Conflict)?;
    if let Some(e) = env.filter(|_| !solo.is_empty()) {
        let node = super::admin::get_node(s, &e.node).await?;
        if !node
            .specs
            .capabilities
            .iter()
            .any(|c| c == caloud_orchestrator::sandbox::GPU_SINGLETON)
            || !built.contains(&t.public_service)
            || solo.iter().any(|name| !e.gpus.iter().any(|g| g.service == *name))
        {
            reasons.push("GPU 單例交接需要支援的 Runner、既有 GPU 服務及可探測的建置入口".into());
        }
        moving.extend(solo);
    }
    // Info: (20261231 - Luphia) FR-ENV-26 背景單例仍須參加驗證，且舊 Runner 不可遺留舊位址。
    let follow = handoff::followers(&v, &built, &t.public_service).map_err(crate::error::ApiError::Conflict)?;
    if let Some(e) = env.filter(|_| !follow.is_empty() || writer.is_some()) {
        let node = super::admin::get_node(s, &e.node).await?;
        if ![caloud_core::agent::CAP_SLOT_FOLLOW, caloud_core::agent::CAP_HTTP_SWITCH]
            .iter()
            .all(|cap| node.specs.capabilities.iter().any(|v| v == cap))
            || e.services.iter().map(|s| &s.name).ne(v.services.iter())
        {
            reasons.push("背景交接需要支援的 Runner，且服務清單與順序必須與線上環境一致".into());
        }
        if writer.is_some()
            && (!node.specs.capabilities.iter().any(|v| v == caloud_core::agent::CAP_SINGLE_WRITER)
                || !super::writer::controlled(s, &e.subdomain).await?
                || e.public_port != t.public_port
                || e.public_service != t.public_service
                || t.migrate
                || !t.verify.release.is_empty())
        {
            reasons.push("單一寫入者需要支援排空的 Runner、固定 HTTP 入口及相同節點，不可執行發布前任務或遷移".into());
        }
        moving.extend(follow);
        let old: String = sqlx::query_scalar("SELECT compose FROM environments WHERE subdomain=?")
            .bind(&e.subdomain)
            .fetch_one(&s.db)
            .await?;
        match caloud_orchestrator::validate_with(&old, caloud_orchestrator::Policy::platform(depth)) {
            Ok(active) => {
                let check = match &writer {
                    Some(lease) => handoff::writer_transition(&active, &v, &moving, &t.public_service, lease),
                    None => handoff::check_fixed(&active, &v, &moving),
                };
                if let Err(message) = check {
                    reasons.push(message);
                }
            }
            Err(_) => reasons.push("原槽設定無法比對，不交接背景服務".into()),
        }
    }
    if let Some(writer) = handoff::writer(&v.doc, &built).filter(|_| writer.is_none()) {
        reasons.push(format!("`{writer}` 會寫入具名卷，無法同時啟動兩位寫入者"));
    }
    reasons.extend(fixed_dependencies(&v.doc, &moving));
    // Info: (20261219 - Luphia) 節點要能再執行一份建置的服務
    if let Some(e) = env.filter(|_| writer.is_none()) {
        let node: Option<(i64, i64)> = sqlx::query_as("SELECT free_cpu,free_mem FROM placement_capacity WHERE node=?")
            .bind(&e.node)
            .fetch_optional(&s.db)
            .await?;
        if let Some((free_cpu, free_mem)) = node {
            let (cpu, mem) = parallel_budget(t, &built);
            if free_cpu < cpu || free_mem < mem {
                reasons.push("節點剩餘的資源不足以同時執行兩個版本".into());
            }
        }
    }
    Ok(if reasons.is_empty() {
        Strategy {
            mode: STRATEGY_BLUE_GREEN,
            reasons,
        }
    } else {
        recreate(reasons)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_built_services_and_dependents() {
        let doc: Value = serde_yaml::from_str(
            "services:\n  web:\n    build: .\n  worker:\n    build: .\n  db:\n    image: postgres\n  proxy:\n    image: nginx\n    depends_on: [web]\n  cron:\n    image: alpine\n    environment:\n      TARGET: http://worker:8080/tick\n  cache:\n    image: redis\n    environment: [A=1]\n",
        )
        .unwrap();
        let built = built_services(&doc);
        assert_eq!(built, ["web", "worker"]);
        let deps = fixed_dependencies(&doc, &built);
        assert_eq!(deps.len(), 2, "{deps:?}");
        assert!(deps[0].contains("`proxy`") && deps[0].contains("`web`"));
        assert!(deps[1].contains("`cron`") && deps[1].contains("`worker`"));
    }
}
