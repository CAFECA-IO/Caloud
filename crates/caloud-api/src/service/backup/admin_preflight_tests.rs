//! Info: (20270101 - Luphia) FR-ENV-06 真實網站路由、合成工作階段與只回傳容量的替身。
use super::*;
use backup::{Access, AdminPreflight};

const DEPLOYMENT: &str = "78c34061-b5da-4d1b-abd1-c6f27da90b28";

// Info: (20270101 - Luphia) FR-ENV-06 兩次正式部署可在同一秒完成，且部署來源指紋完全相同。
pub(super) async fn deployed(lab: &Lab, id: &str) {
    sqlx::query(
        "INSERT INTO deployments(id,project,env,commit_sha,trigger,status,created_at,finished_at)
                 VALUES(?,?,?,?,'push','success',1,1)",
    )
    .bind(id)
    .bind(PROJECT)
    .bind(&lab.env.subdomain)
    .bind(REV)
    .execute(&lab.s.db)
    .await
    .unwrap();
}

async fn site(name: &str) -> Lab {
    site_with_pause(name, None).await
}

async fn site_with_pause(name: &str, pause: Option<Arc<tokio::sync::Barrier>>) -> Lab {
    let mut lab = Lab::new(name).await;
    lab.s.backup_access = Access::Unconfigured;
    lab.s.backup_key = None;
    lab.s.master_key = None;
    lab.me.1 = "web".into();
    deployed(&lab, DEPLOYMENT).await;
    link_with_pause(&lab, false, pause);
    lab
}

pub(super) fn request(pin: &str) -> AdminPreflight {
    AdminPreflight {
        request_id: uuid::Uuid::new_v4(),
        deployment_id: DEPLOYMENT.parse().unwrap(),
        revision: REV.into(),
        source_pin: pin.to_owned(),
    }
}

async fn cookie(db: &Db, account: &str, age: i64) -> String {
    let token = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO sessions(token_hash,account,created_at,expires_at) VALUES(?,?,?,?)")
        .bind(crate::auth::hash_token(&token))
        .bind(account)
        .bind(now() - age)
        .bind(now() + 3600)
        .execute(db)
        .await
        .unwrap();
    format!("caloud_session={token}")
}

