//! Info: (20261219 - Luphia) Runner 直連的專屬 IP（FR-OPS-19，[ADR 0042](../../../docs/adr/0042-runner-direct-ip.md)）。
//!
//! Info: (20261219 - Luphia) 控制面送來「這個節點應該有的直連 IP」完整清單，[`IpManager::apply`] 把主機調整成與清單一致：
//! Info: (20261219 - Luphia) - 對外介面加上位址（只移除自己加過的；位址原本就在網卡上時拒絕接管）
//! Info: (20261219 - Luphia) - `CALOUD-IP-DNAT`／`CALOUD-IP-FWD`：轉發表列出的 TCP／UDP port 轉進環境
//! Info: (20261219 - Luphia) - `CALOUD-IP-IN`：送到專屬 IP 的其他封包一律丟棄，主機自己的服務不會出現在專屬 IP 上
//! Info: (20261219 - Luphia) - `CALOUD-IP-SNAT`：環境的出站流量改用專屬 IP
//!
//! Info: (20261219 - Luphia) 與控制面失聯超過門檻時 [`IpManager::release_if_stale`] 移除位址與規則，避免環境搬走後兩台節點同時回應同一個 IP。
use caloud_core::agent::{IpReport, NodeIp};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::process::Command;

/// Info: (20261219 - Luphia) （表, chain, 掛載點）
const CHAINS: [(&str, &str, &str); 4] = [
    ("nat", "CALOUD-IP-DNAT", "PREROUTING"),
    ("nat", "CALOUD-IP-SNAT", "POSTROUTING"),
    ("filter", "CALOUD-IP-FWD", "DOCKER-USER"),
    ("filter", "CALOUD-IP-IN", "INPUT"),
];
/// Info: (20261219 - Luphia) 沒有收過清單時的釋放門檻（秒），與自動搬移的預設門檻相同
const DEFAULT_RELEASE_SECS: u64 = 300;
const REFUSE_EXISTING: &str = "這個位址已經在主機的網卡上，不是 Caloud 加的。為了不影響主機本身的連線，不會接管。";

/// Info: (20261219 - Luphia) 存在狀態目錄的紀錄：agent 自己加過的位址
#[derive(Debug, Default, Serialize, Deserialize)]
struct Saved {
    addresses: BTreeSet<String>,
    // Info: (20261229 - Luphia) FR-OPS-46 EIP 只擁有規則，不擁有網卡位址。
    #[serde(default)]
    mapped: BTreeSet<String>,
    #[serde(default)]
    release_after_secs: u64,
}

#[derive(Default)]
struct Inner {
    /// Info: (20261219 - Luphia) 最近一次套用的清單與結果：清單沒有變就不重跑指令
    last: Option<(Vec<NodeIp>, Vec<IpReport>)>,
    /// Info: (20261219 - Luphia) 最近一次收到控制面訊息的時間
    contact: Option<Instant>,
}

/// Info: (20261219 - Luphia) 管理節點上的直連 IP；clone 共用同一份狀態
#[derive(Clone)]
pub struct IpManager {
    pub ip_bin: String,
    pub iptables_bin: String,
    pub arping_bin: String,
    /// Info: (20261219 - Luphia) 對外介面；None 時用預設路由的介面
    pub iface: Option<String>,
    state_file: PathBuf,
    inner: Arc<Mutex<Inner>>,
    /// Info: (20261219 - Luphia) 同一時間只跑一次套用或釋放
    busy: Arc<tokio::sync::Mutex<()>>,
}

impl Default for IpManager {
    fn default() -> Self {
        Self::new(PathBuf::from("."), "ip".into(), "iptables".into())
    }
}

