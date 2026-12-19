//! Info: (20261219 - Luphia) 申請平臺子網域（FR-DOM-16、FR-DOM-17，[ADR 0043](../../../../docs/adr/0043-platform-subdomain-claims.md)）。
//!
//! Info: (20261219 - Luphia) 用途含 `claim` 的網域池開放用戶申請一層子網域（`foo.caloud.tw`）。申請到的名稱寫成
//! Info: (20261219 - Luphia) `domains` 中 `pool` 不為空、已驗證的托管網域，之後的指向與主機名稱沿用 `user_domains`。
//! Info: (20261219 - Luphia) 名稱依字數分等級（`claim_tiers`），每位用戶在各等級的配額可個別設定（`claim_limits`）。
use super::user_domains::{self, is_under, HostedDomain};
use crate::error::{ApiError, ApiResult};
use crate::{AppState, CurrentUser};
use caloud_core::db::audit;
use caloud_core::now;
use caloud_core::subdomain::{check_claim_label, claim_reserved_hit};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

/// Info: (20261219 - Luphia) 網域池開放申請的用途名稱
pub const PURPOSE: &str = "claim";
/// Info: (20261219 - Luphia) 等級數量上限
const MAX_TIERS: usize = 10;
/// Info: (20261219 - Luphia) 配額範圍
const QUOTA_MAX: i64 = 1000;

fn bad(msg: impl Into<String>) -> ApiError {
    ApiError::BadRequest(msg.into())
}

fn conflict(msg: impl Into<String>) -> ApiError {
    ApiError::Conflict(msg.into())
}

/// Info: (20261219 - Luphia) FR-DOM-17：依字數的等級
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Tier {
    #[serde(default)]
    pub id: Option<i64>,
    pub name: String,
    pub min_len: i64,
    pub max_len: i64,
    pub quota: i64,
}

impl Tier {
    fn contains(&self, len: usize) -> bool {
        let len = len as i64;
        self.min_len <= len && len <= self.max_len
    }

    fn range(&self) -> String {
        if self.min_len == self.max_len {
            format!("{} 字", self.min_len)
        } else {
            format!("{}–{} 字", self.min_len, self.max_len)
        }
    }
}

/// Info: (20261219 - Luphia) 全部等級（依最少字數排序）
pub async fn tiers(s: &AppState) -> ApiResult<Vec<Tier>> {
    Ok(
        sqlx::query_as("SELECT id, name, min_len, max_len, quota FROM claim_tiers ORDER BY min_len")
            .fetch_all(&s.db)
            .await?,
    )
}

fn tier_of(tiers: &[Tier], len: usize) -> Option<&Tier> {
    tiers.iter().find(|t| t.contains(len))
}

/// Info: (20261219 - Luphia) 名稱（`foo.caloud.tw` 在網域池 `caloud.tw` 下的 `foo`）
fn label_of<'a>(hostname: &'a str, pool: &str) -> &'a str {
    hostname.strip_suffix(pool).and_then(|x| x.strip_suffix('.')).unwrap_or(hostname)
}

/// Info: (20261219 - Luphia) HostedDomain 的 `tier`
pub async fn tier_json(s: &AppState, hostname: &str, pool: &str) -> ApiResult<Option<Value>> {
    let list = tiers(s).await?;
    Ok(tier_of(&list, label_of(hostname, pool).len()).map(|t| json!({ "id": t.id, "name": t.name })))
}

/// Info: (20261219 - Luphia) 開放申請的網域：用途含 `claim` 的網域池，以及開放申請、已驗證的系統服務網域
pub async fn pools(s: &AppState) -> ApiResult<Vec<String>> {
    let rows: Vec<(String, String)> = sqlx::query_as("SELECT root, purposes FROM domain_pools ORDER BY root")
        .fetch_all(&s.db)
        .await?;
    let mut out: Vec<String> = rows
        .into_iter()
        .filter(|(_, p)| serde_json::from_str::<Vec<String>>(p).is_ok_and(|v| v.iter().any(|x| x == PURPOSE)))
        .map(|(root, _)| root)
        .collect();
    out.extend(system_pools(s).await?);
    Ok(out)
}

/// Info: (20261219 - Luphia) 開放申請、已驗證的系統服務網域（ADR 0043 補充）
pub async fn system_pools(s: &AppState) -> ApiResult<Vec<String>> {
    Ok(
        sqlx::query_scalar("SELECT hostname FROM domains WHERE scope = 'system' AND verified = 1 AND claimable = 1 ORDER BY hostname")
            .fetch_all(&s.db)
            .await?,
    )
}