#[tokio::test]
async fn recent_admin_confirms_only_this_deployment_in_the_browser() {
    let lab = site("meterweb").await;
    let s = &lab.s;
    let db = &s.db;
    let status = lab.status().await;
    assert_eq!(status["admin_preflight"]["ready"], true);
    assert_eq!(status["admin_preflight"]["deployment_id"], DEPLOYMENT);
    assert_eq!(status["admin_preflight"]["hostname"], "test.example.org");
    assert_eq!(status["admin_preflight"]["node"], "lab");
    assert_eq!(status["can_measure"], false);
    assert_eq!(status["ready"], false);
    assert_eq!(status["can_schedule"], false);
    let storage = backup::admin_status(s, &lab.me).await.unwrap();
    assert_eq!(storage["recovery_loaded"], false);
    assert_eq!(storage["admin_preflight"], true);
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/api/admin/projects/{PROJECT}/backups/preflight",
        server.local_addr().unwrap()
    );
    let router = crate::router(s.clone());
    let task = tokio::spawn(async move { axum::serve(server, router).await.unwrap() });
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let post = |cookie: &str, data: &Value| http.post(&url).header("cookie", cookie).json(data);
    let pin = status["source_pin"].as_str().unwrap();
    let rid = uuid::Uuid::new_v4().to_string();
    let data = json!({"request_id":rid,"deployment_id":DEPLOYMENT,"revision":REV,"source_pin":pin});
    let member = caloud_core::db::upsert_login(db, "new-member", None, Role::Member).await.unwrap();
    let member_cookie = cookie(db, &member.account, 0).await;
    let old = cookie(db, OWNER, 1001).await;
    let admin = cookie(db, OWNER, 0).await;
    for (who, code) in [("", 401), (&member_cookie[..], 403), (&old[..], 403)] {
        assert_eq!(post(who, &data).send().await.unwrap().status().as_u16(), code);
    }
    assert_eq!(
        post(&admin, &data)
            .header("origin", "https://example.invalid")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    for (field, value, code) in [
        ("revision", json!("a"), 400),
        ("request_id", json!("bad"), 400),
        ("deployment_id", json!(null), 400),
        ("deployment_id", json!(uuid::Uuid::new_v4()), 409),
        ("source_pin", json!("F".repeat(64)), 400),
        ("source_pin", json!("0".repeat(64)), 409),
        ("revision", json!("b".repeat(40)), 409),
        ("destination", json!("not-a-secret-marker"), 400),
        ("volumes", json!(["site"]), 400),
        ("node", json!("elsewhere"), 400),
    ] {
        let mut changed = data.clone();
        changed[field] = value;
        let reply = post(&admin, &changed).send().await.unwrap();
        assert_eq!(reply.status().as_u16(), code, "{field}");
        assert!(!reply.text().await.unwrap().contains("not-a-secret-marker"));
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM backup_jobs")
            .fetch_one(db)
            .await
            .unwrap(),
        0
    );
    let (r1, r2) = tokio::join!(post(&admin, &data).send(), post(&admin, &data).send());
    let one = r1.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
    let two = r2.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
    assert_eq!(one["id"], two["id"]);
    assert_eq!(one["measurement"], true);
    let mut switched = data.clone();
    switched["deployment_id"] = json!(uuid::Uuid::new_v4());
    assert_eq!(post(&admin, &switched).send().await.unwrap().status(), 409);
    sqlx::query("UPDATE users SET role='admin' WHERE account=?")
        .bind(&member.account)
        .execute(db)
        .await
        .unwrap();
    assert_eq!(post(&member_cookie, &data).send().await.unwrap().status(), 409);
    let id = one["id"].as_str().unwrap();
    let req = || Request {
        request_id: rid.clone(),
        revision: Some(REV.to_string()),
    };
    assert!(backup::start(s, &lab.me, PROJECT, None, req()).await.is_err());
    assert!(backup::preflight(s, &lab.me, PROJECT, req()).await.is_err());
    assert!(backup::preflight(
        s,
        &lab.me,
        PROJECT,
        Request {
            request_id: uuid::Uuid::new_v4().to_string(),
            revision: Some(REV.into())
        }
    )
    .await
    .is_err());
    let mut distinct = data.clone();
    distinct["request_id"] = json!(uuid::Uuid::new_v4());
    assert_eq!(post(&admin, &distinct).send().await.unwrap().status(), 409);
    work(s, id).await.unwrap();
    let done = post(&admin, &data)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(done["phase"], "measured");
    assert_eq!(done["id"], id);
    assert_eq!(done["volumes"], 2);
    assert_eq!(done["stream_upper"], 5243904);
    assert!(done["estimate"]["objects"].as_u64().unwrap() > 0);
    assert!(!done.to_string().contains(pin));
    assert_eq!(lab.status().await["checks"][0]["same_deployment"], true);
    deployed(&lab, &uuid::Uuid::new_v4().to_string()).await;
    let next = lab.status().await;
    assert_eq!(next["source_pin"], pin);
    assert_ne!(next["admin_preflight"]["deployment_id"], DEPLOYMENT);
    assert_eq!(next["checks"][0]["same_deployment"], false);
    assert!(backup::admin_preflight(s, &lab.me, PROJECT, request(pin)).await.is_err());
    assert!(done["receipt"].is_null() && done["captured_at"].is_null());
    let counts: (i64, i64, i64, i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT assigned_cpu,assigned_mem,(SELECT count(*) FROM backup_jobs),(SELECT count(*) FROM backup_objects),
         (SELECT count(*) FROM backup_points),(SELECT count(*) FROM backup_probes),
         (SELECT count(*) FROM audit_log WHERE action='backup_admin_preflight'),
         (SELECT count(*) FROM audit_log WHERE action='backup_preflight_finish') FROM nodes",
    )
    .fetch_one(db)
    .await
    .unwrap();
    assert_eq!(counts, (0, 0, 1, 0, 0, 0, 1, 1));
    task.abort();
    lab.cleanup().await;
}

