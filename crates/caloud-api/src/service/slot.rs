//! Info: (20270102 - Luphia) FR-OPS-51 路由生效與容器回收是兩個不同的提交點。
use crate::{
    error::{ApiError, ApiResult},
    AppState,
};
use caloud_core::{
    agent::{ServerMsg, SlotAudit},
    db::Db,
};

pub(crate) async fn ensure_idle(db: &Db, env: &str) -> ApiResult<()> {
    let pending: bool = sqlx::query_scalar("SELECT slot_cleanup IS NOT NULL FROM environments WHERE subdomain=?")
        .bind(env)
        .fetch_one(db)
        .await?;
    if pending {
        return Err(ApiError::Conflict("等待 Runner 確認上一版的平行槽已清除，請稍後再試。".into()));
    }
    Ok(())
}

// Info: (20270102 - Luphia) FR-ENV-25 記錄真正發布的路由。未成功保存時不能通知 Runner 移除舊版。
pub(crate) async fn published(s: &AppState, node: &str, env: &str, host: &str, target: &str, id: &str, replay: bool) -> bool {
    if !s
        .routes
        .lookup_route(host)
        .is_some_and(|u| u.node.as_deref() == Some(node) && u.target == target)
    {
        return false;
    }
    match sqlx::query(
        "UPDATE environments SET slot_published=CASE WHEN slot_cleanup=?3 THEN 1 END,
         slot_published_at=CASE WHEN slot_cleanup=?3 THEN coalesce(slot_published_at,unixepoch()) END
         WHERE subdomain=?1 AND node=?2 AND (slot_cleanup=?3 OR (NOT ?5 AND slot_cleanup IS NULL))
           AND status='running' AND stage='done' AND error IS NULL AND switch_id IS NULL
           AND 'http://'||public_ip||':'||public_port=?4 AND slot_published IS NOT 0",
    )
    .bind(env)
    .bind(node)
    .bind(id)
    .bind(target)
    .bind(replay)
    .execute(&s.db)
    .await
    {
        Ok(r) => r.rows_affected() == 1,
        Err(error) => {
            tracing::warn!(%error,%node,%env,"cannot confirm slot publication");
            false
        }
    }
}

// Info: (20270102 - Luphia) FR-OPS-51 失敗回復不能釋出仍在服務的原槽。重複、過期或相反回執均無效。
pub(crate) async fn cleaned(db: &Db, node: &str, env: &str, id: &str, published: bool) -> sqlx::Result<bool> {
    let updated = sqlx::query(
        "UPDATE environments SET
            slot_budget=CASE WHEN NOT ?4 THEN json_remove(slot_budget,'$.parallelCpu','$.parallelMem') END,
            slot_cleanup=NULL,slot_published=NULL,slot_legacy=0,slot_published_at=NULL,switch_id=NULL
         WHERE subdomain=?1 AND node=?2 AND slot_cleanup=?3 AND ?3<>'' AND slot_published=?4
           AND (switch_id IS NULL OR switch_id=?3) AND writer_hold IS NULL AND writer_previous IS NULL",
    )
    .bind(env)
    .bind(node)
    .bind(id)
    .bind(published)
    .execute(db)
    .await?;
    Ok(updated.rows_affected() == 1)
}

#[derive(sqlx::FromRow)]
struct Pending {
    env: String,
    id: String,
    host: String,
    target: String,
    decision: Option<bool>,
    stage: String,
    may_audit: bool,
    subnet_index: i64,
    service: String,
    ip: Option<String>,
}

impl Pending {
    fn audit(&self) -> Option<SlotAudit> {
        if !self.may_audit || self.decision != Some(true) {
            return None;
        }
        Some(SlotAudit {
            subnet_index: u16::try_from(self.subnet_index).ok()?,
            service: self.service.clone(),
            ip: self.ip.as_ref()?.parse().ok()?,
        })
    }
}

