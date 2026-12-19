//! Info: (20261219 - Luphia) 秘密變數（FR-ENV-05、FR-APP-11，[ADR 0019](../../../../docs/adr/0019-project-vars.md)）。
//!
//! Info: (20261219 - Luphia) - 依環境分開，以主金鑰加密保存（AAD `project_var:<專案>:<環境>:<名稱>`），只寫不讀；
//! Info: (20261219 - Luphia) - 平臺產生的變數（`CALOUD_DB_PASSWORD`、compose 引用的 `CALOUD_GEN_*`）第一次部署時產生，用戶不可修改；
//! Info: (20261219 - Luphia)   `CALOUD_GEN_*` 可明確重新產生，任何變數都可「產生隨機值」（FR-ENV-20，ADR 0044）；
//! Info: (20261219 - Luphia) - 每次變更 `projects.vars_rev` 加 1，部署時記錄到環境，用來提示「重新部署後生效」。
use super::projects::owned;
use crate::error::{ApiError, ApiResult};
use crate::{AppState, CurrentUser};
use caloud_analyzer::{generated_names, Analysis, Evidence, Provider, GEN_PREFIX};
use caloud_core::agent::EnvValue;
use caloud_core::db::audit;
use caloud_core::now;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Info: (20261219 - Luphia) staging 沿用 production、可覆寫（ADR 0032）
pub const ENVS: &[&str] = &["production", "staging"];
/// Info: (20261219 - Luphia) 值的長度上限
pub const MAX_VALUE: usize = 32 * 1024;
/// Info: (20261219 - Luphia) 每個環境的變數上限
pub const MAX_VARS: i64 = 200;
/// Info: (20261219 - Luphia) 平臺產生的資料庫密碼（解析器在 compose 中以 `${CALOUD_DB_PASSWORD}` 引用）
pub const DB_PASSWORD: &str = "CALOUD_DB_PASSWORD";
const PURPOSE: &str = "project_var";
/// Info: (20261219 - Luphia) 平臺產生的值的長度（ADR 0044）
const GEN_LEN: usize = 32;
/// Info: (20261219 - Luphia) 「產生隨機值」的長度範圍
pub const GEN_RANGE: std::ops::RangeInclusive<usize> = 16..=128;

fn bad(m: impl Into<String>) -> ApiError {
    ApiError::BadRequest(m.into())
}

#[derive(Debug, Clone, Serialize)]
pub struct VarItem {
    pub name: String,
    pub set: bool,
    pub hint: Option<String>,
    /// Info: (20261219 - Luphia) `user` | `generated` | `compose` | `image`（ADR 0024）
    pub source: &'static str,
    /// Info: (20261219 - Luphia) compose `environment` 提供的值（`source: compose`；compose 本來就可見，不是秘密）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// Info: (20261219 - Luphia) 確認的解析需要用戶提供
    pub needed: bool,
    /// Info: (20261219 - Luphia) 程式中有預設值（選填，FR-AN-12）
    pub optional: bool,
    /// Info: (20261219 - Luphia) 用戶標為「不需要」
    pub ignored: bool,
    pub build_time: bool,
    pub evidence: Vec<Evidence>,
    pub updated_at: Option<i64>,
    /// Info: (20261219 - Luphia) staging 沒有覆寫、值來自 production（ADR 0032）
    pub inherited: bool,
}

#[derive(Debug, Serialize)]
pub struct VarList {
    pub env: String,
    pub rev: i64,
    pub items: Vec<VarItem>,
}

#[derive(Debug, Deserialize)]
pub struct VarsInput {
    #[serde(default = "default_env")]
    pub env: String,
    #[serde(default)]
    pub set: BTreeMap<String, String>,
    #[serde(default)]
    pub unset: Vec<String>,
    /// Info: (20261219 - Luphia) 標為「不需要」（ADR 0024）
    #[serde(default)]
    pub ignore: Vec<String>,
    #[serde(default)]
    pub unignore: Vec<String>,
}

fn default_env() -> String {
    "production".into()
}

#[derive(sqlx::FromRow)]
struct Row {
    name: String,
    value_enc: String,
    hint: Option<String>,
    generated: bool,
    updated_at: i64,
}