#[tokio::test]
async fn owner_and_deployment_policy_cannot_turn_into_admin_approval() {
    let mut lab = site("meteracl").await;
    let pin = lab.status().await["source_pin"].as_str().unwrap().to_owned();
    for access in [
        Access::Off,
        Access::Platform,
        Access::Inspect(pin.clone()),
        Access::Once {
            source: pin.clone(),
            destination: "b".repeat(64),
        },
    ] {
        lab.s.backup_access = access;
        assert!(lab.status().await["admin_preflight"].is_null());
        assert!(backup::admin_preflight(&lab.s, &lab.me, PROJECT, request(&pin)).await.is_err());
    }
    lab.s.backup_access = Access::Unconfigured;
    lab.me.1 = "mcp:key".into();
    assert!(lab.status().await["admin_preflight"].is_null());
    assert!(backup::admin_preflight(&lab.s, &lab.me, PROJECT, request(&pin)).await.is_err());
    lab.me.1 = "web".into();
    sqlx::query("UPDATE users SET role='member' WHERE account=?")
        .bind(OWNER)
        .execute(&lab.s.db)
        .await
        .unwrap();
    assert!(backup::admin_preflight(&lab.s, &lab.me, PROJECT, request(&pin)).await.is_err());
    lab.me.0.role = "member".into();
    let d = lab.status().await;
    assert!(d["admin_preflight"].is_null() && d["source_pin"].is_null());
    assert_eq!(d["can_measure"], false);
    assert!(backup::admin_preflight(&lab.s, &lab.me, PROJECT, request(&pin)).await.is_err());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM backup_jobs")
            .fetch_one(&lab.s.db)
            .await
            .unwrap(),
        0
    );
    lab.cleanup().await;
}

// Info: (20270101 - Luphia) FR-ENV-06 即使保留同一擁有者與 commit，排隊工作也不可改用不同政策或同版重建的卷。
#[tokio::test]
async fn revoke_before_work_or_change_same_revision_fails_closed() {
    for change in ["demote", "redeploy", "same_second", "no_success", "settings", "policy", "owner"] {
        let mut lab = site("meterpin").await;
        let pin = lab.status().await["source_pin"].as_str().unwrap().to_owned();
        let first = backup::admin_preflight(&lab.s, &lab.me, PROJECT, request(&pin)).await.unwrap();
        let id = first["id"].as_str().unwrap();
        let db = &lab.s.db;
        match change {
            "demote" => {
                sqlx::query("UPDATE users SET role='member'").execute(db).await.unwrap();
            }
            "redeploy" => {
                sqlx::query("UPDATE environments SET deployed_at=deployed_at+1")
                    .execute(db)
                    .await
                    .unwrap();
            }
            "same_second" => deployed(&lab, &uuid::Uuid::new_v4().to_string()).await,
            "no_success" => {
                sqlx::query("UPDATE deployments SET status='failure'").execute(db).await.unwrap();
                let state = lab.status().await;
                assert_eq!(state["admin_preflight"]["ready"], false);
                assert!(state["admin_preflight"]["deployment_id"].is_null());
            }
            "settings" => {
                sqlx::query("UPDATE environments SET compose=compose||char(10)")
                    .execute(db)
                    .await
                    .unwrap();
            }
            "policy" => lab.s.backup_access = Access::Inspect(pin.clone()),
            "owner" => {
                let user = caloud_core::db::upsert_login(db, "another", None, Role::Member).await.unwrap();
                sqlx::query("UPDATE projects SET owner=?")
                    .bind(user.account)
                    .execute(db)
                    .await
                    .unwrap();
            }
            _ => unreachable!(),
        }
        work(&lab.s, id).await.unwrap();
        let row:(String,Option<i64>,i64,i64,Option<String>)=sqlx::query_as(
            "SELECT j.phase,j.stream_upper,n.assigned_cpu,n.assigned_mem,j.receipt FROM backup_jobs j JOIN nodes n ON j.node=n.id WHERE j.id=?"
        ).bind(id).fetch_one(db).await.unwrap();
        assert_eq!(row, ("failed".into(), None, 0, 0, None), "{change}");
        assert!(
            backup::admin_preflight(&lab.s, &lab.me, PROJECT, request(&pin)).await.is_err(),
            "{change}"
        );
        lab.cleanup().await;
    }
}

