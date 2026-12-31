//! Info: (20261219 - Luphia) 依容量選擇節點（FR-OPS-08）。
use crate::agent::GpuAssign;
use serde::{Deserialize, Serialize};

/// Info: (20261219 - Luphia) 偵測規格保留給主機自己的比例（10%）
pub const HOST_RESERVE_PERCENT: u64 = 10;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resources {
    pub cpu_millis: u64,
    pub memory_bytes: u64,
}

impl Resources {
    pub fn fits(&self, need: Resources) -> bool {
        self.cpu_millis >= need.cpu_millis && self.memory_bytes >= need.memory_bytes
    }

    pub fn minus(&self, other: Resources) -> Resources {
        Resources {
            cpu_millis: self.cpu_millis.saturating_sub(other.cpu_millis),
            memory_bytes: self.memory_bytes.saturating_sub(other.memory_bytes),
        }
    }
}

/// Info: (20261219 - Luphia) 由偵測規格算出可配置量：保留 10% 給主機（控制面計算，不信任 agent 自報）
pub fn allocatable(cpu_cores: u32, memory_bytes: u64) -> Resources {
    let keep = 100 - HOST_RESERVE_PERCENT;
    Resources {
        cpu_millis: u64::from(cpu_cores) * 1000 * keep / 100,
        memory_bytes: memory_bytes / 100 * keep,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NodeStatus {
    Active,
    Draining,
    Offline,
}

impl NodeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            NodeStatus::Active => "active",
            NodeStatus::Draining => "draining",
            NodeStatus::Offline => "offline",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [NodeStatus::Active, NodeStatus::Draining, NodeStatus::Offline]
            .into_iter()
            .find(|k| k.as_str() == s)
    }
}

/// Info: (20261219 - Luphia) 調度用的節點快照
#[derive(Debug, Clone)]
pub struct Candidate {
    pub id: String,
    /// Info: (20261219 - Luphia) None：平臺節點；Some：用戶自有設備
    pub owner: Option<String>,
    pub status: NodeStatus,
    pub allocatable: Resources,
    pub allocated: Resources,
}

/// Info: (20261219 - Luphia) 工作要放在哪類節點
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target<'a> {
    /// Info: (20261219 - Luphia) 平臺節點
    Platform,
    /// Info: (20261219 - Luphia) 某位用戶的自有設備
    OwnDevice(&'a str),
}

/// Info: (20261219 - Luphia) FR-OPS-08：在符合目標、`active`、放得下的節點中，選放入後剩餘比例最高者；同分取 id 較小者
pub fn choose_node<'a>(nodes: &'a [Candidate], need: Resources, target: Target<'_>) -> Option<&'a Candidate> {
    let ratio = |free: u64, total: u64| if total == 0 { 0.0 } else { free as f64 / total as f64 };
    nodes
        .iter()
        .filter(|n| n.status == NodeStatus::Active)
        .filter(|n| match target {
            Target::Platform => n.owner.is_none(),
            Target::OwnDevice(account) => n.owner.as_deref() == Some(account),
        })
        .filter(|n| n.allocatable.minus(n.allocated).fits(need))
        .map(|n| {
            let left = n.allocatable.minus(n.allocated).minus(need);
            let score = ratio(left.cpu_millis, n.allocatable.cpu_millis).min(ratio(left.memory_bytes, n.allocatable.memory_bytes));
            (n, score)
        })
        .max_by(|(a, sa), (b, sb)| sa.total_cmp(sb).then_with(|| b.id.cmp(&a.id)))
        .map(|(n, _)| n)
}

/// Info: (20261219 - Luphia) 一張 GPU 卡的容量與已配置量（ADR 0047）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuCard {
    pub memory_mb: u64,
    pub used_mb: u64,
}

/// Info: (20261219 - Luphia) GPU 服務的顯示記憶體需求；`memory_mb` 為 None 表示獨占一張卡（ADR 0047）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuNeed {
    pub service: String,
    pub memory_mb: Option<u64>,
}