fn check_env(env: &str) -> ApiResult<()> {
    ENVS.contains(&env)
        .then_some(())
        .ok_or_else(|| bad("env 需為 production 或 staging。"))
}

pub fn valid_name(n: &str) -> bool {
    let mut c = n.chars();
    n.len() <= 128 && c.next().is_some_and(|f| f.is_ascii_alphabetic() || f == '_') && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
}

/// Info: (20261219 - Luphia) 值 ≥ 12 字元才給末 4 碼提示
fn hint_for(v: &str) -> Option<String> {
    (v.chars().count() >= 12).then(|| caloud_core::secret::hint(v))
}

fn aad_id(project: &str, env: &str, name: &str) -> String {
    format!("{project}:{env}:{name}")
}

/// Info: (20261219 - Luphia) 確認的解析與它的有效 compose
async fn confirmed(s: &AppState, project: &str) -> ApiResult<Option<(Analysis, Option<String>)>> {
    let row: Option<(String, Option<String>)> =
        sqlx::query_as("SELECT a.result, a.compose FROM analyses a JOIN projects p ON p.confirmed_analysis = a.id WHERE p.id = ?")
            .bind(project)
            .fetch_optional(&s.db)
            .await?;
    Ok(row.and_then(|(r, c)| {
        let a: Analysis = serde_json::from_str(&r).ok()?;
        let compose = c.or_else(|| a.compose.clone());
        Some((a, compose))
    }))
}

/// Info: (20261219 - Luphia) compose 中任一服務 `environment` 提供的值；`${NAME}`／`$NAME` 引用自己的不算（ADR 0024）
pub(crate) fn compose_env(compose: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Ok(doc) = serde_yaml::from_str::<serde_yaml::Value>(compose) else {
        return out;
    };
    let Some(svcs) = doc.get("services").and_then(|v| v.as_mapping()) else {
        return out;
    };
    let scalar = |v: &serde_yaml::Value| match v {
        serde_yaml::Value::String(s) => Some(s.clone()),
        serde_yaml::Value::Number(n) => Some(n.to_string()),
        serde_yaml::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    };
    for (_, svc) in svcs {
        let pairs: Vec<(String, Option<String>)> = match svc.get("environment") {
            Some(serde_yaml::Value::Mapping(m)) => m.iter().filter_map(|(k, v)| Some((k.as_str()?.to_string(), scalar(v)))).collect(),
            Some(serde_yaml::Value::Sequence(l)) => l
                .iter()
                .filter_map(|x| {
                    let (k, v) = x.as_str()?.split_once('=')?;
                    Some((k.to_string(), Some(v.to_string())))
                })
                .collect(),
            _ => vec![],
        };
        for (k, v) in pairs {
            let Some(v) = v else { continue };
            if v == format!("${{{k}}}") || v == format!("${k}") {
                continue;
            }
            out.entry(k).or_insert(v);
        }
    }
    out
}

async fn ignores(s: &AppState, project: &str) -> ApiResult<Vec<String>> {
    Ok(sqlx::query_scalar("SELECT name FROM project_var_ignores WHERE project = ?")
        .bind(project)
        .fetch_all(&s.db)
        .await?)
}

async fn rows(s: &AppState, project: &str, env: &str) -> ApiResult<Vec<Row>> {
    Ok(
        sqlx::query_as("SELECT name, value_enc, hint, generated, updated_at FROM project_vars WHERE project = ? AND env = ? ORDER BY name")
            .bind(project)
            .bind(env)
            .fetch_all(&s.db)
            .await?,
    )
}

pub(crate) async fn rev(s: &AppState, project: &str) -> ApiResult<i64> {
    Ok(sqlx::query_scalar("SELECT vars_rev FROM projects WHERE id = ?")
        .bind(project)
        .fetch_one(&s.db)
        .await?)
}

fn blank(name: &str) -> VarItem {
    VarItem {
        name: name.to_string(),
        set: false,
        hint: None,
        source: "user",
        value: None,
        needed: false,
        optional: false,
        ignored: false,
        build_time: false,
        evidence: vec![],
        updated_at: None,
        inherited: false,
    }
}

