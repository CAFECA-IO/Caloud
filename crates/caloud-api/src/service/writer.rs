//! Info: (20270101 - Luphia) FR-ENV-26 排空與回復綁定同一節點、入口及部署，避免 Runner 直接控制其他路由。
use crate::AppState;
use caloud_core::agent::ServerMsg;
use std::time::Duration;

pub(crate) async fn controlled(s: &AppState, env: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT NOT EXISTS (SELECT 1 FROM domains d JOIN environments e ON e.subdomain=d.env_subdomain
        WHERE e.subdomain=?1 AND (d.tls_mode='passthrough' OR d.service IS NOT NULL AND d.service<>e.public_service
        OR d.port IS NOT NULL AND d.port<>e.public_port))
        AND NOT EXISTS (SELECT 1 FROM ip_forwards f JOIN ip_assignments a ON a.address=f.address WHERE a.target_kind='environment' AND a.target=?1)")
        .bind(env).fetch_one(&s.db).await
}

// Info: (20270101 - Luphia) FR-ENV-26 範本遺失交接宣告時自動發布不能改為先停後啟。
pub(crate) async fn enabled(s: &AppState, env: &str) -> anyhow::Result<bool> {
    let (tpl, public): (String, String) = sqlx::query_as("SELECT compose, public_service FROM environments WHERE subdomain=?")
        .bind(env)
        .fetch_one(&s.db)
        .await?;
    let doc: serde_yaml::Value = serde_yaml::from_str(&tpl)?;
    Ok(doc["services"][public.as_str()]["x-caloud"]["single_writer"].as_bool() == Some(true))
}

async fn begin(s: &AppState, node: &str, env: &str, id: &str) -> anyhow::Result<bool> {
    let current = super::environments::get(s, env).await.map_err(|_| anyhow::anyhow!("環境不存在"))?;
    if current.node != node || !controlled(s, env).await? {
        return Ok(false);
    }
    let Some(up) = s
        .routes
        .lookup_route(&current.hostname)
        .filter(|up| up.node.as_deref() == Some(node) && !up.paused && !up.moving && !up.sleeping)
    else {
        return Ok(false);
    };
    let rows = sqlx::query(
        "UPDATE environments SET writer_hold=?1 WHERE subdomain=?2 AND node=?3 AND switch_id=?1 AND stage='start' AND status='running'
        AND error IS NULL AND writer_hold IS NULL AND writer_previous IS NOT NULL AND 'http://'||public_ip||':'||public_port=?4
        AND EXISTS(SELECT 1 FROM deployments WHERE id=?1 AND env=?2 AND status='in_progress' AND strategy='blue_green')",
    )
    .bind(id)
    .bind(env)
    .bind(node)
    .bind(&up.target)
    .execute(&s.db)
    .await?;
    if rows.rows_affected() != 1 {
        return Ok(false);
    }
    if !s.routes.drain_writer(node, &up.target, id, Duration::from_secs(10)).await
        || s.routes.lookup_route(&current.hostname).as_ref() != Some(&up)
        || !controlled(s, env).await.unwrap_or(false)
    {
        restored(s, node, env, id).await?;
        return Ok(false);
    }
    Ok(true)
}

pub(crate) async fn drain(s: &AppState, node: &str, env: &str, id: String) {
    let ok = begin(s, node, env, &id).await.unwrap_or(false);
    s.agents.send(node, ServerMsg::WriterDrained { switch_id: id, ok });
}

// Info: (20270101 - Luphia) FR-ENV-26 限同一握手。未取得排空確認的建置失敗可直接還原。
// Info: (20270101 - Luphia) 進入排空後只有 Runner 主動確認回復才可再開流量。
pub(crate) async fn restored(s: &AppState, node: &str, env: &str, id: &str) -> anyhow::Result<()> {
    let old: Option<String> = sqlx::query_scalar(
        "UPDATE environments SET
            compose=json_extract(writer_previous,'$.compose'), cpu_millis=json_extract(writer_previous,'$.cpu'),
            memory_bytes=json_extract(writer_previous,'$.mem'), vars_rev=json_extract(writer_previous,'$.vars'),
            gpus=json_extract(writer_previous,'$.gpus'),commit_sha=json_extract(writer_previous,'$.rev'),
            slot_budget=NULL,writer_previous=NULL,writer_hold=NULL,switch_id=NULL,candidate_ip=NULL,candidate_services=NULL
        WHERE subdomain=?1 AND node=?2 AND writer_previous IS NOT NULL
            AND ((?3<>'' AND writer_hold=?3 AND (
              (stage='start' AND switch_id=?3) OR (stage='health' AND switch_id IS NULL AND error IS NOT NULL)
            )) OR (?3='' AND writer_hold IS NULL AND stage IN ('fetch','build','release','start')))
        RETURNING 'http://'||public_ip||':'||public_port",
    )
    .bind(env)
    .bind(node)
    .bind(id)
    .fetch_optional(&s.db)
    .await?;
    if let Some(original) = old {
        s.routes.reload(&s.db).await?;
        s.routes.release_writer(node, id, &original);
    }
    Ok(())
}

// Info: (20270101 - Luphia) FR-ENV-26 控制面可在確定拒絕後、送達前中斷。只重述已保存的拒絕。
// Info: (20270101 - Luphia) Runner 的同編號 oneshot 只能消耗一次，恢復入口仍需 WriterRestored。
pub(crate) async fn resume_rejections(s: &AppState, node: &str) -> Result<(), sqlx::Error> {
    let rejected: Vec<String> = sqlx::query_scalar(
        "SELECT e.writer_hold FROM environments e JOIN deployments d ON d.id=e.writer_hold
         WHERE e.node=? AND e.status='running' AND e.stage='health' AND e.error IS NOT NULL
           AND e.writer_previous IS NOT NULL AND e.writer_hold<>'' AND e.switch_id IS NULL
           AND e.candidate_ip IS NULL AND e.candidate_services IS NULL
           AND d.env=e.subdomain AND d.project=e.project AND d.strategy='blue_green'
           AND d.status IN ('in_progress','failure')",
    )
    .bind(node)
    .fetch_all(&s.db)
    .await?;
    for switch_id in rejected {
        s.agents.send(node, ServerMsg::RouteRejected { switch_id });
    }
    Ok(())
}
