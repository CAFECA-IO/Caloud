use arc_swap::ArcSwap;
use caloud_core::model::{IpForward, Route};
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

/// Info: (20261219 - Luphia) 轉發目標
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upstream {
    /// Info: (20261219 - Luphia) HTTP：`http://host:port`；TLS 直通：`host:port`
    pub target: String,
    /// Info: (20261219 - Luphia) 經此 Runner 節點的通道（FR-OPS-09）
    pub node: Option<String>,
    /// Info: (20261219 - Luphia) 專案環境的執行中 commit：回應帶 `X-Caloud-Commit`（ADR 0023）
    pub commit: Option<String>,
    /// Info: (20261219 - Luphia) 專案已暫停：回 503（ADR 0026）
    pub paused: bool,
    /// Info: (20261219 - Luphia) Staging 休眠中：先喚醒（ADR 0032）
    pub sleeping: bool,
    /// Info: (20261219 - Luphia) 正在其他節點重建：回 503「服務搬移中」（ADR 0039）
    pub moving: bool,
    /// Info: (20261219 - Luphia) 遷移進度（FR-OPS-24）
    pub moving_progress: Option<caloud_core::model::MoveProgress>,
}

/// Info: (20261219 - Luphia) 同一個主機名稱多久內只通知一次喚醒（ADR 0032）
const WAKE_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

/// Info: (20261219 - Luphia) hostname → upstream，無鎖讀取
#[derive(Default, Clone)]
pub struct RouteTable {
    pub(crate) writers: crate::writer::Writers,
    // Info: (20261231 - Luphia) FR-OPS-48 Order database reads and publication across clones.
    reload_guard: Arc<tokio::sync::Mutex<()>>,
    traffic: TrafficMap,
    inner: Arc<ArcSwap<HashMap<String, Upstream>>>,
    /// Info: (20261219 - Luphia) TLS 直通：hostname → host:port（FR-DOM-09）
    passthrough: Arc<ArcSwap<HashMap<String, Upstream>>>,
    /// Info: (20261219 - Luphia) ACME HTTP-01：token → key authorization
    acme: Arc<ArcSwap<HashMap<String, String>>>,
    changed: Arc<tokio::sync::Notify>,
    /// Info: (20261219 - Luphia) 專屬 IP → 只服務這些主機名稱（ADR 0037）；不在表中的 IP 視為共用
    ip_rules: Arc<ArcSwap<HashMap<IpAddr, IpRule>>>,
    /// Info: (20261219 - Luphia) 專屬 IP 的 TCP port 轉發：監聽位址 → 目標（ADR 0041）
    forwards: Arc<ArcSwap<HashMap<SocketAddr, IpForward>>>,
    /// Info: (20261219 - Luphia) 轉接容器最近一次回報：（時間, 綁不上的位址）
    relay_report: Arc<std::sync::Mutex<Option<RelayReport>>>,
    /// Info: (20261219 - Luphia) 系統路由（例：管理介面網域，ADR 0017）：每次 `replace` 都一併載入
    fixed: Arc<ArcSwap<Vec<Route>>>,
    /// Info: (20261219 - Luphia) 每個主機名稱最近一次請求（Unix 秒，ADR 0032）
    last_seen: Arc<std::sync::Mutex<HashMap<String, i64>>>,
    /// Info: (20261219 - Luphia) 喚醒休眠的 staging：送出主機名稱（ADR 0032）
    waker: Arc<std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedSender<String>>>>,
    woken: Arc<std::sync::Mutex<HashMap<String, std::time::Instant>>>,
}

/// Info: (20261219 - Luphia) 轉接容器的回報：（時間, 綁不上的位址）
type RelayReport = (std::time::Instant, HashSet<SocketAddr>);

/// Info: (20261219 - Luphia) 專屬 IP 的規則：允許的主機名稱，以及沒有 SNI 時使用的主要網域（清單的第一個）
#[derive(Clone, Debug, Default)]
struct IpRule {
    hosts: HashSet<String>,
    primary: Option<String>,
}

