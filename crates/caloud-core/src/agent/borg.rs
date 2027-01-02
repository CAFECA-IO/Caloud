//! Info: (20270101 - Luphia) FR-ENV-06 Trusted pins are public facts, never credentials.
use super::BackupService;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Info: (20270102 - Luphia) FR-ENV-06 Each new capacity is an explicit controller policy decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub enum BackupCapacity {
    #[default]
    Standard = 2,
    Six = 6,
    Eight = 8,
}

impl TryFrom<u8> for BackupCapacity {
    type Error = &'static str;
    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            2 => Ok(Self::Standard),
            6 => Ok(Self::Six),
            8 => Ok(Self::Eight),
            _ => Err("SIZE_LIMIT"),
        }
    }
}

impl From<BackupCapacity> for u8 {
    fn from(value: BackupCapacity) -> Self {
        value as u8
    }
}

impl BackupCapacity {
    pub const ALL: [Self; 3] = [Self::Standard, Self::Six, Self::Eight];

    pub fn standard(&self) -> bool {
        *self == Self::Standard
    }

    pub fn from_plan(plan: Option<&BorgPlan>) -> Self {
        plan.map(|plan| plan.policy.capacity_gib).unwrap_or_default()
    }

    pub fn logical(self) -> u64 {
        u64::from(u8::from(self)) << 30
    }

    pub fn stream(self) -> u64 {
        self.logical() + (256 << 20)
    }

    pub fn memory(self) -> u64 {
        self.stream() + (if self.standard() { 256 } else { 512 } << 20)
    }

    pub fn fits(self, logical: u64, stream: u64) -> bool {
        logical <= self.logical() && stream <= self.stream()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BorgPolicy {
    /// Info: (20270102 - Luphia) FR-ENV-06 Preserve the exact v2 encoding of existing 2 GiB plans.
    #[serde(default, skip_serializing_if = "BackupCapacity::standard")]
    pub capacity_gib: BackupCapacity,
    pub project: String,
    pub chain: u64,
    pub genesis: String,
    pub genesis_file: String,
    pub height: u64,
    pub block: String,
    pub station: String,
    pub supply: String,
    pub audit_count: u64,
    pub audit_hash: String,
    pub contracts: BTreeMap<String, String>,
    pub factory_tx: String,
    pub reward_tx: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BorgPlan {
    pub policy: BorgPolicy,
    pub data: String,
    pub control: String,
    pub producer: String,
    pub reader: String,
    pub boot: String,
    pub funding: String,
    pub seats: String,
}

fn hex(text: &str, len: usize) -> bool {
    text.len() == len && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn address(text: &str, len: usize) -> bool {
    text.strip_prefix("0x").is_some_and(|body| hex(body, len))
}

// Info: (20270101 - Luphia) FR-ENV-06 站台公開受信資料與 Caloud 專案 ID 分開核對。拒絕額外欄位。
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Station {
    v: u8,
    project: String,
    volume: String,
    generation: u64,
    environment: String,
    purpose: String,
    origin: String,
    rp_id: String,
    custodians: [String; 2],
}

impl BorgPolicy {
    fn parse_station(&self) -> Option<Station> {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
        if !(32..=2048).contains(&self.station.len()) {
            return None;
        }
        let p: Station = serde_json::from_slice(&B64.decode(&self.station).ok()?).ok()?;
        let name = |n: &str| {
            (3..=64).contains(&n.len())
                && n.as_bytes()[0].is_ascii_alphanumeric()
                && n.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b))
        };
        let host = &p.rp_id;
        (p.v == 2
            && p.environment == "production"
            && (p.purpose == "pilot" || p.purpose == "service" && !host.ends_with(".caloud.tw"))
            && p.generation > 0
            && p.generation < 1 << 53
            && name(&p.project)
            && name(&p.volume)
            && host.len() <= 253
            && host.contains('.')
            && host != "caloud.tw"
            && p.origin == format!("https://{host}")
            && host.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            })
            && p.custodians[0] != p.custodians[1]
            && p.custodians.iter().all(|key| B64.decode(key).is_ok_and(|k| k.len() == 32)))
        .then_some(p)
    }

    pub fn valid(&self) -> bool {
        (1..=64).contains(&self.project.len())
            && self.project.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            && self.chain > 0
            && self.chain < 1 << 53
            && self.height > 0
            && self.height < 1 << 53
            && self.audit_count > 0
            && self.audit_count < 1 << 53
            && [&self.genesis_file, &self.supply, &self.audit_hash]
                .iter()
                .all(|value| hex(value, 64))
            && [&self.genesis, &self.block, &self.factory_tx, &self.reward_tx]
                .iter()
                .all(|value| address(value, 64))
            && self.genesis != self.block
            && self.factory_tx != self.reward_tx
            && self.parse_station().is_some()
            && self.contracts.len() == 24
            && self.contracts.iter().all(|(account, code)| address(account, 40) && hex(code, 64))
    }

    // Info: (20270101 - Luphia) FR-ENV-06 derive all paths from the already deployed services.
    pub fn bind(&self, services: &[BackupService]) -> Option<BorgPlan> {
        let mount = |name: &str, target: &str, read_only: bool| {
            let service = services.iter().find(|s| s.name == name)?;
            let mut entries = service.mounts.iter().filter(|m| m.1 == target);
            let (key, _, ro) = entries.next()?;
            (*ro == read_only && entries.next().is_none()).then(|| key.clone())
        };
        let plan = BorgPlan {
            policy: self.clone(),
            data: mount("app", "/app/data", false)?,
            control: mount("app", "/app/deployments", false)?,
            producer: mount("borg-producer", "/history", false)?,
            reader: mount("borg-reader", "/history", false)?,
            boot: mount("borg-producer", "/boot", false)?,
            seats: mount("borg-producer", "/seats", false)?,
            funding: mount("app", "/app/funding-ledger", true)?,
        };
        let volumes = services
            .iter()
            .flat_map(|s| s.mounts.iter().map(|v| v.0.clone()))
            .collect::<Vec<_>>();
        if self.parse_station()?.volume != plan.data || mount("borg-reader", "/boot", true)? != plan.boot || !plan.covers(&volumes) {
            return None;
        }
        for name in plan.keys() {
            let writers = services.iter().flat_map(|s| &s.mounts).filter(|m| &m.0 == name && !m.2).count();
            if writers != usize::from(*name != plan.funding) {
                return None;
            }
        }
        Some(plan)
    }
}