/// Info: (20261219 - Luphia) 解析需要的用戶變數＋已設定＋平臺產生
async fn items(s: &AppState, project: &str, env: &str) -> ApiResult<Vec<VarItem>> {
    let mut out: BTreeMap<String, VarItem> = BTreeMap::new();
    let mut from_compose = BTreeMap::new();
    let mut from_image: BTreeMap<String, String> = BTreeMap::new();
    if let Some((a, compose)) = confirmed(s, project).await? {
        from_compose = compose.as_deref().map(compose_env).unwrap_or_default();
        // Info: (20261219 - Luphia) ADR 0044：平臺產生的變數在第一次部署前也列出（首次部署時產生）
        for name in compose.as_deref().map(generated_names).unwrap_or_default() {
            let mut it = blank(&name);
            it.source = "generated";
            out.insert(name, it);
        }
        for e in a.env.into_iter().filter(|e| e.provider == Provider::User) {
            if let Some(v) = &e.image_value {
                from_image.insert(e.name.clone(), v.clone());
            }
            out.insert(
                e.name.clone(),
                VarItem {
                    name: e.name,
                    set: false,
                    hint: None,
                    source: "user",
                    value: None,
                    needed: true,
                    optional: e.optional,
                    ignored: false,
                    build_time: e.build_time,
                    evidence: e.evidence,
                    updated_at: None,
                    inherited: false,
                },
            );
        }
    }
    // Info: (20261219 - Luphia) ADR 0032：staging 先列出 production 的用戶變數（沿用），再以 staging 的覆寫
    let mut own = rows(s, project, env).await?;
    if env == "staging" {
        let base: Vec<Row> = rows(s, project, "production").await?.into_iter().filter(|r| !r.generated).collect();
        let overridden: Vec<String> = own.iter().map(|r| r.name.clone()).collect();
        for r in base.into_iter().filter(|r| !overridden.contains(&r.name)) {
            let it = out.entry(r.name.clone()).or_insert_with(|| blank(&r.name));
            it.set = true;
            it.hint = r.hint;
            it.updated_at = Some(r.updated_at);
            it.inherited = true;
        }
    }
    for r in own.drain(..) {
        let it = out.entry(r.name.clone()).or_insert_with(|| VarItem {
            name: r.name.clone(),
            set: false,
            hint: None,
            source: "user",
            value: None,
            needed: false,
            optional: false,
            ignored: false,
            build_time: false,
            evidence: vec![],
            updated_at: None,
            inherited: false,
        });
        it.set = true;
        it.hint = r.hint;
        it.updated_at = Some(r.updated_at);
        if r.generated {
            it.source = "generated";
        }
    }
    // Info: (20261219 - Luphia) ADR 0024：compose 已提供（且沒有另外設定秘密值）的變數不需要填寫
    for it in out.values_mut() {
        if !it.set {
            if let Some(v) = from_compose.get(&it.name) {
                it.source = "compose";
                it.value = Some(v.chars().take(500).collect());
            } else if let Some(v) = from_image.get(&it.name) {
                // Info: (20261219 - Luphia) ADR 0024 補充：Dockerfile 最終階段的 ENV
                it.source = "image";
                it.value = Some(v.chars().take(500).collect());
            }
        }
    }
    for n in ignores(s, project).await? {
        if let Some(it) = out.get_mut(&n) {
            it.ignored = true;
        }
    }
    Ok(out.into_values().collect())
}

/// Info: (20261219 - Luphia) `GET /api/projects/{id}/vars`
pub async fn list(s: &AppState, me: &CurrentUser, id: &str, env: &str) -> ApiResult<VarList> {
    owned(s, me, id).await?;
    check_env(env)?;
    Ok(VarList {
        env: env.to_string(),
        rev: rev(s, id).await?,
        items: items(s, id, env).await?,
    })
}

