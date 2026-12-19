//! Info: (20261219 - Luphia) GPU 顯示記憶體需求與依卡排程（FR-ENV-21，[ADR 0047](../../../../docs/adr/0047-gpu-memory.md)）：
//! Info: (20261219 - Luphia) GPU 服務以 `x-caloud.gpu_memory` 宣告需要的顯示記憶體（未宣告＝獨占一張卡），
//! Info: (20261219 - Luphia) 排程時每個服務分到一張放得下的卡，記在 `environments.gpus`。
use super::deploy;
use super::projects::owned;
use crate::error::{ApiError, ApiResult};
use crate::{AppState, CurrentUser};
use caloud_analyzer::Analysis;
use caloud_core::agent::{GpuAssign, NodeSpecs};
use caloud_core::db::audit;
use caloud_core::model::Project;
use caloud_core::placement::{gpu_cards, GpuCard, GpuNeed};
use caloud_orchestrator::sandbox::{gpu_memory, MIN_GPU_MEMORY_MB};
use caloud_orchestrator::{validate_with, Policy, ValidatedCompose};
use serde::Deserialize;
use serde_json::{json, Value};
use serde_yaml::{Mapping, Value as Yaml};

/// Info: (20261219 - Luphia) 設定頁可填的上限（256 GB）
const MAX_GPU_MEMORY_MB: u64 = 262_144;

/// Info: (20261219 - Luphia) compose 中 GPU 服務的顯示記憶體需求；格式錯誤回傳說明
pub fn needs(v: &ValidatedCompose) -> Result<Vec<GpuNeed>, String> {
    Ok(gpu_memory(v)?
        .into_iter()
        .map(|(service, memory_mb)| GpuNeed { service, memory_mb })
        .collect())
}

/// Info: (20261219 - Luphia) 計算節點上各卡已配置量時要略過的環境
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Exclude<'a> {
    /// Info: (20261219 - Luphia) 重新部署的環境本身
    pub env: Option<&'a str>,
    /// Info: (20261219 - Luphia) 驗證：略過同專案 production／staging 的配置（ADR 0047 §2）
    pub project: Option<&'a str>,
    /// Info: (20261219 - Luphia) production／staging：略過同專案驗證環境的配置
    pub verify_of: Option<&'a str>,
}

/// Info: (20261219 - Luphia) 排程的 GPU 需求；`needs` 為空表示沒有 GPU 服務
#[derive(Debug, Clone, Default)]
pub(crate) struct GpuReq<'a> {
    pub needs: Vec<GpuNeed>,
    pub exclude: Exclude<'a>,
}

impl GpuReq<'_> {
    pub fn any(&self) -> bool {
        !self.needs.is_empty()
    }
}

fn parse(json: &str) -> Vec<GpuAssign> {
    serde_json::from_str(json).unwrap_or_default()
}

pub(crate) fn to_json(a: &[GpuAssign]) -> String {
    serde_json::to_string(a).unwrap_or_else(|_| "[]".into())
}

/// Info: (20261219 - Luphia) 環境目前分到的卡
pub(crate) async fn of_env(s: &AppState, env: &str) -> ApiResult<Vec<GpuAssign>> {
    let j: Option<String> = sqlx::query_scalar("SELECT gpus FROM environments WHERE subdomain = ?")
        .bind(env)
        .fetch_optional(&s.db)
        .await?;
    Ok(j.map(|j| parse(&j)).unwrap_or_default())
}

/// Info: (20261219 - Luphia) （子網域、專案、種類、分卡 JSON、驗證所屬專案）
type EnvGpuRow = (String, Option<String>, String, String, Option<String>);

/// Info: (20261219 - Luphia) 節點上各卡的容量與已配置量
pub(crate) async fn cards(s: &AppState, node: &str, specs: &NodeSpecs, ex: Exclude<'_>) -> ApiResult<Vec<GpuCard>> {
    let rows: Vec<EnvGpuRow> = sqlx::query_as(
        "SELECT e.subdomain, e.project, e.kind, e.gpus, (SELECT v.project FROM verifications v WHERE v.env = e.subdomain LIMIT 1) \
         FROM environments e WHERE e.node = ? AND e.gpus != '[]'",
    )
    .bind(node)
    .fetch_all(&s.db)
    .await?;
    let assigned: Vec<GpuAssign> = rows
        .into_iter()
        .filter(|(sub, ..)| ex.env != Some(sub.as_str()))
        .filter(|(_, project, kind, _, _)| {
            !(ex.project.is_some() && project.as_deref() == ex.project && (kind == "production" || kind == "staging"))
        })
        .filter(|(_, _, kind, _, of)| !(ex.verify_of.is_some() && kind == "verify" && of.as_deref() == ex.verify_of))
        .flat_map(|(_, _, _, g, _)| parse(&g))
        .collect();
    let capacity: Vec<u64> = specs.gpus.iter().map(|g| g.capacity_mb()).collect();
    Ok(gpu_cards(&capacity, &assigned))
}