/// Info: (20261219 - Luphia) 放置順序：獨占整張卡的服務先放，其餘依需求由大到小；同需求依服務名稱
fn gpu_order(needs: &[GpuNeed]) -> Vec<&GpuNeed> {
    let mut v: Vec<&GpuNeed> = needs.iter().collect();
    v.sort_by(|a, b| {
        let key = |n: &GpuNeed| n.memory_mb.unwrap_or(u64::MAX);
        key(b).cmp(&key(a)).then_with(|| a.service.cmp(&b.service))
    });
    v
}

/// Info: (20261219 - Luphia) FR-ENV-21：把每個 GPU 服務分到一張卡（best fit：放得下且剩餘最少，同分取索引小者）；
/// Info: (20261219 - Luphia) 獨占的服務只放進還沒有配置的卡。任何一個放不下時回傳 None
pub fn assign_gpus(cards: &[GpuCard], needs: &[GpuNeed]) -> Option<Vec<GpuAssign>> {
    let mut used: Vec<u64> = cards.iter().map(|c| c.used_mb).collect();
    let mut out = Vec::new();
    for n in gpu_order(needs) {
        let pick = cards
            .iter()
            .enumerate()
            .filter_map(|(i, c)| {
                let need = n.memory_mb.unwrap_or(c.memory_mb);
                let fits = match n.memory_mb {
                    None => used[i] == 0 && c.memory_mb > 0,
                    Some(m) => c.memory_mb.saturating_sub(used[i]) >= m,
                };
                fits.then(|| (i, need, c.memory_mb - used[i] - need))
            })
            .min_by_key(|(i, _, left)| (*left, *i))?;
        used[pick.0] += pick.1;
        out.push(GpuAssign {
            service: n.service.clone(),
            index: pick.0 as u32,
            memory_mb: pick.1,
        });
    }
    out.sort_by(|a, b| a.service.cmp(&b.service));
    Some(out)
}

/// Info: (20261219 - Luphia) Admin 遷移（ADR 0048）：放得下時同 [`assign_gpus`]；放不下時改選剩餘最多的卡並允許超額。
/// Info: (20261219 - Luphia) 回傳（分卡結果、是否超額）；節點沒有任何卡時回傳 None
pub fn assign_gpus_forced(cards: &[GpuCard], needs: &[GpuNeed]) -> Option<(Vec<GpuAssign>, bool)> {
    if needs.is_empty() {
        return Some((vec![], false));
    }
    if cards.is_empty() {
        return None;
    }
    if let Some(a) = assign_gpus(cards, needs) {
        return Some((a, false));
    }
    let mut used: Vec<i128> = cards.iter().map(|c| i128::from(c.used_mb)).collect();
    let mut out = Vec::new();
    for n in gpu_order(needs) {
        let (i, c) = cards.iter().enumerate().max_by(|(i, a), (j, b)| {
            (i128::from(a.memory_mb) - used[*i])
                .cmp(&(i128::from(b.memory_mb) - used[*j]))
                .then_with(|| j.cmp(i))
        })?;
        let need = n.memory_mb.unwrap_or(c.memory_mb);
        used[i] += i128::from(need);
        out.push(GpuAssign {
            service: n.service.clone(),
            index: i as u32,
            memory_mb: need,
        });
    }
    out.sort_by(|a, b| a.service.cmp(&b.service));
    Some((out, true))
}

/// Info: (20261219 - Luphia) 卡的標稱容量（MB，ADR 0047 §2）：`nvidia-smi` 回報的總量會扣掉驅動與 ECC 保留的少量記憶體
/// Info: (20261219 - Luphia) （例如 16 GB 的卡回報 16376 MiB、80 GB 的卡回報 81251 MiB）。回報值比上一個整數 GiB 少不到 2% 時，
/// Info: (20261219 - Luphia) 以那個整數 GiB 計，讓「宣告量等於卡的容量」（`gpu_memory: 16g` 對 16 GB 的卡）放得進去。
pub fn card_capacity_mb(reported_mb: u64) -> u64 {
    let nominal = reported_mb.div_ceil(1024) * 1024;
    if (nominal - reported_mb) * 50 <= nominal {
        nominal
    } else {
        reported_mb
    }
}