// Info: (20261220 - Luphia) FR-OPS-39 每個 Runner 上游使用固定大小的回應時間直方圖。
type TrafficMap = Arc<std::sync::Mutex<HashMap<(String, String), Traffic>>>;
#[derive(Clone, Default)]
pub struct Traffic {
    pub errors: u64,
    pub bins: [u64; 22],
}
impl Traffic {
    const LIMITS: [u64; 22] = [
        1,
        2,
        5,
        10,
        20,
        30,
        50,
        75,
        100,
        125,
        150,
        200,
        250,
        350,
        500,
        750,
        1000,
        1500,
        2000,
        3000,
        5000,
        u64::MAX,
    ];
    pub fn record(&mut self, ms: u64, error: bool) {
        self.bins[Self::LIMITS.partition_point(|&v| v < ms)] += 1;
        self.errors += u64::from(error);
    }
    pub fn merge(&mut self, other: &Self) {
        self.errors += other.errors;
        for (v, count) in self.bins.iter_mut().zip(other.bins) {
            *v += count
        }
    }
    pub fn total(&self) -> u64 {
        self.bins.iter().sum()
    }
    pub fn p95(&self) -> Option<u64> {
        let mut count = (self.total() * 95).div_ceil(100);
        if count == 0 {
            return None;
        }
        for (n, bound) in self.bins.iter().zip(Self::LIMITS) {
            if count <= *n {
                return Some(bound.min(5001));
            }
            count -= n;
        }
        None
    }
}
impl RouteTable {
    pub(crate) fn observe(&self, node: &str, target: &str, ms: u64, error: bool) {
        self.traffic
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry((node.into(), target.into()))
            .or_default()
            .record(ms, error);
    }
    pub fn take_traffic(&self) -> HashMap<(String, String), Traffic> {
        std::mem::take(&mut *self.traffic.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Info: (20261219 - Luphia) HTTP 轉發目標的 base URL
    pub fn lookup(&self, host: &str) -> Option<String> {
        self.lookup_route(host).map(|u| u.target)
    }

    pub fn lookup_route(&self, host: &str) -> Option<Upstream> {
        self.inner.load().get(&normalize(host)).cloned()
    }

    /// Info: (20261219 - Luphia) FR-DOM-09：SNI 對應的直通目標
    pub fn lookup_passthrough(&self, sni: &str) -> Option<String> {
        self.lookup_passthrough_route(sni).map(|u| u.target)
    }

    pub fn lookup_passthrough_route(&self, sni: &str) -> Option<Upstream> {
        self.passthrough.load().get(&normalize(sni)).cloned()
    }

    /// Info: (20261219 - Luphia) 設定系統路由；之後的 `replace`／`reload` 都會包含
    pub fn set_fixed(&self, routes: Vec<Route>) {
        self.fixed.store(Arc::new(routes));
    }

    pub fn replace(&self, mut routes: Vec<Route>) {
        routes.extend(self.fixed.load().iter().cloned());
        let pass: HashMap<_, _> = routes
            .iter()
            .filter_map(|r| {
                r.passthrough.clone().map(|p| {
                    (
                        r.hostname.clone(),
                        Upstream {
                            target: p,
                            node: r.node.clone(),
                            commit: None,
                            paused: r.paused,
                            sleeping: r.sleeping,
                            moving: r.moving,
                            moving_progress: r.moving_progress,
                        },
                    )
                })
            })
            .collect();
        let map: HashMap<_, _> = routes
            .into_iter()
            .map(|r| {
                (
                    r.hostname,
                    Upstream {
                        target: r.upstream,
                        node: r.node,
                        commit: r.commit,
                        paused: r.paused,
                        sleeping: r.sleeping,
                        moving: r.moving,
                        moving_progress: r.moving_progress,
                    },
                )
            })
            .collect();
        tracing::info!(count = map.len(), passthrough = pass.len(), "route table reloaded");
        self.inner.store(Arc::new(map));
        self.passthrough.store(Arc::new(pass));
        self.changed.notify_one();
    }

    /// Info: (20261219 - Luphia) 從資料庫重新載入（網域、App 狀態變動後呼叫）
    pub async fn reload(&self, db: &caloud_core::db::Db) -> anyhow::Result<()> {
        let _guard = self.reload_guard.lock().await;
        self.writers.restore_holds(db).await?;
        self.replace(caloud_core::db::load_routes(db).await?);
        self.set_ip_rules(caloud_core::db::load_ip_rules(db).await?);
        self.set_forwards(caloud_core::db::load_ip_forwards(db).await?);
        Ok(())
    }

    /// Info: (20261219 - Luphia) 設定專屬 IP 的規則：`(位址, 允許的主機名稱)`，第一個主機名稱是主要網域；格式不對的位址略過
    pub fn set_ip_rules(&self, rules: Vec<(String, Vec<String>)>) {
        let map: HashMap<IpAddr, IpRule> = rules
            .into_iter()
            .filter_map(|(ip, hosts)| {
                Some((
                    ip.parse::<IpAddr>().ok()?.to_canonical(),
                    IpRule {
                        primary: hosts.first().map(|h| normalize(h)),
                        hosts: hosts.iter().map(|h| normalize(h)).collect(),
                    },
                ))
            })
            .collect();
        self.ip_rules.store(Arc::new(map));
    }

    /// Info: (20261219 - Luphia) FR-OPS-18：訪客連到的 IP 是專屬 IP 時，只服務分配對象的主機名稱。
    /// Info: (20261219 - Luphia) `dst` 為 None（不是經轉接容器進來）或不是專屬 IP 時不限制
    pub fn ip_allows(&self, dst: Option<IpAddr>, host: &str) -> bool {
        match dst.and_then(|ip| self.ip_rules.load().get(&ip.to_canonical()).cloned()) {
            Some(rule) => rule.hosts.contains(&normalize(host)),
            None => true,
        }
    }

    /// Info: (20261219 - Luphia) FR-OPS-18：連到專屬 IP 的 TLS 連線沒有 SNI 時，當作連到分配對象的主要網域（ADR 0037 §5）。
    /// Info: (20261219 - Luphia) 共用 IP、不是經轉接容器進來、或還沒分配時為 None
    pub fn ip_primary_host(&self, dst: Option<IpAddr>) -> Option<String> {
        self.ip_rules.load().get(&dst?.to_canonical())?.primary.clone()
    }

    /// Info: (20261219 - Luphia) 設定 TCP port 轉發表（FR-OPS-18，ADR 0041）
    pub fn set_forwards(&self, list: Vec<IpForward>) {
        self.forwards.store(Arc::new(list.into_iter().map(|f| (f.listen, f)).collect()));
    }

    /// Info: (20261219 - Luphia) 訪客連到 `dst`（專屬 IP 與 port）時的轉發設定
    pub fn lookup_forward(&self, dst: SocketAddr) -> Option<IpForward> {
        self.forwards
            .load()
            .get(&SocketAddr::new(dst.ip().to_canonical(), dst.port()))
            .cloned()
    }

    /// Info: (20261219 - Luphia) 轉接容器要監聽的位址（排序後）
    pub fn forward_listeners(&self) -> Vec<SocketAddr> {
        let mut v: Vec<SocketAddr> = self.forwards.load().keys().copied().collect();
        v.sort();
        v
    }

    /// Info: (20261219 - Luphia) 轉接容器取清單時回報綁不上的位址
    pub fn set_relay_report(&self, failed: HashSet<SocketAddr>) {
        *self.relay_report.lock().unwrap_or_else(|e| e.into_inner()) = Some((std::time::Instant::now(), failed));
    }

    /// Info: (20261219 - Luphia) 這個位址是否監聽中：轉接容器 15 秒內沒有回報時為 None
    pub fn forward_listening(&self, addr: SocketAddr) -> Option<bool> {
        let report = self.relay_report.lock().unwrap_or_else(|e| e.into_inner());
        let (at, failed) = report.as_ref()?;
        (at.elapsed() < std::time::Duration::from_secs(15)).then(|| !failed.contains(&addr))
    }

    pub fn acme_challenge(&self, token: &str) -> Option<String> {
        self.acme.load().get(token).cloned()
    }

    pub fn set_acme_challenge(&self, token: String, key_auth: String) {
        let mut m = (**self.acme.load()).clone();
        m.insert(token, key_auth);
        self.acme.store(Arc::new(m));
    }

    pub fn remove_acme_challenge(&self, token: &str) {
        let mut m = (**self.acme.load()).clone();
        m.remove(token);
        self.acme.store(Arc::new(m));
    }

    /// Info: (20261219 - Luphia) 記錄主機名稱收到請求（ADR 0032）
    pub fn touch(&self, host: &str) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or_default();
        self.last_seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(normalize(host), now);
    }

    /// Info: (20261219 - Luphia) 取出並清空請求時間
    pub fn take_last_seen(&self) -> HashMap<String, i64> {
        std::mem::take(&mut *self.last_seen.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Info: (20261219 - Luphia) 控制面接收喚醒通知的通道
    pub fn set_waker(&self, tx: tokio::sync::mpsc::UnboundedSender<String>) {
        *self.waker.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
    }

    /// Info: (20261219 - Luphia) 通知控制面喚醒；同一主機名稱 30 秒內只通知一次
    pub fn wake(&self, host: &str) {
        let host = normalize(host);
        {
            let mut w = self.woken.lock().unwrap_or_else(|e| e.into_inner());
            if w.get(&host).is_some_and(|t| t.elapsed() < WAKE_EVERY) {
                return;
            }
            w.insert(host.clone(), std::time::Instant::now());
        }
        if let Some(tx) = &*self.waker.lock().unwrap_or_else(|e| e.into_inner()) {
            let _ = tx.send(host);
        }
    }

    /// Info: (20261219 - Luphia) 路由表變動通知（憑證管理據此重新檢查，ADR 0016）
    pub fn changed(&self) -> Arc<tokio::sync::Notify> {
        self.changed.clone()
    }
}

fn normalize(host: &str) -> String {
    host.split(':').next().unwrap_or(host).trim_end_matches('.').to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Info: (20261219 - Luphia) FR-DOM-04
    // Info: (20261220 - Luphia) FR-OPS-39 上游 IP 可在不同節點重複，取樣後不重算。
    #[test]
    fn traffic_is_scoped_and_drained() {
        let routes = RouteTable::default();
        let target = "http://10.240.0.2:80";
        routes.observe("a", target, 24, false);
        routes.observe("b", target, 6500, true);
        let counts = routes.clone().take_traffic();
        assert_eq!(counts[&("a".into(), target.into())].errors, 0);
        assert_eq!(counts[&("b".into(), target.into())].p95(), Some(5001));
        assert!(routes.take_traffic().is_empty());
    }

    #[test]
    fn lookup_normalizes_host() {
        let t = RouteTable::default();
        t.replace(vec![Route {
            hostname: "app.example.com".into(),
            upstream: "http://x:80".into(),
            passthrough: Some("relay:443".into()),
            node: Some("n1".into()),
            commit: None,
            paused: false,
            sleeping: false,
            moving: false,
            moving_progress: None,
        }]);
        assert_eq!(t.lookup("App.Example.com:443").as_deref(), Some("http://x:80"));
        assert_eq!(t.lookup("app.example.com.").as_deref(), Some("http://x:80"));
        assert!(t.lookup("other.example.com").is_none());
        assert_eq!(t.lookup_passthrough("APP.example.com").as_deref(), Some("relay:443"));
        assert_eq!(t.lookup_route("app.example.com").unwrap().node.as_deref(), Some("n1"));
    }

    // Info: (20261219 - Luphia) ADR 0017：系統路由（管理介面網域）在每次重新載入後都保留
    // Info: (20261231 - Luphia) FR-OPS-48
    #[tokio::test]
    async fn cloned_routes_share_writer_order() {
        let table = RouteTable::default();
        let writer = table.reload_guard.lock().await;
        let other = table.clone();
        assert!(other.reload_guard.try_lock().is_err());
        assert!(other.lookup_route("empty.example").is_none());
        drop(writer);
        assert!(other.reload_guard.try_lock().is_ok());
    }

    #[test]
    fn fixed_routes_survive_reload() {
        let t = RouteTable::default();
        t.set_fixed(vec![Route {
            hostname: "caloud.cafeca.io".into(),
            upstream: "http://127.0.0.1:8080".into(),
            passthrough: None,
            node: None,
            commit: None,
            paused: false,
            sleeping: false,
            moving: false,
            moving_progress: None,
        }]);
        t.replace(vec![]);
        assert_eq!(t.lookup("caloud.cafeca.io").as_deref(), Some("http://127.0.0.1:8080"));
        t.replace(vec![Route {
            hostname: "a.example.com".into(),
            upstream: "http://a:80".into(),
            passthrough: None,
            node: None,
            commit: None,
            paused: false,
            sleeping: false,
            moving: false,
            moving_progress: None,
        }]);
        assert!(t.lookup("caloud.cafeca.io").is_some() && t.lookup("a.example.com").is_some());
    }

    // Info: (20261219 - Luphia) FR-OPS-18：專屬 IP 只服務分配對象；共用 IP 與未經轉接的連線不限制
    #[test]
    fn dedicated_ip_serves_only_its_hosts() {
        let t = RouteTable::default();
        t.set_ip_rules(vec![
            ("203.0.113.9".into(), vec!["App.Example.com".into()]),
            ("203.0.113.10".into(), vec![]),
            ("not-an-ip".into(), vec!["x".into()]),
        ]);
        let ip = |s: &str| Some(s.parse::<IpAddr>().unwrap());
        assert!(t.ip_allows(ip("203.0.113.9"), "app.example.com:443"));
        assert!(!t.ip_allows(ip("203.0.113.9"), "other.example.com"));
        assert!(
            !t.ip_allows(ip("203.0.113.10"), "app.example.com"),
            "還沒分配的專屬 IP 不服務任何網域"
        );
        assert!(t.ip_allows(ip("198.51.100.1"), "other.example.com"), "共用 IP");
        assert!(t.ip_allows(None, "other.example.com"));
        assert!(t.ip_allows(ip("::ffff:203.0.113.9"), "app.example.com"));
        // Info: (20261219 - Luphia) 沒有 SNI 時的主要網域
        assert_eq!(t.ip_primary_host(ip("203.0.113.9")).as_deref(), Some("app.example.com"));
        assert_eq!(t.ip_primary_host(ip("203.0.113.10")), None, "還沒分配");
        assert_eq!(t.ip_primary_host(ip("198.51.100.1")), None, "共用 IP");
        assert_eq!(t.ip_primary_host(None), None);
    }
}
