//! Info: (20261225 - Luphia) FR-OPS-40 限正式入口的單次處置。授權綁定原擁有者、環境與版本。
use super::deploy;
use crate::{
    error::{ApiError, ApiResult},
    AppState, CurrentUser,
};
use caloud_core::{db::audit, model::Project, now};
use serde_json::{json, Value};
use std::time::Duration;

/// Info: (20261225 - Luphia) FR-OPS-40 單次復原授權，綁定服務與版本。
#[derive(serde::Deserialize)]
pub struct Policy {
    pub service: String,
    pub revision: String,
    pub enabled: bool,
}

/// Info: (20261225 - Luphia) FR-OPS-40 限管理員指定線上版本，撤銷不重設冷卻期。
pub async fn set(s: &AppState, p: &Project, me: &CurrentUser, i: Policy) -> ApiResult<Value> {
    let env = deploy::production(s, &p.id).await?.ok_or(ApiError::NotFound)?;
    if i.service != env.public_service
        || env.running_commit.as_deref() != Some(&i.revision)
        || (i.enabled && (env.status != "running" || deploy::in_progress(&env)))
    {
        return Err(ApiError::Conflict("正式環境或版本已變更，請重新整理。".into()));
    }
    let changed=sqlx::query("INSERT INTO project_recovery(project,owner,env,revision,service,enabled,state) VALUES(?,?,?,?,?,?,?)
 ON CONFLICT(project) DO UPDATE SET owner=excluded.owner,env=excluded.env,revision=excluded.revision,service=excluded.service,enabled=excluded.enabled,state=excluded.state
 WHERE NOT excluded.enabled OR (project_recovery.attempted<=?)")
 .bind(&p.id).bind(&p.owner).bind(&env.subdomain).bind(&i.revision).bind(&i.service).bind(i.enabled).bind(if i.enabled{"armed"}else{"off"}).bind(now()-1800).execute(&s.db).await?;
    if changed.rows_affected() == 0 {
        return Err(ApiError::Conflict("仍在 30 分鐘冷卻期。".into()));
    }
    audit(
        &s.db,
        Some(&me.0.account),
        if i.enabled {
            "project_recovery_enable"
        } else {
            "project_recovery_disable"
        },
        Some(&p.id),
        me.audit_detail(Some(&i.service)).as_deref(),
    )
    .await;
    Ok(json!({"enabled":i.enabled}))
}
/// Info: (20261225 - Luphia) FR-OPS-40 只回傳目前正式環境的處置狀態。
pub async fn view(s: &AppState, p: &Project) -> ApiResult<Value> {
    let row:Option<(String,bool,String,i64)>=sqlx::query_as("SELECT e.public_service,COALESCE(r.enabled,0),COALESCE(r.state,'off'),COALESCE(r.attempted,0)
 FROM environments e LEFT JOIN project_recovery r ON r.project=e.project AND r.owner=? AND r.env=e.subdomain AND r.revision=e.running_commit AND r.service=e.public_service WHERE e.project=? AND e.kind='production'").bind(&p.owner).bind(&p.id).fetch_optional(&s.db).await?;
    Ok(row.map_or(Value::Null,|(service,enabled,state,attempted)|json!({"service":service,"enabled":enabled,"state":if state=="checking"&&now()-attempted>=120{"failed"}else{&state},"attempted":attempted})))
}
fn candidate<'a>(stats: &'a Value, service: &str) -> Option<&'a str> {
    let items = stats["containers"].as_array()?;
    let mut target = None;
    let expected = stats["expected"].as_array()?;
    if !expected.iter().any(|x| x == service) {
        return None;
    }
    for name in expected {
        if !items.iter().any(|v| v["service"] == *name) {
            return None;
        }
    }
    for c in items {
        if c["service"] == service {
            if target.is_some() || c["recoverable"] != true || c["state"] != "exited" || c["oom"] != false {
                return None;
            }
            target = Some(c["id"].as_str()?);
        } else if c["state"] != "running" || !matches!(c["health"].as_str(), Some("none" | "healthy")) || c["oom"] != false {
            return None;
        }
    }
    target.filter(|id| id.len() == 64 && id.bytes().all(|x| x.is_ascii_hexdigit()))
}
/// Info: (20261225 - Luphia) FR-OPS-40 探測後以條件更新取得單次執行權或檢查復原。
pub async fn check(s: &AppState, project: &str, stats: &Value, streak: i64, at: i64) -> ApiResult<()> {
    let row:Option<(String,String,String,String,i64)>=sqlx::query_as("SELECT r.env,e.node,r.service,r.state,r.attempted FROM project_recovery r JOIN projects p ON p.id=r.project AND p.owner=r.owner JOIN environments e ON e.subdomain=r.env AND e.project=p.id AND e.running_commit=r.revision AND e.public_service=r.service WHERE p.id=? AND (r.enabled OR r.state='checking') AND e.status='running'").bind(project).fetch_optional(&s.db).await?;
    let Some((env, node, service, state, attempted)) = row else {
        return Ok(());
    };
    if state == "checking" {
        let recovered = streak >= 3
            && stats["containers"].as_array().is_some_and(|cs| {
                cs.iter()
                    .any(|c| c["service"] == service && c["state"] == "running" && matches!(c["health"].as_str(), Some("none" | "healthy")))
            });
        if recovered || at - attempted >= 120 {
            let ok = recovered && at - attempted <= 120;
            sqlx::query("UPDATE project_recovery SET state=? WHERE project=? AND state='checking'")
                .bind(if ok { "recovered" } else { "failed" })
                .bind(project)
                .execute(&s.db)
                .await?;
            audit(
                &s.db,
                None,
                if ok { "project_recovered" } else { "project_recovery_failed" },
                Some(project),
                Some(&service),
            )
            .await;
        }
        return Ok(());
    }
    if streak > -3 || state != "armed" || now() - at > 30 || !caloud_core::agent::valid_service_name(&service) {
        return Ok(());
    }
    let Some(id) = candidate(stats, &service) else { return Ok(()) };
    let result=sqlx::query("UPDATE project_recovery SET attempted=?1,state='checking',enabled=0 WHERE project=?2 AND env=?3 AND service=?4 AND enabled=1 AND attempted<=?1-1800
 AND EXISTS(SELECT 1 FROM environments e JOIN projects p ON e.project=p.id WHERE e.subdomain=?3 AND e.node=?5 AND p.id=?2 AND p.owner=project_recovery.owner AND e.status='running' AND e.running_commit=project_recovery.revision)
 AND NOT EXISTS(SELECT 1 FROM deployments WHERE project=?2 AND status='in_progress')
 AND NOT EXISTS(SELECT 1 FROM env_migrations WHERE project=?2 AND status='running')")
 .bind(at).bind(project).bind(&env).bind(&service).bind(&node).execute(&s.db).await?;
    if result.rows_affected() == 0 {
        return Ok(());
    }
    audit(&s.db, None, "project_recovery_attempt", Some(project), Some(&service)).await;
    let line = format!("RECOVER {env} {service} {id}");
    if !matches!(
        tokio::time::timeout(Duration::from_secs(24), s.tunnels.open_line(&node, &line, Duration::from_secs(22))).await,
        Ok(Ok(_))
    ) {
        sqlx::query("UPDATE project_recovery SET state='failed' WHERE project=? AND state='checking'")
            .bind(project)
            .execute(&s.db)
            .await?;
        audit(&s.db, None, "project_recovery_failed", Some(project), Some(&service)).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn requires_exactly_one_eligible_target_and_all_dependencies() {
        let id = "a".repeat(64);
        let mut data = json!({"expected":["web","db"],"containers":[{"service":"web","id":id,"state":"exited","oom":false,"recoverable":true},{"service":"db","state":"running","health":"healthy","oom":false}]});
        assert_eq!(candidate(&data, "web"), Some(id.as_str()));
        data["containers"][1]["state"] = json!("exited");
        assert_eq!(candidate(&data, "web"), None);
        data["containers"][1]["state"] = json!("running");
        data["containers"][0]["oom"] = json!(true);
        assert_eq!(candidate(&data, "web"), None);
        data["containers"][0]["oom"] = json!(false);
        data["containers"][1]["service"] = json!("web");
        assert_eq!(candidate(&data, "web"), None);
    }
}
