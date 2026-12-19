//! Info: (20261219 - Luphia) 遠端更新（FR-OPS-28，[ADR 0051](../../../docs/adr/0051-runner-upgrade.md)）。
//!
//! Info: (20261219 - Luphia) agent 收到 `upgrade` 後下載控制面的 `runner-setup.sh`、核對 SHA-256，再以 `systemd-run` 在 agent 之外執行
//! Info: (20261219 - Luphia) `runner-setup.sh upgrade`：腳本套用主機設定、換 agent 並重新啟動，等新 agent 寫出 `session.json`，
//! Info: (20261219 - Luphia) 否則換回舊版。結果寫在狀態目錄的 `upgrade.json`，agent 註冊時回報。
use caloud_core::agent::UpgradeReport;
use std::path::{Path, PathBuf};

/// Info: (20261219 - Luphia) 更新結果（腳本寫入）
pub const REPORT_FILE: &str = "upgrade.json";
/// Info: (20261219 - Luphia) 這次連線的版本與自我檢查（agent 註冊成功後寫入，腳本據此判斷新 agent 是否正常）
pub const SESSION_FILE: &str = "session.json";

/// Info: (20261219 - Luphia) 更新程序的啟動方式
#[derive(Debug, Clone)]
pub struct Upgrader {
    /// Info: (20261219 - Luphia) 下載指令（預設 `curl`）
    pub curl: String,
    /// Info: (20261219 - Luphia) 啟動腳本的指令前綴（預設 `systemd-run --collect --quiet --unit caloud-upgrade-<id>`）；空白＝預設
    pub launcher: Vec<String>,
}

impl Default for Upgrader {
    fn default() -> Self {
        Self {
            curl: "curl".into(),
            launcher: vec![],
        }
    }
}

/// Info: (20261219 - Luphia) 一次更新的參數
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub id: String,
    pub commit: String,
    pub script_sha256: String,
    pub agent_sha256: String,
}

/// Info: (20261219 - Luphia) id、commit 只允許英數字與 `-`（會成為 unit 名稱與腳本參數）；雜湊必須是 64 碼 hex
pub fn validate(r: &Request) -> Result<(), String> {
    let ok_id = |v: &str| !v.is_empty() && v.len() <= 64 && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    let ok_sha = |v: &str| v.len() == 64 && v.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !ok_id(&r.id) || !ok_id(&r.commit) {
        return Err("更新的 id 或版本格式不正確".into());
    }
    if !ok_sha(&r.script_sha256) || !ok_sha(&r.agent_sha256) {
        return Err("更新的雜湊格式不正確".into());
    }
    Ok(())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(ring::digest::digest(&ring::digest::SHA256, bytes))
}

