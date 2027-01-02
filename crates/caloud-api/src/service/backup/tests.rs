//! Info: (20261231 - Luphia) FR-ENV-06 合成專案與復原點。不得讀取操作人的帳密或遠端端點。
use super::super::{self as backup, sha, store, Request, Schedule};
use super::*;
use crate::CurrentUser;
use caloud_core::{
    agent::{AgentMsg, ServerMsg, CAP_RECOVERY},
    config::Config,
    model::Role,
    secret::MasterKey,
    tunnel::{read_line, write_line},
};
use caloud_runner::transfer::{TransferConfig, Transfers};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio_yamux::{Config as MuxConfig, Session};

const PROJECT: &str = "backup-lab";
const NODE: &str = "test-node";
const OWNER: &str = "test-owner";
const REV: &str = "9012345678901234567890123456789012345678";
const IMAGE: &str = "python@sha256:632b142d1919e68b62ff253ce73cec78dc0ea7ae7809f096f50e36311ac3d0b2";

// Info: (20270102 - Luphia) FR-ENV-06 走真實 HTTP 路由，外部主機名、路徑與方法都不能改寫公開文件。
#[tokio::test]
async fn anonymous_identity_routes_only_serve_pinned_public_documents() {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
    use reqwest::StatusCode;
    let mut lab = Lab::new("backup-identity").await;
    let n = B64.encode([199; 384]);
    let raw = format!(r#"{{"n":"{n}","kty":"RSA","e":"AQAB"}}"#);
    let canonical = format!(r#"{{"e":"AQAB","kty":"RSA","n":"{n}"}}"#);
    let kid = B64.encode(ring::digest::digest(&ring::digest::SHA256, canonical.as_bytes()));
    let origin = "https://control.example.org";
    let path = format!("/backup-identity/{kid}");
    let public = format!("{origin}{path}");
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    for enabled in [false, true] {
        lab.s.backup_identity = enabled.then(|| Arc::new(backup::BackupIdentity::parse(origin, &raw).unwrap()));
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = format!("http://{}{path}", socket.local_addr().unwrap());
        let router = crate::router(lab.s.clone());
        let serving = tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
        for file in [".well-known/openid-configuration", "jwks.json"] {
            let url = format!("{local}/{file}");
            let reply = http
                .get(&url)
                .header("Host", "spoof.invalid")
                .header("X-Forwarded-Host", "other.invalid")
                .send()
                .await
                .unwrap();
            if !enabled {
                assert_eq!(reply.status(), StatusCode::NOT_FOUND);
                continue;
            }
            assert_eq!(reply.status(), StatusCode::OK);
            assert_eq!(reply.headers()["content-type"], "application/json");
            let doc = reply.json::<Value>().await.unwrap();
            if file == "jwks.json" {
                assert_eq!(
                    doc,
                    json!({"keys":[{"n":n, "e":"AQAB", "kty":"RSA", "kid":kid, "use":"sig","alg":"RS256"}]})
                );
            } else {
                assert_eq!(
                    doc,
                    json!({"issuer":public, "jwks_uri":format!("{public}/jwks.json"),
                    "response_types_supported":["id_token"],"subject_types_supported":["public"],"id_token_signing_alg_values_supported":["RS256"]})
                );
            }
            let head = http.head(&url).send().await.unwrap();
            assert_eq!(head.status(), StatusCode::OK);
            assert!(head.bytes().await.unwrap().is_empty());
            for bad in [
                url.replace(&kid, "other"),
                url.replace(&kid, &format!("%{:02X}{}", kid.as_bytes()[0], &kid[1..])),
                format!("{url}?x=1"),
                format!("{url}/"),
                url.replace(&kid, &format!("{kid}x")),
            ] {
                assert_eq!(http.get(bad).send().await.unwrap().status(), StatusCode::NOT_FOUND);
            }
            assert_eq!(http.post(&url).send().await.unwrap().status(), StatusCode::METHOD_NOT_ALLOWED);
        }
        assert_eq!(
            http.get(format!("{local}/token")).send().await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
        serving.abort();
        let _stopped = serving.await;
    }
    lab.cleanup().await;
}

struct Lab {
    s: AppState,
    me: CurrentUser,
    env: Environment,
}

impl Lab {
    async fn new(env: &str) -> Self {
        let mut cfg = Config::from_env().unwrap();
        cfg.data_dir = std::env::temp_dir().join(format!("caloud-lab-{}", migrate::new_id()));
        let db = caloud_core::db::connect(&cfg.data_dir).await.unwrap();
        let me = CurrentUser(
            caloud_core::db::upsert_login(&db, OWNER, None, Role::Member).await.unwrap(),
            "session".into(),
        );
        let s = AppState {
            verifier: Arc::new(caloud_auth::CafecaVerifier::new("https://example.invalid", None)),
            runner: caloud_orchestrator::ComposeRunner::new(cfg.data_dir.join("apps"), "test".into(), "false".into(), "false".into()),
            db: db.clone(),
            http: reqwest::Client::new(),
            cfg: Arc::new(cfg),
            routes: Default::default(),
            agents: Default::default(),
            tunnels: Default::default(),
            certs: Default::default(),
            master_key: Some(Arc::new(MasterKey::from_bytes(&[1; 32]).unwrap())),
            backup_access: crate::service::backup::Access::Platform,
            backup_sts: None,
            backup_identity: None,
            backup_borg: None,
            backup_key: Some(Arc::new(MasterKey::from_bytes(&[2; 32]).unwrap())),
            github: Default::default(),
            limiter: Default::default(),
            app_deploys: Default::default(),
        };
        sqlx::query("INSERT INTO projects(id,owner,name,repo_url,status,created_at,updated_at) VALUES(?,?,'lab','https://example.invalid','confirmed',1,1)")
            .bind(PROJECT).bind(OWNER).execute(&db).await.unwrap();
        let specs = json!({"arch":"amd64","os":"linux","cpu_cores":4,"disk_free_bytes":10000000000u64,"memory_bytes":8000000000u64,"gvisor":true,"buildkit":true,"isolation":true,"agent_version":"test","capabilities":[CAP_RECOVERY,caloud_core::agent::CAP_MEASURE,caloud_core::agent::CAP_BORG_CHECKPOINT,caloud_core::agent::CAP_BORG_CAPACITY]});
        sqlx::query("INSERT INTO nodes(id,name,specs,alloc_cpu,alloc_mem,token_hash,last_seen,created_at) VALUES(?,'lab',?,4000,8000000000,'test',?,1)")
            .bind(NODE).bind(specs.to_string()).bind(now()).execute(&db).await.unwrap();
        let compose = format!(
            "services:\n  app:\n    image: {IMAGE}\n    volumes: [site:/data,control:/control]\nvolumes: {{site: {{}}, control: {{}}}}\n"
        );
        let ip = if env.starts_with("m804") {
            std::env::var("CALOUD_LAB_IP").unwrap()
        } else {
            "10.240.1.10".into()
        };
        let svcs = json!([{"name":"app","image":IMAGE,"ip":ip}]);
        sqlx::query("INSERT INTO environments(subdomain,hostname,kind,node,subnet_index,compose,public_service,public_port,cpu_millis,memory_bytes,status,services,created_by,created_at,updated_at,project,commit_sha,running_commit,stage,deployed_at)
            VALUES(?, 'test.example.org','production',?,1,?,'app',8080,250,67108864,'running',?,?,1,1,?,?,?,'done',1)")
            .bind(env).bind(NODE).bind(compose).bind(svcs.to_string()).bind(OWNER).bind(PROJECT).bind(REV).bind(REV).execute(&db).await.unwrap();
        let env = deploy::production(&s, PROJECT).await.unwrap().unwrap();
        Self { s, me, env }
    }

    async fn cleanup(self) {
        self.s.db.close().await;
        std::fs::remove_dir_all(&self.s.cfg.data_dir).unwrap();
    }

    // Info: (20270101 - Luphia) FR-ENV-06 用合成控制面的一致副本重驗。關閉原資料庫，另建通道和測試金鑰物件。
    async fn restore_index(&mut self, docker: bool) {
        let root = self.s.cfg.data_dir.join("recovered");
        std::fs::create_dir(&root).unwrap();
        sqlx::query("VACUUM INTO ?")
            .bind(root.join("caloud.db").to_str().unwrap())
            .execute(&self.s.db)
            .await
            .unwrap();
        self.s.db.close().await;
        self.s.db = caloud_core::db::connect(&root).await.unwrap();
        let check: String = sqlx::query_scalar("PRAGMA integrity_check").fetch_one(&self.s.db).await.unwrap();
        assert_eq!(check, "ok");
        assert!(sqlx::query("PRAGMA foreign_key_check")
            .fetch_optional(&self.s.db)
            .await
            .unwrap()
            .is_none());
        self.s.agents = Default::default();
        self.s.tunnels = Default::default();
        self.env = deploy::production(&self.s, PROJECT).await.unwrap().unwrap();
        link(self, docker);
        let synthetic = |n| Some(Arc::new(MasterKey::from_bytes(&[n; 32]).unwrap()));
        for (master, backup) in [(1, 3), (3, 2)] {
            self.s.master_key = synthetic(master);
            self.s.backup_key = synthetic(backup);
            assert!(matches!(backup::configuration(&self.s).await, Err(backup::KEY)));
            assert_ne!(self.status().await["latest"]["can_verify"], true);
        }
        self.s.master_key = synthetic(1);
        self.s.backup_key = synthetic(2);
        let restored = self.status().await;
        assert_eq!(restored["latest"]["can_verify"], true);
        assert_eq!(restored["issue"], access::USED);
        assert!(enqueue(&self.s, OWNER, &self.env, OWNER, "retry", None).await.is_err());
        println!("control_index_restored=true wrong_keys_blocked=2 original_quota_preserved=true");
    }

    async fn start(&self, origin: Option<&str>) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        let request = || Request {
            request_id: id.clone(),
            revision: origin.is_none().then(|| REV.into()),
        };
        let one = backup::start(&self.s, &self.me, PROJECT, origin, request()).await.unwrap();
        let two = backup::start(&self.s, &self.me, PROJECT, origin, request()).await.unwrap();
        assert_eq!(one["id"], two["id"]);
        assert_eq!(one["phase"], "queued");
        one["id"].as_str().unwrap().into()
    }
    async fn run(&self, origin: Option<&str>) -> Value {
        let job = self.start(origin).await;
        assert!(backup::ensure_idle(&self.s, &self.env.subdomain).await.is_err());
        // Info: (20270102 - Luphia) FR-ENV-06 The opt-in full-size local S3 drill may stream thousands of objects.
        let limit = if self.env.subdomain.starts_with("m804") { 900 } else { 100 };
        timeout(Duration::from_secs(limit), work(&self.s, &job)).await.unwrap().unwrap();
        backup::ensure_idle(&self.s, &self.env.subdomain).await.unwrap();
        backup::details(&self.s, &self.me, PROJECT, &job).await.unwrap()
    }
    async fn status(&self) -> Value {
        backup::status(&self.s, &self.me, PROJECT).await.unwrap()
    }
}

// Info: (20261231 - Luphia) FR-ENV-06 最久未執行的 12 個專案都在資源不足的節點，不得阻擋第 13 個。
#[tokio::test]
async fn unavailable_schedules_do_not_starve_other_nodes() {
    check_schedules(false).await;
}

// Info: (20270102 - Luphia) FR-OPS-51 額度僅夠常駐及驗證，備份候選不得阻擋其他主機。
#[tokio::test]
async fn pinned_schedules_do_not_starve_other_nodes() {
    check_schedules(true).await;
}

async fn check_schedules(pinned: bool) {
    let lab = Lab::new("labtest2").await;
    // Info: (20270101 - Luphia) FR-ENV-06 預約會檢查能力與原環境連線，測試也接上合成 Agent。
    link(&lab, false);
    let db = &lab.s.db;
    sqlx::query(
        "INSERT INTO nodes(id,name,specs,alloc_cpu,alloc_mem,token_hash,last_seen,created_at)
                 SELECT 'tiny','tiny',specs,4000,2684354559,'tiny',last_seen,created_at FROM nodes WHERE id=?",
    )
    .bind(NODE)
    .execute(db)
    .await
    .unwrap();
    for i in 1..=12 {
        let id = format!("busy{i:04}");
        sqlx::query(
            "INSERT INTO projects(id,owner,name,repo_url,status,created_at,updated_at)
                     SELECT ?,owner,?,repo_url,status,1,1 FROM projects WHERE id=?",
        )
        .bind(&id)
        .bind(&id)
        .bind(PROJECT)
        .execute(db)
        .await
        .unwrap();
        sqlx::query("INSERT INTO environments(subdomain,hostname,kind,node,subnet_index,compose,public_service,public_port,
                     cpu_millis,memory_bytes,status,services,created_by,created_at,updated_at,project,commit_sha,running_commit,stage,deployed_at)
                     SELECT ?,?,kind,'tiny',?,compose,public_service,public_port,cpu_millis,memory_bytes,status,services,
                     created_by,1,1,?,commit_sha,running_commit,stage,1 FROM environments WHERE project=?")
            .bind(&id).bind(format!("{id}.example.org")).bind(i).bind(&id).bind(PROJECT).execute(db).await.unwrap();
    }
    if pinned {
        sqlx::query("UPDATE nodes SET alloc_mem=8000000000,assigned_cpu=3000,assigned_mem=805306368 WHERE id='tiny'")
            .execute(db)
            .await
            .unwrap();
        sqlx::query("UPDATE environments SET pinned_tpm=1 WHERE node='tiny' AND subnet_index=1")
            .execute(db)
            .await
            .unwrap();
    }
    sqlx::query("INSERT INTO backup_schedules SELECT project,created_by,subdomain,1,3,CASE WHEN node='tiny' THEN 0 ELSE 1 END,NULL FROM environments")
        .execute(db).await.unwrap();
    schedule_due(&lab.s).await.unwrap();
    let jobs: Vec<String> = sqlx::query_scalar("SELECT project FROM backup_jobs").fetch_all(db).await.unwrap();
    assert_eq!(jobs, [PROJECT]);
    let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM backup_schedules WHERE next_at=0")
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(remaining, 12);
    lab.cleanup().await;
}

// Info: (20270102 - Luphia) FR-OPS-51 非固定的租戶也須保留同機驗證額度。
#[tokio::test]
async fn preflight_respects_neighboring_pinned_slot() {
    let lab = Lab::new("labpin11").await;
    link(&lab, false);
    let db = &lab.s.db;
    sqlx::query(
        "INSERT INTO environments(subdomain,hostname,kind,node,subnet_index,compose,public_service,public_port,
                cpu_millis,memory_bytes,status,created_by,created_at,updated_at,pinned_tpm)
                SELECT 'neighbor','neighbor.invalid','production',node,2,compose,public_service,public_port,750,1073741824,
                status,created_by,1,1,1 FROM environments WHERE project=?",
    )
    .bind(PROJECT)
    .execute(db)
    .await
    .unwrap();
    sqlx::query("UPDATE nodes SET alloc_cpu=2749").execute(db).await.unwrap();
    assert_eq!(agent::ready(&lab.s, &lab.env).await, Err("MEMORY_LIMIT"));
    sqlx::query("UPDATE nodes SET alloc_cpu=2750").execute(db).await.unwrap();
    assert_eq!(agent::ready(&lab.s, &lab.env).await, Ok(()));
    lab.cleanup().await;
}

// Info: (20270102 - Luphia) FR-ENV-06 同時量測 SQL、配額重算、租約回收和舊版控制面搶件。只接合成的 Agent。
#[tokio::test]
async fn capacity_reservation_cannot_be_downgraded_or_reused() {
    let lab = Lab::new("large001").await;
    link(&lab, false);
    let s = &lab.s;
    let db = &s.db;
    let budget = || {
        sqlx::query_as::<_, (i64, i64)>("SELECT assigned_cpu,assigned_mem FROM nodes WHERE id=?")
            .bind(NODE)
            .fetch_one(db)
    };
    let insert = |id: &'static str, gib: i64, measure: bool, checkpoint: bool| {
        sqlx::query(
            "INSERT INTO backup_jobs(id,project,owner,env,node,revision,actor,request_id,created_at,phase,lease_until,measurement,checkpoint_pin,capacity_gib)
             VALUES(?,?,?,'large001',?,?,?,?,?,'queued',?,?,?,?)")
            .bind(id).bind(PROJECT).bind(OWNER).bind(NODE).bind(REV).bind(OWNER).bind(id).bind(now())
            .bind(now()+300).bind(measure).bind(checkpoint.then(||"a".repeat(64))).bind(gib).execute(db)
    };
    let verify = |mib: i64| async move {
        let expected = (1250, (64 + mib) << 20);
        assert_eq!(budget().await.unwrap(), expected);
        crate::service::environments::refresh_assigned(s, NODE).await.unwrap();
        assert_eq!(budget().await.unwrap(), expected);
        let active: (i64, i64) = sqlx::query_as("SELECT assigned_cpu,assigned_mem FROM live_capacity WHERE node=?")
            .bind(NODE)
            .fetch_one(db)
            .await
            .unwrap();
        assert_eq!(active, expected);
        sqlx::query("UPDATE backup_jobs SET lease_until=0 WHERE finished_at IS NULL")
            .execute(db)
            .await
            .unwrap();
        tick(s).await.unwrap();
        assert_eq!(budget().await.unwrap(), (250, 64 << 20));
    };
    crate::service::environments::refresh_assigned(s, NODE).await.unwrap();
    assert_eq!(budget().await.unwrap(), (250, 64 << 20));
    assert!(insert("unbound", 6, false, false).await.is_err());
    assert!(insert("invalid", 7, false, true).await.is_err());
    assert!(insert("oversized", 8, false, true).await.is_err());
    assert_eq!(agent::ready_at(s, &lab.env, BackupCapacity::Eight).await, Err("MEMORY_LIMIT"));
    insert("small", 8, true, false).await.unwrap();
    assert_eq!(agent::ready_at(s, &lab.env, BackupCapacity::Six).await, Err("MEMORY_LIMIT"));
    verify(2560).await;
    sqlx::query("UPDATE nodes SET alloc_mem=?")
        .bind((6976_i64 << 20) - 1)
        .execute(db)
        .await
        .unwrap();
    assert!(insert("tight", 6, false, true).await.is_err());
    sqlx::query("UPDATE nodes SET alloc_mem=?")
        .bind(6976_i64 << 20)
        .execute(db)
        .await
        .unwrap();
    insert("six", 6, false, true).await.unwrap();
    assert!(insert("six", 6, false, true)
        .await
        .unwrap_err()
        .as_database_error()
        .unwrap()
        .is_unique_violation());
    assert_eq!(agent::ready_at(s, &lab.env, BackupCapacity::Six).await, Ok(()));
    for change in [
        "capacity_gib=2",
        "measurement=1",
        "node='other'",
        "phase='capturing',claimed_checkpoint=1",
    ] {
        assert!(sqlx::query(&format!("UPDATE backup_jobs SET {change} WHERE id='six'"))
            .execute(db)
            .await
            .is_err());
    }
    sqlx::query("UPDATE backup_jobs SET phase='capturing',claimed_checkpoint=1,claimed_capacity=1 WHERE id='six'")
        .execute(db)
        .await
        .unwrap();
    verify(6912).await;
    sqlx::query("UPDATE nodes SET alloc_mem=12000000000, specs=json_set(specs,'$.memory_bytes',12000000000)")
        .execute(db)
        .await
        .unwrap();
    assert_eq!(agent::ready_at(s, &lab.env, BackupCapacity::Eight).await, Ok(()));
    insert("eight", 8, false, true).await.unwrap();
    verify(8960).await;
    sqlx::query("UPDATE nodes SET specs=json_set(specs,'$.capabilities',json(?))")
        .bind(
            json!([
                CAP_RECOVERY,
                caloud_core::agent::CAP_MEASURE,
                caloud_core::agent::CAP_BORG_CHECKPOINT
            ])
            .to_string(),
        )
        .execute(db)
        .await
        .unwrap();
    assert!(agent::ready(s, &lab.env).await.is_ok());
    assert_eq!(agent::ready_at(s, &lab.env, BackupCapacity::Six).await, Err("UPGRADE_REQUIRED"));
    lab.cleanup().await;
}

// Info: (20261231 - Luphia) FR-ENV-06 未完成、逾時、失敗重驗和被刪除的版本不能取代已驗證的資料時間。
#[tokio::test]
async fn journal_retention_and_scheduling() {
    let lab = Lab::new("labtest1").await;
    // Info: (20270101 - Luphia) FR-ENV-06 預約會檢查能力與原環境連線，測試也接上合成 Agent。
    link(&lab, false);
    let s = &lab.s;
    let queue = |key: String, origin: Option<String>| {
        let env = &lab.env;
        async move { enqueue(s, OWNER, env, OWNER, &key, origin.as_deref()).await }
    };
    let (a, b) = tokio::join!(queue("same".into(), None), queue("same".into(), None));
    let first = a.unwrap();
    assert_eq!(first, b.unwrap());
    assert!(queue("different".into(), None).await.is_err());
    let db = &s.db;
    let budget = || {
        sqlx::query_as::<_, (i64, i64)>("SELECT assigned_cpu,assigned_mem FROM nodes WHERE id=?")
            .bind(NODE)
            .fetch_one(db)
    };
    assert_eq!(budget().await.unwrap(), (1000, 2684354560));
    crate::service::environments::refresh_assigned(s, NODE).await.unwrap();
    assert_eq!(budget().await.unwrap(), (1250, 2684354560 + 67108864));
    sqlx::query("UPDATE backup_jobs SET lease_until=0").execute(db).await.unwrap();
    tick(s).await.unwrap();
    assert_eq!(budget().await.unwrap(), (250, 67108864));
    sqlx::query("UPDATE nodes SET alloc_cpu=1100").execute(db).await.unwrap();
    assert!(queue("budget".into(), None).await.is_err());
    sqlx::query("UPDATE nodes SET alloc_cpu=4000").execute(db).await.unwrap();
    let state = lab.status().await;
    assert!(state["latest"].is_null());
    assert_eq!(state["checks"][0]["issue"], STALE);
    sqlx::query("UPDATE environments SET switch_id='publishing'")
        .execute(db)
        .await
        .unwrap();
    assert!(queue("busy".into(), None).await.is_err());
    sqlx::query("UPDATE environments SET switch_id=NULL").execute(db).await.unwrap();
    // Info: (20261231 - Luphia) FR-ENV-06 已到期且首次擷取失敗時，不得因排程推進而掩蓋逾期。
    sqlx::query("INSERT INTO backup_schedules VALUES(?,?,?,1,3,?,?)")
        .bind(PROJECT)
        .bind(OWNER)
        .bind(&lab.env.subdomain)
        .bind(now() + 10800)
        .bind(now() - 1)
        .execute(db)
        .await
        .unwrap();
    assert_eq!(lab.status().await["overdue"], true);
    sqlx::query("DELETE FROM backup_schedules WHERE project=?")
        .bind(PROJECT)
        .execute(db)
        .await
        .unwrap();
    let proof = |job: &Job, when: i64| {
        let scope = Scope {
            id: job.origin.clone().unwrap_or_else(|| job.id.clone()),
            project: PROJECT.into(),
            owner: OWNER.into(),
            node: NODE.into(),
            env: lab.env.subdomain.clone(),
            revision: REV.into(),
            storage: "test".into(),
            fingerprint: "lab".into(),
        };
        let (master, recovery) = require_keys(s).unwrap();
        let index = master.seal("backup-receipt", &scope.binding().unwrap(), b"fixture").unwrap();
        let receipt = backup::archive::Receipt {
            checkpoint: None,
            scope,
            index: backup::sha(&index),
            manifest: "a".repeat(64),
            captured: when,
            volumes: 2,
            entries: 7,
            bytes: 512,
            started: job.created_at,
            finished: now(),
        };
        (index, receipt.seal(recovery, &job.id))
    };
    let mut points = Vec::new();
    for index in 1..=9 {
        let id = queue(index.to_string(), None).await.unwrap();
        points.push(id.clone());
        let job: Job = sqlx::query_as(
            "UPDATE backup_jobs SET captured_at=?,volumes=2,entries=7,logical_bytes=512,fingerprint='lab' WHERE id=? RETURNING *",
        )
        .bind(index)
        .bind(&id)
        .fetch_one(db)
        .await
        .unwrap();
        let (sealed, receipt) = proof(&job, index);
        sqlx::query("UPDATE backup_jobs SET sealed_index=? WHERE id=?")
            .bind(&sealed)
            .bind(&id)
            .execute(db)
            .await
            .unwrap();
        finish(db, &job, if index == 9 { Err("SOURCE_CHANGED") } else { receipt })
            .await
            .unwrap();
    }
    let status = lab.status().await;
    assert_eq!(status["latest"]["captured_at"], 8);
    assert_eq!(status["checks"][8]["available"], false);
    let recheck = queue("retry".into(), Some(points[7].clone())).await.unwrap();
    let job: Job = sqlx::query_as("SELECT * FROM backup_jobs WHERE id=?")
        .bind(&recheck)
        .fetch_one(db)
        .await
        .unwrap();
    finish(db, &job, Err("RESTORE_MISMATCH")).await.unwrap();
    assert_eq!(lab.status().await["latest"]["captured_at"], 7);
    let recheck = queue("recovered".into(), Some(points[7].clone())).await.unwrap();
    let job: Job = sqlx::query_as("SELECT * FROM backup_jobs WHERE id=?")
        .bind(&recheck)
        .fetch_one(db)
        .await
        .unwrap();
    let (sealed, receipt) = proof(&job, 8);
    sqlx::query("UPDATE backup_jobs SET sealed_index=? WHERE id=?")
        .bind(&sealed)
        .bind(&points[7])
        .execute(db)
        .await
        .unwrap();
    finish(db, &job, receipt).await.unwrap();
    assert_eq!(lab.status().await["latest"]["captured_at"], 8);
    assert_eq!(lab.status().await["latest"]["origin"], points[7]);
    let keep: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM backup_points WHERE phase='verified' AND disposal='keep'")
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(keep, 7);
    sqlx::query("INSERT INTO backup_schedules VALUES(?,?,?,1,3,0,NULL)")
        .bind(PROJECT)
        .bind(OWNER)
        .bind(&lab.env.subdomain)
        .execute(db)
        .await
        .unwrap();
    assert!(enqueue(s, OWNER, &lab.env, "scheduler", "scheduled-labtest1-previous", None)
        .await
        .is_err());
    let (x, y) = tokio::join!(schedule_due(s), schedule_due(s));
    x.unwrap();
    y.unwrap();
    schedule_due(s).await.unwrap();
    let due: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM backup_jobs WHERE actor='scheduler'")
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(due, 1);
    assert!(crate::service::upgrade::busy(s, &lab.env.node)
        .await
        .unwrap()
        .iter()
        .any(|x| x.starts_with("備份查核 ")));
    assert!(lab.status().await["next_at"].as_i64().unwrap() > now() + 10790);
    let log: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE action='backup_finish'")
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(log, 12);
    lab.cleanup().await;
}

// Info: (20261231 - Luphia) FR-ENV-06 控制面、工作登記和 Yamux 通道一致。日常測試替代 Docker，整合演練則啟動封閉的真實工作容器。
fn link(lab: &Lab, docker: bool) {
    link_with_pause(lab, docker, None);
}

// Info: (20270101 - Luphia) FR-ENV-06 回報前可暫停合成量測，測試中途撤權而不依賴計時。
fn link_with_pause(lab: &Lab, docker: bool, pause: Option<Arc<tokio::sync::Barrier>>) {
    use caloud_core::agent::TransferSpec;
    use std::collections::HashMap;
    let (c, a) = tokio::io::duplex(65536);
    let mut client = Session::new_client(c, MuxConfig::default());
    let s = &lab.s;
    s.tunnels.register(NODE, client.control());
    tokio::spawn(async move { while let Some(Ok(_)) = client.next().await {} });
    let mut agent = Session::new_server(a, MuxConfig::default());
    let (opened, mut accepted) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(Ok(mut io)) = agent.next().await {
            let opened = opened.clone();
            tokio::spawn(async move {
                if let Ok(line) = read_line(&mut io).await {
                    let id = line.strip_prefix("XFER ").unwrap().to_owned();
                    let _ = opened.send((id, io));
                }
            });
        }
    });
    let transfers = Transfers::new(TransferConfig {
        docker_bin: if docker { "docker" } else { "false" }.into(),
        iptables_bin: "false".into(),
        helper_image: "unused".into(),
        state_dir: s.cfg.data_dir.clone(),
        lan_addr: None,
    });
    let mut control = s.agents.test_link(NODE);
    let hub = s.agents.clone();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let sub = lab.env.subdomain.clone();
    tokio::spawn(async move {
        let mut pending = HashMap::<String, TransferSpec>::new();
        loop {
            tokio::select! {
                msg=control.recv()=>match msg {
                    Some(ServerMsg::Transfer{spec})=>{
                        assert_eq!(spec.env_id,sub);
                        assert!(matches!(spec.item,TransferItem::Backup{..}|TransferItem::VerifyBackup{..}|TransferItem::MeasureBackup{..}));
                        if docker {
                            transfers.register(*spec,tx.clone());
                        } else {
                            pending.insert(spec.id.clone(),*spec);
                        }
                    }
                    Some(ServerMsg::CancelTransfer{id})=>{transfers.cancel(&id);pending.remove(&id);}
                    _=>break,
                },
                response=rx.recv()=>if let Some(msg)=response {
                    if let AgentMsg::TransferDone{id,..}=&msg {hub.deliver(&id.clone(),NODE,msg);}
                },
                stream=accepted.recv()=>if let Some((id,mut io))=stream {
                    let t=transfers.clone();
                    if docker {
                        tokio::spawn(async move{t.serve_stream(&id,io).await.unwrap();});
                    } else if let Some(spec)=pending.remove(&id){
                        let tx=tx.clone();
                        let pause=pause.clone();
                        tokio::spawn(async move{
                            write_line(&mut io,"OK").await.unwrap();
                            let mut payload=Vec::new();
                            if matches!(spec.item,TransferItem::MeasureBackup{..}) {
                                if let Some(barrier) = pause {
                                    barrier.wait().await;
                                    barrier.wait().await;
                                }
                                let summary=json!({"volumes":2,"entries":4,"logical_bytes":5242880,"stream_upper":5243904,"stable":true});
                                payload.extend_from_slice(summary.to_string().as_bytes());
                                WriteOnly(&mut io).write_all(&payload).await.unwrap();
                            } else if matches!(spec.item,TransferItem::Backup{..}) {
                                let head=json!(["caloud-backup-v1",now(),2,4,5*1024*1024,"a".repeat(64),"b".repeat(64)]);
                                payload.extend_from_slice(format!("{head}\nsite/private-test-value").as_bytes());
                                payload.resize(5*1024*1024,b'x');
                                WriteOnly(&mut io).write_all(&payload).await.unwrap();
                            } else {
                                // Info: (20270101 - Luphia) FR-ENV-06 模擬接收端遇到缺段時，控制面必須中斷流量，禁止產生成功回執。
                                if let Err(error)=io.read_to_end(&mut payload).await{
                                    assert!(matches!(error.kind(),std::io::ErrorKind::ConnectionReset|std::io::ErrorKind::UnexpectedEof));
                                    return;
                                }
                            }
                            let _=io.shutdown().await;
                            let _=tx.send(AgentMsg::TransferDone{id,bytes:payload.len() as u64,sha256:sha(payload),error:None});
                        });
                    } else {
                        let _=write_line(&mut io,"ERR unknown transfer").await;
                    }
                } else {break}
            }
        }
    });
}