// Info: (20270102 - Luphia) FR-ENV-25、FR-OPS-51 重連或盤點只補送同一決定、查詢既有回執，不重派工作。
pub(crate) async fn resume(s: &AppState, node: &str) -> sqlx::Result<()> {
    let pending: Vec<Pending> = sqlx::query_as(
        "SELECT subdomain AS env,slot_cleanup AS id,hostname AS host,coalesce('http://'||public_ip||':'||public_port,'') AS target,
            slot_published AS decision,coalesce(stage,'') AS stage,coalesce(slot_published_at<=unixepoch()-60,0) AS may_audit,
            subnet_index,public_service AS service,public_ip AS ip
         FROM environments WHERE node=? AND slot_cleanup IS NOT NULL AND (slot_published IS NOT NULL OR stage='done')",
    )
    .bind(node)
    .fetch_all(&s.db)
    .await?;
    for p in pending {
        let mut audit = None;
        if p.decision == Some(false) {
            if p.stage == "health" {
                s.agents.send(node, ServerMsg::RouteRejected { switch_id: p.id.clone() });
            }
        } else if published(s, node, &p.env, &p.host, &p.target, &p.id, true).await {
            s.agents.send(node, ServerMsg::RoutePublished { switch_id: p.id.clone() });
            audit = p.audit();
        }
        s.agents.send(
            node,
            ServerMsg::SlotStatus {
                env_id: p.env,
                switch_id: p.id,
                audit,
            },
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn capacity(db: &Db) -> (i64, i64) {
        sqlx::query_as("SELECT free_cpu,free_mem/1048576 FROM placement_capacity WHERE node='runner'")
            .fetch_one(db)
            .await
            .unwrap()
    }

    // Info: (20270102 - Luphia) FR-OPS-51 爭用最後 1m CPU，驗證回執必須對應所屬節點、工作及已保存的切換決定。
    #[tokio::test]
    async fn release_only_after_matching_decision_and_cleanup() {
        let dir = std::env::temp_dir().join(format!("caloud-slot-{}", uuid::Uuid::new_v4()));
        let db = caloud_core::db::connect(&dir).await.unwrap();
        sqlx::query(
            "INSERT INTO nodes(id,name,specs,alloc_cpu,alloc_mem,token_hash,last_seen,created_at)
            VALUES('runner','tpm','{}',1800,3221225472,'t',1,1),('other','other','{}',3600,4294967296,'o',1,1)",
        )
        .execute(&db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO environments(subdomain,hostname,kind,node,subnet_index,compose,public_service,public_port,
            cpu_millis,memory_bytes,status,created_by,created_at,updated_at,pinned_tpm)
            VALUES('seat','seat','production','runner',1,'{}','app',8080,750,1073741824,'running','admin',1,1,1),
                  ('web','web','production','runner',2,'{}','app',8080,100,134217728,'running','admin',1,1,0)",
        )
        .execute(&db)
        .await
        .unwrap();
        let contender = "INSERT INTO environments(subdomain,hostname,kind,node,subnet_index,compose,public_service,public_port,
            cpu_millis,memory_bytes,status,created_by,created_at,updated_at,pinned_tpm)
            VALUES('tiny','tiny','production','runner',3,'{}','app',8080,1,1048576,'running','admin',1,1,0)";
        for (published, id) in [(false, "rollback"), (true, "next")] {
            sqlx::query(
                "UPDATE environments SET slot_cleanup=?, slot_published=NULL, stage='done', error=NULL,
                slot_budget=json_object('cpu',250,'mem',536870912,'parallelCpu',50,'parallelMem',134217728)
                WHERE subdomain='web'",
            )
            .bind(id)
            .execute(&db)
            .await
            .unwrap();
            assert!(ensure_idle(&db, "web").await.is_err());
            assert!(!cleaned(&db, "runner", "web", id, published).await.unwrap());
            assert_eq!(capacity(&db).await, (0, 384));
            sqlx::query("UPDATE environments SET slot_published=?1,error=CASE WHEN NOT ?1 THEN 'failed' END WHERE subdomain='web'")
                .bind(published)
                .execute(&db)
                .await
                .unwrap();
            for (node, env, receipt, actual) in [
                ("other", "web", id, published),
                ("runner", "seat", id, published),
                ("runner", "web", "stale", published),
                ("runner", "web", id, !published),
            ] {
                assert!(!cleaned(&db, node, env, receipt, actual).await.unwrap());
            }
            for (query, code) in [
                (contender, "PINNED_CAPACITY"),
                (
                    "UPDATE environments SET slot_cleanup='replacement' WHERE subdomain='web'",
                    "SLOT_CLEANUP",
                ),
                ("UPDATE environments SET node='other' WHERE subdomain='web'", "SLOT_CLEANUP"),
                ("INSERT INTO env_migrations(env) VALUES('web')", "SLOT_CLEANUP"),
                ("INSERT INTO backup_jobs(env) VALUES('web')", "BACKUP_BUSY"),
            ] {
                let err = sqlx::query(query).execute(&db).await.unwrap_err();
                assert_eq!(err.as_database_error().unwrap().message(), code, "{query}");
            }
            assert_eq!(capacity(&db).await, (0, 384));
            // Info: (20270102 - Luphia) FR-OPS-51 時間經過僅允許舊程式升級，不能釋放空間或中斷新工作回收。
            let blocked = || sqlx::query_scalar::<_, i64>("SELECT count(*) FROM slot_upgrade_blockers").fetch_one(&db);
            assert_eq!(blocked().await.unwrap(), 1);
            sqlx::query("UPDATE environments SET slot_published_at=unixepoch()-61 WHERE subdomain='web'")
                .execute(&db)
                .await
                .unwrap();
            assert_eq!(blocked().await.unwrap(), 1);
            sqlx::query("UPDATE environments SET slot_legacy=1 WHERE subdomain='web'")
                .execute(&db)
                .await
                .unwrap();
            assert_eq!(blocked().await.unwrap(), i64::from(!published));
            assert_eq!(capacity(&db).await, (0, 384));
            let ack = || cleaned(&db, "runner", "web", id, published);
            let (a, b) = tokio::join!(ack(), ack());
            assert_ne!(a.unwrap(), b.unwrap());
            ensure_idle(&db, "web").await.unwrap();
            assert_eq!(capacity(&db).await, if published { (200, 896) } else { (50, 512) });
        }
        sqlx::query(contender).execute(&db).await.unwrap();
        db.close().await;
        std::fs::remove_dir_all(dir).unwrap();
    }
}