/// Info: (20261219 - Luphia) 名稱本身由網域池的萬用字元憑證（DNS-01）涵蓋；系統服務網域底下的名稱改以 HTTP-01 個別申請
pub async fn platform_cert(s: &AppState, pool: &str) -> ApiResult<bool> {
    let n: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM domain_pools WHERE root = ? AND cloudflare_token_enc IS NOT NULL AND cloudflare_zone_id IS NOT NULL",
    )
    .bind(pool)
    .fetch_one(&s.db)
    .await?;
    Ok(n > 0)
}

/// Info: (20261219 - Luphia) 這位用戶在各等級已申請的數量（依目前的字數範圍，跨網域池合計）
async fn used(s: &AppState, account: &str, tiers: &[Tier]) -> ApiResult<HashMap<i64, i64>> {
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT hostname, pool FROM domains WHERE scope = 'user' AND parent IS NULL AND pool IS NOT NULL AND owner = ?")
            .bind(account)
            .fetch_all(&s.db)
            .await?;
    let mut out = HashMap::new();
    for (host, pool) in rows {
        if let Some(id) = tier_of(tiers, label_of(&host, &pool).len()).and_then(|t| t.id) {
            *out.entry(id).or_insert(0) += 1;
        }
    }
    Ok(out)
}

/// Info: (20261219 - Luphia) 這位用戶在各等級的配額（個別設定優先）
async fn quotas(s: &AppState, account: &str, tiers: &[Tier]) -> ApiResult<HashMap<i64, i64>> {
    let own: Vec<(i64, i64)> = sqlx::query_as("SELECT tier, quota FROM claim_limits WHERE account = ?")
        .bind(account)
        .fetch_all(&s.db)
        .await?;
    let own: HashMap<i64, i64> = own.into_iter().collect();
    Ok(tiers
        .iter()
        .filter_map(|t| t.id.map(|id| (id, own.get(&id).copied().unwrap_or(t.quota))))
        .collect())
}

/// Info: (20261219 - Luphia) `GET /api/my/domains` 的 `claim`（FR-DOM-16、FR-DOM-17）
pub async fn summary(s: &AppState, me: &CurrentUser) -> ApiResult<Value> {
    let list = tiers(s).await?;
    let used = used(s, &me.0.account, &list).await?;
    let admin = me.role().is_admin();
    let quota = quotas(s, &me.0.account, &list).await?;
    let tiers: Vec<Value> = list
        .iter()
        .map(|t| {
            let id = t.id.unwrap_or_default();
            json!({
                "id": id, "name": t.name, "min_len": t.min_len, "max_len": t.max_len,
                "quota": if admin { Value::Null } else { json!(quota.get(&id).copied().unwrap_or(0)) },
                "used": used.get(&id).copied().unwrap_or(0),
            })
        })
        .collect();
    Ok(json!({ "pools": pools(s).await?, "tiers": tiers }))
}

/// Info: (20261219 - Luphia) 申請前的檢查結果
struct Verdict {
    hostname: String,
    pool: String,
    tier: Option<Tier>,
}

/// Info: (20261219 - Luphia) 把輸入（`foo` 或 `foo.caloud.tw`）解析為 `(名稱, 網域池)`
fn parse(name: &str, pool: Option<&str>, open: &[String]) -> ApiResult<(String, String)> {
    let name = user_domains::clean(name);
    let pool = match pool.map(user_domains::clean).filter(|p| !p.is_empty()) {
        Some(p) => {
            if !open.contains(&p) {
                return Err(bad(format!("{p} 目前不開放申請子網域。")));
            }
            p
        }
        None => match open.iter().find(|p| is_under(&name, p)) {
            Some(p) => p.clone(),
            None => open.first().cloned().ok_or_else(|| bad("目前沒有開放申請的網域。"))?,
        },
    };
    let label = if is_under(&name, &pool) {
        name[..name.len() - pool.len() - 1].to_string()
    } else {
        name
    };
    if label.contains('.') {
        return Err(bad(format!("只能申請一層名稱，例如 myapp.{pool}。")));
    }
    check_claim_label(&label).map_err(bad)?;
    Ok((label, pool))
}

