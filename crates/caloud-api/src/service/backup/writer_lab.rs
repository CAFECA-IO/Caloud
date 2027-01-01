//! Info: (20270101 - Luphia) FR-ENV-26、FR-DOM-04 真實代理及健康檢查。僅將 Docker Desktop 的容器路由換成本機轉接。
use super::*;
use crate::service::{environments, writer};
use std::{path::Path, time::Duration};

const HOST: &str = "test.example.org";
const TIMEOUT: Duration = Duration::from_secs(80);

fn commit(version: u8) -> String {
    version.to_string().repeat(40)
}

async fn seed(l: &Lab, ip: &str) {
    sqlx::query("UPDATE environments SET public_ip=?1,public_port=3000,running_commit=?2,commit_sha=?2 WHERE subdomain=?3")
        .bind(ip)
        .bind(commit(1))
        .bind(&l.env.subdomain)
        .execute(&l.s.db)
        .await
        .unwrap();
    l.s.routes.reload(&l.s.db).await.unwrap();
    assert_eq!(l.s.routes.lookup(HOST), Some(format!("http://{ip}:3000")));
}
async fn stage(l: &Lab, id: &str, rev: u8) {
    sqlx::query("INSERT INTO deployments(id,project,env,commit_sha,trigger,status,strategy,created_at) VALUES(?,?,?,?,'push','in_progress','blue_green',?)")
        .bind(id).bind(PROJECT).bind(&l.env.subdomain).bind(commit(rev)).bind(now()).execute(&l.s.db).await.unwrap();
    sqlx::query(
        "UPDATE environments SET stage='start',switch_id=?1,error=NULL,commit_sha=?2,
            writer_previous=json_object('compose',compose,'cpu',cpu_millis,'mem',memory_bytes,'vars',vars_rev,'gpus',gpus,'rev',commit_sha)
            WHERE subdomain=?3 AND writer_previous IS NULL AND writer_hold IS NULL",
    )
    .bind(id)
    .bind(commit(rev))
    .bind(&l.env.subdomain)
    .execute(&l.s.db)
    .await
    .unwrap();
}
async fn marker(dir: &Path, key: &str) -> String {
    tokio::time::timeout(TIMEOUT, async {
        loop {
            if let Ok(line) = std::fs::read_to_string(dir.join(key)) {
                if !line.trim().is_empty() {
                    return line;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("missing {key}"))
}

#[tokio::test]
async fn handoff_owns_only_one_deployment_and_runner() {
    let lab = Lab::new("writerunit").await;
    let s = &lab.s;
    let sub = &lab.env.subdomain;
    let mut replies = s.agents.test_link(NODE);
    seed(&lab, "10.240.1.10").await;
    stage(&lab, "deploy-a", 2).await;
    writer::drain(s, NODE, sub, "other".into()).await;
    assert!(matches!(replies.recv().await, Some(ServerMsg::WriterDrained { ok: false, .. })));
    writer::drain(s, NODE, sub, "deploy-a".into()).await;
    assert!(matches!(replies.recv().await, Some(ServerMsg::WriterDrained { ok: true, .. })));
    for (node, id) in [("elsewhere", "deploy-a"), (NODE, "old"), (NODE, "")] {
        writer::restored(s, node, sub, id).await.unwrap();
        assert_eq!(
            caloud_core::db::writer_holds(&s.db).await.unwrap(),
            [(NODE.into(), "http://10.240.1.10:3000".to_string())]
        );
    }
    // Info: (20270101 - Luphia) FR-ENV-26 還沒收到負面健康回報前不能解封正在檢查的候選入口。
    sqlx::query("UPDATE environments SET stage='health'").execute(&s.db).await.unwrap();
    writer::restored(s, NODE, sub, "deploy-a").await.unwrap();
    assert_eq!(caloud_core::db::writer_holds(&s.db).await.unwrap().len(), 1);
    assert!(backup::ensure_idle(s, sub).await.is_err());
    assert!(environments::request_destroy(s, &lab.env).await.is_err());
    writer::resume_rejections(s, NODE).await.unwrap();
    assert!(replies.try_recv().is_err());
    sqlx::query("UPDATE environments SET switch_id=NULL,error='502'")
        .execute(&s.db)
        .await
        .unwrap();
    sqlx::query("UPDATE deployments SET status='failure' WHERE id='deploy-a'")
        .execute(&s.db)
        .await
        .unwrap();
    writer::resume_rejections(s, "other-node").await.unwrap();
    assert!(replies.try_recv().is_err());
    writer::resume_rejections(s, NODE).await.unwrap();
    assert!(matches!(replies.try_recv(),Ok(ServerMsg::RouteRejected { switch_id }) if switch_id=="deploy-a"));
    writer::restored(s, NODE, sub, "deploy-a").await.unwrap();
    writer::resume_rejections(s, NODE).await.unwrap();
    assert!(replies.try_recv().is_err());
    backup::ensure_idle(s, sub).await.unwrap();
    assert!(caloud_core::db::writer_holds(&s.db).await.unwrap().is_empty());
    assert_eq!(environments::get(s, sub).await.unwrap().commit_sha, Some(commit(1)));
    lab.cleanup().await;
}

// Info: (20270101 - Luphia) FR-ENV-26 使用正常派工入口，檢查授權前斷線、禁止降級、無人操作的再次派工。
#[tokio::test]
async fn handoff_dispatch_and_preflight_failure() {
    use crate::service::{deploy, projects};
    use caloud_core::agent::{CAP_HTTP_SWITCH, CAP_SINGLE_WRITER, CAP_SLOT_FOLLOW};
    let lab = Lab::new("dispatchlab").await;
    let s = &lab.s;
    let env = &lab.env.subdomain;
    seed(&lab, "10.240.1.10").await;
    let compose="services:\n  app:\n    build: ./app\n    x-caloud: {single_writer: true}\n    volumes: [site:/data,control:/control]\nvolumes: {site: {}, control: {}}\n";
    sqlx::query("UPDATE environments SET compose=?")
        .bind(compose)
        .execute(&s.db)
        .await
        .unwrap();
    let caps = json!([CAP_HTTP_SWITCH, CAP_SLOT_FOLLOW, CAP_SINGLE_WRITER]);
    sqlx::query("UPDATE nodes SET specs=json_set(specs,'$.capabilities',json(?))")
        .bind(caps.to_string())
        .execute(&s.db)
        .await
        .unwrap();
    let p = projects::get_project(s, PROJECT).await.unwrap();
    let target = |value: String| deploy::Target {
        compose: value,
        compose_dir: String::new(),
        public_service: "app".into(),
        public_port: 3000,
        commit: commit(2),
        pending_changes: false,
        analysis: "test".into(),
        settings: "test".into(),
        verify: Default::default(),
        gpu: vec![],
        limits: vec![],
        need: caloud_core::placement::Resources {
            cpu_millis: 250,
            memory_bytes: 67108864,
        },
        migrate: false,
        prebuilt: vec![],
        confirm_migration: false,
        migrated: false,
    };
    let go = |text| deploy::start_target(s, &p, target(text), "push", Some(OWNER));
    drop(s.agents.test_link(NODE));
    assert!(writer::enabled(s, env).await.unwrap());
    assert!(go(compose.replace("true", "false")).await.is_err());
    assert!(go(compose.to_owned()).await.is_err());
    let before = environments::get(s, env).await.unwrap();
    assert!(before.error.as_ref().is_some_and(|e| e.contains("派工前")), "{:?}", before.error);
    assert_eq!(before.running_commit, Some(commit(1)));
    assert_eq!(before.running_commit, before.commit_sha);
    backup::ensure_idle(s, env).await.unwrap();
    let mut rx = s.agents.test_link(NODE);
    go(compose.to_owned()).await.unwrap();
    let ServerMsg::Deploy { env: spec } = rx.try_recv().unwrap() else {
        panic!("wrong message")
    };
    assert_eq!(spec.strategy, "blue_green");
    assert!(!spec.switch_id.is_empty());
    assert_eq!(spec.published_ip, "10.240.1.10");
    assert!(spec.platform_vars.iter().any(|v| v.name == "CALOUD_ENV" && v.value == "production"));
    assert!(backup::ensure_idle(s, env).await.is_err());
    environments::report(s, NODE, env, "failed", Some("build".into()), Some("offline".into()), vec![])
        .await
        .unwrap();
    backup::ensure_idle(s, env).await.unwrap();
    let status = environments::get(s, env).await.unwrap();
    assert_eq!(status.running_commit, Some(commit(1)));
    assert_eq!(status.running_commit, status.commit_sha);
    lab.cleanup().await;
}

fn bridge(l: &Lab, a: String, b: String) {
    let port = |key| std::env::var(key).unwrap().parse::<u16>().unwrap();
    let targets = [
        (format!("{a}:3000"), port("CALOUD_SLOT_A")),
        (format!("{b}:3000"), port("CALOUD_SLOT_B")),
    ];
    let (c, r) = tokio::io::duplex(1024 * 1024);
    let mut client = Session::new_client(c, MuxConfig::default());
    l.s.tunnels.register(NODE, client.control());
    tokio::spawn(async move { while let Some(Ok(_)) = client.next().await {} });
    let mut agent = Session::new_server(r, MuxConfig::default());
    tokio::spawn(async move {
        while let Some(Ok(mut stream)) = agent.next().await {
            let wanted = targets.clone();
            tokio::spawn(async move {
                let Ok(request) = read_line(&mut stream).await else { return };
                let Some(target) = request.strip_prefix("CONNECT ") else { return };
                let Some((_, port)) = wanted.iter().find(|(ip, _)| ip == target) else {
                    return;
                };
                let mut socket = tokio::net::TcpStream::connect(("127.0.0.1", *port)).await.unwrap();
                write_line(&mut stream, "OK").await.unwrap();
                let _ = tokio::io::copy_bidirectional(&mut stream, &mut socket).await;
            });
        }
    });
}

#[tokio::test]
#[ignore = "scripts/test-slot-lab.py --writer 提供隔離的雙槽、回環 HTTP 轉接和 Runner"]
async fn isolated_writer_edge() {
    use caloud_core::agent::EnvService;
    let dir = std::path::PathBuf::from(std::env::var("CALOUD_SLOT_TMP").unwrap());
    let sub = std::env::var("CALOUD_SLOT_LAB").unwrap();
    assert!(sub.starts_with("slab") && sub.len() == 20 && marker(&dir, "id").await == sub);
    let mut lab = Lab::new(&sub).await;
    // Info: (20270101 - Luphia) FR-ENV-26 即使一般發布不探測，寫入權仍需控制面核對。
    Arc::get_mut(&mut lab.s.cfg).unwrap().deploy_health_secs = 0;
    let s = &lab.s;
    let mut replies = s.agents.test_link(NODE);
    let net = caloud_orchestrator::sandbox::EnvNet::new(std::env::var("CALOUD_SLOT_INDEX").unwrap().parse().unwrap()).unwrap();
    let a = net.service_ip(0).unwrap().to_string();
    let b = net.service_ip_b(0).unwrap().to_string();
    std::fs::write(dir.join("slots"), format!("{a} {b}")).unwrap();
    bridge(&lab, a.clone(), b.clone());
    seed(&lab, &a).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let edge = listener.local_addr().unwrap();
    let server = tokio::spawn(caloud_proxy::serve_listener(
        listener,
        s.routes.clone(),
        s.tunnels.clone(),
        Default::default(),
    ));
    std::fs::write(dir.join("edge-ready"), "yes").unwrap();
    marker(&dir, "target").await;
    let client = tokio::spawn({
        let dir = dir.clone();
        async move {
            let http = reqwest::Client::builder().no_proxy().timeout(TIMEOUT).build().unwrap();
            let mut ids = 0;
            let mut slow = 0;
            while !dir.join("edge-done").exists() {
                ids += 1;
                let started = tokio::time::Instant::now();
                let res = http
                    .post(format!("http://{edge}/entry"))
                    .header("host", HOST)
                    .body(ids.to_string())
                    .send()
                    .await
                    .unwrap();
                assert_eq!(res.status(), 200, "request {ids}");
                let rev = res.headers()["x-caloud-commit"].to_str().unwrap().to_owned();
                let version = res.text().await.unwrap();
                assert!(matches!(version.as_str(), "v1" | "v2" | "v4" | "v6"), "unknown {version}");
                assert_eq!(rev, version[1..].repeat(7));
                if started.elapsed() > Duration::from_secs(1) {
                    slow += 1;
                }
                std::fs::write(dir.join(format!("seen-{version}")), "ok").unwrap();
                tokio::time::sleep(Duration::from_millis(80)).await;
            }
            assert!(slow >= 6);
            std::fs::write(dir.join("posts"), ids.to_string()).unwrap();
            println!("writer_proxy_posts={ids} queued_at_least={slow} mismatches=0");
        }
    });
    for (version, ip) in [(2, &b), (3, &a), (4, &a), (5, &b), (6, &b), (7, &a)] {
        let id = format!("v{version}");
        marker(&dir, &format!("request-{id}")).await;
        stage(&lab, &id, version).await;
        writer::drain(s, NODE, &sub, id.clone()).await;
        assert!(matches!(replies.recv().await,Some(ServerMsg::WriterDrained{switch_id,ok:true}) if switch_id==id));
        std::fs::write(dir.join(format!("drained-{id}")), "ok").unwrap();
        if matches!(version, 5 | 7) {
            marker(&dir, &format!("restored-{id}")).await;
            writer::restored(s, NODE, &sub, &id).await.unwrap();
            environments::report(s, NODE, &sub, "failed", Some("start".into()), Some("failed".into()), vec![])
                .await
                .unwrap();
            let original = environments::get(s, &sub).await.unwrap();
            assert_eq!(original.commit_sha, Some(commit(version - 1)));
            assert_eq!(original.running_commit, original.commit_sha);
            assert_eq!(original.status, "running");
            assert!(caloud_core::db::writer_holds(&s.db).await.unwrap().is_empty());
            std::fs::write(dir.join(format!("kept-{id}")), "ok").unwrap();
            continue;
        }
        marker(&dir, &format!("started-{id}")).await;
        let services = vec![EnvService {
            name: "app".into(),
            ip: ip.clone(),
            image: Some(IMAGE.into()),
        }];
        if version == 2 {
            // Info: (20270101 - Luphia) FR-ENV-26 模擬已暫存候選後重啟，晚於控制連線才恢復資料通道。
            let staged = sqlx::query(
                "UPDATE environments SET stage='health', candidate_ip=?,candidate_services=? WHERE subdomain=? AND writer_hold=switch_id",
            )
            .bind(ip)
            .bind(serde_json::to_string(&services).unwrap())
            .bind(&sub)
            .execute(&s.db)
            .await
            .unwrap();
            assert_eq!(staged.rows_affected(), 1);
            s.tunnels.remove(NODE, None);
            assert_eq!(crate::service::deploy::resume_health_checks(s).await.unwrap(), 1);
            assert!(tokio::time::timeout(Duration::from_millis(2500), replies.recv()).await.is_err());
            assert_eq!(caloud_core::db::writer_holds(&s.db).await.unwrap().len(), 1);
            bridge(&lab, a.clone(), b.clone());
            println!("resumed_health_waited_for_tunnel=true");
        } else {
            environments::report(s, NODE, &sub, "running", None, None, services).await.unwrap();
        }
        let ack = tokio::time::timeout(TIMEOUT, replies.recv()).await.unwrap().unwrap();
        let confirmed = match ack {
            ServerMsg::RoutePublished { switch_id } if switch_id == id => true,
            ServerMsg::RouteRejected { switch_id } if switch_id == id => false,
            _ => panic!("wrong ack"),
        };
        assert_eq!(confirmed, version != 3);
        if !confirmed {
            // Info: (20270101 - Luphia) FR-ENV-26 第一份拒絕未抵達 Runner，改走重連後取得的同一決議。
            replies = s.agents.test_link(NODE);
            writer::resume_rejections(s, NODE).await.unwrap();
            assert!(matches!(replies.try_recv(),Ok(ServerMsg::RouteRejected {switch_id}) if switch_id==id));
            println!("rejected_on_reconnect=true");
        }
        std::fs::write(dir.join(format!("ack-{id}")), if confirmed { "yes" } else { "no" }).unwrap();
        if !confirmed {
            marker(&dir, &format!("restored-{id}")).await;
            assert_eq!(caloud_core::db::writer_holds(&s.db).await.unwrap().len(), 1);
            writer::restored(s, NODE, &sub, &id).await.unwrap();
        }
        assert!(caloud_core::db::writer_holds(&s.db).await.unwrap().is_empty());
        let expected = if version == 4 { &a } else { &b };
        assert_eq!(s.routes.lookup(HOST), Some(format!("http://{expected}:3000")));
    }
    client.await.unwrap();
    server.abort();
    lab.cleanup().await;
}