fn gb(mb: u64) -> String {
    let s = format!("{:.1}", mb as f64 / 1024.0);
    format!("{} GB", s.strip_suffix(".0").unwrap_or(&s))
}

/// Info: (20261219 - Luphia) 宣告方式的說明（錯誤訊息共用）
pub(crate) const HOW_TO_DECLARE: &str = "宣告方式：在 compose 的服務加上 `x-caloud: { gpu_memory: 12g }`（也可寫 8192m），或在專案「設定」分頁的「GPU 顯示記憶體」填寫；不宣告的服務獨占一張卡。";

/// Info: (20261219 - Luphia) 需求的說明：「`llm` 12 GB、`tts` 獨占一張卡」
pub(crate) fn describe(needs: &[GpuNeed]) -> String {
    needs
        .iter()
        .map(|n| match n.memory_mb {
            Some(m) => format!("`{}` {}", n.service, gb(m)),
            None => format!("`{}` 獨占一張卡", n.service),
        })
        .collect::<Vec<_>>()
        .join("、")
}

/// Info: (20261219 - Luphia) 沒有節點放得下時的說明；`largest`：GPU 就緒節點上最大一張卡
pub(crate) fn no_fit(needs: &[GpuNeed], largest: Option<u64>) -> String {
    if let (Some(n), Some(max)) = (needs.iter().filter(|n| n.memory_mb.is_some()).max_by_key(|n| n.memory_mb), largest) {
        let m = n.memory_mb.unwrap_or_default();
        if m > max {
            return format!(
                "`{}` 需要 {} 顯示記憶體，超過平臺上最大的一張 GPU（{}）。請把需求降到 {} 以內（等於卡的容量可以）或聯絡 Admin。{HOW_TO_DECLARE}",
                n.service,
                gb(m),
                gb(max),
                gb(max)
            );
        }
    }
    format!(
        "沒有足夠 GPU 顯示記憶體的 Runner 節點：需要 {}，目前沒有一個 GPU 節點的卡放得下。{HOW_TO_DECLARE}",
        describe(needs)
    )
}

/// Info: (20261219 - Luphia) 專案頁的 `gpu`
pub async fn view(s: &AppState, p: &Project, compose: Option<&ValidatedCompose>) -> ApiResult<Value> {
    let services: Vec<Value> = match compose {
        None => vec![],
        Some(c) => c
            .services
            .iter()
            .filter(|n| c.gpu_services.contains(n))
            .map(|n| {
                let r = caloud_orchestrator::sandbox::gpu_memory_mb(n, &c.doc["services"][n.as_str()]);
                json!({ "service": n, "memory_mb": r.clone().ok().flatten(), "error": r.err() })
            })
            .collect(),
    };
    let rows: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT e.kind, e.node, e.gpus, COALESCE(n.specs, '{}') FROM environments e LEFT JOIN nodes n ON n.id = e.node \
         WHERE e.project = ? AND e.gpus != '[]' ORDER BY e.kind",
    )
    .bind(&p.id)
    .fetch_all(&s.db)
    .await?;
    let mut assigned = Vec::new();
    for (kind, node, gpus, specs) in rows {
        let specs: Option<NodeSpecs> = serde_json::from_str(&specs).ok();
        let name: Option<String> = sqlx::query_scalar("SELECT name FROM nodes WHERE id = ?")
            .bind(&node)
            .fetch_optional(&s.db)
            .await?;
        for a in parse(&gpus) {
            let card = specs.as_ref().and_then(|sp| sp.gpus.get(a.index as usize)).map(|g| g.name.clone());
            assigned.push(json!({
                "env": kind, "node": name.clone().unwrap_or_else(|| node.clone()), "service": a.service,
                "index": a.index, "card": card, "memory_mb": a.memory_mb,
            }));
        }
    }
    Ok(json!({ "services": services, "assigned": assigned, "largest_card_mb": largest_card(s).await? }))
}