impl BorgPlan {
    fn keys(&self) -> [&String; 7] {
        [
            &self.data,
            &self.control,
            &self.producer,
            &self.reader,
            &self.boot,
            &self.funding,
            &self.seats,
        ]
    }

    pub fn covers(&self, volumes: &[String]) -> bool {
        self.policy.valid()
            && self.keys().into_iter().collect::<BTreeSet<_>>().len() == 7
            && self.keys().iter().all(|v| volumes.contains(v))
    }
}

// Info: (20270101 - Luphia) FR-ENV-06 Multiple paths never alias a writable checkpoint role.
#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> BorgPolicy {
        BorgPolicy {
            capacity_gib: BackupCapacity::default(),
            project: "test-only".into(),
            chain: 13303498,
            genesis: format!("0x{}", "1".repeat(64)),
            genesis_file: "1".repeat(64),
            height: 120,
            block: format!("0x{}", "f".repeat(64)),
            station: {
                use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
                B64.encode(
                    serde_json::json!({
                        "v":2,"volume":"site","project":"lab","generation":1,"purpose":"pilot","environment":"production",
                        "origin":"https://site.example","rpId":"site.example","custodians":[B64.encode([1;32]),B64.encode([2;32])]
                    })
                    .to_string(),
                )
            },
            supply: "2".repeat(64),
            audit_count: 1,
            audit_hash: "4".repeat(64),
            contracts: (1..=24).map(|n| (format!("0x{n:040x}"), "9".repeat(64))).collect(),
            factory_tx: format!("0x{}", "5".repeat(64)),
            reward_tx: format!("0x{}", "6".repeat(64)),
        }
    }

    // Info: (20270102 - Luphia) FR-ENV-06 Default manifests must survive a byte-for-byte re-encode on upgrade.
    #[test]
    fn explicit_capacity_is_bounded_and_legacy_encoding_is_unchanged() {
        let mut policy = fixture();
        let legacy = serde_json::to_string(&policy).unwrap();
        assert!(!legacy.contains("capacity_gib"));
        assert_eq!(serde_json::from_str::<BorgPolicy>(&legacy).unwrap(), policy);
        for (cap, gib, memory) in [
            (BackupCapacity::Standard, 2, 2560),
            (BackupCapacity::Six, 6, 6912),
            (BackupCapacity::Eight, 8, 8960),
        ] {
            policy.capacity_gib = cap;
            let encoded = serde_json::to_string(&policy).unwrap();
            assert_eq!(serde_json::from_str::<BorgPolicy>(&encoded).unwrap(), policy);
            assert_eq!(cap.logical(), gib << 30);
            assert_eq!(cap.memory(), memory << 20);
            assert!(cap.fits(cap.logical(), cap.stream()));
            assert!(!cap.fits(cap.logical() + 1, cap.stream()));
            assert!(!cap.fits(cap.logical(), cap.stream() + 1));
        }
        for bad in ["null", "false", "0", "-1", "7", "256", "8.5", r#""6""#] {
            let invalid = legacy.replacen('{', &format!("{{\"capacity_gib\":{bad},"), 1);
            assert!(serde_json::from_str::<BorgPolicy>(&invalid).is_err());
        }
    }

    #[test]
    fn reject_mixed_sources_and_additional_writers() {
        let mut p = fixture();
        let service = |name: &str, list: Vec<(&str, &str, bool)>| BackupService {
            name: name.into(),
            image: "test".into(),
            ip: "10.0.1.1".parse().unwrap(),
            mounts: list.into_iter().map(|(a, b, c)| (a.into(), b.into(), c)).collect(),
        };
        let mut services = vec![
            service(
                "app",
                vec![
                    ("site", "/app/data", false),
                    ("control", "/app/deployments", false),
                    ("ledger", "/app/funding-ledger", true),
                ],
            ),
            service(
                "borg-producer",
                vec![("a", "/history", false), ("boot", "/boot", false), ("keys", "/seats", false)],
            ),
            service("borg-reader", vec![("b", "/history", false), ("boot", "/boot", true)]),
        ];
        let initial = p.bind(&services).unwrap();
        let mut invalid = p.clone();
        invalid.station = "a".repeat(128);
        assert!(!invalid.valid());
        assert!(invalid.bind(&services).is_none());
        assert!(p.valid());
        assert!(!initial.covers(&["a".into(), "b".into()]));
        services.push(service("other", vec![("site", "/data", false)]));
        assert!(p.bind(&services).is_none());
        services[3].mounts[0].2 = true;
        assert_eq!(p.bind(&services).unwrap(), initial);
        services[2].mounts[0].0 = "a".into();
        assert!(p.bind(&services).is_none());
        services[2].mounts[0].0 = "b".into();
        services[2].mounts[1].0 = "foreign".into();
        assert!(p.bind(&services).is_none());
        services[2].mounts[1].0 = "boot".into();
        p.reward_tx = p.factory_tx.clone();
        assert!(p.bind(&services).is_none());
        p = fixture();
        p.contracts.pop_last();
        assert!(!p.valid());
    }
}
