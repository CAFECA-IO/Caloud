//! Info: (20270101 - Luphia) FR-ENV-26 共用 API 與 Runner 的寫入者、具名卷及相依檢查。
use super::{check_fixed, fixed_dependencies, followers};
use crate::ValidatedCompose;
use serde_yaml::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriterPlan {
    /// Info: (20270101 - Luphia) 卷名 → 唯一可寫服務，含隨入口移動的背景單例。
    pub owners: BTreeMap<String, String>,
    /// Info: (20270101 - Luphia) 切換服務 → 掛載點 → (卷名, 可寫)。
    pub mounts: BTreeMap<String, BTreeMap<String, (String, bool)>>,
}

fn mount(v: &Value) -> Option<(&str, &str, bool)> {
    if let Some(short) = v.as_str() {
        let mut parts = short.split(':');
        let (name, path) = (parts.next()?, parts.next()?);
        let writable = match parts.next() {
            None | Some("rw") => true,
            Some("ro") => false,
            _ => return None,
        };
        return parts.next().is_none().then_some((name, path, writable));
    }
    if v["type"].as_str() != Some("volume")
        || v.as_mapping()?
            .keys()
            .any(|k| !matches!(k.as_str(), Some("type" | "source" | "target" | "read_only")))
    {
        return None;
    }
    let rw = match v.get("read_only") {
        None => true,
        Some(value) => !value.as_bool()?,
    };
    Some((v["source"].as_str()?, v["target"].as_str()?, rw))
}

fn plan(c: &ValidatedCompose, moving: &[String], public: &str) -> Result<WriterPlan, String> {
    let mut owners = BTreeMap::new();
    let mut mounts = BTreeMap::new();
    if !c.gpu_services.is_empty() || !fixed_dependencies(&c.doc, moving).is_empty() {
        return Err("單一寫入者不支援 GPU 或尚未交接的相依服務".into());
    }
    for name in &c.services {
        let service = &c.doc["services"][name.as_str()];
        if service.get("volumes_from").is_some()
            || service.get("extends").is_some()
            || service.get("profiles").is_some()
            || service.get("scale").is_some()
            || service["deploy"].get("replicas").is_some()
            || service["deploy"].get("restart_policy").is_some()
            || (moving.contains(name)
                && service
                    .get("restart")
                    .is_some_and(|r| !matches!(r.as_str(), Some("no" | "unless-stopped"))))
        {
            return Err(format!("服務 `{name}` 不符合單一寫入者限制"));
        }
        let mut targets = BTreeMap::new();
        if let Some(vols) = service.get("volumes") {
            for v in vols.as_sequence().ok_or("無法核對卷清單")? {
                let (src, dst, rw) = mount(v).ok_or_else(|| format!("服務 `{name}` 僅能使用明確的具名卷掛載"))?;
                let def = c.doc["volumes"].get(src).ok_or("卷未宣告")?;
                if src.is_empty()
                    || !src.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
                    || !src.as_bytes()[0].is_ascii_alphanumeric()
                    || !dst.starts_with('/')
                    || dst[1..].split('/').any(|p| matches!(p, "" | "." | "..") || p.contains('$'))
                    || !(def.is_null() || def.as_mapping().is_some_and(|m| m.is_empty()))
                    || targets.insert(dst.to_owned(), (src.to_owned(), rw)).is_some()
                {
                    return Err(format!("服務 `{name}` 使用外部、非本機或不明確的卷"));
                }
                if rw && owners.insert(src.to_owned(), name.clone()).is_some() {
                    return Err(format!("卷 `{src}` 有多個可寫掛載"));
                }
            }
        }
        if moving.contains(name) {
            mounts.insert(name.clone(), targets);
        }
    }
    owners.retain(|_, name| moving.contains(name));
    if !owners.values().any(|owner| owner == public) {
        return Err("單一寫入者需要入口的具名可寫卷".into());
    }
    Ok(WriterPlan { owners, mounts })
}

pub fn single_writer(c: &ValidatedCompose, built: &[String], public: &str) -> Result<Option<WriterPlan>, String> {
    let mut selected = false;
    for name in &c.services {
        if let Some(flag) = c.doc["services"][name.as_str()]["x-caloud"].get("single_writer") {
            match flag.as_bool() {
                Some(false) => (),
                Some(true) if name == public && built.len() == 1 && built[0] == public => selected = true,
                _ => return Err("single_writer 必須是布林值且只能在唯一的建置入口啟用".into()),
            }
        }
    }
    if !selected {
        return Ok(None);
    }
    let mut moving = built.to_vec();
    moving.extend(followers(c, built, public)?);
    plan(c, &moving, public).map(Some)
}