// Info: (20261231 - Luphia) FR-ENV-06 版本化 S3 替身僅接受條件寫入與指定版本讀取、刪除，並核對三種操作的身分。
type Objects = Arc<std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>>;
async fn storage(
    axum::extract::State(objects): axum::extract::State<Objects>,
    method: axum::http::Method,
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> axum::response::Response {
    use axum::{
        http::{Method, StatusCode},
        response::IntoResponse,
    };
    let id = uri.path();
    let mut objects = objects.lock().unwrap();
    assert!(id.starts_with("/caloud-backups/caloud/v1/"));
    assert_eq!(headers["x-amz-content-sha256"], sha(&body));
    let who = match method {
        Method::PUT => 1,
        Method::GET => 2,
        Method::DELETE => 3,
        _ => panic!(),
    };
    let authorization = headers["authorization"].to_str().unwrap();
    if let Some(token) = headers.get("x-amz-security-token") {
        let serial = token.to_str().unwrap().strip_prefix(&format!("session+{who}/")).unwrap();
        assert!(authorization.contains(&format!("Credential=ASIATEST{who}{serial}/")));
        assert!(authorization.contains("x-amz-date;x-amz-security-token, Signature="));
    } else {
        assert!(authorization.contains(&format!("Credential=key{who}/")));
    }
    let v = [("x-amz-version-id", "v1+/=")];
    if method == Method::PUT {
        assert_eq!(headers["if-none-match"], "*");
        assert!(uri.query().is_none());
        if objects.contains_key(id) {
            return StatusCode::PRECONDITION_FAILED.into_response();
        }
        objects.insert(id.into(), body.to_vec());
        return (v, "").into_response();
    }
    assert_eq!(uri.query(), Some("versionId=v1%2B%2F%3D"));
    if method == Method::DELETE {
        if objects.contains_key(&format!("lock:{id}")) {
            return StatusCode::FORBIDDEN.into_response();
        }
        objects.remove(id);
        return (StatusCode::NO_CONTENT, v).into_response();
    }
    match objects.get(id) {
        Some(data) => (v, data.clone()).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn configured(lab: &Lab) {
    let s = &lab.s;
    let configured = backup::configure(s, &lab.me, store::tests::dest()).await.unwrap();
    assert_eq!(configured["ready"], true);
    assert!(!configured.to_string().contains("secret00"));
    let saved: String = sqlx::query_scalar("SELECT sealed FROM backup_destination")
        .fetch_one(&s.db)
        .await
        .unwrap();
    assert!(!saved.contains("key1") && !saved.contains("secret001"));
    let state = backup::schedule(
        s,
        &lab.me,
        PROJECT,
        Schedule {
            enabled: true,
            interval_hours: 24,
        },
    )
    .await
    .unwrap();
    assert_eq!(state["volume_count"], 2, "{state}");
    assert!(state["enabled"].as_bool().unwrap());
}

#[tokio::test]
async fn backup_with_versioned_store_and_missing_part() {
    use axum::{extract::DefaultBodyLimit, Router};
    let objects = Objects::default();
    let app = Router::new()
        .fallback(storage)
        .layer(DefaultBodyLimit::max(8 << 20))
        .with_state(objects.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    store::LOCAL_STORE
        .scope(port, async {
            let mut lab = Lab::new("labtest2").await;
            link(&lab, false);
            configured(&lab).await;
            let first = lab.run(None).await;
            assert_eq!(first["phase"], "verified", "{first}");
            assert_eq!(first["bytes_done"], 5 * 1024 * 1024);
            assert_eq!(first["receipt"].as_str().unwrap().len(), 64);
            let point = first["id"].as_str().unwrap();
            // Info: (20261231 - Luphia) FR-ENV-06 移除具名卷之後，歷史副本仍可重驗，但不代表新版有備份。
            let current = lab.status().await;
            assert_eq!(current["latest"]["same_deployment"], true);
            let yaml: String = sqlx::query_scalar("SELECT compose FROM environments WHERE subdomain='labtest2'")
                .fetch_one(&lab.s.db)
                .await
                .unwrap();
            sqlx::query("UPDATE environments SET compose='services: {app: {image: demo}}' WHERE subdomain='labtest2'")
                .execute(&lab.s.db)
                .await
                .unwrap();
            let history = lab.status().await;
            assert_eq!(history["ready"], false);
            assert_eq!(history["latest"]["can_verify"], true);
            assert_eq!(history["latest"]["same_deployment"], false);
            let check = lab.run(Some(point)).await;
            sqlx::query("UPDATE environments SET compose=? WHERE subdomain='labtest2'")
                .bind(yaml)
                .execute(&lab.s.db)
                .await
                .unwrap();
            assert_eq!(check["phase"], "verified", "{check}");
            assert_eq!(first["captured_at"], check["captured_at"]);
            assert_ne!(first["receipt"], check["receipt"]);
            let path = format!("/caloud-backups/caloud/v1/{point}/00000001");
            let bytes = {
                let mut objs = objects.lock().unwrap();
                assert_eq!(objs.len(), 3);
                for body in objs.values() {
                    let text = std::str::from_utf8(body).unwrap();
                    for field in ["site/private-test-value", "site", "control", "test-node", "labtest2", "secret001"] {
                        if field == "site" || field == "control" {
                            assert!(!text.contains(&format!("\"{field}\"")))
                        } else {
                            assert!(!text.contains(field))
                        }
                    }
                }
                objs.remove(&path).unwrap()
            };
            let failure = lab.run(Some(point)).await;
            assert_eq!(failure["issue"], "OBJECT_MISMATCH");
            assert_eq!(lab.status().await["latest"], Value::Null);
            objects.lock().unwrap().insert(path, bytes);
            let retry = lab.run(Some(point)).await;
            assert_eq!(retry["phase"], "verified");
            assert_eq!(lab.status().await["latest"]["captured_at"], first["captured_at"]);
            let job = retry["id"].as_str().unwrap();
            for (bad, good) in [
                ("captured_at=captured_at+1", "captured_at=captured_at-1"),
                ("volumes=volumes+1", "volumes=volumes-1"),
                ("finished_at=finished_at+1", "finished_at=finished_at-1"),
                ("receipt='bad'||receipt", "receipt=substr(receipt,4)"),
            ] {
                sqlx::query(&format!("UPDATE backup_jobs SET {bad} WHERE id=?"))
                    .bind(job)
                    .execute(&lab.s.db)
                    .await
                    .unwrap();
                let status = lab.status().await;
                assert!(status["latest"].is_null(), "{bad}");
                assert_eq!(status["points"][0]["issue"], "RECEIPT_MISMATCH");
                sqlx::query(&format!("UPDATE backup_jobs SET {good} WHERE id=?"))
                    .bind(job)
                    .execute(&lab.s.db)
                    .await
                    .unwrap();
                assert_eq!(lab.status().await["latest"]["id"], job);
            }
            let correct = lab.s.backup_key.replace(Arc::new(MasterKey::from_bytes(&[3; 32]).unwrap()));
            assert_eq!(lab.status().await["issue"], KEY);
            assert_eq!(lab.status().await["latest"], Value::Null);
            assert!(backup::configure(&lab.s, &lab.me, store::tests::dest()).await.is_err());
            lab.s.backup_key = correct;
            let other = lab.run(None).await;
            assert_eq!(other["phase"], "verified");
            let locked = format!("lock:/caloud-backups/caloud/v1/{point}/00000002");
            objects.lock().unwrap().insert(locked.clone(), Vec::new());
            sqlx::query("UPDATE backup_jobs SET disposal='due' WHERE id=? OR id=?")
                .bind(other["id"].as_str().unwrap())
                .bind(point)
                .execute(&lab.s.db)
                .await
                .unwrap();
            assert_eq!(retire(&lab.s).await, Err("STORE_UNAVAILABLE"));
            assert_eq!(objects.lock().unwrap().len(), 4);
            objects.lock().unwrap().remove(&locked);
            assert!(enqueue(&lab.s, OWNER, &lab.env, OWNER, "retired", Some(point)).await.is_err());
            retire(&lab.s).await.unwrap();
            assert_eq!(objects.lock().unwrap().len(), 3);
            sqlx::query("UPDATE backup_jobs SET cleanup_after=0")
                .execute(&lab.s.db)
                .await
                .unwrap();
            retire(&lab.s).await.unwrap();
            assert!(objects.lock().unwrap().is_empty());
            lab.cleanup().await;
        })
        .await;
}

// Info: (20261231 - Luphia) FR-ENV-06 保持串流開啟，單靠控制面取消訊號中止容器。查核清理時只看本次標籤。
async fn cancellation_lab(lab: &Lab) {
    let transfer = agent::Transfer::new(
        &lab.s,
        NODE,
        &lab.env.subdomain,
        TransferItem::VerifyBackup {
            borg: None,
            volumes: vec!["site".into()],
        },
    )
    .unwrap();
    let tag = format!("label=io.caloud.backup={}", transfer.helper_tag());
    let stream = transfer.stream().await.unwrap();
    let wait = |present: bool| {
        let tag = tag.clone();
        async move {
            timeout(Duration::from_secs(20), async {
                loop {
                    let output = tokio::process::Command::new("docker")
                        .args(["ps", if present { "-q" } else { "-aq" }, "--filter", &tag])
                        .kill_on_drop(true)
                        .output()
                        .await
                        .unwrap();
                    assert!(output.status.success());
                    if output.stdout.is_empty() != present {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(120)).await;
                }
            })
            .await
            .unwrap();
        }
    };
    wait(true).await;
    drop(transfer);
    wait(false).await;
    drop(stream);
    println!("cancelled_helper_removed=true");
}

// Info: (20270101 - Luphia) FR-ENV-06 相同的真實卷演練可接本機 STS 與版本化 S3。只接受測試程序提供的回環端點。
async fn verify_site(lab: &mut Lab, layout: &str, pin: String, stats: &Value, target: store::Destination) {
    lab.s.backup_access = backup::Access::Once {
        source: pin,
        destination: target.identifier(),
    };
    backup::configure(&lab.s, &lab.me, target).await.unwrap();
    if layout == "live" {
        let pins = lab.s.backup_borg.take();
        let disabled = lab.status().await;
        assert_eq!(disabled["ready"], false);
        assert_eq!(disabled["issue"], "BORG_POLICY");
        assert_eq!(disabled["can_measure"], true);
        assert!(enqueue(&lab.s, OWNER, &lab.env, OWNER, "no-pins", None).await.is_err());
        lab.s.backup_borg = pins;
        let ready = lab.status().await;
        assert_eq!(ready["ready"], true);
        let cap = lab.s.backup_borg.as_ref().unwrap().capacity_gib;
        assert_eq!(ready["capacity_gib"], u8::from(cap));
        if stats["logical_bytes"].as_u64().unwrap() > 2 << 30 {
            assert_eq!(stats["required_gib"], 6);
            assert_eq!(ready["capacity_options"][1]["memory_bytes"], 6912u64 << 20);
            assert_eq!(ready["capacity_options"][2]["issue"], "MEMORY_LIMIT");
            assert!(stats["estimate"]["objects"].as_u64().unwrap() > 512);
        }
    }
    let first = lab.run(None).await;
    assert!(enqueue(&lab.s, OWNER, &lab.env, OWNER, "next", None).await.is_err());
    if layout == "writing" {
        assert_eq!(first["phase"], "failed", "{first}");
        assert_eq!(first["bytes_done"], 0, "{first}");
        assert!(lab.status().await["latest"].is_null());
        println!("changing_files_rejected=true published_bytes=0");
    } else {
        if layout != "live" {
            assert_eq!(stats["stable"], true);
        }
        assert_eq!(first["phase"], "verified", "{first}");
        assert_eq!(first["volumes"], 16);
        if layout == "live" {
            let cp = &first["checkpoint"];
            assert!(cp["height"].as_u64().unwrap() >= lab.s.backup_borg.as_ref().unwrap().height);
            assert_eq!(cp["hash"].as_str().unwrap().len(), 66);
            assert!(cp["audit_count"].as_u64().unwrap() > 0);
            println!("active_checkpoint={} hash={} audit={}", cp["height"], cp["hash"], cp["audit_count"]);
            println!(
                "captured_bytes={} transferred_bytes={} capacity_gib={}",
                first["logical_bytes"],
                first["bytes_done"],
                u8::from(lab.s.backup_borg.as_ref().unwrap().capacity_gib)
            );
        } else {
            assert!(first["checkpoint"].is_null());
            assert_eq!(first["logical_bytes"], stats["logical_bytes"]);
            assert!(first["bytes_done"].as_u64().unwrap() <= stats["stream_upper"].as_u64().unwrap());
        }
        let origin = first["id"].as_str().unwrap();
        if layout == "live" {
            // Info: (20270101 - Luphia) FR-ENV-06 讀取器變更不得扣掉唯一的指定版本重驗額度。
            let db = &lab.s.db;
            let pin: String = sqlx::query_scalar("SELECT checkpoint_pin FROM backup_jobs WHERE id=?")
                .bind(origin)
                .fetch_one(db)
                .await
                .unwrap();
            assert_eq!(pin.len(), 64);
            assert!(sqlx::query("UPDATE backup_jobs SET checkpoint_pin=NULL WHERE id=?")
                .bind(origin)
                .execute(db)
                .await
                .is_err());
            let caps: String = sqlx::query_scalar("SELECT specs FROM nodes WHERE id=?")
                .bind(NODE)
                .fetch_one(db)
                .await
                .unwrap();
            sqlx::query("UPDATE nodes SET specs=json_set(specs,'$.capabilities',json(?)) WHERE id=?")
                .bind(json!([CAP_RECOVERY, caloud_core::agent::CAP_MEASURE]).to_string())
                .bind(NODE)
                .execute(db)
                .await
                .unwrap();
            assert_eq!(lab.status().await["latest"]["can_verify"], false);
            assert!(enqueue(&lab.s, OWNER, &lab.env, OWNER, "no-reader", Some(origin)).await.is_err());
            sqlx::query("UPDATE nodes SET specs=? WHERE id=?")
                .bind(caps)
                .bind(NODE)
                .execute(db)
                .await
                .unwrap();
            // Info: (20270101 - Luphia) FR-ENV-06 原資料需靠原索引驗證，不能依賴現在的控制面設定。
            lab.s.backup_borg = None;
            println!("missing_pins_blocked=true missing_reader_blocked=true checkpoint_bound=true");
        }
        lab.restore_index(true).await;
        let second = lab.run(Some(origin)).await;
        assert_eq!(second["phase"], "verified", "{second}");
        assert_eq!(second["captured_at"], first["captured_at"]);
        assert_eq!(second["checkpoint"], first["checkpoint"]);
        assert_ne!(second["receipt"], first["receipt"]);
        assert!(enqueue(&lab.s, OWNER, &lab.env, OWNER, "third", Some(origin)).await.is_err());
        println!("scope=once captures=1 readbacks=2 reuse_blocked=true volumes=16");
    }
}

// Info: (20261231 - Luphia) FR-ENV-06 只接受 scripts/test-backup-lab.py 剛建立的本機合成卷與臨時 S3 埠。
#[tokio::test]
#[ignore = "scripts/test-backup-lab.py 提供拋棄式 Docker 卷與本機 Moto S3"]
async fn isolated_docker_s3_roundtrip() {
    let port: u16 = std::env::var("CALOUD_LAB_PORT").unwrap().parse().unwrap();
    let sub = std::env::var("CALOUD_LAB_SUB").unwrap();
    assert!(sub.starts_with("m804") && sub.len() == 24 && sub[4..].bytes().all(|b| b.is_ascii_hexdigit()));
    store::LOCAL_STORE
        .scope(port, async {
            let mut lab = Lab::new(&sub).await;
            // Info: (20270101 - Luphia) FR-ENV-06 只在這個拋棄式專案測試五服務共用卷，不讓正式流程依賴特定網站。
            let site = std::env::var("CALOUD_LAB_LAYOUT").ok();
            if let Some(layout) = site.as_deref() {
                assert!(matches!(layout, "writing" | "frozen" | "live"));
                if layout == "live" {
                    lab.s.backup_borg = Some(std::sync::Arc::new(backup::borg_policy().unwrap().unwrap()));
                    assert_eq!(lab.s.backup_borg.as_ref().unwrap().project, PROJECT);
                }
                let services: Vec<serde_json::Value> = serde_json::from_str(&std::env::var("CALOUD_LAB_INSTANCES").unwrap()).unwrap();
                assert_eq!(services.len(), 5);
                assert!(services.iter().all(|v| v["image"] == IMAGE));
                sqlx::query("UPDATE environments SET services=?, compose=? WHERE subdomain=?")
                    .bind(serde_json::to_string(&services).unwrap())
                    .bind(std::env::var("CALOUD_LAB_COMPOSE").unwrap())
                    .bind(&sub)
                    .execute(&lab.s.db)
                    .await
                    .unwrap();
                lab.env = deploy::production(&lab.s, PROJECT).await.unwrap().unwrap();
            }
            link(&lab, true);
            let pin = lab.status().await["source_pin"].as_str().unwrap().to_owned();
            // Info: (20270101 - Luphia) FR-ENV-06 五服務演練從管理頁授權開始，量測全程不提供復原鑰。
            let recovery = lab.s.backup_key.take();
            let item = if site.is_some() {
                lab.s.backup_access = backup::Access::Unconfigured;
                lab.me.1 = "web".into();
                let request = admin_preflight_tests::request(&pin);
                admin_preflight_tests::deployed(&lab, &request.deployment_id.to_string()).await;
                assert_eq!(lab.status().await["admin_preflight"]["ready"], true);
                backup::admin_preflight(&lab.s, &lab.me, PROJECT, request).await
            } else {
                lab.s.backup_access = backup::Access::Inspect(pin.clone());
                backup::preflight(
                    &lab.s,
                    &lab.me,
                    PROJECT,
                    Request {
                        request_id: uuid::Uuid::new_v4().to_string(),
                        revision: Some(REV.into()),
                    },
                )
                .await
            }
            .unwrap();
            work(&lab.s, item["id"].as_str().unwrap()).await.unwrap();
            let view = lab.status().await;
            lab.s.backup_key = recovery;
            let stats = &view["checks"][0];
            assert_eq!(stats["phase"], "measured", "{stats}");
            assert_eq!(stats["bytes_done"], 0);
            assert!(stats["receipt"].is_null() && view["latest"].is_null());
            println!(
                "preflight_volumes={} logical_bytes={} stream_upper={} stable={} store_unconfigured=true",
                stats["volumes"], stats["logical_bytes"], stats["stream_upper"], stats["stable"]
            );
            if let Some(layout) = site {
                assert_eq!(stats["volumes"], 16);
                assert!(stats["logical_bytes"].as_u64().unwrap() >= 512 << 20);
                #[cfg(unix)]
                temporary_roles::exercise_site(&mut lab, &layout, pin, stats).await;
                #[cfg(not(unix))]
                verify_site(&mut lab, &layout, pin, stats, store::tests::dest()).await;
                lab.cleanup().await;
                return;
            }
            lab.s.backup_access = backup::Access::Platform;
            configured(&lab).await;
            cancellation_lab(&lab).await;
            // Info: (20261231 - Luphia) FR-ENV-06 服務名、映像、卷都相符但槽位 IP 不同時，不接受擷取。
            let saved: String =
                sqlx::query_scalar("UPDATE environments SET services=json_set(services,'$[0].ip','10.199.1.117') RETURNING services")
                    .fetch_one(&lab.s.db)
                    .await
                    .unwrap();
            let wrong = lab.run(None).await;
            assert_eq!(wrong["phase"], "failed", "{wrong}");
            assert_eq!(wrong["bytes_done"], 0);
            sqlx::query("UPDATE environments SET services=? WHERE services=?")
                .bind(serde_json::to_string(&lab.env.services).unwrap())
                .bind(saved)
                .execute(&lab.s.db)
                .await
                .unwrap();
            // Info: (20261231 - Luphia) FR-ENV-06 以同一套到期選取、工作者及查詢路徑驗證，測試時推進排程而不改系統時鐘。
            sqlx::query("UPDATE backup_schedules SET next_at=?")
                .bind(now() - 10)
                .execute(&lab.s.db)
                .await
                .unwrap();
            schedule_due(&lab.s).await.unwrap();
            let scheduled: String = sqlx::query_scalar("SELECT id FROM backup_jobs WHERE actor='scheduler' AND phase='queued'")
                .fetch_one(&lab.s.db)
                .await
                .unwrap();
            timeout(Duration::from_secs(100), work(&lab.s, &scheduled)).await.unwrap().unwrap();
            let view = lab.status().await;
            let first = &view["latest"];
            assert_eq!(first["phase"], "verified", "{view}");
            assert_eq!(first["id"], scheduled);
            assert_eq!(first["same_deployment"], true);
            assert_eq!(view["overdue"], false);
            assert!(view["next_at"].as_i64().unwrap() > now() + 23 * 3600);
            assert_eq!(first["volumes"], 2);
            assert!(first["bytes_done"].as_i64().unwrap() > 4 * 1024 * 1024);
            let again = lab.run(first["id"].as_str()).await;
            assert_eq!(again["phase"], "verified", "{again}");
            assert_eq!(again["captured_at"], first["captured_at"]);
            assert_ne!(first["receipt"], again["receipt"]);
            println!(
                "volume_files_verified={} logical_bytes={} successful_transfers=3 scheduled=true wrong_slot_rejected=true",
                first["entries"], first["logical_bytes"]
            );
            lab.cleanup().await;
        })
        .await;
}

// Info: (20270101 - Luphia) FR-ENV-06 不給金鑰或目的地，整個預檢仍可完成，且不能誤當復原點。
#[tokio::test]
async fn capacity_only_is_not_a_restore_point() {
    let mut lab = Lab::new("meter001").await;
    link(&lab, false);
    lab.s.backup_key = None;
    lab.s.master_key = None;
    lab.s.backup_access = backup::Access::Off;
    let off = lab.status().await;
    assert_eq!(off["can_measure"], false);
    let pin = off["source_pin"].as_str().unwrap().to_string();
    let key = uuid::Uuid::new_v4().to_string();
    let req = || Request {
        request_id: key.clone(),
        revision: Some(REV.into()),
    };
    assert!(backup::preflight(&lab.s, &lab.me, PROJECT, req()).await.is_err());
    lab.s.backup_access = backup::Access::Inspect(pin.clone());
    let src = agent::source(&lab.s, &lab.env).await.unwrap();
    assert_ne!(access::pin("another-owner", &lab.env, &src), pin);
    let ready = lab.status().await;
    assert_eq!(ready["can_measure"], true, "{ready}");
    assert_eq!(ready["can_schedule"], false);
    assert_eq!(ready["ready"], false);
    assert!(backup::start(&lab.s, &lab.me, PROJECT, None, req()).await.is_err());
    assert!(backup::configure(&lab.s, &lab.me, store::tests::dest()).await.is_err());
    let record = backup::preflight(&lab.s, &lab.me, PROJECT, req()).await.unwrap();
    let id = record["id"].as_str().unwrap();
    assert_eq!(record["measurement"], true);
    assert_eq!(id, backup::preflight(&lab.s, &lab.me, PROJECT, req()).await.unwrap()["id"]);
    assert!(backup::start(&lab.s, &lab.me, PROJECT, None, req()).await.is_err());
    assert!(sqlx::query("UPDATE backup_jobs SET phase='capturing' WHERE id=?")
        .bind(id)
        .execute(&lab.s.db)
        .await
        .is_err());
    work(&lab.s, id).await.unwrap();
    let state = lab.status().await;
    let report = &state["checks"][0];
    assert_eq!(report["phase"], "measured", "{state}");
    assert_eq!(report["volumes"], 2);
    assert_eq!(report["stable"], true);
    assert_eq!(report["stream_upper"], 5243904);
    assert_eq!(report["same_deployment"], true);
    assert!(report.get("fingerprint").is_none());
    assert_eq!(report["available"], false);
    assert!(report["captured_at"].is_null() && report["receipt"].is_null());
    assert!(state["latest"].is_null() && state["points"] == json!([]));
    assert!(!report.to_string().contains("site/private"));
    let db = &lab.s.db;
    let counts: (i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT assigned_cpu,assigned_mem,(SELECT COUNT(*) FROM backup_objects),(SELECT COUNT(*) FROM backup_points),
         (SELECT COUNT(*) FROM audit_log WHERE action='backup_preflight_finish' AND json_extract(detail,'$.phase')='measured') FROM nodes",
    )
    .fetch_one(db)
    .await
    .unwrap();
    assert_eq!(counts, (0, 0, 0, 0, 1));
    let request = Request {
        request_id: uuid::Uuid::new_v4().to_string(),
        revision: Some(REV.into()),
    };
    let pending = backup::preflight(&lab.s, &lab.me, PROJECT, request).await.unwrap();
    sqlx::query("UPDATE environments SET deployed_at=deployed_at+1")
        .execute(db)
        .await
        .unwrap();
    let changed = lab.status().await;
    assert_eq!(changed["can_measure"], false);
    assert_eq!(changed["checks"][1]["same_deployment"], false);
    work(&lab.s, pending["id"].as_str().unwrap()).await.unwrap();
    let failed = lab.status().await;
    assert_eq!(failed["checks"][0]["issue"], access::DENIED);
    sqlx::query("UPDATE environments SET deployed_at=1").execute(db).await.unwrap();
    sqlx::query("UPDATE nodes SET specs=json_remove(specs,'$.capabilities[1]')")
        .execute(db)
        .await
        .unwrap();
    let state = lab.status().await;
    assert_eq!(state["can_measure"], false);
    assert_eq!(state["measure_message"], backup::reason("UPGRADE_REQUIRED"));
    lab.cleanup().await;
}

// Info: (20270101 - Luphia) FR-ENV-06 即便同一擁有者、網址、節點、版本及掛載，專案 ID 不同也不能沿用授權。
#[tokio::test]
async fn admission_is_bound_to_the_project_even_for_the_same_owner() {
    let mut lab = Lab::new("meter003").await;
    link(&lab, false);
    let source = lab.status().await["source_pin"].as_str().unwrap().to_owned();
    lab.s.backup_access = backup::Access::Inspect(source.clone());
    let mut member = CurrentUser(lab.me.0.clone(), "session".into());
    member.0.role = "member".into();
    let view = backup::status(&lab.s, &member, PROJECT).await.unwrap();
    assert_eq!(view["can_measure"], true);
    assert!(view["source_pin"].is_null());
    let other = "other-project";
    sqlx::query("INSERT INTO projects(id,owner,name,repo_url,status,created_at,updated_at) VALUES(?,?,'other','https://example.invalid/other','confirmed',1,1)")
        .bind(other).bind(OWNER).execute(&lab.s.db).await.unwrap();
    sqlx::query("UPDATE environments SET project=? WHERE project=?")
        .bind(other)
        .bind(PROJECT)
        .execute(&lab.s.db)
        .await
        .unwrap();
    let env = deploy::production(&lab.s, other).await.unwrap().unwrap();
    let view = backup::status(&lab.s, &lab.me, other).await.unwrap();
    assert_ne!(view["source_pin"].as_str().unwrap(), source);
    assert_eq!(view["can_measure"], false);
    let request = || Request {
        request_id: uuid::Uuid::new_v4().to_string(),
        revision: Some(REV.into()),
    };
    assert!(backup::preflight(&lab.s, &member, other, request()).await.is_err());
    lab.s.backup_access = backup::Access::Once {
        source,
        destination: store::tests::dest().identifier(),
    };
    assert_eq!(access::authorize(&lab.s, OWNER, &env, false).await, Err(access::DENIED));
    assert!(enqueue(&lab.s, OWNER, &env, OWNER, "other", None).await.is_err());
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM backup_jobs")
        .fetch_one(&lab.s.db)
        .await
        .unwrap();
    assert_eq!(count, 0);
    lab.cleanup().await;
}

// Info: (20270101 - Luphia) FR-ENV-06 互斥與額度由交易守門。舊版排程、跨來源、跨儲存桶和過期作業均不得擴權。
#[tokio::test]
async fn pinned_first_capture_and_single_readback() {
    use axum::{extract::DefaultBodyLimit, Router};
    let objects = Objects::default();
    let app = Router::new()
        .fallback(storage)
        .layer(DefaultBodyLimit::max(8 << 20))
        .with_state(objects.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    store::LOCAL_STORE
        .scope(port, async {
            let mut lab = Lab::new("meter002").await;
            link(&lab, false);
            let db = &lab.s.db;
            let source = lab.status().await["source_pin"].as_str().unwrap().to_owned();
            let destination = store::tests::dest().identifier();
            let once = backup::Access::Once {
                source: source.clone(),
                destination: destination.clone(),
            };
            lab.s.backup_access = backup::Access::Once {
                source: source.clone(),
                destination: "0".repeat(64),
            };
            assert!(backup::configure(&lab.s, &lab.me, store::tests::dest()).await.is_err());
            lab.s.backup_access = once.clone();
            let saved = backup::configure(&lab.s, &lab.me, store::tests::dest()).await.unwrap();
            assert_eq!(saved["can_rotate"], false);
            assert!(backup::configure(&lab.s, &lab.me, store::tests::dest()).await.is_err());
            assert!(backup::schedule(
                &lab.s,
                &lab.me,
                PROJECT,
                Schedule {
                    enabled: true,
                    interval_hours: 1
                }
            )
            .await
            .is_err());
            sqlx::query("INSERT INTO backup_schedules VALUES(?,?,?,1,3,0,NULL)")
                .bind(PROJECT)
                .bind(OWNER)
                .bind(&lab.env.subdomain)
                .execute(db)
                .await
                .unwrap();
            schedule_due(&lab.s).await.unwrap();
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM backup_jobs")
                    .fetch_one(db)
                    .await
                    .unwrap(),
                0
            );
            assert_eq!(lab.status().await["schedule_paused"], true);
            sqlx::query("UPDATE environments SET compose=compose||char(10)")
                .execute(db)
                .await
                .unwrap();
            assert_eq!(lab.status().await["ready"], false);
            assert!(enqueue(&lab.s, OWNER, &lab.env, OWNER, "different", None).await.is_err());
            sqlx::query("UPDATE environments SET compose=substr(compose,1,length(compose)-1)")
                .execute(db)
                .await
                .unwrap();
            assert_eq!(lab.status().await["ready"], true);
            let (a, b) = tokio::join!(
                enqueue(&lab.s, OWNER, &lab.env, OWNER, "racer1", None),
                enqueue(&lab.s, OWNER, &lab.env, OWNER, "racer2", None)
            );
            assert_ne!(a.is_ok(), b.is_ok());
            let id = a.or(b).unwrap();
            work(&lab.s, &id).await.unwrap();
            let state = lab.status().await;
            assert_eq!(state["latest"]["phase"], "verified", "{state}");
            assert_eq!(state["latest"]["can_verify"], true);
            assert_eq!(state["issue"], access::USED);
            assert!(enqueue(&lab.s, OWNER, &lab.env, OWNER, "later", None).await.is_err());
            lab.restore_index(false).await;
            let db = &lab.s.db;
            let second = lab.run(Some(&id)).await;
            assert_eq!(second["phase"], "verified", "{second}");
            assert_ne!(second["receipt"], state["latest"]["receipt"]);
            assert_eq!(lab.status().await["latest"]["can_verify"], false);
            assert!(enqueue(&lab.s, OWNER, &lab.env, OWNER, "third", Some(&id)).await.is_err());
            assert_eq!(objects.lock().unwrap().len(), 3);
            sqlx::query("UPDATE backup_jobs SET disposal='due' WHERE id=?")
                .bind(&id)
                .execute(db)
                .await
                .unwrap();
            retire(&lab.s).await.unwrap();
            assert_eq!(objects.lock().unwrap().len(), 3);
            lab.s.backup_access = backup::Access::Platform;
            retire(&lab.s).await.unwrap();
            assert_eq!(objects.lock().unwrap().len(), 3);
            let old = lab.start(None).await;
            lab.s.backup_access = once;
            work(&lab.s, &old).await.unwrap();
            let old = backup::details(&lab.s, &lab.me, PROJECT, &old).await.unwrap();
            assert_eq!(old["issue"], access::DENIED);
            assert_eq!(objects.lock().unwrap().len(), 3);
            lab.cleanup().await;
        })
        .await;
}

// Info: (20270101 - Luphia) FR-ENV-06 估算須符合實際密文格式，跨塊與索引均計入。
#[test]
fn first_backup_estimate_matches_sealed_blocks() {
    let key = MasterKey::from_bytes(&[3; 32]).unwrap();
    let block = 4 * 1024 * 1024;
    let data = vec![0u8; block + 1];
    for n in [1, 2, 3, 4, block - 1, block, block + 1] {
        let parts = data[..n].chunks(block);
        let plan = backup::archive::estimate(n as u64).unwrap();
        assert_eq!(plan["objects"], parts.len() + 1);
        let wire = parts.map(|p| key.seal("fixture", "abc", p).unwrap().len()).sum::<usize>() + store::MAX_OBJECT;
        assert_eq!(plan["encrypted_bytes"], wire);
        assert_eq!(plan["read_twice_bytes"], 2 * wire);
    }
    assert!(backup::archive::estimate(0).is_none());
    assert!(backup::archive::estimate(u64::MAX).is_none());
    assert_eq!(backup::archive::estimate(2304 << 20).unwrap()["objects"], 577);
    assert_eq!(backup::archive::estimate(backup::archive::MAX).unwrap()["objects"], 2113);
    assert!(backup::archive::estimate(backup::archive::MAX + 1).is_none());
    assert_eq!(
        backup::archive::estimate(5_820_081_498).unwrap(),
        json!({"objects":1389,"encrypted_bytes":7_768_555_104u64,"read_twice_bytes":15_537_110_208u64})
    );
}

// Info: (20270101 - Luphia) FR-ENV-06 以本機 STS 與記憶體版本儲存跑過真實作業和換發。沒有外部身分來源。
#[cfg(unix)]
mod temporary_roles {
    use super::*;
    use axum::{
        extract::{DefaultBodyLimit, Form, State},
        http::StatusCode,
        response::IntoResponse,
        routing::post,
        Router,
    };
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use std::{
        collections::HashMap,
        os::unix::fs::PermissionsExt,
        path::Path,
        sync::{
            atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering::SeqCst},
            Mutex,
        },
    };
    use store::sts::{LOCAL_STS, TEST_NOW};

    #[derive(Default)]
    struct Broker {
        clock: Arc<AtomicI64>,
        calls: [AtomicUsize; 3],
        seen: Mutex<Vec<String>>,
        revoked: AtomicBool,
    }
    async fn exchange(State(b): State<Arc<Broker>>, Form(data): Form<HashMap<String, String>>) -> axum::response::Response {
        assert_eq!(data.len(), 7);
        assert_eq!(data["Action"], "AssumeRoleWithWebIdentity");
        assert_eq!(data["Version"], "2011-06-15");
        assert_eq!(data["DurationSeconds"], "900");
        let arn = data["RoleArn"].strip_prefix("arn:aws:iam::123456789012:role/").unwrap();
        let n = match arn {
            "write" => 1,
            "read" => 2,
            "retire" => 3,
            _ => panic!(),
        };
        let serial = b.calls[n - 1].fetch_add(1, SeqCst) + 1;
        let session = &data["RoleSessionName"];
        let id = session.strip_prefix(&format!("caloud-{arn}-")).unwrap();
        assert_eq!(id.len(), 32);
        let policy: Value = serde_json::from_str(&data["Policy"]).unwrap();
        let prefix = format!("arn:aws:s3:::caloud-backups/caloud/v1/{id}/");
        let statement = match n {
            1 => {
                json!({"Action":"s3:PutObject","Effect":"Allow","Resource":format!("{prefix}*"),"Condition":{"StringEquals":{"s3:if-none-match":"*"}}})
            }
            2 => json!({"Action":"s3:GetObjectVersion","Effect":"Allow","Resource":format!("{prefix}*")}),
            _ => {
                let version = policy["Statement"][0]["Condition"]["StringEquals"]["s3:VersionId"]
                    .as_str()
                    .unwrap();
                assert!(version == "v1+/=" || uuid::Uuid::parse_str(version).is_ok());
                json!({"Action":"s3:DeleteObjectVersion","Effect":"Allow","Resource":format!("{prefix}00000000"),"Condition":{"StringEquals":{"s3:VersionId":version}}})
            }
        };
        assert_eq!(policy, json!({"Version":"2012-10-17","Statement":[statement]}));
        b.seen
            .lock()
            .unwrap()
            .push(data["WebIdentityToken"].split('.').next_back().unwrap().to_string());
        if b.revoked.load(SeqCst) {
            return (StatusCode::FORBIDDEN, "provider-secret-error").into_response();
        }
        let expiry = time::OffsetDateTime::from_unix_timestamp(b.clock.load(SeqCst) + 900).unwrap();
        let (y, month, d) = expiry.to_calendar_date();
        let expiry = format!(
            "{y}-{:02}-{d:02}T{:02}:{:02}:{:02}Z",
            month as u8,
            expiry.hour(),
            expiry.minute(),
            expiry.second()
        );
        format!(r#"<AssumeRoleWithWebIdentityResponse xmlns="https://sts.amazonaws.com/doc/2011-06-15/">
            <AssumeRoleWithWebIdentityResult><Provider>https://id.example.org</Provider><Audience>storage</Audience>
            <SubjectFromWebIdentityToken>unit-backup</SubjectFromWebIdentityToken>
            <AssumedRoleUser><Arn>arn:aws:sts::123456789012:assumed-role/{arn}/{session}</Arn></AssumedRoleUser>
            <Credentials><AccessKeyId>ASIATEST{n}{serial}</AccessKeyId><SecretAccessKey>test-only-secret-{serial}</SecretAccessKey>
            <SessionToken>session+{n}/{serial}</SessionToken><Expiration>{expiry}</Expiration></Credentials></AssumeRoleWithWebIdentityResult>
            </AssumeRoleWithWebIdentityResponse>"#).into_response()
    }
    fn rotate(file: &Path, sub: &str, now: i64, suffix: &str) {
        let tmp = file.with_extension("new");
        let claims = json!({"iss":"https://id.example.org","sub":sub,"aud":"storage","exp":now+1200});
        std::fs::write(&tmp, format!("dGVzdA.{}.{suffix}\n", URL_SAFE_NO_PAD.encode(claims.to_string()))).unwrap();
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::rename(tmp, file).unwrap();
    }
    async fn setup(lab: &mut Lab) -> (Arc<Broker>, u16, u16, Value) {
        let b = Arc::new(Broker::default());
        b.clock.store(now(), SeqCst);
        let root = lab.s.cfg.data_dir.canonicalize().unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = root.join("identity");
        rotate(&path, "unit-backup", now(), "initial");
        let policy = json!({"bucket":"caloud-backups","issuer":"https://id.example.org","subject":"unit-backup","audience":"storage",
            "write":"arn:aws:iam::123456789012:role/write","read":"arn:aws:iam::123456789012:role/read","retire":"arn:aws:iam::123456789012:role/retire"});
        let p = Arc::new(backup::StsProfile::parse(&policy.to_string(), path).unwrap());
        let mut input = json!({"offsite":true});
        p.describe(&mut input);
        lab.s.backup_sts = Some(p);
        async fn local(app: Router) -> u16 {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            port
        }
        let sts = local(Router::new().route("/", post(exchange)).with_state(b.clone())).await;
        let s3 = local(
            Router::new()
                .fallback(storage)
                .layer(DefaultBodyLimit::max(8 << 20))
                .with_state(Objects::default()),
        )
        .await;
        (b, sts, s3, input)
    }

    // Info: (20270101 - Luphia) FR-ENV-06 每次以新身分讀取原始版本，僅在交換前讀取工作負載檔。
    pub(super) async fn exercise_site(lab: &mut Lab, layout: &str, pin: String, stats: &Value) {
        let (broker, sts, _, data) = setup(lab).await;
        let target = serde_json::from_value(data).unwrap();
        LOCAL_STS.scope(sts, verify_site(lab, layout, pin, stats, target)).await;
        let calls = broker.calls.each_ref().map(|c| c.load(SeqCst));
        assert_eq!(calls, if layout == "writing" { [1, 1, 1] } else { [2, 3, 1] });
        println!(
            "sts_write={} sts_read={} sts_retire={} control_only=true",
            calls[0], calls[1], calls[2]
        );
    }

    #[tokio::test]
    async fn renew_before_request_and_never_fallback() {
        let mut lab = Lab::new("ststest1").await;
        let (b, sts, s3, data) = setup(&mut lab).await;
        let profile = &lab.s.backup_sts;
        let path = lab.s.cfg.data_dir.join("identity");
        let target = || serde_json::from_value::<backup::Destination>(data.clone()).unwrap();
        assert!(target().authorize(None).is_err());
        assert!(store::tests::dest().authorize(profile.as_deref()).is_err());
        for (key, bad) in [
            ("bucket", json!("another-bucket")),
            ("region", json!("eu-west-1")),
            ("endpoint", json!("https://other.example.org")),
            ("write", json!({"access":"test","secret":"not-a-secret"})),
            ("sts", json!("d".repeat(64))),
        ] {
            let mut invalid = data.clone();
            invalid[key] = bad;
            assert!(serde_json::from_value::<backup::Destination>(invalid)
                .unwrap()
                .authorize(profile.as_deref())
                .is_err());
        }
        let counts = || b.calls.each_ref().map(|counter| counter.load(SeqCst));
        TEST_NOW
            .scope(
                b.clock.clone(),
                LOCAL_STS.scope(
                    sts,
                    store::LOCAL_STORE.scope(s3, async {
                        let id = "a".repeat(32);
                        let client = target().connect(profile.clone(), store::Grant::Capture(id.clone())).await.unwrap();
                        let o = client.put(&id, 1, b"data".to_vec()).await.unwrap();
                        assert!(client.retire(&id, o.part, &o.version).await.is_err());
                        assert!(client.get(&"b".repeat(32), &o).await.is_err());
                        assert_eq!(client.get(&id, &o).await.unwrap(), b"data");
                        b.clock.fetch_add(689, SeqCst);
                        client.get(&id, &o).await.unwrap();
                        assert_eq!(counts(), [1, 1, 0]);
                        rotate(&path, "unit-backup", b.clock.load(SeqCst), "rotated");
                        b.clock.fetch_add(1, SeqCst);
                        let (a, c) = tokio::join!(client.get(&id, &o), client.get(&id, &o));
                        assert_eq!(a.unwrap(), c.unwrap());
                        assert_eq!(counts(), [1, 2, 0]);
                        assert_eq!(*b.seen.lock().unwrap(), ["initial", "initial", "rotated"]);
                        let second = client.put(&id, 2, b"new".to_vec()).await.unwrap();
                        b.clock.fetch_add(900, SeqCst);
                        rotate(&path, "other-account", b.clock.load(SeqCst), "wrong");
                        assert_eq!(client.get(&id, &second).await.unwrap_err(), store::sts::FAILED);
                        assert_eq!(counts(), [2, 2, 0]);
                        rotate(&path, "unit-backup", b.clock.load(SeqCst), "latest");
                        b.revoked.store(true, SeqCst);
                        assert_eq!(client.get(&id, &second).await.unwrap_err(), store::sts::FAILED);
                        assert_eq!(counts(), [2, 3, 0]);
                        std::fs::remove_file(path).unwrap();
                        assert!(client.get(&id, &second).await.is_err());
                        assert_eq!(counts(), [2, 3, 0]);
                    }),
                ),
            )
            .await;
        lab.cleanup().await;
    }
    #[tokio::test]
    async fn sts_probe_capture_and_isolated_readback() {
        for revoked in [false, true] {
            let mut lab = Lab::new("ststest2").await;
            link(&lab, false);
            let (b, sts, s3, data) = setup(&mut lab).await;
            let target = || serde_json::from_value::<backup::Destination>(data.clone()).unwrap();
            lab.s.backup_access = backup::Access::Once {
                source: lab.status().await["source_pin"].as_str().unwrap().to_string(),
                destination: target().identifier(),
            };
            b.revoked.store(revoked, SeqCst);
            TEST_NOW
                .scope(
                    b.clock.clone(),
                    LOCAL_STS.scope(
                        sts,
                        store::LOCAL_STORE.scope(s3, async {
                            let (one, two) = tokio::join!(
                                backup::configure(&lab.s, &lab.me, target()),
                                backup::configure(&lab.s, &lab.me, target())
                            );
                            let admin = backup::admin_status(&lab.s, &lab.me).await.unwrap();
                            assert_eq!(admin["auth"], "sts");
                            assert_eq!(admin["probe_spent"], true);
                            assert_eq!(admin["ready"], !revoked);
                            assert!(!admin.to_string().contains("arn:") && !admin.to_string().contains("provider-secret"));
                            assert!(backup::configure(&lab.s, &lab.me, target()).await.is_err());
                            assert_eq!(b.calls[0].load(SeqCst), 1);
                            if revoked {
                                assert!(one.is_err() && two.is_err());
                                return;
                            }
                            assert_ne!(one.is_ok(), two.is_ok());
                            let d = backup::configuration(&lab.s).await.unwrap();
                            let encoded = serde_json::to_string(&d).unwrap();
                            assert_eq!(serde_json::from_str::<Value>(&encoded).unwrap(), data);
                            let result = lab.run(None).await;
                            assert_eq!(result["phase"], "verified", "{result}");
                            let id = result["id"].as_str().unwrap();
                            lab.restore_index(false).await;
                            let verify = lab.run(Some(id)).await;
                            assert_eq!(verify["phase"], "verified", "{verify}");
                            assert_eq!(b.calls.each_ref().map(|c| c.load(SeqCst)), [2, 3, 1]);
                            assert_eq!(backup::admin_status(&lab.s, &lab.me).await.unwrap()["probe_spent"], true);
                        }),
                    ),
                )
                .await;
            lab.cleanup().await;
        }
    }
}

// Info: (20270101 - Luphia) FR-ENV-26 共用隔離的控制面、真實 SQLite 與本機通道。
#[path = "writer_lab.rs"]
mod writer_lab;

// Info: (20270101 - Luphia) FR-ENV-06 使用共用合成站與量測通道驗證平台管理員的單次預檢。
#[path = "admin_preflight_tests.rs"]
mod admin_preflight_tests;