/// Info: (20261219 - Luphia) 註冊時回報的上次更新結果
pub fn report(state_dir: &Path) -> Option<UpgradeReport> {
    let text = std::fs::read_to_string(state_dir.join(REPORT_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Info: (20261219 - Luphia) 註冊成功後記錄這次連線（版本、隔離自我檢查）
pub fn write_session(state_dir: &Path, isolation: bool) -> std::io::Result<()> {
    let body = serde_json::json!({
        "commit": caloud_core::build::COMMIT,
        "isolation": isolation,
        "at": caloud_core::now(),
    });
    let path = state_dir.join(SESSION_FILE);
    let tmp = state_dir.join(format!("{SESSION_FILE}.tmp"));
    std::fs::create_dir_all(state_dir)?;
    std::fs::write(&tmp, body.to_string())?;
    std::fs::rename(tmp, path)
}

/// Info: (20261219 - Luphia) 啟動腳本的完整指令
pub fn command(u: &Upgrader, server: &str, script: &Path, r: &Request) -> Vec<String> {
    let mut cmd = if u.launcher.is_empty() {
        let short: String = r.id.chars().take(8).collect();
        vec![
            "systemd-run".into(),
            "--collect".into(),
            "--quiet".into(),
            format!("--unit=caloud-upgrade-{short}"),
            "--property=TimeoutStartSec=infinity".into(),
        ]
    } else {
        u.launcher.clone()
    };
    cmd.extend(
        [
            "/bin/bash",
            &script.display().to_string(),
            "upgrade",
            "--server",
            server,
            "--id",
            &r.id,
            "--commit",
            &r.commit,
            "--expect",
            &r.agent_sha256,
        ]
        .map(String::from),
    );
    cmd
}

/// Info: (20261219 - Luphia) 下載並核對腳本，啟動更新程序；回傳錯誤訊息供回報
pub async fn start(u: &Upgrader, server: &str, state_dir: &Path, r: &Request) -> Result<(), String> {
    validate(r)?;
    let dir = state_dir.join("upgrade");
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| format!("無法建立暫存目錄：{e}"))?;
    let script: PathBuf = dir.join("runner-setup.sh");
    let url = format!("{}/runner-setup.sh", server.trim_end_matches('/'));
    let out = tokio::process::Command::new(&u.curl)
        .args(["-fsSL", "--max-time", "60", &url])
        .output()
        .await
        .map_err(|e| format!("無法執行 curl：{e}"))?;
    if !out.status.success() {
        return Err(format!(
            "下載 runner-setup.sh 失敗：{}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    if sha256_hex(&out.stdout) != r.script_sha256 {
        return Err("下載的 runner-setup.sh 與控制面的雜湊不符".into());
    }
    tokio::fs::write(&script, &out.stdout)
        .await
        .map_err(|e| format!("無法寫入腳本：{e}"))?;
    let _ = tokio::fs::remove_file(state_dir.join(REPORT_FILE)).await;
    let cmd = command(u, server, &script, r);
    let out = tokio::process::Command::new(&cmd[0])
        .args(&cmd[1..])
        .output()
        .await
        .map_err(|e| format!("無法啟動更新程序：{e}"))?;
    if !out.status.success() {
        return Err(format!("啟動更新程序失敗：{}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req() -> Request {
        Request {
            id: "0b5c2f9e-1d2a-4c3b-9e8f-7a6b5c4d3e2f".into(),
            commit: "2ac217f".into(),
            script_sha256: "a".repeat(64),
            agent_sha256: "b".repeat(64),
        }
    }

    // Info: (20261219 - Luphia) ADR 0051：參數會成為 unit 名稱與腳本參數，格式要嚴格
    #[test]
    fn validates_request_and_builds_command() {
        assert!(validate(&req()).is_ok());
        let mut bad = req();
        bad.id = "x; rm -rf /".into();
        assert!(validate(&bad).is_err());
        let mut bad = req();
        bad.agent_sha256 = "Z".repeat(64);
        assert!(validate(&bad).is_err());
        let cmd = command(
            &Upgrader::default(),
            "https://c.test",
            Path::new("/s/upgrade/runner-setup.sh"),
            &req(),
        );
        assert_eq!(cmd[0], "systemd-run");
        assert!(cmd.contains(&"--unit=caloud-upgrade-0b5c2f9e".to_string()));
        let tail: Vec<&str> = cmd.iter().skip(5).map(String::as_str).collect();
        assert_eq!(
            tail,
            [
                "/bin/bash",
                "/s/upgrade/runner-setup.sh",
                "upgrade",
                "--server",
                "https://c.test",
                "--id",
                "0b5c2f9e-1d2a-4c3b-9e8f-7a6b5c4d3e2f",
                "--commit",
                "2ac217f",
                "--expect",
                &"b".repeat(64)
            ]
        );
    }

    // Info: (20261219 - Luphia) ADR 0051：下載的腳本雜湊不符時不執行；相符時以啟動指令執行
    #[tokio::test]
    async fn verifies_script_before_launching() {
        let dir = std::env::temp_dir().join(format!("caloud-upgrade-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let body = b"#!/usr/bin/env bash\necho hi\n";
        // Info: (20261219 - Luphia) 假的 curl：輸出固定內容；假的啟動指令：記錄參數
        let curl = dir.join("curl");
        let src = dir.join("body");
        std::fs::write(&src, body).unwrap();
        std::fs::write(&curl, format!("#!/bin/sh\ncat {}\n", src.display())).unwrap();
        let launched = dir.join("launched");
        let launcher = dir.join("launch");
        std::fs::write(&launcher, format!("#!/bin/sh\necho \"$@\" > {}\n", launched.display())).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for p in [&curl, &launcher] {
                std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let u = Upgrader {
            curl: curl.display().to_string(),
            launcher: vec![launcher.display().to_string()],
        };
        let state = dir.join("state");
        let mut r = req();
        let err = start(&u, "https://c.test", &state, &r).await.unwrap_err();
        assert!(err.contains("雜湊不符"), "{err}");
        assert!(!launched.exists());
        r.script_sha256 = sha256_hex(body);
        std::fs::write(state.join(REPORT_FILE), r#"{"id":"old","status":"done","at":1}"#).unwrap();
        start(&u, "https://c.test", &state, &r).await.unwrap();
        let args = std::fs::read_to_string(&launched).unwrap();
        assert!(args.contains("upgrade --server https://c.test --id"), "{args}");
        assert_eq!(std::fs::read(state.join("upgrade/runner-setup.sh")).unwrap(), body);
        // Info: (20261219 - Luphia) 舊的結果在啟動時清除
        assert!(report(&state).is_none());
        std::fs::write(state.join(REPORT_FILE), r#"{"id":"x","status":"rolled_back","error":"e","at":2}"#).unwrap();
        assert_eq!(report(&state).unwrap().status, "rolled_back");
        write_session(&state, true).unwrap();
        let s: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(state.join(SESSION_FILE)).unwrap()).unwrap();
        assert_eq!(s["isolation"], true);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
