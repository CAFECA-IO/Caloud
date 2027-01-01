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
            Err(std::env::VarError::NotPresent) => Ok(Self::Off),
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

pub(super) fn pin(owner: &str, e: &Environment, source: &agent::Source) -> String {
    // Info: (20270101 - Luphia) FR-ENV-06 部署指紋已包括專案、環境、節點、版本、部署時間、設定及服務。
    sha(format!("caloud-source-v1\n{}\n{}\n{}", e.created_at, source.fingerprint, owner))
}

pub(super) async fn authorize(s: &AppState, owner: &str, e: &Environment, measurement: bool) -> Checked<()> {
    match &s.backup_access {
        Access::Platform => Ok(()),
        Access::Off => Err(DENIED),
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