// Info: (20270101 - Luphia) FR-ENV-06 量測開始後撤銷管理權，即使回傳有效數字也不可保存。
#[tokio::test]
async fn revoke_while_measuring_discards_totals() {
    let gate = Arc::new(tokio::sync::Barrier::new(2));
    let lab = site_with_pause("meterstop", Some(gate.clone())).await;
    let pin = lab.status().await["source_pin"].as_str().unwrap().to_owned();
    let first = backup::admin_preflight(&lab.s, &lab.me, PROJECT, request(&pin)).await.unwrap();
    let id = first["id"].as_str().unwrap();
    let db = &lab.s.db;
    let revoke = async {
        gate.wait().await;
        sqlx::query("UPDATE users SET role='member' WHERE account=?")
            .bind(OWNER)
            .execute(db)
            .await
            .unwrap();
        gate.wait().await;
    };
    timeout(Duration::from_secs(10), async {
        let (result, ()) = tokio::join!(work(&lab.s, id), revoke);
        result.unwrap();
    })
    .await
    .unwrap();
    let discarded: bool = sqlx::query_scalar(
        "SELECT phase='failed' AND volumes IS NULL AND logical_bytes IS NULL AND stream_upper IS NULL
         AND entries IS NULL AND receipt IS NULL AND bytes_done=0 AND n.assigned_cpu=0 AND n.assigned_mem=0
         FROM backup_jobs j JOIN nodes n ON n.id=j.node WHERE j.id=?",
    )
    .bind(id)
    .fetch_one(db)
    .await
    .unwrap();
    assert!(discarded);
    lab.cleanup().await;
}

// Info: (20270101 - Luphia) FR-ENV-06 非擁有者的管理員只為選定的正式部署送出一次預檢。
#[tokio::test]
async fn operator_can_count_another_owners_volumes_without_granting_any_storage_access() {
    let lab = site("meteroperator").await;
    let s = &lab.s;
    let operator = CurrentUser(
        caloud_core::db::upsert_login(&s.db, "operator", None, Role::Admin).await.unwrap(),
        "web".into(),
    );
    let before = backup::status(s, &operator, PROJECT).await.unwrap();
    let pin = before["source_pin"].as_str().unwrap();
    let job = backup::admin_preflight(s, &operator, PROJECT, request(pin)).await.unwrap();
    let id = job["id"].as_str().unwrap();
    work(s, id).await.unwrap();
    let view = backup::status(s, &operator, PROJECT).await.unwrap();
    assert_eq!(view["checks"][0]["phase"], "measured");
    assert_eq!(view["checks"][0]["same_deployment"], true);
    assert!(view["latest"].is_null());
    assert_eq!(view["can_measure"], false);
    assert_eq!(view["can_schedule"], false);
    assert_eq!(view["ready"], false);
    let schedule = Schedule {
        enabled: true,
        interval_hours: 6,
    };
    assert!(backup::schedule(s, &operator, PROJECT, schedule).await.is_err());
    assert!(backup::configure(s, &operator, store::tests::dest()).await.is_err());
    for origin in [None, Some(id)] {
        let input = Request {
            request_id: uuid::Uuid::new_v4().to_string(),
            revision: origin.is_none().then(|| REV.into()),
        };
        assert!(backup::start(s, &operator, PROJECT, origin, input).await.is_err());
    }
    let audit: (String, String, i64, i64, i64) = sqlx::query_as(
        "SELECT owner,actor,(SELECT count(*) FROM backup_jobs),(SELECT count(*) FROM backup_schedules),
         (SELECT count(*) FROM backup_probes) FROM backup_jobs WHERE id=?",
    )
    .bind(id)
    .fetch_one(&s.db)
    .await
    .unwrap();
    assert_eq!(audit, (OWNER.into(), "operator".into(), 1, 0, 0));
    lab.cleanup().await;
}