/// Info: (20261219 - Luphia) 平臺 GPU 就緒節點上最大一張卡
pub(crate) async fn largest_card(s: &AppState) -> ApiResult<Option<u64>> {
    let specs: Vec<String> = sqlx::query_scalar("SELECT specs FROM nodes WHERE owner IS NULL")
        .fetch_all(&s.db)
        .await?;
    Ok(specs
        .iter()
        .filter_map(|j| serde_json::from_str::<NodeSpecs>(j).ok())
        .filter(|sp| sp.gpu_ready)
        .flat_map(|sp| sp.gpus.into_iter().map(|g| g.capacity_mb()))
        .max())
}

/// Info: (20261219 - Luphia) 後台節點頁：每張卡的總量、已配置量與使用中的環境
pub(crate) async fn usage(s: &AppState, node: &str, specs: &NodeSpecs) -> ApiResult<Vec<Value>> {
    if specs.gpus.is_empty() {
        return Ok(vec![]);
    }
    let rows: Vec<(String, String, String)> =
        sqlx::query_as("SELECT subdomain, hostname, gpus FROM environments WHERE node = ? AND gpus != '[]' ORDER BY hostname")
            .bind(node)
            .fetch_all(&s.db)
            .await?;
    Ok(specs
        .gpus
        .iter()
        .enumerate()
        .map(|(i, g)| {
            let envs: Vec<Value> = rows
                .iter()
                .flat_map(|(sub, host, j)| {
                    parse(j)
                        .into_iter()
                        .filter(|a| a.index as usize == i)
                        .map(|a| json!({ "env": sub, "hostname": host, "service": a.service, "memory_mb": a.memory_mb }))
                        .collect::<Vec<_>>()
                })
                .collect();
            let allocated: u64 = envs.iter().filter_map(|e| e["memory_mb"].as_u64()).sum();
            json!({ "index": i, "name": g.name, "memory_mb": g.capacity_mb(), "allocated_mb": allocated, "envs": envs })
        })
        .collect())
}

/// Info: (20261219 - Luphia) 在 compose 中設定（或移除）服務的 `x-caloud.gpu_memory`
pub fn patch(compose: &str, service: &str, memory_mb: Option<u64>) -> Result<String, String> {
    let mut doc: Yaml = serde_yaml::from_str(compose).map_err(|e| format!("compose 格式錯誤：{e}"))?;
    let svc = doc
        .get_mut("services")
        .and_then(Yaml::as_mapping_mut)
        .and_then(|m| m.get_mut(service))
        .and_then(Yaml::as_mapping_mut)
        .ok_or_else(|| format!("compose 中沒有服務 `{service}`。"))?;
    match memory_mb {
        Some(mb) => {
            let x = svc.entry("x-caloud".into()).or_insert_with(|| Yaml::Mapping(Mapping::new()));
            if !x.is_mapping() {
                *x = Yaml::Mapping(Mapping::new());
            }
            if let Some(m) = x.as_mapping_mut() {
                m.insert("gpu_memory".into(), Yaml::String(format!("{mb}m")));
            }
        }
        None => {
            let empty = match svc.get_mut("x-caloud").and_then(Yaml::as_mapping_mut) {
                Some(m) => {
                    m.remove("gpu_memory");
                    m.is_empty()
                }
                None => false,
            };
            if empty {
                svc.remove("x-caloud");
            }
        }
    }
    serde_yaml::to_string(&doc).map_err(|e| e.to_string())
}