/// Info: (20261219 - Luphia) FR-DOM-16、FR-DOM-17：名稱是否可以由 `me` 申請
async fn evaluate(s: &AppState, me: &CurrentUser, name: &str, pool: Option<&str>) -> ApiResult<Verdict> {
    let open = pools(s).await?;
    let (label, pool) = parse(name, pool, &open)?;
    let hostname = format!("{label}.{pool}");
    // Info: (20261219 - Luphia) 全站唯一：任何網域與環境的平臺子網域
    let taken: i64 = sqlx::query_scalar(
        "SELECT (SELECT COUNT(*) FROM domains WHERE hostname = ?1) + (SELECT COUNT(*) FROM environments WHERE hostname = ?1)",
    )
    .bind(&hostname)
    .fetch_one(&s.db)
    .await?;
    if taken > 0 {
        return Err(conflict(format!("{hostname} 已經有人使用，請換一個名稱。")));
    }
    let blocked: Vec<String> = sqlx::query_scalar("SELECT hostname FROM blocked_hosts").fetch_all(&s.db).await?;
    if blocked.iter().any(|b| *b == hostname || is_under(&hostname, b)) {
        return Err(bad(format!("{hostname} 已被平臺封鎖，請換一個名稱。")));
    }
    let list = tiers(s).await?;
    let tier = tier_of(&list, label.len()).cloned();
    if !me.role().is_admin() {
        let reserved: Vec<String> = sqlx::query_scalar("SELECT name FROM reserved_names").fetch_all(&s.db).await?;
        if let Some(word) = claim_reserved_hit(&label, &reserved) {
            return Err(bad(format!("名稱包含平臺保留字「{word}」，請換一個名稱。")));
        }
        let Some(t) = tier.as_ref() else {
            return Err(bad(format!("{} 個字元的名稱目前不開放申請。", label.len())));
        };
        let id = t.id.unwrap_or_default();
        let quota = quotas(s, &me.0.account, &list).await?.get(&id).copied().unwrap_or(0);
        let n = used(s, &me.0.account, &list).await?.get(&id).copied().unwrap_or(0);
        if quota == 0 {
            return Err(conflict(format!(
                "{}等級（{}）的名稱目前沒有開放給你申請，如有需要請聯絡管理者。",
                t.name,
                t.range()
            )));
        }
        if n >= quota {
            return Err(conflict(format!(
                "{}等級（{}）的配額已用完（{n} / {quota}），請先釋放不用的名稱，或聯絡管理者提高配額。",
                t.name,
                t.range()
            )));
        }
    }
    Ok(Verdict { hostname, pool, tier })
}

/// Info: (20261219 - Luphia) `GET /api/my/claims/check`：可否申請；不可申請時附原因（格式錯誤也回 200）
pub async fn check(s: &AppState, me: &CurrentUser, name: &str, pool: Option<&str>) -> ApiResult<Value> {
    me.require_deploy()?;
    let open = pools(s).await?;
    let (hostname, tier) = match parse(name, pool, &open) {
        Ok((label, pool)) => {
            let list = tiers(s).await?;
            let tier = tier_of(&list, label.len()).map(|t| json!({ "id": t.id, "name": t.name }));
            (Some(format!("{label}.{pool}")), tier)
        }
        Err(_) => (None, None),
    };
    let reason = match evaluate(s, me, name, pool).await {
        Ok(_) => None,
        Err(e @ (ApiError::BadRequest(_) | ApiError::Conflict(_))) => Some(e.to_string()),
        Err(e) => return Err(e),
    };
    Ok(json!({ "hostname": hostname, "available": reason.is_none(), "tier": tier, "reason": reason }))
}

/// Info: (20261219 - Luphia) `POST /api/my/claims`（FR-DOM-16、FR-DOM-17）
pub async fn claim(s: &AppState, me: &CurrentUser, name: &str, pool: Option<&str>) -> ApiResult<HostedDomain> {
    me.require_deploy()?;
    let v = evaluate(s, me, name, pool).await?;
    let t = now();
    sqlx::query(
        "INSERT INTO domains (hostname, owner, verify_token, verified, created_at, scope, pool, verify_checked_at) \
         VALUES (?, ?, '', 1, ?, 'user', ?, ?)",
    )
    .bind(&v.hostname)
    .bind(&me.0.account)
    .bind(t)
    .bind(&v.pool)
    .bind(t)
    .execute(&s.db)
    .await
    .map_err(|_| conflict(format!("{} 已經有人使用，請換一個名稱。", v.hostname)))?;
    let detail = format!("tier={}", v.tier.as_ref().map_or("none", |x| x.name.as_str()));
    audit(
        &s.db,
        Some(&me.0.account),
        "domain_claim",
        Some(&v.hostname),
        me.audit_detail(Some(&detail)).as_deref(),
    )
    .await;
    let r = user_domains::row(s, &v.hostname).await?.ok_or(ApiError::NotFound)?;
    user_domains::domain_view(s, &r).await
}

