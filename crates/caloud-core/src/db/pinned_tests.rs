//! Info: (20270101 - Luphia) FR-OPS-51 在實際遷移後的資料庫驗證併發、回收與額度。
use super::*;

async fn fixture() -> (Db, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("caloud-pin-{}", uuid::Uuid::new_v4()));
    let db = connect(&dir).await.unwrap();
    sqlx::query(
        "INSERT INTO nodes(id,name,specs,alloc_cpu,alloc_mem,token_hash,last_seen,created_at)
        VALUES('runner','tpm','{}',1800,3221225472,'test',1,1)",
    )
    .execute(&db)
    .await
    .unwrap();
    (db, dir)
}

async fn insert(db: &Db, index: i64, kind: &str, pin: Option<bool>, cpu: i64, mib: i64) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO environments(subdomain,hostname,kind,node,subnet_index,compose,public_service,public_port,
        cpu_millis,memory_bytes,status,created_by,created_at,updated_at,pinned_tpm)
        VALUES(?1,?1,?2,'runner',?3,'{}','app',8080,?4,?5,'running','admin',1,1,?6)",
    )
    .bind(format!("env{index}"))
    .bind(kind)
    .bind(index)
    .bind(cpu)
    .bind(mib << 20)
    .bind(pin)
    .execute(db)
    .await?;
    Ok(())
}