#[derive(Debug, Deserialize)]
pub struct GpuServiceInput {
    pub service: String,
    pub memory_mb: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub struct GpuInput {
    pub services: Vec<GpuServiceInput>,
}

fn bad(m: impl Into<String>) -> ApiError {
    ApiError::BadRequest(m.into())
}

/// Info: (20261219 - Luphia) `PUT /api/projects/{id}/gpu`：寫進確認的 compose，下次部署生效
pub async fn set(s: &AppState, me: &CurrentUser, id: &str, input: GpuInput) -> ApiResult<Value> {
    let p = owned(s, me, id).await?;
    let c = deploy::confirmed(s, &p).await?;
    let a: Analysis = serde_json::from_str(&c.result).map_err(|e| ApiError::Internal(e.into()))?;
    let before = c
        .compose
        .clone()
        .or_else(|| a.compose.clone())
        .ok_or_else(|| ApiError::Conflict("確認的解析沒有 compose。".into()))?;
    let depth = a.compose_dir.split('/').filter(|x| !x.is_empty()).count();
    let current = validate_with(&before, Policy::platform(depth)).map_err(|e| ApiError::Conflict(e.to_string()))?;
    if input.services.is_empty() || input.services.len() > 32 {
        return Err(bad("請列出要設定的 GPU 服務。"));
    }
    let mut after = before.clone();
    let mut detail = Vec::new();
    for x in &input.services {
        if !current.gpu_services.contains(&x.service) {
            return Err(bad(format!("`{}` 不是宣告 GPU 的服務。", x.service)));
        }
        if let Some(m) = x.memory_mb {
            if !(MIN_GPU_MEMORY_MB..=MAX_GPU_MEMORY_MB).contains(&m) {
                return Err(bad("顯示記憶體需介於 256 MB 與 256 GB。"));
            }
        }
        after = patch(&after, &x.service, x.memory_mb).map_err(bad)?;
        detail.push(format!(
            "{}={}",
            x.service,
            x.memory_mb.map(|m| format!("{m}MB")).unwrap_or_else(|| "card".into())
        ));
    }
    let v = validate_with(&after, Policy::platform(depth)).map_err(|e| bad(e.to_string()))?;
    needs(&v).map_err(bad)?;
    if after != before {
        // Info: (20261219 - Luphia) 先固定舊驗證的設定指紋，再改確認的 compose（同 volume 修正，ADR 0024）
        deploy::freeze_settings(s, &c).await?;
        sqlx::query("UPDATE analyses SET compose = ? WHERE id = ?")
            .bind(&after)
            .bind(&c.id)
            .execute(&s.db)
            .await?;
    }
    audit(
        &s.db,
        Some(&me.0.account),
        "project_gpu",
        Some(id),
        me.audit_detail(Some(&detail.join(" "))).as_deref(),
    )
    .await;
    view(s, &p, Some(&v)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    const C: &str = "services:\n  llm:\n    image: x\n    deploy: {resources: {reservations: {devices: [{capabilities: [gpu]}]}}}\n  web:\n    image: y\n";

    // Info: (20261219 - Luphia) FR-ENV-21
    #[test]
    fn patch_sets_and_removes_gpu_memory() {
        let out = patch(C, "llm", Some(12_288)).unwrap();
        let v = validate_with(&out, Policy::platform(0)).unwrap();
        assert_eq!(
            needs(&v).unwrap(),
            vec![GpuNeed {
                service: "llm".into(),
                memory_mb: Some(12_288)
            }]
        );
        let back = patch(&out, "llm", None).unwrap();
        assert!(!back.contains("x-caloud"), "{back}");
        // Info: (20261219 - Luphia) 其他 x-caloud 欄位保留
        let other = out.replace("gpu_memory: 12288m", "gpu_memory: 12288m\n      note: keep");
        assert!(patch(&other, "llm", None).unwrap().contains("note: keep"));
        assert!(patch(C, "nope", Some(1024)).unwrap_err().contains("沒有服務"));
    }

    // Info: (20261219 - Luphia) FR-ENV-21
    #[test]
    fn explains_why_nothing_fits() {
        let n = |s: &str, m: Option<u64>| GpuNeed {
            service: s.into(),
            memory_mb: m,
        };
        assert!(no_fit(&[n("llm", Some(40_960))], Some(24_576)).contains("超過平臺上最大的一張 GPU（24 GB）"));
        let m = no_fit(&[n("llm", Some(40_960))], Some(24_576));
        assert!(m.contains("降到 24 GB 以內") && m.contains("x-caloud: { gpu_memory: 12g }"), "{m}");
        assert_eq!(gb(16_376), "16 GB");
        assert_eq!(gb(12_800), "12.5 GB");
        let m = no_fit(&[n("llm", Some(12_288)), n("tts", None)], Some(24_576));
        assert!(
            m.contains("沒有足夠 GPU 顯示記憶體") && m.contains("`llm` 12 GB、`tts` 獨占一張卡"),
            "{m}"
        );
    }
}