/// Info: (20261219 - Luphia) `PUT /api/projects/{id}/vars`
pub async fn update(s: &AppState, me: &CurrentUser, id: &str, input: VarsInput) -> ApiResult<VarList> {
    owned(s, me, id).await?;
    check_env(&input.env)?;
    let env = input.env.as_str();
    if !input.ignore.is_empty() || !input.unignore.is_empty() {
        mark_ignored(s, me, id, &input.ignore, &input.unignore).await?;
    }
    if input.set.is_empty() && input.unset.is_empty() {
        return list(s, me, id, env).await;
    }
    for name in input.set.keys().chain(input.unset.iter()) {
        if !valid_name(name) {
            return Err(bad(format!("變數名稱 `{name}` 只能用英數與底線，且不可以數字開頭。")));
        }
        if name.starts_with("CALOUD_") {
            return Err(bad(format!("`{name}`：CALOUD_ 開頭的名稱保留給平臺。")));
        }
    }
    for (name, v) in &input.set {
        if v.len() > MAX_VALUE {
            return Err(bad(format!("`{name}` 的值超過 32 KB。")));
        }
    }
    let key = s
        .master_key
        .as_ref()
        .ok_or_else(|| ApiError::Conflict("伺服器未設定主金鑰 CALOUD_MASTER_KEY，無法保存秘密變數。".into()))?;
    let existing = rows(s, id, env).await?;
    if existing
        .iter()
        .any(|r| r.generated && (input.set.contains_key(&r.name) || input.unset.contains(&r.name)))
    {
        return Err(bad("平臺產生的變數不可修改。"));
    }
    let new_names = input.set.keys().filter(|n| !existing.iter().any(|r| &r.name == *n)).count() as i64;
    if existing.len() as i64 + new_names > MAX_VARS {
        return Err(bad(format!("每個環境最多 {MAX_VARS} 個變數。")));
    }
    let t = now();
    let mut tx = s.db.begin().await?;
    for (name, value) in &input.set {
        let enc = key
            .seal(PURPOSE, &aad_id(id, env, name), value.as_bytes())
            .map_err(ApiError::Internal)?;
        sqlx::query(
            "INSERT INTO project_vars (project, env, name, value_enc, hint, generated, updated_by, updated_at) VALUES (?, ?, ?, ?, ?, 0, ?, ?)
             ON CONFLICT(project, env, name) DO UPDATE SET value_enc = excluded.value_enc, hint = excluded.hint,
             updated_by = excluded.updated_by, updated_at = excluded.updated_at",
        )
        .bind(id)
        .bind(env)
        .bind(name)
        .bind(enc)
        .bind(hint_for(value))
        .bind(&me.0.account)
        .bind(t)
        .execute(&mut *tx)
        .await?;
    }
    for name in &input.unset {
        sqlx::query("DELETE FROM project_vars WHERE project = ? AND env = ? AND name = ? AND generated = 0")
            .bind(id)
            .bind(env)
            .bind(name)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("UPDATE projects SET vars_rev = vars_rev + 1 WHERE id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    // Info: (20261219 - Luphia) 稽核只記名稱（ADR 0019）
    let mut detail = Vec::new();
    if !input.set.is_empty() {
        detail.push(format!("set {}", input.set.keys().cloned().collect::<Vec<_>>().join(",")));
    }
    if !input.unset.is_empty() {
        detail.push(format!("unset {}", input.unset.join(",")));
    }
    audit(
        &s.db,
        Some(&me.0.account),
        "project_vars",
        Some(id),
        me.audit_detail(Some(&format!("{env}: {}", detail.join("; ")))).as_deref(),
    )
    .await;
    list(s, me, id, env).await
}

/// Info: (20261219 - Luphia) ADR 0024：標記或取消「不需要」（只影響提示，不影響 `rev` 與部署注入）
async fn mark_ignored(s: &AppState, me: &CurrentUser, id: &str, ignore: &[String], unignore: &[String]) -> ApiResult<()> {
    for name in ignore.iter().chain(unignore) {
        if !valid_name(name) {
            return Err(bad(format!("變數名稱 `{name}` 只能用英數與底線，且不可以數字開頭。")));
        }
    }
    if ignore.len() + unignore.len() > MAX_VARS as usize {
        return Err(bad(format!("一次最多 {MAX_VARS} 個變數。")));
    }
    let t = now();
    for name in ignore {
        sqlx::query("INSERT OR IGNORE INTO project_var_ignores (project, name, created_by, created_at) VALUES (?, ?, ?, ?)")
            .bind(id)
            .bind(name)
            .bind(&me.0.account)
            .bind(t)
            .execute(&s.db)
            .await?;
    }
    for name in unignore {
        sqlx::query("DELETE FROM project_var_ignores WHERE project = ? AND name = ?")
            .bind(id)
            .bind(name)
            .execute(&s.db)
            .await?;
    }
    let mut detail = Vec::new();
    if !ignore.is_empty() {
        detail.push(format!("ignore {}", ignore.join(",")));
    }
    if !unignore.is_empty() {
        detail.push(format!("unignore {}", unignore.join(",")));
    }
    audit(
        &s.db,
        Some(&me.0.account),
        "project_vars",
        Some(id),
        me.audit_detail(Some(&detail.join("; "))).as_deref(),
    )
    .await;
    Ok(())
}

/// Info: (20261219 - Luphia) 部署用：解密這個環境的變數；compose 用到資料庫密碼且尚未產生時產生一個
pub(crate) async fn for_deploy(s: &AppState, project: &str, env: &str, compose: &str) -> ApiResult<Vec<EnvValue>> {
    let mut list = rows(s, project, env).await?;
    // Info: (20261219 - Luphia) FR-ENV-20：compose 引用、這個環境還沒有值的平臺產生變數
    let to_generate: Vec<String> = generated_names(compose)
        .into_iter()
        .filter(|n| !list.iter().any(|r| &r.name == n))
        .collect();
    let inherit: Vec<Row> = if env == "staging" {
        rows(s, project, "production").await?.into_iter().filter(|r| !r.generated).collect()
    } else {
        vec![]
    };
    if list.is_empty() && inherit.is_empty() && to_generate.is_empty() {
        return Ok(vec![]);
    }
    let key = s
        .master_key
        .as_ref()
        .ok_or_else(|| ApiError::Conflict("伺服器未設定主金鑰 CALOUD_MASTER_KEY，無法使用秘密變數。".into()))?;
    if !to_generate.is_empty() {
        for name in &to_generate {
            let value = caloud_auth::new_secret(GEN_LEN);
            let enc = key
                .seal(PURPOSE, &aad_id(project, env, name), value.as_bytes())
                .map_err(ApiError::Internal)?;
            sqlx::query(
                "INSERT OR IGNORE INTO project_vars (project, env, name, value_enc, hint, generated, updated_by, updated_at) VALUES (?, ?, ?, ?, NULL, 1, NULL, ?)",
            )
            .bind(project)
            .bind(env)
            .bind(name)
            .bind(enc)
            .bind(now())
            .execute(&s.db)
            .await?;
        }
        list = rows(s, project, env).await?;
    }
    // Info: (20261219 - Luphia) ADR 0032：staging 沿用 production 的用戶變數，同名以 staging 覆寫
    let mut list: Vec<(String, Row)> = list.into_iter().map(|r| (env.to_string(), r)).collect();
    for r in inherit {
        if !list.iter().any(|(_, x)| x.name == r.name) {
            list.push(("production".into(), r));
        }
    }
    list.sort_by(|a, b| a.1.name.cmp(&b.1.name));
    list.into_iter()
        .map(|(from, r)| {
            let plain = key
                .open(PURPOSE, &aad_id(project, &from, &r.name), &r.value_enc)
                .map_err(|e| ApiError::Conflict(format!("無法解密變數 `{}`：{e}；請重新設定。", r.name)))?;
            Ok(EnvValue {
                value: String::from_utf8(plain).map_err(|_| ApiError::Conflict(format!("變數 `{}` 不是有效的文字。", r.name)))?,
                user: !r.generated,
                name: r.name,
            })
        })
        .collect()
}

/// Info: (20261219 - Luphia) 驗證用（ADR 0020）：production 的用戶變數；資料庫密碼每次重新產生，不寫入資料庫
/// Info: (20261219 - Luphia) `user`：是否帶入用戶變數（PR 驗證不帶，ADR 0021）
pub(crate) async fn for_verify(s: &AppState, project: &str, compose: &str, user: bool) -> ApiResult<Vec<EnvValue>> {
    let list: Vec<Row> = if user {
        rows(s, project, "production").await?.into_iter().filter(|r| !r.generated).collect()
    } else {
        vec![]
    };
    let mut out = Vec::new();
    if !list.is_empty() {
        let key = s
            .master_key
            .as_ref()
            .ok_or_else(|| ApiError::Conflict("伺服器未設定主金鑰 CALOUD_MASTER_KEY，無法使用秘密變數。".into()))?;
        for r in list {
            let plain = key
                .open(PURPOSE, &aad_id(project, "production", &r.name), &r.value_enc)
                .map_err(|e| ApiError::Conflict(format!("無法解密變數 `{}`：{e}；請重新設定。", r.name)))?;
            out.push(EnvValue {
                value: String::from_utf8(plain).map_err(|_| ApiError::Conflict(format!("變數 `{}` 不是有效的文字。", r.name)))?,
                user: true,
                name: r.name,
            });
        }
    }
    // Info: (20261219 - Luphia) 平臺產生的變數每次驗證重新產生，不寫入資料庫（ADR 0044）
    for name in generated_names(compose) {
        out.push(EnvValue {
            name,
            value: caloud_auth::new_secret(GEN_LEN),
            user: false,
        });
    }
    Ok(out)
}

#[derive(Debug, Deserialize)]
pub struct GenerateInput {
    #[serde(default = "default_env")]
    pub env: String,
    pub name: String,
    #[serde(default)]
    pub length: Option<usize>,
}

/// Info: (20261219 - Luphia) `POST /api/projects/{id}/vars/generate`（FR-ENV-20，ADR 0044）：產生隨機值並保存，值不回傳
pub async fn generate(s: &AppState, me: &CurrentUser, id: &str, input: GenerateInput) -> ApiResult<VarList> {
    owned(s, me, id).await?;
    check_env(&input.env)?;
    let (env, name) = (input.env.as_str(), input.name.trim());
    if !valid_name(name) {
        return Err(bad(format!("變數名稱 `{name}` 只能用英數與底線，且不可以數字開頭。")));
    }
    let platform = name.starts_with(GEN_PREFIX) && name.len() > GEN_PREFIX.len();
    if name.starts_with("CALOUD_") && !platform {
        return Err(bad(if name == DB_PASSWORD {
            "資料庫密碼不能重新產生：資料庫以它初始化，改了會無法登入。".to_string()
        } else {
            format!("`{name}`：CALOUD_ 開頭的名稱保留給平臺；要由平臺產生請用 CALOUD_GEN_ 開頭。")
        }));
    }
    let len = input.length.unwrap_or(GEN_LEN);
    if !GEN_RANGE.contains(&len) {
        return Err(bad(format!("長度需介於 {} 到 {} 字元。", GEN_RANGE.start(), GEN_RANGE.end())));
    }
    let key = s
        .master_key
        .as_ref()
        .ok_or_else(|| ApiError::Conflict("伺服器未設定主金鑰 CALOUD_MASTER_KEY，無法保存秘密變數。".into()))?;
    let existing = rows(s, id, env).await?;
    if !existing.iter().any(|r| r.name == name) && existing.len() as i64 >= MAX_VARS {
        return Err(bad(format!("每個環境最多 {MAX_VARS} 個變數。")));
    }
    let value = caloud_auth::new_secret(len);
    let enc = key
        .seal(PURPOSE, &aad_id(id, env, name), value.as_bytes())
        .map_err(ApiError::Internal)?;
    let mut tx = s.db.begin().await?;
    sqlx::query(
        "INSERT INTO project_vars (project, env, name, value_enc, hint, generated, updated_by, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(project, env, name) DO UPDATE SET value_enc = excluded.value_enc, hint = excluded.hint, generated = excluded.generated,
         updated_by = excluded.updated_by, updated_at = excluded.updated_at",
    )
    .bind(id)
    .bind(env)
    .bind(name)
    .bind(enc)
    .bind(if platform { None } else { hint_for(&value) })
    .bind(platform)
    .bind(&me.0.account)
    .bind(now())
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE projects SET vars_rev = vars_rev + 1 WHERE id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    audit(
        &s.db,
        Some(&me.0.account),
        "project_vars",
        Some(id),
        me.audit_detail(Some(&format!("{env}: generate {name}"))).as_deref(),
    )
    .await;
    list(s, me, id, env).await
}

/// Info: (20261219 - Luphia) FR-DOM-18（ADR 0045）：主要網址改變時，把這個環境用戶變數值中的舊主機名稱改為新的；
/// Info: (20261219 - Luphia) 回傳改寫的變數名稱。平臺產生的變數與 staging 沿用自 production 的值不改。
pub(crate) async fn rewrite_host(s: &AppState, project: &str, env: &str, old: &str, new: &str) -> ApiResult<Vec<String>> {
    if old == new || !ENVS.contains(&env) {
        return Ok(vec![]);
    }
    let list: Vec<Row> = rows(s, project, env).await?.into_iter().filter(|r| !r.generated).collect();
    let Some(key) = s.master_key.as_ref() else {
        return Ok(vec![]);
    };
    let mut changed = Vec::new();
    let t = now();
    for r in list {
        let Ok(plain) = key.open(PURPOSE, &aad_id(project, env, &r.name), &r.value_enc) else {
            continue;
        };
        let Ok(value) = String::from_utf8(plain) else { continue };
        if !value.contains(old) {
            continue;
        }
        let next = value.replace(&format!("http://{old}"), &format!("https://{new}")).replace(old, new);
        let enc = key
            .seal(PURPOSE, &aad_id(project, env, &r.name), next.as_bytes())
            .map_err(ApiError::Internal)?;
        sqlx::query(
            "UPDATE project_vars SET value_enc = ?, hint = ?, updated_by = NULL, updated_at = ? WHERE project = ? AND env = ? AND name = ?",
        )
        .bind(enc)
        .bind(hint_for(&next))
        .bind(t)
        .bind(project)
        .bind(env)
        .bind(&r.name)
        .execute(&s.db)
        .await?;
        changed.push(r.name);
    }
    if !changed.is_empty() {
        sqlx::query("UPDATE projects SET vars_rev = vars_rev + 1 WHERE id = ?")
            .bind(project)
            .execute(&s.db)
            .await?;
        // Info: (20261219 - Luphia) 稽核只記名稱與主機名稱（ADR 0019）
        audit(
            &s.db,
            None,
            "project_vars",
            Some(project),
            Some(&format!("via=system; {env}: rewrite {} ({old} → {new})", changed.join(","))),
        )
        .await;
    }
    Ok(changed)
}

/// Info: (20261219 - Luphia) 部署卡片：必填、未設定、不是 compose 提供、沒有標為不需要的變數（ADR 0024）
pub(crate) async fn missing(s: &AppState, project: &str, env: &str) -> ApiResult<Vec<String>> {
    Ok(items(s, project, env)
        .await?
        .into_iter()
        .filter(|i| i.needed && !i.set && !i.optional && !i.ignored && i.source == "user")
        .map(|i| i.name)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_hints() {
        assert!(valid_name("SESSION_SECRET"));
        assert!(valid_name("_x1"));
        assert!(!valid_name("1A"));
        assert!(!valid_name("A-B"));
        assert!(!valid_name(""));
        assert!(!valid_name("A B"));
        assert_eq!(hint_for("short"), None);
        assert_eq!(hint_for("abcdefghijkLMNO").as_deref(), Some("…LMNO"));
    }

    #[test]
    fn compose_environment_values() {
        let c = "services:\n  web:\n    environment:\n      DATA_DIR: /app/.data\n      PORT: 3000\n      SECRET: ${SECRET}\n      EMPTY:\n  worker:\n    environment:\n      - MODE=worker\n      - TOKEN=$TOKEN\n";
        let m = compose_env(c);
        assert_eq!(m.get("DATA_DIR").map(String::as_str), Some("/app/.data"));
        assert_eq!(m.get("PORT").map(String::as_str), Some("3000"));
        assert_eq!(m.get("MODE").map(String::as_str), Some("worker"));
        for n in ["SECRET", "TOKEN", "EMPTY"] {
            assert!(!m.contains_key(n), "{n}");
        }
    }
}