// Info: (20261219 - Luphia) ───────────────────────── 後台（FR-DOM-17） ─────────────────────────

/// Info: (20261219 - Luphia) `GET /api/admin/domain-settings` 的 `claim_users`
pub async fn user_quotas(s: &AppState) -> ApiResult<Vec<Value>> {
    let rows: Vec<(String, i64, i64)> = sqlx::query_as("SELECT account, tier, quota FROM claim_limits ORDER BY account, tier")
        .fetch_all(&s.db)
        .await?;
    let mut by: BTreeMap<String, serde_json::Map<String, Value>> = BTreeMap::new();
    for (account, tier, quota) in rows {
        by.entry(account).or_default().insert(tier.to_string(), json!(quota));
    }
    Ok(by
        .into_iter()
        .map(|(account, quotas)| json!({ "account": account, "quotas": quotas }))
        .collect())
}

/// Info: (20261219 - Luphia) 等級清單是否合法：名稱 1–20 字、字數 1–63、不重疊、配額 0～1000、最多 10 個
pub fn check_tiers(list: &[Tier]) -> Result<(), String> {
    if list.len() > MAX_TIERS {
        return Err(format!("最多 {MAX_TIERS} 個等級。"));
    }
    for t in list {
        let n = t.name.trim().chars().count();
        if n == 0 || n > 20 {
            return Err("等級名稱需為 1–20 個字。".into());
        }
        if !(1..=63).contains(&t.min_len) || !(1..=63).contains(&t.max_len) || t.min_len > t.max_len {
            return Err(format!("「{}」的字數範圍需在 1–63 之間，且最少不大於最多。", t.name.trim()));
        }
        if !(0..=QUOTA_MAX).contains(&t.quota) {
            return Err(format!("「{}」的預設配額必須是 0 到 {QUOTA_MAX}。", t.name.trim()));
        }
    }
    let mut sorted: Vec<&Tier> = list.iter().collect();
    sorted.sort_by_key(|t| t.min_len);
    for w in sorted.windows(2) {
        if w[1].min_len <= w[0].max_len {
            return Err(format!("「{}」與「{}」的字數範圍重疊。", w[0].name.trim(), w[1].name.trim()));
        }
    }
    Ok(())
}

