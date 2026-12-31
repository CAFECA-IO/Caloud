//! Info: (20261231 - Luphia) FR-ENV-26 控制面與 Runner 對固定 IP 的相依分析必須一致。
use crate::ValidatedCompose;
use serde_yaml::Value;
use std::collections::BTreeSet;

/// Info: (20261231 - Luphia) FR-ENV-26 限明確指定的背景服務，不改變驗證排程。
pub const FOLLOW_SLOT: &str = "follow_slot";

fn text_ref(text: &str, service: &str) -> bool {
    // Info: (20261231 - Luphia) FR-ENV-26 要比對完整主機名稱，避免把 app-worker、/app 與 app 混為一談。
    let host = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    let text = text.to_ascii_lowercase();
    let service = service.to_ascii_lowercase();
    text.match_indices(&service).any(|(at, _)| {
        let left = &text[..at];
        let right = &text[at + service.len()..];
        if left.ends_with(host) || right.starts_with(host) || left.ends_with('$') || left.ends_with("${") {
            return false;
        }
        left.ends_with("//") || left.ends_with('@') || !left.ends_with('/')
    })
}

fn contains_host(v: &Value, name: &str) -> bool {
    match v {
        Value::String(x) => text_ref(x, name),
        Value::Sequence(xs) => xs.iter().any(|x| contains_host(x, name)),
        Value::Mapping(xs) => xs.values().any(|x| contains_host(x, name)),
        _ => false,
    }
}

fn refers(svc: &Value, name: &str) -> bool {
    let dep = &svc["depends_on"];
    dep.get(name).is_some()
        || dep.as_sequence().is_some_and(|l| l.iter().any(|d| d.as_str() == Some(name)))
        || svc["links"]
            .as_sequence()
            .is_some_and(|l| l.iter().filter_map(Value::as_str).any(|s| s.split(':').next() == Some(name)))
        || match &svc["environment"] {
            Value::Sequence(vars) => vars
                .iter()
                .filter_map(Value::as_str)
                .filter_map(|s| s.split_once('='))
                .any(|(_, v)| text_ref(v, name)),
            other => contains_host(other, name),
        }
        || ["command", "entrypoint", "healthcheck"]
            .iter()
            .any(|k| contains_host(&svc[*k], name))
}

/// Info: (20261231 - Luphia) FR-ENV-26 找出仍會連到舊 IP 的服務，不回傳環境值。
pub fn fixed_dependencies(doc: &Value, moving: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(services) = doc["services"].as_mapping() {
        for (key, svc) in services {
            let Some(name) = key.as_str() else { continue };
            if !moving.iter().any(|s| s == name) {
                if let Some(target) = moving.iter().find(|s| refers(svc, s)) {
                    out.push(format!("`{name}` 依賴切換服務 `{target}`，請先核對是否可設定 x-caloud.follow_slot"));
                }
            }
        }
    }
    out
}

/// Info: (20261231 - Luphia) FR-ENV-26 依啟動順序回傳要交接的單例，先探測入口才能停止原服務。
pub fn followers(c: &ValidatedCompose, built: &[String], public: &str) -> Result<Vec<String>, String> {
    let specs = &c.doc["services"];
    let mut selected = BTreeSet::new();
    for name in &c.services {
        let svc = &specs[name.as_str()];
        let Some(flag) = svc.get("x-caloud").and_then(|v| v.get(FOLLOW_SLOT)) else {
            continue;
        };
        if flag.as_bool() == Some(false) {
            continue;
        }
        if flag.as_bool() != Some(true)
            || name == public
            || !built.iter().any(|s| s == public)
            || built.contains(name)
            || svc.get("build").is_some()
            || svc.get("image").and_then(Value::as_str).is_none()
            || c.gpu_services.contains(name)
            || svc["x-caloud"]["gpu_singleton"].as_bool() == Some(true)
            || svc.get("profiles").is_some()
            || svc.get("scale").is_some()
            || svc["deploy"].get("replicas").is_some()
        {
            return Err(format!("`{name}` 的 follow_slot 只能用於有建置入口的非 GPU 背景映像單例"));
        }
        selected.insert(name.clone());
    }
    let mut ordered = Vec::new();
    if selected.is_empty() {
        return Ok(ordered);
    }
    for name in &c.services {
        if !selected.contains(name) && selected.iter().any(|s| refers(&specs[name.as_str()], s)) {
            return Err(format!("`{name}` 依賴交接中的背景服務，無法先啟動候選版本"));
        }
    }
    while !selected.is_empty() {
        let next = selected
            .iter()
            .find(|name| {
                let svc = &specs[name.as_str()];
                !selected.iter().any(|s| refers(svc, s)) && built.iter().chain(&ordered).any(|s| refers(svc, s))
            })
            .cloned()
            .ok_or_else(|| "follow_slot 必須依賴建置服務且不得形成循環".to_owned())?;
        selected.remove(&next);
        ordered.push(next);
    }
    Ok(ordered)
}

/// Info: (20261231 - Luphia) FR-ENV-26 固定服務不執行 up，若配置變更即不能假設交接後已生效。
pub fn check_fixed(current: &ValidatedCompose, next: &ValidatedCompose, moving: &[String]) -> Result<(), String> {
    if current.services != next.services {
        return Err("服務清單或順序變更，無法沿用原槽的 IP。".into());
    }
    for name in current.services.iter().filter(|n| !moving.contains(n)) {
        if current.doc["services"][name.as_str()] != next.doc["services"][name.as_str()] {
            return Err(format!("固定服務 `{name}` 的設定發生變更，無法原地保留。"));
        }
    }
    Ok(())
}

