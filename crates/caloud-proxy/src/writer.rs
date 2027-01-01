//! Info: (20270101 - Luphia) FR-DOM-04、FR-ENV-26 同一 Runner 上游的所有別名共用排空與有界等候。
use crate::{RouteTable, Upstream};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{watch, Notify, Semaphore};
use tokio::time::timeout;

type Target = (String, String);
const MAX_WAITING: usize = 256;
const QUEUE_TIME: Duration = Duration::from_secs(90);

#[derive(Clone, Default)]
pub(crate) struct Writers(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    holds: HashSet<Target>,
    entries: HashMap<Target, Entry>,
}
#[derive(Default)]
struct Entry {
    active: usize,
    gate: Option<Arc<Gate>>,
}
struct Gate {
    id: String,
    empty: Notify,
    done: watch::Sender<Option<String>>,
    places: Semaphore,
}

impl Writers {
    // Info: (20270101 - Luphia) FR-ENV-26 重啟後沒有原排空工作時，仍禁止將請求送往未確認恢復的寫入者。
    pub async fn restore_holds(&self, db: &caloud_core::db::Db) -> anyhow::Result<()> {
        let holds = caloud_core::db::writer_holds(db).await?;
        self.0.lock().unwrap_or_else(|e| e.into_inner()).holds = holds.into_iter().collect();
        Ok(())
    }
}

pub(crate) struct InFlight {
    registry: Writers,
    key: Target,
}
impl Drop for InFlight {
    fn drop(&mut self) {
        let mut state = self.registry.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = state.entries.get_mut(&self.key) {
            entry.active -= 1;
            if entry.active == 0 {
                if let Some(gate) = &entry.gate {
                    gate.empty.notify_one()
                } else {
                    state.entries.remove(&self.key);
                }
            }
        }
    }
}

impl RouteTable {
    /// Info: (20270101 - Luphia) FR-ENV-26 控制面只可對已核對歸屬的部署呼叫。逾時前保留隔離直至明確回復。
    pub async fn drain_writer(&self, node: &str, target: &str, id: &str, limit: Duration) -> bool {
        let key = (node.to_owned(), target.to_owned());
        let gate = Arc::new(Gate {
            id: id.to_owned(),
            empty: Notify::new(),
            done: watch::channel(None).0,
            places: Semaphore::new(MAX_WAITING),
        });
        let busy = {
            let mut state = self.writers.0.lock().unwrap_or_else(|e| e.into_inner());
            if id.is_empty() || state.entries.values().any(|entry| entry.gate.as_ref().is_some_and(|g| g.id == id)) {
                return false;
            }
            let entry = state.entries.entry(key).or_default();
            if entry.gate.is_some() {
                return false;
            }
            entry.gate = Some(gate.clone());
            entry.active != 0
        };
        !busy || timeout(limit, gate.empty.notified()).await.is_ok()
    }

    pub fn release_writer(&self, node: &str, id: &str, verified_target: &str) {
        let mut state = self.writers.0.lock().unwrap_or_else(|e| e.into_inner());
        state.entries.retain(|(n, _), entry| {
            if n == node && entry.gate.as_ref().is_some_and(|g| g.id == id) {
                if let Some(g) = entry.gate.take() {
                    g.done.send_replace(Some(verified_target.to_owned()));
                }
                entry.active > 0
            } else {
                true
            }
        });
    }

