//! Info: (20261219 - Luphia) 部署策略（FR-ENV-10，[ADR 0031](../../../../docs/adr/0031-blue-green.md)）：
//! Info: (20261219 - Luphia) 預設藍綠；符合條件時改用先停後啟，並說明原因。
use super::deploy::Target;
use super::environments::Environment;
use crate::error::ApiResult;
use crate::AppState;
use caloud_analyzer::Analysis;
use caloud_core::agent::{STRATEGY_BLUE_GREEN, STRATEGY_RECREATE};
use caloud_core::model::Project;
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

/// Info: (20261219 - Luphia) 非建置的服務依賴建置的服務：它的 `extra_hosts` 不會跟著切換
fn depends_on_built(compose: &Value, built: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let Some(services) = compose["services"].as_mapping() else {
        return out;
    };
    for (k, v) in services {
        let Some(name) = k.as_str() else { continue };
        if built.iter().any(|b| b == name) {
            continue;
        }
        let mut refs: Vec<String> = Vec::new();
        match v.get("depends_on") {
            Some(Value::Sequence(l)) => refs.extend(l.iter().filter_map(Value::as_str).map(str::to_string)),
            Some(Value::Mapping(m)) => refs.extend(m.keys().filter_map(Value::as_str).map(str::to_string)),
            _ => {}
        }
        if let Some(Value::Sequence(l)) = v.get("links") {
            refs.extend(
                l.iter()
                    .filter_map(Value::as_str)
                    .map(|x| x.split(':').next().unwrap_or(x).to_string()),
            );
        }
        let values: Vec<String> = match v.get("environment") {
            Some(Value::Mapping(m)) => m.values().filter_map(|x| x.as_str().map(str::to_string)).collect(),
            Some(Value::Sequence(l)) => l.iter().filter_map(Value::as_str).map(str::to_string).collect(),
            _ => vec![],
        };
        let hit = built.iter().find(|b| {
            refs.iter().any(|r| r == *b)
                || values
                    .iter()
                    .any(|x| x.contains(&format!("{b}:")) || x.contains(&format!("//{b}")) || x.contains(&format!("@{b}")))
        });
        if let Some(b) = hit {
            out.push(format!("`{name}` 依賴建置的服務 `{b}`，它不會跟著切換"));
        }
    }
    out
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
    if let Some(a) = result.and_then(|r| serde_json::from_str::<Analysis>(&r).ok()) {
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
    reasons.extend(depends_on_built(&v.doc, &moving));
    // Info: (20261219 - Luphia) 節點要能再執行一份建置的服務
    if let Some(e) = env {
        let node: Option<(i64, i64, i64, i64)> =
            sqlx::query_as("SELECT alloc_cpu, alloc_mem, assigned_cpu, assigned_mem FROM nodes WHERE id = ?")
                .bind(&e.node)
                .fetch_optional(&s.db)
                .await?;
        if let Some((alloc_cpu, alloc_mem, used_cpu, used_mem)) = node {
            let (cpu, mem) = built.iter().fold((0i64, 0i64), |(c, m), b| {
                let l = t.limits.iter().find(|l| &l.service == b);
                (
                    c + l.map_or(1000, |l| l.cpu_millis as i64),
                    m + l.map_or(1024, |l| l.memory_mb as i64) * 1024 * 1024,
                )
            });
            if alloc_cpu - used_cpu < cpu || alloc_mem - used_mem < mem {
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
        let deps = depends_on_built(&doc, &built);
        assert_eq!(deps.len(), 2, "{deps:?}");
        assert!(deps[0].contains("`proxy`") && deps[0].contains("`web`"));
        assert!(deps[1].contains("`cron`") && deps[1].contains("`worker`"));
    }
}
