//! Info: (20261231 - Luphia) FR-ENV-26 使用真正的 Compose、固定 IP 與 HTTP 檢查，僅供本機隔離測試。
use super::*;

const TEMPLATE: &str = r#"services:
  app:
    image: IMAGE
    depends_on: [borg-reader]
    command: ["python3", "-I", "-B", "-c", "from pathlib import Path; import os,http.server; os.chdir('/tmp'); Path('ready').write_text('VERSION'); http.server.ThreadingHTTPServer(('0.0.0.0',3000),http.server.SimpleHTTPRequestHandler).serve_forever()"]
    healthcheck:
      test: ["CMD","python3","-I","-B","-c","import urllib.request; urllib.request.urlopen('http://127.0.0.1:3000/ready',timeout=1)"]
      interval: 1s
      timeout: 2s
      retries: 10
  borg-producer:
    image: IMAGE
    command: [sleep, '900']
    volumes: ["ledger:/data"]
  borg-reader:
    image: IMAGE
    depends_on: [borg-producer]
    command: [sleep, '900']
  borg-node:
    image: IMAGE
    depends_on: {app: {condition: service_healthy}}
    command: [sleep, '900']
    x-caloud: {follow_slot: true}
  cron:
    image: IMAGE
    environment: {TARGET: "http://app:3000/ready"}
    command: [sleep, '900']
    x-caloud: {follow_slot: true}
volumes: {ledger: {}}
"#;