/// Info: (20261219 - Luphia) 各卡的已配置量：把這些環境的分卡結果加總（索引超出範圍的忽略）
pub fn gpu_cards(capacity_mb: &[u64], assigned: &[GpuAssign]) -> Vec<GpuCard> {
    capacity_mb
        .iter()
        .enumerate()
        .map(|(i, &m)| GpuCard {
            memory_mb: m,
            used_mb: assigned.iter().filter(|a| a.index as usize == i).map(|a| a.memory_mb).sum(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_capacity_rounds_reported_total_to_nominal() {
        // Info: (20261219 - Luphia) 驅動保留的少量記憶體不算：16 GB、24 GB、40 GB、80 GB 的卡
        assert_eq!(card_capacity_mb(16_376), 16_384);
        assert_eq!(card_capacity_mb(24_564), 24_576);
        assert_eq!(card_capacity_mb(40_536), 40_960);
        assert_eq!(card_capacity_mb(81_251), 81_920);
        assert_eq!(card_capacity_mb(16_384), 16_384);
        // Info: (20261219 - Luphia) 差距超過 2%：照回報值（例如 L4 回報 23034 MiB，不當成 24 GB）
        assert_eq!(card_capacity_mb(23_034), 23_034);
        assert_eq!(card_capacity_mb(15_360), 15_360);
        assert_eq!(card_capacity_mb(0), 0);
        // Info: (20261219 - Luphia) 宣告 16g 放得進回報 16376 MiB 的卡；多 1 MB 就放不下
        let c = gpu_cards(&[card_capacity_mb(16_376)], &[]);
        assert!(assign_gpus(
            &c,
            &[GpuNeed {
                service: "inference".into(),
                memory_mb: Some(16_384)
            }]
        )
        .is_some());
        assert!(assign_gpus(
            &c,
            &[GpuNeed {
                service: "inference".into(),
                memory_mb: Some(16_385)
            }]
        )
        .is_none());
    }

    const GB: u64 = 1 << 30;

    fn node(id: &str, owner: Option<&str>, status: NodeStatus, cores: u32, mem_gb: u64, used_cpu: u64, used_gb: u64) -> Candidate {
        Candidate {
            id: id.into(),
            owner: owner.map(Into::into),
            status,
            allocatable: allocatable(cores, mem_gb * GB),
            allocated: Resources {
                cpu_millis: used_cpu,
                memory_bytes: used_gb * GB,
            },
        }
    }

    // Info: (20261219 - Luphia) FR-OPS-08
    #[test]
    fn allocatable_keeps_ten_percent() {
        let r = allocatable(16, 64 * GB);
        assert_eq!(r.cpu_millis, 14_400);
        assert_eq!(r.memory_bytes, 64 * GB / 100 * 90);
    }

    // Info: (20261219 - Luphia) FR-OPS-08、FR-OPS-06、FR-DEV-02
    #[test]
    fn picks_most_room_and_respects_status_and_owner() {
        let need = Resources {
            cpu_millis: 1000,
            memory_bytes: GB,
        };
        let nodes = vec![
            node("a", None, NodeStatus::Active, 16, 64, 12_000, 50),
            node("b", None, NodeStatus::Active, 8, 32, 1_000, 4),
            node("c", None, NodeStatus::Draining, 32, 128, 0, 0),
            node("d", None, NodeStatus::Offline, 32, 128, 0, 0),
            node("e", Some("0xaa"), NodeStatus::Active, 32, 128, 0, 0),
        ];
        assert_eq!(choose_node(&nodes, need, Target::Platform).unwrap().id, "b");
        assert_eq!(choose_node(&nodes, need, Target::OwnDevice("0xaa")).unwrap().id, "e");
        assert!(choose_node(&nodes, need, Target::OwnDevice("0xbb")).is_none());
        // Info: (20261219 - Luphia) 放不下就不選
        let huge = Resources {
            cpu_millis: 20_000,
            memory_bytes: GB,
        };
        assert!(choose_node(&nodes, huge, Target::Platform).is_none());
        // Info: (20261219 - Luphia) 同分取 id 較小者
        let twins = vec![
            node("y", None, NodeStatus::Active, 4, 8, 0, 0),
            node("x", None, NodeStatus::Active, 4, 8, 0, 0),
        ];
        assert_eq!(choose_node(&twins, need, Target::Platform).unwrap().id, "x");
    }

    fn cards(list: &[(u64, u64)]) -> Vec<GpuCard> {
        list.iter().map(|&(m, u)| GpuCard { memory_mb: m, used_mb: u }).collect()
    }

    fn need(service: &str, mb: Option<u64>) -> GpuNeed {
        GpuNeed {
            service: service.into(),
            memory_mb: mb,
        }
    }

    // Info: (20261219 - Luphia) FR-ENV-21
    #[test]
    fn gpu_best_fit_and_exclusive_cards() {
        // Info: (20261219 - Luphia) 兩張 24 GB，第 0 張已用 16 GB：8 GB 的服務放進剩餘最少的第 0 張
        let c = cards(&[(24_576, 16_384), (24_576, 0)]);
        let a = assign_gpus(&c, &[need("a", Some(8_192))]).unwrap();
        assert_eq!((a[0].index, a[0].memory_mb), (0, 8_192));
        // Info: (20261219 - Luphia) 沒有宣告的服務獨占一張還沒有配置的卡
        let a = assign_gpus(&c, &[need("llm", None)]).unwrap();
        assert_eq!((a[0].index, a[0].memory_mb), (1, 24_576));
        // Info: (20261219 - Luphia) 兩個獨占的服務只剩一張空卡 → 放不下
        assert!(assign_gpus(&c, &[need("x", None), need("y", None)]).is_none());
        // Info: (20261219 - Luphia) 大的先放：16 GB 放進空卡、8 GB 放進第 0 張
        let a = assign_gpus(&c, &[need("s", Some(8_192)), need("b", Some(16_384))]).unwrap();
        assert_eq!(
            a.iter().map(|x| (x.service.as_str(), x.index)).collect::<Vec<_>>(),
            vec![("b", 1), ("s", 0)]
        );
        // Info: (20261219 - Luphia) 單一服務超過一張卡 → 不跨卡
        assert!(assign_gpus(&c, &[need("huge", Some(30_000))]).is_none());
        // Info: (20261219 - Luphia) 沒有 GPU 服務 → 空
        assert_eq!(assign_gpus(&c, &[]).unwrap(), vec![]);
    }

    // Info: (20270101 - Luphia) FR-ENV-21 整卡預留，避免實際已用 48096 MiB 卻仍派送其他服務。
    #[test]
    fn exclusive_assignment_leaves_no_nominal_headroom() {
        let capacity = [card_capacity_mb(49140)];
        let assigned = assign_gpus(&gpu_cards(&capacity, &[]), &[need("locutus", None)]).unwrap();
        assert_eq!(assigned[0].memory_mb, 49152);
        assert!(assign_gpus(&gpu_cards(&capacity, &assigned), &[need("other", Some(256))]).is_none());
        assert!(assign_gpus(&cards(&[(49152, 256)]), &[need("locutus", None)]).is_none());
    }

    // Info: (20261219 - Luphia) FR-ENV-21
    #[test]
    fn gpu_usage_sums_assignments() {
        let used = gpu_cards(
            &[24_576, 16_384],
            &[
                GpuAssign {
                    service: "a".into(),
                    index: 1,
                    memory_mb: 4_096,
                },
                GpuAssign {
                    service: "b".into(),
                    index: 1,
                    memory_mb: 2_048,
                },
                GpuAssign {
                    service: "c".into(),
                    index: 7,
                    memory_mb: 1,
                },
            ],
        );
        assert_eq!(used, cards(&[(24_576, 0), (16_384, 6_144)]));
    }

    // Info: (20261219 - Luphia) FR-OPS-22
    #[test]
    fn forced_gpu_assignment_overcommits_emptiest_card() {
        let c = cards(&[(24_576, 20_000), (16_384, 10_000)]);
        let (a, over) = assign_gpus_forced(&c, &[need("llm", Some(12_288))]).unwrap();
        assert!(over);
        assert_eq!(a[0].index, 1);
        let (a, over) = assign_gpus_forced(&c, &[need("s", Some(1_024))]).unwrap();
        assert!(!over);
        assert_eq!(a[0].index, 0);
        assert!(assign_gpus_forced(&[], &[need("s", Some(1))]).is_none());
        assert_eq!(assign_gpus_forced(&[], &[]).unwrap(), (vec![], false));
    }
}