/// Info: (20261231 - Luphia) FR-ENV-25 同一具名卷不能同時交給兩個應用版本寫入。
pub fn writer(doc: &Value, built: &[String]) -> Option<String> {
    built
        .iter()
        .find(|name| {
            doc["services"][name.as_str()]["volumes"].as_sequence().is_some_and(|vols| {
                vols.iter().any(|v| {
                    if let Some(short) = v.as_str() {
                        let mut parts = short.split(':');
                        let source = parts.next().unwrap_or_default();
                        return !source.starts_with('/')
                            && parts.next().is_some()
                            && !parts.next().is_some_and(|s| s.split(',').any(|f| f == "ro"));
                    }
                    v["type"].as_str().unwrap_or("volume") == "volume"
                        && v.get("source").is_some()
                        && v["read_only"].as_bool() != Some(true)
                })
            })
        })
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{validate_with, Policy};
    const FIVE: &str = r#"services:
  app: {build: ., depends_on: [borg-reader]}
  borg-producer: {image: engine, volumes: ['ledger:/data']}
  borg-reader: {image: engine, depends_on: [borg-producer]}
  borg-node: {image: legacy, depends_on: {app: {condition: service_healthy}}, command: ['sleep','infinity'], x-caloud: {follow_slot: true}}
  cron: {image: helper, command: ['curl', 'http://app:3000/tick'], x-caloud: {follow_slot: true}}
volumes: {ledger: {}}
"#;
    fn parse(s: &str) -> ValidatedCompose {
        validate_with(s, Policy::platform(0)).unwrap()
    }
    // Info: (20261231 - Luphia) FR-ENV-26 五服務中只交接兩個明確指定的背景單例。
    #[test]
    fn follow_five_services() {
        let c = parse(FIVE);
        let mut moving = vec!["app".to_owned()];
        assert_eq!(fixed_dependencies(&c.doc, &moving).len(), 2);
        let helpers = followers(&c, &moving, "app").unwrap();
        assert_eq!(helpers, ["borg-node", "cron"]);
        moving.extend(helpers);
        assert_eq!(fixed_dependencies(&c.doc, &moving), Vec::<String>::new());
        let slot = crate::sandbox::slot_b_compose("k2m9xq7a", &c, &moving).unwrap();
        let d: Value = serde_yaml::from_str(&slot).unwrap();
        assert!(d["services"].get("borg-reader").is_none());
        assert_eq!(d["services"]["borg-node"]["depends_on"]["app"]["condition"], "service_healthy");
        assert_eq!(writer(&c.doc, &["app".into()]), None);
    }
    // Info: (20261231 - Luphia) FR-ENV-26 防止相依漏判、服務改名誤判及互相依賴。
    #[test]
    fn closure_and_bounds() {
        let built = vec!["app".into()];
        for bad in [
            FIVE.replace("follow_slot: true", "follow_slot: 'true'"),
            FIVE.replace("depends_on: [borg-reader]", "depends_on: [cron]"),
            FIVE.replace("http://app:", "http://app-new:"),
            FIVE.replace("image: legacy", "image: legacy, depends_on: [cron]")
                .replace("depends_on: {app: {condition: service_healthy}}, ", "")
                .replace("http://app:", "http://borg-node:"),
            FIVE.replace("image: helper", "image: helper, profiles: [tools]"),
        ] {
            assert!(followers(&parse(&bad), &built, "app").is_err(), "{bad}");
        }
        let nested = parse(&FIVE.replace("http://app:", "http://borg-node:"));
        assert_eq!(followers(&nested, &built, "app").unwrap(), ["borg-node", "cron"]);
        for extra in [
            "environment: {HOST: app}",
            "environment: [URL=http://app/path]",
            "command: [curl, 'https://APP/']",
            "command: [redis-cli, -h, app]",
            "links: [app:old]",
            "healthcheck: {test: ['CMD', 'curl', 'http://app/']}",
            "entrypoint: ['sh','-c','nc app:92']",
        ] {
            let doc: Value = serde_yaml::from_str(&format!("services:\n  helper: {{{extra}}}")).unwrap();
            assert_eq!(fixed_dependencies(&doc, &built).len(), 1);
        }
        for val in [
            "http://app-worker:80",
            "myapp:8080",
            "http://app.example.com",
            "/app/data",
            "app_server",
        ] {
            assert!(!text_ref(val, "app"), "{val}");
        }
        let current = parse(FIVE);
        let moving = vec!["app".to_string(), "cron".into(), "borg-node".into()];
        assert!(check_fixed(&current, &parse(&FIVE.replace("image: engine", "image: changed")), &moving).is_err());
        assert!(check_fixed(&current, &parse(&FIVE.replace("image: helper", "image: changed")), &moving).is_ok());
        for extra in [
            "environment: [APP=value]",
            "command: ['echo', '$APP']",
            "command: ['cat','/app/bin']",
        ] {
            let doc: Value = serde_yaml::from_str(&format!("services:\n  helper: {{{extra}}}")).unwrap();
            assert!(fixed_dependencies(&doc, &built).is_empty());
        }
        for (mount, rw) in [
            ("'ledger:/db:ro'", false),
            ("'ledger:/db'", true),
            ("{type: volume, source: ledger, target: /db, read_only: true}", false),
            ("{type: volume, source: ledger, target: /db}", true),
        ] {
            let doc = parse(&FIVE.replace("build: .", &format!("build: ., volumes: [{mount}]")));
            assert_eq!(writer(&doc.doc, &built).is_some(), rw);
        }
    }
}
