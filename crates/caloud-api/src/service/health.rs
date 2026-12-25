//! Info: (20261225 - Luphia) FR-OPS-40 依當次部署的服務清單合併副本。歷史缺口不以現在資料補值。
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

#[derive(Default)]
struct Slot {
    n: u32,
    worst: u8,
    first: Option<i64>,
    last: Option<i64>,
    reason: &'static str,
    peak: Option<f64>,
    revision: Option<String>,
    mixed: bool,
}
const LABEL: [&str; 4] = ["unknown", "healthy", "degraded", "down"];
impl Slot {
    fn record(&mut self, at: i64, status: u8, why: &'static str, memory: Option<f64>, rev: Option<&str>) {
        if status == 0 {
            return;
        }
        if self.n == 0 {
            self.revision = rev.map(str::to_string)
        } else if self.revision.as_deref() != rev {
            self.mixed = true
        }
        self.n += 1;
        if status >= self.worst {
            self.reason = why;
            self.worst = status
        }
        if status > 1 {
            self.first.get_or_insert(at);
            self.last = Some(at)
        }
        if let Some(x) = memory {
            self.peak = Some(self.peak.unwrap_or(0.).max(x))
        }
    }
    fn value(&self, expected: i64) -> Value {
        let coverage = (i64::from(self.n) * 100 / expected).min(100);
        let status = if coverage < 80 && self.worst < 2 { 0 } else { self.worst };
        json!({"health":LABEL[status as usize],"samples":self.n,"coverage":coverage,"first":self.first,"last":self.last,
            "reason":if status==0{"樣本不足"}else{self.reason},"peak":self.peak,"revision":self.revision,"mixed":self.mixed})
    }
}
#[derive(Default)]
struct Series {
    slots: [Slot; 24],
    last: i64,
    current: u8,
    reason: &'static str,
    cpu: Option<f64>,
    memory: Option<f64>,
    recent: Vec<f64>,
    transitions: std::collections::VecDeque<Value>,
}
#[derive(Default)]
pub(super) struct Matrix {
    rows: BTreeMap<String, Series>,
    counters: HashMap<String, u64>,
}
#[derive(Default)]
struct Reading {
    status: u8,
    reason: &'static str,
    cpu: Option<f64>,
    mem: Option<f64>,
    count: usize,
    running: usize,
}
impl Reading {
    fn add(&mut self, c: &Value, restart: bool) {
        self.count += 1;
        let running = c["state"] == "running";
        self.running += usize::from(running && c["health"] != "unhealthy" && c["oom"] != true);
        let (status, reason) = if c["oom"] == true {
            (3, "記憶體耗盡")
        } else if !running {
            (3, "容器未運行")
        } else if c["health"] == "unhealthy" {
            (3, "容器健康檢查失敗")
        } else if c["health"] == "starting" {
            (2, "容器啟動中")
        } else if restart {
            (2, "容器重新啟動")
        } else {
            (1, "程序運行中")
        };
        if status >= self.status {
            self.status = status;
            self.reason = reason
        }
        if let Some(x) = c["cpu"].as_f64() {
            self.cpu = Some(self.cpu.unwrap_or(0.) + x)
        }
        if let Some(x) = c["memory"].as_f64() {
            self.mem = Some(self.mem.unwrap_or(0.).max(x))
        }
    }
}
impl Matrix {
    pub fn sample(&mut self, at: i64, slot: usize, revision: Option<&str>, entry: u8, stats: &Value, recent: bool) {
        let mut map = BTreeMap::<&str, Reading>::new();
        if let Some(expected) = stats["expected"].as_array() {
            for service in expected.iter().filter_map(Value::as_str) {
                self.rows.entry(service.to_string()).or_default();
            }
        }
        if let Some(items) = stats["containers"].as_array() {
            for service in stats["expected"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                map.entry(service).or_default();
            }
            for c in items {
                let Some(service) = c["service"].as_str().filter(|s| !s.is_empty()) else {
                    continue;
                };
                let id = c["id"].as_str().or(c["name"].as_str()).unwrap_or_default();
                let n = c["restarts"].as_u64().unwrap_or_default();
                let restart = self.counters.insert(id.into(), n).is_some_and(|old| old < n);
                map.entry(service).or_default().add(c, restart);
            }
        }
        map.insert(
            "",
            Reading {
                status: entry,
                reason: match entry {
                    3 => "入口連續探測失敗",
                    2 => "入口探測或流量異常",
                    _ => "入口可達",
                },
                ..Default::default()
            },
        );
        for (name, mut r) in map {
            if !name.is_empty() {
                if r.count == 0 {
                    r.status = 3;
                    r.reason = "缺少預期服務"
                } else if r.status == 3 && r.running > 0 && r.count > 1 {
                    r.status = 2
                }
            }
            let row = self.rows.entry(name.into()).or_default();
            row.slots[slot].record(at, r.status, r.reason, r.mem, revision);
            if row.current != r.status && (row.last != 0 || r.status > 1) {
                if row.transitions.len() >= 100 {
                    row.transitions.pop_front();
                }
                row.transitions
                    .push_back(json!({"at":at,"health":LABEL[r.status as usize],"reason":r.reason,"revision":revision}));
            }
            row.current = r.status;
            row.last = at;
            row.cpu = r.cpu;
            row.memory = r.mem;
            row.reason = r.reason;
            if let Some(x) = r.mem.filter(|_| recent) {
                row.recent.push(x)
            }
        }
    }
    pub fn finish(self, expected: i64, latest: i64) -> Value {
        Value::Array(self.rows.into_iter().map(|(name,row)|{
            let fresh=latest>0 && row.last==latest;
            let cells=row.slots.iter().map(|s|s.value(expected)).collect::<Vec<_>>();
            let peak=row.recent.iter().copied().reduce(f64::max);
            json!({"service":(!name.is_empty()).then_some(name),"current":if fresh{LABEL[row.current as usize]}else{"unknown"},
                "last":row.last,"transitions":row.transitions,"reason":if fresh{row.reason}else{"無最新樣本"},"cpu":row.cpu.filter(|_|fresh),"memory":row.memory.filter(|_|fresh),
                "recent_peak":peak.filter(|_|fresh),"recent_count":row.recent.len(),"cells":cells})
        }).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_outages_missing_samples_and_restarts() {
        let mut matrix = Matrix::default();
        let stats = json!({"expected":["web","db"],"containers":[{"service":"web","name":"a","restarts":0,"state":"running","memory":92.0},{"service":"web","name":"b","state":"running"}]});
        matrix.sample(30, 0, Some("a"), 1, &stats, true);
        let mut changed = stats.clone();
        changed["containers"][0]["restarts"] = json!(1);
        matrix.sample(60, 0, Some("b"), 3, &changed, true);
        matrix.sample(90, 0, Some("b"), 1, &stats, true);
        let result = matrix.finish(5, 90);
        assert_eq!(result[0]["cells"][0]["health"], "down");
        assert_eq!(result[1]["current"], "down");
        assert_eq!(result[2]["cells"][0]["health"], "degraded");
        assert_eq!(result[2]["cells"][0]["samples"], 3);
        assert_eq!(result[2]["cells"][0]["mixed"], true);
        assert_eq!(result[2]["cells"][1]["health"], "unknown");
        assert_eq!(result[2]["current"], "healthy");
        assert_eq!(result[2]["transitions"][1]["health"], "healthy");
        assert_eq!(result[2]["recent_count"], 3);
    }
    #[test]
    fn sparse_and_stale_are_unknown() {
        let mut m = Matrix::default();
        m.sample(30, 0, None, 1, &json!({"expected":["web"]}), false);
        let r = m.finish(5, 0);
        assert_eq!(r[0]["cells"][0]["health"], "unknown");
        assert_eq!(r[0]["current"], "unknown");
        assert_eq!(r[1]["current"], "unknown");
        assert_eq!(r[1]["cells"][0]["samples"], 0);
    }
}