async fn run(bin: &str, args: &[&str]) -> Result<String, String> {
    let out = tokio::time::timeout(Duration::from_secs(15), Command::new(bin).args(args).kill_on_drop(true).output())
        .await
        .map_err(|_| format!("{bin} 逾時"))?
        .map_err(|e| format!("無法執行 {bin}：{e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Info: (20261219 - Luphia) 清單中格式正確的項目；位址與目標都必須是 IPv4，協定只能是 tcp／udp
fn check(ip: &NodeIp) -> Result<(), String> {
    ip.address.parse::<Ipv4Addr>().map_err(|_| "位址不是 IPv4。".to_string())?;
    if let Some(net) = &ip.egress_subnet {
        let ok = net
            .split_once('/')
            .is_some_and(|(a, p)| a.parse::<Ipv4Addr>().is_ok() && p.parse::<u8>().is_ok_and(|p| p <= 32));
        if !ok {
            return Err("出站網段格式錯誤。".into());
        }
    }
    if let Some(bind) = &ip.bind_address {
        if !bind.parse::<Ipv4Addr>().is_ok_and(|a| a.is_private())
            || ip.egress_subnet.is_some()
            || ip.ports.len() > 1
            || ip.ports.iter().any(|p| {
                p.protocol != "udp"
                    || p.port != 4720
                    || p.target_port != 4720
                    || !p
                        .target_ip
                        .parse::<Ipv4Addr>()
                        .is_ok_and(|a| matches!(a.octets(), [10, 240..=255, _, 2..=254]))
            })
        {
            return Err("EIP 僅支援私有 IPv4 與環境 UDP 4720。".into());
        }
    }
    for p in &ip.ports {
        if !matches!(p.protocol.as_str(), "tcp" | "udp") || p.target_ip.parse::<Ipv4Addr>().is_err() || p.port == 0 || p.target_port == 0 {
            return Err("轉發表格式錯誤。".into());
        }
    }
    Ok(())
}

/// Info: (20261219 - Luphia) 產生 iptables 規則（不含 `-w`）；每一項是一條指令的參數
pub fn rules(ips: &[NodeIp], iface: &str) -> Vec<Vec<String>> {
    let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let mut out = Vec::new();
    for ip in ips {
        // Info: (20261229 - Luphia) FR-OPS-46 AWS 已將 EIP 轉成 ENI 私址，禁止加整址 INPUT 或 SNAT。
        if let Some(bind) = &ip.bind_address {
            for p in &ip.ports {
                let to = format!("{}:4720", p.target_ip);
                out.push(v(&[
                    "-t",
                    "nat",
                    "-A",
                    "CALOUD-IP-DNAT",
                    "-i",
                    iface,
                    "-d",
                    bind,
                    "-p",
                    "udp",
                    "--dport",
                    "4720",
                    "-j",
                    "DNAT",
                    "--to-destination",
                    &to,
                ]));
                out.push(v(&[
                    "-A",
                    "CALOUD-IP-FWD",
                    "-i",
                    iface,
                    "-d",
                    &p.target_ip,
                    "-p",
                    "udp",
                    "--dport",
                    "4720",
                    "-m",
                    "conntrack",
                    "--ctstate",
                    "DNAT",
                    "--ctorigdst",
                    bind,
                    "--ctorigdstport",
                    "4720",
                    "-j",
                    "ACCEPT",
                ]));
            }
            continue;
        }
        let a = ip.address.as_str();
        for p in &ip.ports {
            let (port, tport) = (p.port.to_string(), p.target_port.to_string());
            let to = format!("{}:{}", p.target_ip, p.target_port);
            out.push(v(&[
                "-t",
                "nat",
                "-A",
                "CALOUD-IP-DNAT",
                "-d",
                a,
                "-p",
                &p.protocol,
                "--dport",
                &port,
                "-j",
                "DNAT",
                "--to-destination",
                &to,
            ]));
            // Info: (20261219 - Luphia) 只放行經過 DNAT、而且不是從環境介面進來的連線
            out.push(v(&[
                "-A",
                "CALOUD-IP-FWD",
                "!",
                "-i",
                "cld+",
                "-d",
                &p.target_ip,
                "-p",
                &p.protocol,
                "--dport",
                &tport,
                "-m",
                "conntrack",
                "--ctstate",
                "DNAT",
                "-j",
                "ACCEPT",
            ]));
        }
        out.push(v(&[
            "-A",
            "CALOUD-IP-IN",
            "-d",
            a,
            "-p",
            "icmp",
            "--icmp-type",
            "echo-request",
            "-j",
            "ACCEPT",
        ]));
        out.push(v(&["-A", "CALOUD-IP-IN", "-d", a, "-j", "DROP"]));
        if let Some(net) = &ip.egress_subnet {
            out.push(v(&[
                "-t",
                "nat",
                "-A",
                "CALOUD-IP-SNAT",
                "-s",
                net,
                "!",
                "-o",
                "cld+",
                "-j",
                "SNAT",
                "--to-source",
                a,
            ]));
        }
    }
    out
}

impl IpManager {
    pub fn new(state_dir: PathBuf, ip_bin: String, iptables_bin: String) -> Self {
        Self {
            ip_bin,
            iptables_bin,
            arping_bin: "arping".into(),
            iface: None,
            state_file: state_dir.join("ips.json"),
            inner: Arc::default(),
            busy: Arc::default(),
        }
    }

    fn load(&self) -> Saved {
        std::fs::read(&self.state_file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save(&self, s: &Saved) {
        if let Some(dir) = self.state_file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = std::fs::write(&self.state_file, serde_json::to_vec(s).unwrap_or_default()) {
            tracing::warn!(error = %e, "cannot save dedicated IP state");
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Info: (20261219 - Luphia) 收到控制面的任何訊息時呼叫
    pub fn touch(&self) {
        self.lock().contact = Some(Instant::now());
    }

    /// Info: (20261219 - Luphia) 對外介面：預設路由的介面
    async fn iface(&self) -> Result<String, String> {
        if let Some(i) = &self.iface {
            return Ok(i.clone());
        }
        let out = run(&self.ip_bin, &["-4", "-o", "route", "show", "default"]).await?;
        let mut words = out.split_whitespace();
        words
            .find(|w| *w == "dev")
            .and_then(|_| words.next())
            .map(str::to_string)
            .ok_or_else(|| "找不到預設路由的網路介面。".to_string())
    }

    /// Info: (20261219 - Luphia) 介面上現有的 IPv4 位址
    async fn present(&self, iface: &str) -> Result<BTreeSet<String>, String> {
        let out = run(&self.ip_bin, &["-4", "-o", "addr", "show", "dev", iface]).await?;
        Ok(out
            .lines()
            .filter_map(|l| {
                let mut w = l.split_whitespace();
                w.find(|x| *x == "inet")?;
                Some(w.next()?.split('/').next()?.to_string())
            })
            .collect())
    }

    async fn iptables(&self, args: &[&str]) -> Result<String, String> {
        let mut full = vec!["-w", "5"];
        full.extend_from_slice(args);
        run(&self.iptables_bin, &full).await
    }

    /// Info: (20261219 - Luphia) 建立四條 chain 並掛上（已存在就沿用），然後清空
    async fn reset_chains(&self) -> Result<(), String> {
        for (table, chain, parent) in CHAINS {
            let _ = self.iptables(&["-t", table, "-N", chain]).await;
            if parent == "DOCKER-USER" {
                let _ = self.iptables(&["-t", table, "-N", parent]).await;
            }
            if self.iptables(&["-t", table, "-C", parent, "-j", chain]).await.is_err() {
                self.iptables(&["-t", table, "-I", parent, "1", "-j", chain]).await?;
            }
            self.iptables(&["-t", table, "-F", chain]).await?;
        }
        Ok(())
    }

    /// Info: (20261219 - Luphia) 把主機調整成與 `desired` 一致，回傳每個位址的結果
    pub async fn apply(&self, release_after_secs: u64, desired: Vec<NodeIp>) -> Vec<IpReport> {
        let _busy = self.busy.lock().await;
        self.touch();
        if let Some((last, reports)) = &self.lock().last {
            if *last == desired && !desired.iter().any(|d| d.bind_address.is_some()) {
                return reports.clone();
            }
        }
        let mut saved = self.load();
        saved.release_after_secs = release_after_secs;
        // Info: (20261219 - Luphia) 沒有直連 IP、也從來沒有加過：不碰主機的網路設定
        if desired.is_empty() && saved.addresses.is_empty() && saved.mapped.is_empty() {
            self.lock().last = Some((desired, Vec::new()));
            return Vec::new();
        }
        // Info: (20261229 - Luphia) FR-OPS-46 即使預設路由已消失，也要能撤銷只含映射的清單。
        if desired.is_empty() && saved.addresses.is_empty() {
            self.release_locked(saved).await;
            return Vec::new();
        }
        let fail_all = |e: String| -> Vec<IpReport> {
            desired
                .iter()
                .map(|d| IpReport {
                    address: d.address.clone(),
                    ok: false,
                    error: Some(e.clone()),
                })
                .collect()
        };
        let iface = match self.iface().await {
            Ok(i) => i,
            Err(e) => return fail_all(e),
        };
        let present = match self.present(&iface).await {
            Ok(p) => p,
            Err(e) => return fail_all(format!("讀取網路介面 {iface} 失敗：{e}")),
        };
        // Info: (20261219 - Luphia) 移除自己加過、清單裡已經沒有的位址
        let wanted: BTreeSet<&str> = desired
            .iter()
            .filter(|d| d.bind_address.is_none())
            .map(|d| d.address.as_str())
            .collect();
        for a in saved.addresses.clone() {
            if wanted.contains(a.as_str()) {
                continue;
            }
            if present.contains(&a) {
                if let Err(e) = run(&self.ip_bin, &["addr", "del", &format!("{a}/32"), "dev", &iface]).await {
                    tracing::warn!(address = %a, error = %e, "cannot remove dedicated IP");
                    continue;
                }
                tracing::info!(address = %a, %iface, "dedicated IP removed");
            }
            saved.addresses.remove(&a);
        }
        let mut reports = Vec::with_capacity(desired.len());
        let mut active = Vec::new();
        for d in &desired {
            let result = async {
                check(d)?;
                if let Some(bind) = &d.bind_address {
                    if !present.contains(bind)
                        || saved.addresses.contains(bind)
                        || wanted.contains(bind.as_str())
                        || present.contains(&d.address)
                    {
                        return Err(format!("EIP 必須對應 {iface} 既有且未受管理的私址 {bind}。"));
                    }
                    return Ok(());
                }
                if present.contains(&d.address) {
                    if !saved.addresses.contains(&d.address) {
                        return Err(REFUSE_EXISTING.to_string());
                    }
                    return Ok(());
                }
                run(&self.ip_bin, &["addr", "add", &format!("{}/32", d.address), "dev", &iface])
                    .await
                    .map_err(|e| format!("無法把位址加到 {iface}：{e}"))?;
                saved.addresses.insert(d.address.clone());
                tracing::info!(address = %d.address, %iface, "dedicated IP added");
                // Info: (20261219 - Luphia) 通知同網段的設備位址換了主機；沒有 arping 時略過
                let _ = run(&self.arping_bin, &["-U", "-c", "3", "-I", &iface, &d.address]).await;
                Ok(())
            }
            .await;
            match result {
                Ok(()) => active.push(d.clone()),
                Err(e) => reports.push(IpReport {
                    address: d.address.clone(),
                    ok: false,
                    error: Some(e),
                }),
            }
        }
        let mapped: BTreeSet<_> = active
            .iter()
            .filter(|d| d.bind_address.is_some())
            .map(|d| d.address.clone())
            .collect();
        saved.mapped.extend(mapped.iter().cloned());
        self.save(&saved);
        let fw = async {
            self.reset_chains().await?;
            for r in rules(&active, &iface) {
                let args: Vec<&str> = r.iter().map(String::as_str).collect();
                self.iptables(&args).await?;
            }
            Ok::<(), String>(())
        }
        .await;
        if fw.is_ok() {
            saved.mapped = mapped;
            self.save(&saved);
        }
        for d in &active {
            reports.push(IpReport {
                address: d.address.clone(),
                ok: fw.is_ok(),
                error: fw.as_ref().err().map(|e| format!("防火牆規則設定失敗：{e}")),
            });
        }
        // Info: (20261219 - Luphia) 只有全部成功才記住，否則下次收到同一份清單時重試
        if fw.is_ok() && reports.iter().all(|r| r.ok) && saved.addresses.iter().all(|a| wanted.contains(a.as_str())) {
            self.lock().last = Some((desired, reports.clone()));
        } else {
            self.lock().last = None;
        }
        reports
    }

    /// Info: (20261219 - Luphia) 移除自己加過的位址並清空規則；回傳移除的位址
    pub async fn release_all(&self) -> Vec<String> {
        let _busy = self.busy.lock().await;
        self.release_locked(self.load()).await
    }

    async fn release_locked(&self, mut saved: Saved) -> Vec<String> {
        if saved.addresses.is_empty() && saved.mapped.is_empty() {
            return Vec::new();
        }
        let mut gone = Vec::new();
        if let Ok(iface) = self.iface().await {
            for a in saved.addresses.clone() {
                // Info: (20261219 - Luphia) 已經不在介面上（例如主機重開機）也視為移除
                // Info: (20261229 - Luphia) FR-OPS-19 保留未確認移除的位址供下次重試。
                if let Err(error) = run(&self.ip_bin, &["addr", "del", &format!("{a}/32"), "dev", &iface]).await {
                    if !self.present(&iface).await.is_ok_and(|ips| !ips.contains(&a)) {
                        tracing::warn!(address = %a, %error, "dedicated IP release unconfirmed");
                        continue;
                    }
                }
                saved.addresses.remove(&a);
                gone.push(a);
            }
        }
        let mut cleared = true;
        for (table, chain, _) in CHAINS {
            if self.iptables(&["-t", table, "-F", chain]).await.is_err() {
                cleared = false;
            }
        }
        if cleared {
            gone.extend(std::mem::take(&mut saved.mapped));
        }
        self.save(&saved);
        self.lock().last = None;
        gone
    }

    /// Info: (20261219 - Luphia) 與控制面失聯超過門檻時釋放（ADR 0042 §5）。`since_start`：agent 啟動到現在的時間，
    /// Info: (20261219 - Luphia) 啟動後還沒有連上過控制面時以它計算
    pub async fn release_if_stale(&self, since_start: Duration) -> Vec<String> {
        let saved = self.load();
        if saved.addresses.is_empty() && saved.mapped.is_empty() {
            return Vec::new();
        }
        let limit = Duration::from_secs(match saved.release_after_secs {
            0 => DEFAULT_RELEASE_SECS,
            n => n,
        });
        let silent = self.lock().contact.map_or(since_start, |t| t.elapsed());
        if silent < limit {
            return Vec::new();
        }
        let gone = self.release_all().await;
        if !gone.is_empty() {
            tracing::warn!(addresses = ?gone, secs = silent.as_secs(), "lost contact with the control plane; dedicated IPs released");
        }
        gone
    }

    /// Info: (20261219 - Luphia) 背景檢查：每 5 秒看一次是否該釋放
    pub fn spawn_watchdog(&self) {
        let (me, start) = (self.clone(), Instant::now());
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(5)).await;
                me.release_if_stale(start.elapsed()).await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use caloud_core::agent::IpPort;
    use std::os::unix::fs::PermissionsExt;

    /// Info: (20261219 - Luphia) 替身指令：記錄參數；`ip addr show` 與 `route show` 回應固定內容；`fail` 檔存在時 iptables 的 -A 失敗
    fn manager(dir: &std::path::Path, addrs: &str) -> IpManager {
        std::fs::create_dir_all(dir).unwrap();
        let script = |name: &str, body: &str| {
            let p = dir.join(name);
            std::fs::write(
                &p,
                format!("#!/bin/sh\necho \"$*\" >> '{}'\n{body}\n", dir.join("cmd.log").display()),
            )
            .unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p.display().to_string()
        };
        std::fs::write(dir.join("addrs"), addrs).unwrap();
        let ip = script(
            "ip",
            &format!(
                "case \"$*\" in *'route show default') echo 'default via 211.22.118.145 dev eno1 proto static';; *'addr show dev eno1') cat '{a}';; \
                 'addr add '*) echo \"2: eno1    inet $3 scope global eno1\" >> '{a}';; 'addr del '*) [ -f '{a}.busy' ] && exit 2; grep -v \" $3 \" '{a}' > '{a}.n'; mv '{a}.n' '{a}';; esac; exit 0",
                a = dir.join("addrs").display()
            ),
        );
        let ipt = script(
            "iptables",
            &format!(
                "case \"$*\" in *' -C '*) exit 1;; *' -A '*) [ -e '{}' ] && {{ echo 'Bad rule' >&2; exit 2; }};; esac; exit 0",
                dir.join("fail").display()
            ),
        );
        let mut m = IpManager::new(dir.to_path_buf(), ip, ipt);
        m.arping_bin = script("arping", "exit 0");
        m
    }

    fn log(dir: &std::path::Path) -> String {
        let s = std::fs::read_to_string(dir.join("cmd.log")).unwrap_or_default();
        let _ = std::fs::remove_file(dir.join("cmd.log"));
        s
    }

    fn sample() -> NodeIp {
        NodeIp {
            address: "211.22.118.147".into(),
            bind_address: None,
            env_id: "abcdef12".into(),
            egress_subnet: Some("10.240.3.0/24".into()),
            ports: vec![
                IpPort {
                    protocol: "tcp".into(),
                    port: 5432,
                    target_ip: "10.240.3.12".into(),
                    target_port: 5432,
                },
                IpPort {
                    protocol: "udp".into(),
                    port: 7842,
                    target_ip: "10.240.3.10".into(),
                    target_port: 7000,
                },
            ],
        }
    }

    const HOST: &str = "2: eno1    inet 211.22.118.146/29 brd 211.22.118.151 scope global eno1\n";

    // Info: (20261219 - Luphia) FR-OPS-19：DNAT、只放行 DNAT 過的連線、其餘 port 丟棄、出站 SNAT
    #[test]
    fn generates_rules() {
        let r: Vec<String> = rules(&[sample()], "eno1").iter().map(|x| x.join(" ")).collect();
        assert_eq!(
            r,
            [
                "-t nat -A CALOUD-IP-DNAT -d 211.22.118.147 -p tcp --dport 5432 -j DNAT --to-destination 10.240.3.12:5432",
                "-A CALOUD-IP-FWD ! -i cld+ -d 10.240.3.12 -p tcp --dport 5432 -m conntrack --ctstate DNAT -j ACCEPT",
                "-t nat -A CALOUD-IP-DNAT -d 211.22.118.147 -p udp --dport 7842 -j DNAT --to-destination 10.240.3.10:7000",
                "-A CALOUD-IP-FWD ! -i cld+ -d 10.240.3.10 -p udp --dport 7000 -m conntrack --ctstate DNAT -j ACCEPT",
                "-A CALOUD-IP-IN -d 211.22.118.147 -p icmp --icmp-type echo-request -j ACCEPT",
                "-A CALOUD-IP-IN -d 211.22.118.147 -j DROP",
                "-t nat -A CALOUD-IP-SNAT -s 10.240.3.0/24 ! -o cld+ -j SNAT --to-source 211.22.118.147",
            ]
        );
        let mut plain = sample();
        plain.egress_subnet = None;
        plain.ports.clear();
        assert_eq!(rules(&[plain], "eno1").len(), 2, "沒有轉發也沒有出站：只剩丟棄規則");
    }

    // Info: (20261219 - Luphia) FR-OPS-19：加位址、建立 chain 與規則；清單不變不重跑；清單變空時移除位址並清空規則
    #[tokio::test]
    async fn applies_and_removes_addresses() {
        let dir = std::env::temp_dir().join(format!("caloud-ips-apply-{}", std::process::id()));
        let m = manager(&dir, HOST);
        // Info: (20261219 - Luphia) 沒有直連 IP、也沒有加過：不碰主機
        assert!(m.apply(300, vec![]).await.is_empty());
        assert_eq!(log(&dir), "");

        let reports = m.apply(300, vec![sample()]).await;
        assert_eq!(
            reports,
            [IpReport {
                address: "211.22.118.147".into(),
                ok: true,
                error: None
            }]
        );
        let l = log(&dir);
        assert!(l.contains("addr add 211.22.118.147/32 dev eno1"), "{l}");
        assert!(l.contains("-U -c 3 -I eno1 211.22.118.147"), "gratuitous ARP：{l}");
        for (table, chain, parent) in CHAINS {
            assert!(l.contains(&format!("-w 5 -t {table} -I {parent} 1 -j {chain}")), "{chain}: {l}");
            assert!(l.contains(&format!("-w 5 -t {table} -F {chain}")), "{chain}: {l}");
        }
        assert!(
            l.contains("--to-destination 10.240.3.12:5432") && l.contains("--to-source 211.22.118.147"),
            "{l}"
        );
        // Info: (20261219 - Luphia) 同一份清單：直接回傳上次的結果
        assert_eq!(m.apply(300, vec![sample()]).await, reports);
        assert_eq!(log(&dir), "");
        // Info: (20261219 - Luphia) 轉發表改變：位址不重加，只重建規則
        let mut changed = sample();
        changed.ports.pop();
        assert!(m.apply(300, vec![changed]).await[0].ok);
        let l = log(&dir);
        assert!(!l.contains("addr add") && !l.contains("7842") && l.contains("5432"), "{l}");
        // Info: (20261219 - Luphia) 清單變空：移除自己加的位址，主機原本的位址不動
        assert!(m.apply(300, vec![]).await.is_empty());
        let l = log(&dir);
        assert!(
            l.contains("addr del 211.22.118.147/32 dev eno1") && !l.contains("211.22.118.146"),
            "{l}"
        );
        assert!(l.contains("-F CALOUD-IP-DNAT") && !l.contains(" -A "), "{l}");
        assert_eq!(std::fs::read_to_string(dir.join("addrs")).unwrap(), HOST);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Info: (20261219 - Luphia) ADR 0042：不接管主機原有的位址；格式不對的項目與規則失敗都如實回報，下次重試
    #[tokio::test]
    async fn refuses_host_addresses_and_reports_failures() {
        let dir = std::env::temp_dir().join(format!("caloud-ips-refuse-{}", std::process::id()));
        let m = manager(&dir, HOST);
        let mut host = sample();
        host.address = "211.22.118.146".into();
        let mut bad = sample();
        bad.address = "211.22.118.148".into();
        bad.ports[0].protocol = "sctp; rm -rf /".into();
        let reports = m.apply(300, vec![host, bad]).await;
        assert!(
            !reports[0].ok && reports[0].error.as_deref() == Some(REFUSE_EXISTING),
            "{reports:?}"
        );
        assert!(
            !reports[1].ok && reports[1].error.as_deref() == Some("轉發表格式錯誤。"),
            "{reports:?}"
        );
        let l = log(&dir);
        assert!(
            !l.contains("addr add") && !l.contains("211.22.118.146 ") && !l.contains("sctp"),
            "{l}"
        );

        std::fs::write(dir.join("fail"), "").unwrap();
        let reports = m.apply(300, vec![sample()]).await;
        assert!(
            !reports[0].ok && reports[0].error.as_deref().unwrap().contains("Bad rule"),
            "{reports:?}"
        );
        log(&dir);
        std::fs::remove_file(dir.join("fail")).unwrap();
        // Info: (20261219 - Luphia) 失敗後同一份清單會重試
        assert!(m.apply(300, vec![sample()]).await[0].ok);
        assert!(log(&dir).contains(" -A CALOUD-IP-IN"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Info: (20261219 - Luphia) FR-OPS-19：與控制面失聯超過門檻時自行釋放；重新啟動後依狀態檔判斷
    #[tokio::test]
    async fn releases_after_losing_contact() {
        let dir = std::env::temp_dir().join(format!("caloud-ips-release-{}", std::process::id()));
        let m = manager(&dir, HOST);
        assert!(m.apply(120, vec![sample()]).await[0].ok);
        log(&dir);
        // Info: (20261219 - Luphia) 剛收到訊息：不釋放
        assert!(m.release_if_stale(Duration::from_secs(9999)).await.is_empty());
        assert_eq!(log(&dir), "");
        // Info: (20261219 - Luphia) agent 重新啟動（沒有聯絡紀錄），啟動後 60 秒還在門檻內
        // Info: (20261229 - Luphia) FR-OPS-19 模擬重啟時保留原指令與介面，僅重建程序狀態。
        let mut restarted = IpManager::new(dir.clone(), m.ip_bin.clone(), m.iptables_bin.clone());
        restarted.arping_bin = m.arping_bin.clone();
        assert!(restarted.release_if_stale(Duration::from_secs(60)).await.is_empty());
        // Info: (20261219 - Luphia) 超過門檻（清單帶來的 120 秒）：移除位址並清空規則
        std::fs::write(dir.join("addrs.busy"), "").unwrap();
        assert!(restarted.release_if_stale(Duration::from_secs(120)).await.is_empty());
        assert!(restarted.load().addresses.contains("211.22.118.147"));
        std::fs::remove_file(dir.join("addrs.busy")).unwrap();
        log(&dir);
        assert_eq!(restarted.release_if_stale(Duration::from_secs(121)).await, ["211.22.118.147"]);
        let l = log(&dir);
        assert!(
            l.contains("addr del 211.22.118.147/32 dev eno1") && l.contains("-F CALOUD-IP-SNAT"),
            "{l}"
        );
        assert_eq!(std::fs::read_to_string(dir.join("addrs")).unwrap(), HOST);
        // Info: (20261219 - Luphia) 已經釋放：不再動作；重新連線後依清單重建
        assert!(restarted.release_if_stale(Duration::from_secs(9999)).await.is_empty());
        assert!(restarted.apply(120, vec![sample()]).await[0].ok);
        assert!(log(&dir).contains("addr add 211.22.118.147/32"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Info: (20261229 - Luphia) FR-OPS-46 驗證既有 ENI、限定轉送、重啟失聯釋放與一般收回。
    #[tokio::test]
    async fn eip_never_owns_host_addresses() {
        let dir = std::env::temp_dir().join(format!("caloud-eip-{}", std::process::id()));
        let eni = "2: eno1 inet 10.171.0.197/24 scope global eno1";
        let m = manager(&dir, eni);
        let mut ip = sample();
        ip.bind_address = Some("10.171.0.197".into());
        assert!(check(&ip).is_err());
        ip.egress_subnet = None;
        ip.ports.remove(0);
        assert!(check(&ip).is_err());
        ip.ports[0].port = 4720;
        ip.ports[0].target_port = 4720;
        assert!(m.apply(60, vec![ip.clone()]).await[0].ok);
        let cmds = log(&dir);
        assert!(cmds.contains("CALOUD-IP-DNAT -i eno1 -d 10.171.0.197 -p udp --dport 4720 -j DNAT --to-destination 10.240.3.10:4720"));
        assert!(cmds.contains("--ctorigdst 10.171.0.197 --ctorigdstport 4720"));
        for bad in ["addr add", "addr del", "-A CALOUD-IP-IN", "-A CALOUD-IP-SNAT", "211.22.118.147"] {
            assert!(!cmds.contains(bad));
        }
        let m = manager(&dir, eni);
        assert_eq!(m.release_if_stale(Duration::from_secs(61)).await, vec![ip.address.clone()]);
        let cmds = log(&dir);
        assert!(cmds.contains("-F CALOUD-IP-DNAT") && !cmds.contains("addr del"));
        assert!(m.apply(60, vec![ip.clone()]).await[0].ok);
        let mut offline = m.clone();
        offline.ip_bin = "/nonexistent/ip".into();
        offline.apply(60, vec![]).await;
        assert!(m.load().mapped.is_empty());
        std::fs::write(dir.join("addrs"), HOST).unwrap();
        assert!(!m.apply(60, vec![ip]).await[0].ok);
        assert!(!log(&dir).contains("addr del"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
