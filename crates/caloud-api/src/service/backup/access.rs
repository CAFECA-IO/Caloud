//! Info: (20270101 - Luphia) FR-ENV-06 政策由控制面部署提供，專案和 Agent 不可調整。
use super::{agent, sha, Checked};
use crate::{service::environments::Environment, AppState};

pub(super) const DENIED: &str = "SCOPE_DENIED";
pub(super) const USED: &str = "GRANT_USED";

/// Info: (20270101 - Luphia) FR-ENV-06 未明確選擇時禁止擷取、傳出、重驗與清理。
#[derive(Clone, Default)]
pub enum Access {
    #[default]
    Off,
    /// Info: (20270101 - Luphia) FR-ENV-06 未提供外部政策。管理員只能逐次確認一個部署的純量測。
    Unconfigured,
    Inspect(String),
    Once {
        source: String,
        destination: String,
    },
    Platform,
}

impl std::str::FromStr for Access {
    type Err = &'static str;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let hash = |x: &str| x.len() == 64 && x.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        match input.split(':').collect::<Vec<_>>().as_slice() {
            ["off"] | [""] => Ok(Self::Off),
            ["platform"] => Ok(Self::Platform),
            ["inspect", p] if hash(p) => Ok(Self::Inspect((*p).into())),
            ["once", p, d] if hash(p) && hash(d) => Ok(Self::Once {
                source: (*p).into(),
                destination: (*d).into(),
            }),
            _ => Err("CALOUD_BACKUP_ACCESS 格式錯誤"),
        }
    }
}

impl Access {
    pub fn from_env() -> Result<Self, &'static str> {
        match std::env::var("CALOUD_BACKUP_ACCESS") {
            Ok(text) => text.parse(),
            Err(std::env::VarError::NotPresent) => Ok(Self::Unconfigured),
            Err(_) => Err("CALOUD_BACKUP_ACCESS 格式錯誤"),
        }
    }

    pub fn needs_storage(&self) -> bool {
        matches!(self, Self::Platform | Self::Once { .. })
    }

    pub(super) fn platform(&self) -> bool {
        matches!(self, Self::Platform)
    }

    pub(super) fn destination(&self, storage: &str) -> Checked<()> {
        match self {
            Self::Platform => Ok(()),
            Self::Once { destination, .. } if destination == storage => Ok(()),
            _ => Err(DENIED),
        }
    }

    pub(super) fn permits(&self, pin: Option<&str>, measurement: bool) -> Checked<()> {
        match self {
            Self::Platform => Ok(()),
            Self::Once { source, .. } if pin == Some(source) => Ok(()),
            Self::Inspect(source) if measurement && pin == Some(source) => Ok(()),
            _ => Err(DENIED),
        }
    }

    // Info: (20270101 - Luphia) FR-ENV-06 重新啟動後不可將待處理工作改送其他目的地。
    pub(super) fn scope(&self, measurement: bool) -> (Option<&str>, Option<&str>) {
        match self {
            Self::Once { source, destination } => (Some(source), (!measurement).then_some(destination.as_str())),
            Self::Inspect(source) if measurement => (Some(source), None),
            _ => (None, None),
        }
    }
}

// Info: (20270101 - Luphia) FR-ENV-06 作業的用途由端點決定。管理員確認不會改變控制面政策。
#[derive(Clone, Copy)]
pub(super) enum Operation<'a> {
    Archive,
    Measure,
    AdminMeasure(&'a str),
}

// Info: (20270101 - Luphia) FR-ENV-06 與所有部署設定的 64 碼指紋分開，舊工作者不能承接此確認。
const ADMIN_PREFIX: &str = "admin-v1:";

pub(super) fn admin_marker(pin: Option<&str>) -> Option<&str> {
    pin.filter(|p| p.starts_with(ADMIN_PREFIX))
}

pub(super) fn confirmation(deployment: uuid::Uuid, source_pin: &str) -> String {
    format!("{ADMIN_PREFIX}{deployment}:{source_pin}")
}