    // Info: (20270101 - Luphia) FR-DOM-04 請求尚未被讀取，僅能前往本次交接明確核對的新舊入口。
    pub(crate) async fn admit_writer(&self, host: &str, up: &mut Upstream) -> Result<Option<Arc<InFlight>>, ()> {
        let Some(node) = up.node.clone() else { return Ok(None) };
        for attempt in 0..=1 {
            let key = (node.clone(), up.target.clone());
            let gate = {
                let mut state = self.writers.0.lock().unwrap_or_else(|e| e.into_inner());
                if self.lookup_route(host).as_ref() != Some(up) || up.moving || up.sleeping || up.paused {
                    return Err(());
                }
                if let Some(gate) = state.entries.get(&key).and_then(|e| e.gate.clone()) {
                    if attempt != 0 {
                        return Err(());
                    }
                    gate
                } else {
                    if state.holds.contains(&key) {
                        return Err(());
                    }
                    state.entries.entry(key.clone()).or_default().active += 1;
                    return Ok(Some(Arc::new(InFlight {
                        registry: self.writers.clone(),
                        key,
                    })));
                }
            };
            let _place = gate.places.try_acquire().map_err(|_| ())?;
            let mut done = gate.done.subscribe();
            let target = timeout(QUEUE_TIME, done.wait_for(Option::is_some))
                .await
                .map_err(|_| ())?
                .map_err(|_| ())?
                .clone()
                .ok_or(())?;
            let next = self.lookup_route(host).ok_or(())?;
            if next.node.as_ref() != Some(&node) || next.target != target {
                return Err(());
            }
            *up = next;
        }
        Err(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use caloud_core::model::Route;
    const HOST: &str = "single.example.test";
    const ALIAS: &str = "second.example.test";
    const OLD: &str = "http://10.0.5.2:80";
    const NEW: &str = "http://10.0.5.66:80";
    fn route(host: &str, target: &str, node: &str) -> Route {
        Route {
            hostname: host.into(),
            upstream: target.into(),
            passthrough: None,
            node: Some(node.into()),
            commit: None,
            paused: false,
            sleeping: false,
            moving: false,
            moving_progress: None,
        }
    }
    fn lab() -> RouteTable {
        let t = RouteTable::default();
        t.replace(vec![route(HOST, OLD, "n1"), route(ALIAS, OLD, "n1")]);
        t
    }

    // Info: (20270101 - Luphia) FR-DOM-04 排空時換綁別名到另一個節點或同一節點的其他服務，均不可轉送。
    #[tokio::test]
    async fn waiting_body_never_follows_rebound_alias() {
        for (other, target) in [("n2", NEW), ("n1", "http://10.0.5.4:80")] {
            let t = lab();
            assert!(t.drain_writer("n1", OLD, "id", Duration::ZERO).await);
            let mut up = t.lookup_route(ALIAS).unwrap();
            let admission = t.admit_writer(ALIAS, &mut up);
            tokio::pin!(admission);
            assert!(timeout(Duration::from_millis(5), &mut admission).await.is_err());
            t.replace(vec![route(HOST, NEW, "n1"), route(ALIAS, target, other)]);
            t.release_writer("n1", "id", NEW);
            assert!(admission.await.is_err());
            assert!(t.writers.0.lock().unwrap().entries.is_empty());
        }
    }

    // Info: (20270101 - Luphia) FR-ENV-26 滿載、錯誤握手與重啟後的隔離均應拒絕，不能提早解除等候。
    #[tokio::test]
    async fn waits_are_bounded_and_specific_to_a_deployment() {
        let t = lab();
        let mut up = t.lookup_route(HOST).unwrap();
        let active = t.admit_writer(HOST, &mut up).await.unwrap().unwrap();
        assert!(!t.drain_writer("n1", OLD, "id", Duration::from_millis(5)).await);
        assert!(!t.drain_writer("n1", OLD, "second", Duration::ZERO).await);
        t.release_writer("n2", "id", OLD);
        t.release_writer("n1", "second", OLD);
        let key = ("n1".into(), OLD.into());
        let g = t.writers.0.lock().unwrap().entries.get(&key).unwrap().gate.clone().unwrap();
        let permit = g.places.try_acquire_many(MAX_WAITING as u32).unwrap();
        assert!(t.admit_writer(HOST, &mut up).await.is_err());
        drop(permit);
        drop(active);
        t.release_writer("n1", "id", OLD);
        assert!(t.admit_writer(HOST, &mut up).await.is_ok());
        t.writers.0.lock().unwrap().holds.insert(key);
        assert!(t.admit_writer(HOST, &mut up).await.is_err());
        let mut up = t.lookup_route(ALIAS).unwrap();
        assert!(t.admit_writer(ALIAS, &mut up).await.is_err());
        t.replace(vec![route(ALIAS, OLD, "n2")]);
        assert!(t.admit_writer(ALIAS, &mut up).await.is_err());
        let mut up = t.lookup_route(ALIAS).unwrap();
        assert!(t.admit_writer(ALIAS, &mut up).await.is_ok());
    }
}