pub fn writer_transition(
    old: &ValidatedCompose,
    new: &ValidatedCompose,
    moving: &[String],
    public: &str,
    expected: &WriterPlan,
) -> Result<(), String> {
    check_fixed(old, new, moving)?;
    if moving.first().is_none_or(|n| n != public)
        || moving.iter().collect::<BTreeSet<_>>() != expected.mounts.keys().collect()
        || &plan(old, moving, public)? != expected
        || &plan(new, moving, public)? != expected
    {
        return Err("交接不允許變更服務的寫入者或卷掛載".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{validate_with, Policy};

    const FIVE: &str = r#"services:
  app:
    build: ./app
    x-caloud: {single_writer: true}
    volumes: ['data:/data', 'ctrl:/control', 'evidence:/e', 'orders:/orders:ro']
    depends_on: [borg-reader]
  borg-node:
    image: legacy
    x-caloud: {follow_slot: true}
    volumes: ['history:/history', 'evidence:/e:ro']
    depends_on: [app]
  cron: {image: helper, x-caloud: {follow_slot: true}, command: ['curl','http://app:3000']}
  borg-producer: {image: engine, volumes: ['producer:/history', 'boot:/boot']}
  borg-reader: {image: engine, volumes: ['reader:/history', 'boot:/boot:ro'], depends_on: [borg-producer]}
volumes: {data: null, ctrl: {}, evidence: {}, orders: {}, history: {}, producer: {}, reader: {}, boot: {}}
"#;
    fn parse(y: &str) -> ValidatedCompose {
        validate_with(y, Policy::platform(0)).unwrap()
    }
    fn check(y: &str) -> Result<Option<WriterPlan>, String> {
        single_writer(&parse(y), &["app".into()], "app")
    }

    // Info: (20270101 - Luphia) FR-ENV-26 同一範本的 staging 舊節點不得造成誤判或隱藏正式相依。
    #[test]
    fn production_initializer_is_narrow() {
        let guarded = FIVE.replace(
            "    depends_on: [borg-reader]",
            r#"    depends_on: [borg-reader]
    environment: { CALOUD_ENV: '${CALOUD_ENV:-production}' }
    command:
      - /bin/sh
      - '-ec'
      - |
        if [ "$$CALOUD_ENV" != production ]; then
          unset LOCAL_KEY WRAP
          export CHAIN=123 RPC=http://borg-node:8555
        fi
        exec node server"#,
        );
        check(&guarded).unwrap().unwrap();
        for bad in [
            guarded.replace("!= production", "= production"),
            guarded.replace("-ec", "-c"),
            guarded.replace("/bin/sh", "/bin/bash"),
            guarded.replace("fi\n", "else\n"),
            guarded.replace("unset LOCAL_KEY", "unset CALOUD_ENV"),
            guarded.replace("CHAIN=123", "CHAIN=$(date)"),
            guarded.replace("CHAIN=123", "CHAIN=123;"),
            guarded.replace("exec node server", "exec node server borg-node"),
            guarded.replace("    command:\n", "    entrypoint: [cmd]\n    command:\n"),
            guarded.replace("CALOUD_ENV:-production", "CALOUD_ENV:-staging"),
            guarded.replace("[borg-reader]", "[borg-reader, borg-node]"),
            guarded.replace("environment: {", "environment: { URL: 'http://borg-node',"),
            guarded.replace(
                "    command:\n",
                "    healthcheck: {test: ['CMD','curl','http://borg-node']}\n    command:\n",
            ),
        ] {
            assert!(check(&bad).is_err(), "{bad}");
        }
        let off = guarded.replace("single_writer: true", "single_writer: false");
        assert!(followers(&parse(&off), &["app".into()], "app").is_err());
    }

    #[test]
    fn one_way_adoption_preserves_mounts() {
        let expected = check(FIVE).unwrap().unwrap();
        assert_eq!(expected.owners.len(), 4);
        assert_eq!(expected.owners["history"], "borg-node");
        assert!(!expected.owners.contains_key("orders"));
        let before = FIVE
            .replace("single_writer: true", "single_writer: false")
            .replace("follow_slot: true", "follow_slot: false");
        let moving = ["app".into(), "borg-node".into(), "cron".into()];
        assert!(check(&before).unwrap().is_none());
        let transition = |old: &str| writer_transition(&parse(old), &parse(FIVE), &moving, "app", &expected);
        transition(&before).unwrap();
        transition(&before.replace(
            "'ctrl:/control'",
            "{type: volume, source: ctrl, target: /control, read_only: false}",
        ))
        .unwrap();
        for old in [
            before.replace("ctrl:/control", "ctrl:/control:ro"),
            before.replace("ctrl:/control", "ctrl:/new"),
            before.replace("reader:/history", "reader:/history:ro"),
            before.replace("history:/history", "history:/new"),
        ] {
            assert!(transition(&old).is_err());
        }
    }

    #[test]
    fn unsafe_handoffs_blocked() {
        for y in [
            FIVE.replace("ctrl: {}", "ctrl: {name: data}"),
            FIVE.replace("data: null", "data: {driver: nfs}"),
            FIVE.replace("single_writer: true", "single_writer: 'true'"),
            FIVE.replace("single_writer: true", "single_writer: true, follow_slot: true"),
            FIVE.replace("build: ./app", "build: ./app\n    restart: always"),
            FIVE.replace("image: legacy", "image: legacy\n    deploy: {replicas: 2}"),
            FIVE.replace("image: helper", "image: helper, volumes: ['data:/another']"),
            FIVE.replace("image: helper", "image: helper, x-other: {}, restart: always"),
            FIVE.replace("follow_slot: true", "follow_slot: true, single_writer: true"),
            FIVE.replace("follow_slot: true", "follow_slot: false"),
            FIVE.replace("reader:/history", "evidence:/history"),
            FIVE.replace("ctrl:/control", "ctrl:/control:ro,rw"),
            FIVE.replace("ctrl:/control", "ctrl:/data"),
            FIVE.replace("ctrl:/control", "/control"),
        ] {
            let result = validate_with(&y, Policy::platform(0))
                .map_err(|e| e.to_string())
                .and_then(|v| single_writer(&v, &["app".into()], "app"));
            assert!(result.is_err(), "{y}");
        }
        assert!(single_writer(&parse(FIVE), &["app".into(), "other".into()], "app").is_err());
    }
}