// Info: (20261231 - Luphia) FR-ENV-25 獨立 HTTP 用戶端讀到新版後才承認路由，舊槽退役全程持續探測。
async fn route(dir: &std::path::Path, address: std::net::Ipv4Addr, version: &str) {
    let pending = dir.join("target.next");
    std::fs::write(&pending, format!("{address} {version}")).unwrap();
    std::fs::rename(pending, dir.join("target")).unwrap();
    tokio::time::timeout(Duration::from_secs(15), async {
        while !dir.join(format!("seen-{version}")).exists() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("route was not confirmed by the independent reader");
}

async fn wait_reply(dir: &std::path::Path, key: &str) -> String {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(value) = std::fs::read_to_string(dir.join(key)) {
                if !value.is_empty() {
                    return value;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("missing {key}"))
}
#[tokio::test]
#[ignore = "scripts/test-slot-lab.py 備妥本機測試容器與回環 HTTP 探針"]
async fn slot_compose_lab() {
    let sub = std::env::var("CALOUD_SLOT_LAB").unwrap();
    let dir = PathBuf::from(std::env::var("CALOUD_SLOT_TMP").unwrap());
    assert!(sub.starts_with("slab") && sub.len() == 20 && valid_env_id(&sub));
    assert_eq!(std::fs::read_to_string(dir.join("id")).unwrap(), sub);
    let mut r = EnvRunner::new(dir.join("compose-test").display().to_string(), dir.clone(), vec![]);
    let port = std::env::var("CALOUD_SLOT_PROBE").unwrap().parse::<u16>().unwrap();
    r.smoke_target = Some(format!("127.0.0.1:{port}"));
    r.switch_grace = Duration::ZERO;
    let i = std::env::var("CALOUD_SLOT_INDEX").unwrap().parse::<u16>().unwrap();
    let net = EnvNet::new(i).unwrap();
    let template = TEMPLATE.replace(
        "IMAGE",
        "python@sha256:632b142d1919e68b62ff253ce73cec78dc0ea7ae7809f096f50e36311ac3d0b2",
    );
    let writer = std::env::var("CALOUD_SLOT_WRITER").as_deref() == Ok("1");
    let template = if writer {
        template.replace("  app:\n", "  app:\n    volumes: ['records:/records']\n")
         .replace("  borg-node:\n","  borg-node:\n    init: true\n    volumes: ['history:/history']\n")
         .replace("  cron:\n","  cron:\n    init: true\n").replace("volumes: {ledger: {}}","volumes: {ledger: {}, records: {}, history: {}}")
         .replace("import os,http.server;", "import os,http.server,signal,fcntl; signal.signal(signal.SIGTERM,lambda *a:exit(0)); fd=open('/records/history','a'); fcntl.flock(fd,fcntl.LOCK_EX|fcntl.LOCK_NB); fd.write('VERSION '); fd.flush();")
    } else {
        template
    };
    let template = if writer {
        template.replace("http.server.SimpleHTTPRequestHandler).serve_forever()",r#"type('Recorder',(http.server.SimpleHTTPRequestHandler,),{'do_POST':lambda s:(open('/records/requests','ab').write(s.rfile.read(int(s.headers['Content-Length']))+b' '),s.send_response(200),s.end_headers(),s.wfile.write(b'VERSION'))})).serve_forever()"#)
    } else {
        template
    };
    let mut spec = EnvSpec {
        switch_id: String::new(),
        switch_path: "/ready".into(),
        published_ip: String::new(),
        id: sub.clone(),
        kind: "production".into(),
        subnet_index: i,
        compose: template.replace("VERSION", "v1"),
        public_service: "app".into(),
        public_port: 3000,
        source: None,
        build: None,
        release: vec![],
        vars: vec![],
        platform_vars: vec![caloud_core::agent::PlatformVar {
            name: "CALOUD_ENV".into(),
            value: "production".into(),
        }],
        limits: vec![],
        strategy: STRATEGY_BLUE_GREEN.into(),
        prebuilt: vec!["app".into()],
        gpus: vec![],
    };
    if writer {
        // Info: (20270101 - Luphia) FR-ENV-26 真正的舊背景單例只執行 sleep，第一次交接才加 init。
        spec.compose = spec
            .compose
            .replace(
                "    init: true\n    volumes: ['history:/history']",
                "    volumes: ['history:/history']",
            )
            .replacen(
                "depends_on: {app: {condition: service_healthy}}\n    command: [sleep, '900']",
                "depends_on: {app: {condition: service_healthy}}\n    command: ['/bin/sh','-ec','exec sleep infinity']",
                1,
            );
        assert!(spec.compose.contains("exec sleep infinity"));
    }
    r.try_deploy(&spec, &spec.compose, &[]).await.unwrap();
    let fixture = || r.docker(&["fixture"], Duration::from_secs(20));
    let initial = fixture().await.unwrap();
    let (fixed, who) = initial.trim_end().rsplit_once(' ').unwrap();
    assert_eq!(who, "v1");
    route(&dir, net.service_ip(0).unwrap(), "v1").await;
    let template = if writer {
        template.replace("  app:\n", "  app:\n    x-caloud: {single_writer: true}\n")
    } else {
        template
    };
    if writer {
        spec.switch_id = "collision".into();
        spec.published_ip = net.service_ip(0).unwrap().to_string();
        spec.compose = template.replace("VERSION", "bad");
        r.docker(&["block", "open"], Duration::from_secs(12)).await.unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let result = r.deploy_with(&spec, Some(&tx)).await;
        r.docker(&["block", "close"], Duration::from_secs(12)).await.unwrap();
        assert!(
            matches!(&result,AgentMsg::EnvStatus{status,error:Some(err),..} if status=="failed" && err.contains("另有容器")),
            "{result:?}"
        );
        assert_eq!(fixture().await.unwrap(), initial);
        println!("foreign_writer_blocked=true original_running=true");
    }
    let mut cases = vec![("v2", true, true, "v2"), ("v3", false, false, "v2"), ("v4", false, true, "v4")];
    if writer {
        cases.extend([("v5", true, false, "v4"), ("v6", true, true, "v6"), ("v7", false, false, "v6")]);
    }
    for (version, b, ack, expected) in cases {
        spec.switch_id = version.into();
        spec.published_ip = if b { net.service_ip(0) } else { net.service_ip_b(0) }.unwrap().to_string();
        spec.compose = template.replace("VERSION", version);
        let dest = if b { net.service_ip_b(0) } else { net.service_ip(0) }.unwrap();
        let local_failure = matches!(version, "v5" | "v7");
        if version == "v5" {
            spec.compose = spec.compose.replace("from pathlib import Path;", "raise SystemExit(32);");
        }
        if version == "v6" {
            spec.compose = spec.compose.replace("lambda *a:exit(0)", "lambda *a:os._exit(137)");
        }
        let probe = if local_failure {
            format!("{} {expected}", spec.published_ip)
        } else {
            format!("{dest} {version}")
        };
        std::fs::write(dir.join("candidate"), probe).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let state = if writer {
            let drain = async {
                while let Some(event) = rx.recv().await {
                    if let AgentMsg::WriterDrain { env_id, switch_id } = event {
                        assert_eq!(env_id, sub);
                        assert_eq!(switch_id, version);
                        std::fs::write(dir.join(format!("request-{version}")), version).unwrap();
                        wait_reply(&dir, &format!("drained-{version}")).await;
                        r.switch_result(&format!("writer/{version}"), true);
                        break;
                    }
                }
            };
            let work = async {
                let state = r.deploy_with(&spec, Some(&tx)).await;
                drop(tx);
                state
            };
            tokio::join!(work, drain).0
        } else {
            r.deploy_with(&spec, Some(&tx)).await
        };
        if local_failure {
            assert!(
                matches!(&state,AgentMsg::EnvStatus{status,stage:Some(stage),error:Some(error),..} if status=="failed" && stage=="start"
              && !error.contains("回復待確認") && (version!="v7" || error.contains("舊寫入者未正常退出"))),
                "{state:?}"
            );
            assert!(std::iter::from_fn(|| rx.try_recv().ok())
                .any(|event| matches!(event,AgentMsg::WriterRestored{switch_id,..} if switch_id==version)));
            assert_eq!(r.slot_b_active(&sub), !b);
            assert_eq!(fixture().await.unwrap().trim_end(), format!("{fixed} {expected}"));
            std::fs::write(dir.join(format!("restored-{version}")), version).unwrap();
            wait_reply(&dir, &format!("kept-{version}")).await;
            println!("version={version} early_failure=blocked previous={expected} restored=true");
            continue;
        }
        assert!(matches!(&state,AgentMsg::EnvStatus{status,..} if status=="running"), "{state:?}");
        assert_eq!(fixture().await.unwrap().trim_end(), format!("{fixed} {version}"));
        if writer {
            std::fs::write(dir.join(format!("started-{version}")), version).unwrap();
            let response = wait_reply(&dir, &format!("ack-{version}")).await;
            assert_eq!(response, if ack { "yes" } else { "no" });
        }
        if ack {
            route(&dir, dest, version).await;
        } else if writer {
            std::fs::write(dir.join("candidate"), format!("{} {expected}", spec.published_ip)).unwrap();
        }
        // Info: (20270102 - Luphia) FR-OPS-51 入口尚未表決以前，不得提早釋放並行用量。
        if !writer {
            assert!(!std::iter::from_fn(|| rx.try_recv().ok()).any(|event| matches!(event, AgentMsg::SlotCleaned { .. })));
        }
        r.switch_result(version, ack);
        tokio::time::sleep(Duration::from_millis(250)).await;
        let lock = r.lock(&sub);
        let _guard = lock.lock().await;
        if !writer {
            let matches_decision = |event| matches!(event,AgentMsg::SlotCleaned{env_id,switch_id,published} if env_id==sub && switch_id==version && published==ack);
            assert!(std::iter::from_fn(|| rx.try_recv().ok()).any(matches_decision));
            let (tx, mut replay) = tokio::sync::mpsc::unbounded_channel();
            r.slot_status(&sub, "obsolete", &tx, None).await;
            assert!(replay.try_recv().is_err());
            r.slot_status(&sub, version, &tx, None).await;
            assert!(matches_decision(replay.try_recv().unwrap()));
            println!("cleanup={version} confirmed=true replay=true");
            if ack {
                // Info: (20270102 - Luphia) FR-OPS-51 模擬舊版沒有保存回執，只有正確的已發布位址與原槽盤點可復原。
                drop(_guard);
                std::fs::remove_file(r.dir.join(&sub).join("slot-cleaned")).unwrap();
                let mut audit = caloud_core::agent::SlotAudit {
                    subnet_index: i,
                    service: spec.public_service.clone(),
                    ip: spec.published_ip.parse().unwrap(),
                };
                r.slot_status(&sub, version, &tx, Some(&audit)).await;
                assert!(replay.try_recv().is_err());
                audit.ip = dest;
                r.slot_status(&sub, "old", &tx, Some(&audit)).await;
                assert!(replay.try_recv().is_err());
                r.slot_status(&sub, version, &tx, Some(&audit)).await;
                assert!(matches_decision(replay.try_recv().unwrap()));
                println!("audit={version} legacy=true wrong_target_rejected=true");
            }
        }
        if writer && !ack {
            let notice = tokio::time::timeout(Duration::from_secs(5), async {
                while let Some(event) = rx.recv().await {
                    if matches!(event, AgentMsg::WriterRestored { .. }) {
                        return event;
                    }
                }
                panic!("no rollback confirmation")
            })
            .await
            .unwrap();
            assert!(matches!(notice,AgentMsg::WriterRestored{switch_id,..} if switch_id==version));
            std::fs::write(dir.join(format!("restored-{version}")), version).unwrap();
        }
        assert_eq!(r.slot_b_active(&sub), if ack { b } else { !b });
        assert_eq!(fixture().await.unwrap().trim_end(), format!("{fixed} {expected}"));
        println!("version={version} published={ack} cron={expected} fixed_unchanged=true");
    }
    if writer {
        std::fs::write(dir.join("edge-done"), "ok").unwrap();
        let posts = wait_reply(&dir, "posts").await.parse::<usize>().unwrap();
        let ids = r.docker(&["posts"], Duration::from_secs(10)).await.unwrap();
        let received = ids.split_whitespace().map(|t| t.parse::<usize>().unwrap()).collect::<Vec<_>>();
        assert!(posts > 2);
        assert!(received.into_iter().eq(1..=posts));
        println!("writes_once={posts} missed=0 duplicates=0");
        let history = r.docker(&["history"], Duration::from_secs(10)).await.unwrap();
        assert_eq!(history.trim(), "v1 v2 v3 v2 v4 v4 v6 v6");
        println!("exclusive_writes={} rollback_checked=true", history.trim());
    }
}