/// Info: (20261219 - Luphia) `PUT /api/admin/domain-settings/tiers`：整份取代
pub async fn set_tiers(s: &AppState, me: &CurrentUser, list: Vec<Tier>) -> ApiResult<Value> {
    me.require_admin()?;
    check_tiers(&list).map_err(bad)?;
    let existing: Vec<i64> = sqlx::query_scalar("SELECT id FROM claim_tiers").fetch_all(&s.db).await?;
    if let Some(id) = list.iter().filter_map(|t| t.id).find(|id| !existing.contains(id)) {
        return Err(bad(format!("等級 {id} 不存在，請重新整理後再試。")));
    }
    let mut tx = s.db.begin().await?;
    let keep: Vec<i64> = list.iter().filter_map(|t| t.id).collect();
    for id in existing.iter().filter(|id| !keep.contains(id)) {
        sqlx::query("DELETE FROM claim_limits WHERE tier = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM claim_tiers WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    for t in &list {
        let q = sqlx::query(match t.id {
            Some(_) => "UPDATE claim_tiers SET name = ?, min_len = ?, max_len = ?, quota = ? WHERE id = ?",
            None => "INSERT INTO claim_tiers (name, min_len, max_len, quota) VALUES (?, ?, ?, ?)",
        })
        .bind(t.name.trim())
        .bind(t.min_len)
        .bind(t.max_len)
        .bind(t.quota);
        match t.id {
            Some(id) => q.bind(id).execute(&mut *tx).await?,
            None => q.execute(&mut *tx).await?,
        };
    }
    tx.commit().await?;
    let detail = list
        .iter()
        .map(|t| format!("{}={}-{}:{}", t.name.trim(), t.min_len, t.max_len, t.quota))
        .collect::<Vec<_>>()
        .join(", ");
    audit(
        &s.db,
        Some(&me.0.account),
        "claim_tiers",
        None,
        me.audit_detail(Some(&detail)).as_deref(),
    )
    .await;
    user_domains::settings(s, me).await
}

/// Info: (20261219 - Luphia) `PUT /api/admin/domain-settings/users/{account}/claims`：只改列出的等級；None 回到預設
pub async fn set_user_quotas(s: &AppState, me: &CurrentUser, account: &str, quotas: BTreeMap<String, Option<i64>>) -> ApiResult<Value> {
    me.require_admin()?;
    let account = account.trim().to_ascii_lowercase();
    let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE account = ?")
        .bind(&account)
        .fetch_one(&s.db)
        .await?;
    if exists == 0 {
        return Err(ApiError::NotFound);
    }
    let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM claim_tiers").fetch_all(&s.db).await?;
    let mut parsed = Vec::with_capacity(quotas.len());
    for (k, v) in &quotas {
        let id: i64 = k
            .parse()
            .ok()
            .filter(|id| ids.contains(id))
            .ok_or_else(|| bad(format!("等級 {k} 不存在。")))?;
        if let Some(n) = v {
            if !(0..=QUOTA_MAX).contains(n) {
                return Err(bad(format!("配額必須是 0 到 {QUOTA_MAX}。")));
            }
        }
        parsed.push((id, *v));
    }
    for (id, v) in &parsed {
        match v {
            Some(n) => {
                sqlx::query(
                    "INSERT INTO claim_limits (account, tier, quota) VALUES (?, ?, ?) ON CONFLICT(account, tier) DO UPDATE SET quota = excluded.quota",
                )
                .bind(&account)
                .bind(id)
                .bind(n)
                .execute(&s.db)
                .await?;
            }
            None => {
                sqlx::query("DELETE FROM claim_limits WHERE account = ? AND tier = ?")
                    .bind(&account)
                    .bind(id)
                    .execute(&s.db)
                    .await?;
            }
        }
    }
    let detail = parsed
        .iter()
        .map(|(id, v)| format!("{id}={}", v.map_or("default".to_string(), |n| n.to_string())))
        .collect::<Vec<_>>()
        .join(", ");
    audit(
        &s.db,
        Some(&me.0.account),
        "claim_limits",
        Some(&account),
        me.audit_detail(Some(&detail)).as_deref(),
    )
    .await;
    user_domains::settings(s, me).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tier(name: &str, min_len: i64, max_len: i64) -> Tier {
        Tier {
            id: None,
            name: name.into(),
            min_len,
            max_len,
            quota: 0,
        }
    }

    // Info: (20261219 - Luphia) FR-DOM-17：字數範圍不可重疊，可以有空隙
    #[test]
    fn tiers_must_not_overlap() {
        assert!(check_tiers(&[tier("頂級", 1, 2), tier("稀有", 3, 3), tier("一般", 5, 63)]).is_ok());
        assert!(check_tiers(&[tier("a", 1, 3), tier("b", 3, 5)]).is_err());
        assert!(check_tiers(&[tier("a", 4, 2)]).is_err());
        assert!(check_tiers(&[tier("a", 1, 64)]).is_err());
        assert!(check_tiers(&[tier("", 1, 2)]).is_err());
        let mut q = tier("a", 1, 2);
        q.quota = 1001;
        assert!(check_tiers(&[q]).is_err());
    }

    // Info: (20261219 - Luphia) FR-DOM-16：輸入可為名稱或完整主機名稱
    #[test]
    fn parse_accepts_label_or_hostname() {
        let open = vec!["caloud.tw".to_string()];
        assert_eq!(parse("Foo", None, &open).unwrap(), ("foo".into(), "caloud.tw".into()));
        assert_eq!(parse("foo.caloud.tw.", None, &open).unwrap(), ("foo".into(), "caloud.tw".into()));
        assert!(parse("a.b.caloud.tw", None, &open).is_err());
        assert!(parse("foo", Some("example.com"), &open).is_err());
        assert!(parse("foo", None, &[]).is_err());
        assert_eq!(label_of("foo.caloud.tw", "caloud.tw"), "foo");
    }
}
