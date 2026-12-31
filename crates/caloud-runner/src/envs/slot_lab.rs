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
        platform_vars: vec![],
        limits: vec![],
        strategy: STRATEGY_BLUE_GREEN.into(),
        prebuilt: vec!["app".into()],
        gpus: vec![],
    };
    r.try_deploy(&spec, &spec.compose, &[]).await.unwrap();
    let fixture = || r.docker(&["fixture"], Duration::from_secs(20));
    let initial = fixture().await.unwrap();
    let (fixed, who) = initial.trim_end().rsplit_once(' ').unwrap();
    assert_eq!(who, "v1");
    route(&dir, net.service_ip(0).unwrap(), "v1").await;
    for (version, b, ack, expected) in [("v2", true, true, "v2"), ("v3", false, false, "v2"), ("v4", false, true, "v4")] {
        spec.switch_id = version.into();
        spec.published_ip = if b { net.service_ip(0) } else { net.service_ip_b(0) }.unwrap().to_string();
        spec.compose = template.replace("VERSION", version);
        let dest = if b { net.service_ip_b(0) } else { net.service_ip(0) }.unwrap();
        std::fs::write(dir.join("candidate"), format!("{dest} {version}")).unwrap();
        let state = r.deploy_unchecked(&spec).await;
        assert!(matches!(&state,AgentMsg::EnvStatus{status,..} if status=="running"), "{state:?}");
        assert_eq!(fixture().await.unwrap().trim_end(), format!("{fixed} {version}"));
        if ack {
            route(&dir, dest, version).await;
        }
        r.switch_result(version, ack);
        tokio::time::sleep(Duration::from_millis(250)).await;
        let lock = r.lock(&sub);
        let _guard = lock.lock().await;
        assert_eq!(r.slot_b_active(&sub), if ack { b } else { !b });
        assert_eq!(fixture().await.unwrap().trim_end(), format!("{fixed} {expected}"));
        println!("version={version} published={ack} cron={expected} fixed_unchanged=true");
    }
}