#[tokio::test]
async fn concurrent_verifications_use_one_slot_until_delete() {
    let (db, dir) = fixture().await;
    insert(&db, 1, "production", Some(true), 750, 1024).await.unwrap();
    insert(&db, 2, "production", Some(false), 250, 512).await.unwrap();
    let (a, b) = tokio::join!(
        insert(&db, 3, "verify", Some(true), 750, 1024),
        insert(&db, 4, "verify", Some(true), 750, 1024)
    );
    assert_ne!(a.is_ok(), b.is_ok());
    let error = a.err().or_else(|| b.err()).unwrap();
    assert_eq!(error.as_database_error().unwrap().message(), "PINNED_BUSY");
    sqlx::query("UPDATE environments SET status='destroying' WHERE kind='verify'")
        .execute(&db)
        .await
        .unwrap();
    assert!(insert(&db, 5, "verify", Some(true), 1, 1).await.is_err());
    sqlx::query("DELETE FROM environments WHERE kind='verify'")
        .execute(&db)
        .await
        .unwrap();
    insert(&db, 6, "verify", Some(true), 500, 512).await.unwrap();
    let spare: (i64, i64) = sqlx::query_as("SELECT extra_cpu,extra_mem FROM pinned_capacity")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(spare, (250, 512 << 20));
    db.close().await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn other_tenants_and_backups_cannot_spend_the_reserve() {
    let (db, dir) = fixture().await;
    insert(&db, 1, "production", Some(true), 750, 1024).await.unwrap();
    for (cpu, mem, pin) in [(500, 1024, true), (301, 1, false), (1, 1025, false)] {
        let error = insert(&db, 2, "production", Some(pin), cpu, mem).await.unwrap_err();
        assert_eq!(error.as_database_error().unwrap().message(), "PINNED_CAPACITY");
    }
    for change in ["cpu_millis=901", "memory_bytes=1610612737", "pinned_tpm=0"] {
        assert!(sqlx::query(&format!("UPDATE environments SET {change}"))
            .execute(&db)
            .await
            .is_err());
    }
    upsert_login(&db, "owner", None, Role::Pending).await.unwrap();
    sqlx::query("INSERT INTO projects(id,owner,name,repo_url,status,created_at,updated_at) VALUES('p','owner','sample','https://example.invalid','confirmed',1,1)").execute(&db).await.unwrap();
    sqlx::query("UPDATE environments SET project='p',commit_sha='c',running_commit='c'")
        .execute(&db)
        .await
        .unwrap();
    let backup = "INSERT INTO backup_jobs(id,project,owner,env,node,revision,request_id,actor,created_at,phase,lease_until)
                 VALUES('b','p','owner','env1','runner','c','r','owner',1,'queued',20)";
    let err = sqlx::query(backup).execute(&db).await.unwrap_err();
    assert_eq!(err.as_database_error().unwrap().message(), "BACKUP_RESOURCE");
    sqlx::query("UPDATE nodes SET alloc_cpu=2500,alloc_mem=4831838208")
        .execute(&db)
        .await
        .unwrap();
    sqlx::query(backup).execute(&db).await.unwrap();
    assert!(insert(&db, 2, "production", Some(false), 1, 1).await.is_err());
    insert(&db, 3, "verify", Some(true), 750, 1024).await.unwrap();
    db.close().await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn backfill_understands_yaml_and_retains_oversized_services() {
    let (db, dir) = fixture().await;
    insert(&db, 1, "production", None, 1200, 1024).await.unwrap();
    insert(&db, 2, "staging", None, 100, 512).await.unwrap();
    sqlx::query("UPDATE environments SET compose='<<: {x-caloud-runner: runner}' WHERE subnet_index=1")
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("UPDATE environments SET compose='# x-caloud-runner: comment' WHERE subnet_index=2")
        .execute(&db)
        .await
        .unwrap();
    db.close().await;
    let db = connect(&dir).await.unwrap();
    let pins: Vec<bool> = sqlx::query_scalar("SELECT pinned_tpm FROM environments ORDER BY subnet_index")
        .fetch_all(&db)
        .await
        .unwrap();
    assert_eq!(pins, [true, false]);
    assert!(insert(&db, 3, "verify", Some(true), 1, 1).await.is_err());
    sqlx::query("UPDATE environments SET cpu_millis=750 WHERE subnet_index=1")
        .execute(&db)
        .await
        .unwrap();
    insert(&db, 3, "verify", Some(true), 750, 1024).await.unwrap();
    db.close().await;
    std::fs::remove_dir_all(dir).unwrap();
}

// Info: (20270102 - Luphia) FR-OPS-51 新槽變小也不可提早重用仍在線上的額度。
#[tokio::test]
async fn overlap_is_charged_until_switch_and_failed_shrink_retains_old_slot() {
    let (db, dir) = fixture().await;
    insert(&db, 1, "production", Some(true), 750, 1024).await.unwrap();
    insert(&db, 2, "production", Some(false), 250, 512).await.unwrap();
    let start = "UPDATE environments SET cpu_millis=100,memory_bytes=134217728,
        slot_budget=json_object('cpu',cpu_millis,'mem',memory_bytes,'parallelCpu',?,'parallelMem',134217728)
        WHERE subnet_index=2";
    let excess = sqlx::query(start).bind(51).execute(&db).await.unwrap_err();
    assert_eq!(excess.as_database_error().unwrap().message(), "PINNED_CAPACITY");
    sqlx::query(start).bind(50).execute(&db).await.unwrap();
    let available = || sqlx::query_as::<_, (i64, i64)>("SELECT free_cpu, free_mem FROM placement_capacity").fetch_one(&db);
    assert_eq!(available().await.unwrap(), (0, 384 << 20));
    assert!(insert(&db, 3, "production", Some(false), 1, 1).await.is_err());
    insert(&db, 4, "verify", Some(true), 750, 1024).await.unwrap();
    sqlx::query("UPDATE environments SET error='kept' WHERE subnet_index=2")
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(available().await.unwrap(), (50, 512 << 20));
    sqlx::query("UPDATE environments SET error=NULL,slot_budget=NULL WHERE subnet_index=2")
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(available().await.unwrap(), (200, 896 << 20));
    db.close().await;
    std::fs::remove_dir_all(dir).unwrap();
}

// Info: (20270102 - Luphia) FR-OPS-51 舊控制面可能在啟動、回復或建置時升級。只有可證明未啟動的失敗能釋出平行額度。
#[tokio::test]
async fn migrating_active_switches_does_not_assume_cleanup() {
    let db = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let schema = sqlx::migrate!("./migrations");
    for migration in schema.iter().filter(|m| m.version < 48) {
        sqlx::raw_sql(&migration.sql).execute(&db).await.unwrap();
    }
    sqlx::query(
        "INSERT INTO nodes(id,name,specs,alloc_cpu,alloc_mem,token_hash,last_seen,created_at)
        VALUES('runner','tpm','{}',1800,3221225472,'migration',1,1)",
    )
    .execute(&db)
    .await
    .unwrap();
    for (index, stage, error) in [
        (1, Some("health"), None),
        (2, Some("build"), Some("failed")),
        (3, Some("start"), Some("failed")),
        (4, None, Some("missing")),
    ] {
        insert(&db, index, "production", Some(false), 50, 32).await.unwrap();
        sqlx::query(
            "UPDATE environments SET switch_id=subdomain,slot_budget=json_object('cpu',50,'parallelCpu',25),stage=?,error=?
                WHERE subnet_index=?",
        )
        .bind(stage)
        .bind(error)
        .bind(index)
        .execute(&db)
        .await
        .unwrap();
    }
    let upgrade = schema.iter().find(|m| m.version == 48).unwrap();
    sqlx::raw_sql(&upgrade.sql).execute(&db).await.unwrap();
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT d.subdomain,d.charge_cpu FROM slot_demand d JOIN environments e ON e.subdomain=d.subdomain
        WHERE e.slot_cleanup=d.subdomain AND e.slot_legacy=1 ORDER BY d.subdomain",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(rows, [("env1".into(), 75), ("env3".into(), 75), ("env4".into(), 75)]);
    let charged: i64 = sqlx::query_scalar("SELECT used_cpu FROM placement_capacity WHERE node='runner'")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(charged, 275);
}