// Info: (20270101 - Luphia) FR-ENV-06 同一秒重發相同版本也必須重新確認，不能只使用 commit 與時間。
pub(super) async fn deployment(s: &AppState, e: &Environment) -> Checked<uuid::Uuid> {
    const UNKNOWN: &str = "DEPLOYMENT_UNKNOWN";
    let Some(t) = e.deployed_at.filter(|t| *t > 0) else {
        return Err(UNKNOWN);
    };
    let last: Option<(String, String)> = sqlx::query_as(
        "SELECT id,commit_sha FROM deployments WHERE project=? AND env=? AND status='success'
         AND created_at>=? AND finished_at IS NOT NULL ORDER BY created_at DESC,rowid DESC LIMIT 1",
    )
    .bind(&e.project)
    .bind(&e.subdomain)
    .bind(e.created_at)
    .fetch_optional(&s.db)
    .await
    .map_err(|_| super::DB)?;
    let (id, version) = last.ok_or(UNKNOWN)?;
    if e.running_commit.as_ref() != Some(&version) || t < e.created_at {
        return Err(UNKNOWN);
    }
    uuid::Uuid::parse_str(&id).map_err(|_| UNKNOWN)
}

impl Operation<'_> {
    pub(super) fn measurement(self) -> bool {
        !matches!(self, Self::Archive)
    }

    pub(super) async fn scope<'s>(self, s: &'s AppState, owner: &str, e: &Environment) -> Checked<(Option<String>, Option<&'s str>)> {
        if let Self::AdminMeasure(expected) = self {
            if !matches!(s.backup_access, Access::Unconfigured) {
                return Err(DENIED);
            }
            let source = agent::source(s, e).await?;
            if confirmation(deployment(s, e).await?, &pin(owner, e, &source)) != expected {
                return Err("SOURCE_MISMATCH");
            }
            return Ok((Some(expected.to_owned()), None));
        }
        authorize(s, owner, e, self.measurement()).await?;
        let (source, destination) = s.backup_access.scope(self.measurement());
        Ok((source.map(str::to_owned), destination))
    }
}

pub(super) fn pin(owner: &str, e: &Environment, source: &agent::Source) -> String {
    // Info: (20270101 - Luphia) FR-ENV-06 部署指紋已包括專案、環境、節點、版本、部署時間、設定及服務。
    sha(format!("caloud-source-v1\n{}\n{}\n{}", e.created_at, source.fingerprint, owner))
}

pub(super) async fn authorize(s: &AppState, owner: &str, e: &Environment, measurement: bool) -> Checked<()> {
    match &s.backup_access {
        Access::Platform => Ok(()),
        Access::Off | Access::Unconfigured => Err(DENIED),
        Access::Inspect(_) if !measurement => Err(DENIED),
        access => {
            let src = agent::source(s, e).await?;
            access.permits(Some(&pin(owner, e, &src)), measurement)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_source_and_destination() {
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        for bad in [
            "*",
            "Platform",
            "platform:",
            "inspect",
            " platform",
            "once:a:b",
            &format!("inspect:{}", a.to_uppercase()),
            &format!("once:{a}:{b}:extra"),
        ] {
            assert!(bad.parse::<Access>().is_err());
        }
        for value in ["off", ""] {
            assert!(matches!(value.parse::<Access>(), Ok(Access::Off)));
        }
        for measurement in [true, false] {
            assert_eq!(Access::Unconfigured.permits(Some(&a), measurement), Err(DENIED));
        }
        assert_eq!(Access::Unconfigured.destination(&b), Err(DENIED));
        let inspect: Access = format!("inspect:{a}").parse().unwrap();
        let once: Access = format!("once:{a}:{b}").parse().unwrap();
        assert_eq!(Access::default().permits(Some(&a), true), Err(DENIED));
        assert_eq!(inspect.permits(Some(&a), true), Ok(()));
        assert_eq!(inspect.permits(Some(&a), false), Err(DENIED));
        assert_eq!(inspect.destination(&b), Err(DENIED));
        assert_eq!(once.permits(Some(&a), false), Ok(()));
        assert_eq!(once.permits(Some(&b), true), Err(DENIED));
        assert_eq!(once.destination(&b), Ok(()));
        assert_eq!(once.destination(&a), Err(DENIED));
    }
}
