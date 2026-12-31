//! Info: (20261219 - Luphia) 平臺環境沙箱（FR-OPS-11、ADR 0015）：每個環境以 gVisor 執行，獨立的 `cld<索引>` bridge 與固定網段。
//!
//! Info: (20261219 - Luphia) gVisor 下 Docker 內建 DNS 不能用，所以服務使用固定 IP，名稱以 `extra_hosts` 寫入，
//! Info: (20261219 - Luphia) 並掛載 agent 產生的 `resolv.conf`。控制面與 agent 共用這裡的計算，結果一致。
use crate::policy::ValidatedCompose;
use serde_yaml::value::{Tag, TaggedValue};
use serde_yaml::{Mapping, Value};
use std::net::Ipv4Addr;

/// Info: (20261219 - Luphia) gVisor runtime 在 daemon.json 的名稱
pub const RUNTIME: &str = "runsc";
/// Info: (20261219 - Luphia) GPU 服務的 runtime：同一個 runsc，帶 `--nvproxy`（ADR 0022）
pub const RUNTIME_GPU: &str = "runsc-gpu";
/// Info: (20261219 - Luphia) GPU 以 CDI 裝置掛入（`runner-setup.sh` 產生 `/etc/cdi/caloud-gpu.json`，ADR 0022）
pub const GPU_DEVICE: &str = "caloud.dev/gpu=all";
/// Info: (20261219 - Luphia) 注入 GPU 服務的配置量（MB，ADR 0047）
pub const GPU_MEMORY_VAR: &str = "CALOUD_GPU_MEMORY_MB";
/// Info: (20261219 - Luphia) `x-caloud.gpu_memory` 的下限（MB，ADR 0047）
pub const MIN_GPU_MEMORY_MB: u64 = 256;

/// Info: (20261219 - Luphia) 分到第 `index` 張卡時的 CDI 裝置（`nvidia-ctk cdi generate` 預設以索引命名，ADR 0047）
pub fn gpu_device(index: Option<u32>) -> String {
    match index {
        Some(i) => format!("caloud.dev/gpu={i}"),
        None => GPU_DEVICE.into(),
    }
}

/// Info: (20261219 - Luphia) 服務宣告的顯示記憶體（`x-caloud.gpu_memory`，FR-ENV-21，ADR 0047）：沒有宣告為 None，格式錯誤回傳說明
pub fn gpu_memory_mb(name: &str, svc: &Value) -> Result<Option<u64>, String> {
    let Some(v) = svc.get("x-caloud").and_then(|x| x.get("gpu_memory")) else {
        return Ok(None);
    };
    match parse_memory_mb(v) {
        Some(mb) if mb >= MIN_GPU_MEMORY_MB => Ok(Some(mb)),
        Some(_) => Err(format!("`{name}` 的 x-caloud.gpu_memory 至少要 {MIN_GPU_MEMORY_MB} MB。")),
        None => Err(format!(
            "`{name}` 的 x-caloud.gpu_memory 格式不正確，請寫成 12g 或 8192m 這類寫法。"
        )),
    }
}

/// Info: (20261219 - Luphia) 每個 GPU 服務宣告的顯示記憶體（依 compose 順序，ADR 0047）
pub fn gpu_memory(compose: &ValidatedCompose) -> Result<Vec<(String, Option<u64>)>, String> {
    compose
        .services
        .iter()
        .filter(|s| compose.gpu_services.contains(s))
        .map(|name| Ok((name.clone(), gpu_memory_mb(name, &compose.doc["services"][name.as_str()])?)))
        .collect()
}

/// Info: (20261219 - Luphia) 是否有服務宣告 GPU（ADR 0022）
pub fn needs_gpu(compose: &ValidatedCompose) -> bool {
    !compose.gpu_services.is_empty()
}

/// Info: (20261219 - Luphia) 未經政策檢查的 compose 是否有服務宣告 GPU（agent 端用；compose 已由控制面檢查過）
pub fn declares_gpu(yaml: &str) -> bool {
    serde_yaml::from_str::<Value>(yaml)
        .ok()
        .and_then(|d| d.get("services").and_then(Value::as_mapping).cloned())
        .is_some_and(|svcs| {
            svcs.values().any(|v| {
                v.get("deploy")
                    .and_then(|d| d.get("resources"))
                    .and_then(|r| r.get("reservations"))
                    .and_then(|r| r.get("devices"))
                    .is_some()
            })
        })
}

/// Info: (20261219 - Luphia) 清掉用戶的 GPU 宣告（Docker 的 `--gpus` 要重啟 daemon 才能用），改由 CDI 裝置掛入所有 GPU（分時共用）
fn reset(v: Value) -> Value {
    Value::Tagged(Box::new(TaggedValue {
        tag: Tag::new("reset"),
        value: v,
    }))
}

/// Info: (20261219 - Luphia) override 的 `deploy`：GPU 改以 CDI 裝置掛入（移除 reservations.devices）；移除原本的 resources.limits
fn deploy_override(gpu: bool, reset_limits: bool) -> Value {
    let mut resources = Mapping::new();
    if gpu {
        let mut reservations = Mapping::new();
        reservations.insert("devices".into(), reset(Value::Sequence(vec![])));
        resources.insert("reservations".into(), Value::Mapping(reservations));
    }
    if reset_limits {
        resources.insert("limits".into(), reset(Value::Mapping(Mapping::new())));
    }
    let mut deploy = Mapping::new();
    deploy.insert("resources".into(), Value::Mapping(resources));
    Value::Mapping(deploy)
}
/// Info: (20261219 - Luphia) 環境網段的索引上限（`10.240.0.0/12` 共 4096 個 /24）
pub const MAX_INDEX: u16 = 4095;
/// Info: (20261219 - Luphia) 保留給自我檢查探測環境的索引（控制面不配置）
pub const PROBE_INDEXES: [u16; 2] = [4094, 4095];
/// Info: (20261219 - Luphia) 控制面可配置的最大索引
pub const MAX_ALLOC_INDEX: u16 = 4093;
/// Info: (20261219 - Luphia) 環境內服務的固定 IP 從 `.10` 起
const FIRST_HOST: u8 = 10;
/// Info: (20261219 - Luphia) 環境內最多服務數（.10–.253）
pub const MAX_SERVICES: usize = 122;
/// Info: (20261219 - Luphia) 藍綠的 slot B（ADR 0031）：IP 從 `FIRST_HOST + MAX_SERVICES` 起
const SLOT_B_OFFSET: u8 = MAX_SERVICES as u8;
/// Info: (20261219 - Luphia) override 中環境網路的鍵
const NET_KEY: &str = "caloud_env";

/// Info: (20261219 - Luphia) 一個環境的網段
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnvNet {
    pub index: u16,
}

impl EnvNet {
    pub fn new(index: u16) -> Option<Self> {
        (index <= MAX_INDEX).then_some(Self { index })
    }

    fn octets(&self) -> (u8, u8) {
        (240 + (self.index >> 8) as u8, (self.index & 0xff) as u8)
    }

    /// Info: (20261219 - Luphia) 例：索引 0 → `10.240.0.0/24`，索引 300 → `10.241.44.0/24`
    pub fn subnet(&self) -> String {
        let (b, c) = self.octets();
        format!("10.{b}.{c}.0/24")
    }

    pub fn gateway(&self) -> Ipv4Addr {
        let (b, c) = self.octets();
        Ipv4Addr::new(10, b, c, 1)
    }

    /// Info: (20261219 - Luphia) Linux 介面名稱（≤ 15 字元），防火牆以 `cld+` 比對
    pub fn bridge(&self) -> String {
        format!("cld{:x}", self.index)
    }

    /// Info: (20261219 - Luphia) 第 n 個服務（從 0 起）的固定 IP
    pub fn service_ip(&self, n: usize) -> Option<Ipv4Addr> {
        (n < MAX_SERVICES).then(|| {
            let (b, c) = self.octets();
            Ipv4Addr::new(10, b, c, FIRST_HOST + n as u8)
        })
    }

    /// Info: (20261219 - Luphia) 藍綠 slot B 中第 n 個服務的固定 IP（ADR 0031）
    pub fn service_ip_b(&self, n: usize) -> Option<Ipv4Addr> {
        (n < MAX_SERVICES).then(|| {
            let (b, c) = self.octets();
            Ipv4Addr::new(10, b, c, FIRST_HOST + SLOT_B_OFFSET + n as u8)
        })
    }
}

/// Info: (20261219 - Luphia) 每個服務的資源上限
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    pub cpus: f64,
    pub memory_mb: u64,
    pub pids: u32,
    /// Info: (20261219 - Luphia) GPU 服務分到的卡與配置量（ADR 0047）；None 掛全部的卡
    pub gpu: Option<(u32, u64)>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            cpus: 1.0,
            memory_mb: 1024,
            pids: 512,
            gpu: None,
        }
    }
}

/// Info: (20261219 - Luphia) compose 中服務宣告的資源（ADR 0025）
#[derive(Debug, Clone, PartialEq)]
pub struct Declared {
    pub service: String,
    pub memory_mb: Option<u64>,
    pub cpus: Option<f64>,
}

/// Info: (20261219 - Luphia) `12g`、`512m`、`1.5G`、`1073741824` → MB（無條件捨去）
pub fn parse_memory_mb(v: &Value) -> Option<u64> {
    let bytes = match v {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => {
            let s = s.trim().to_ascii_lowercase();
            let s = s
                .strip_suffix('b')
                .filter(|x| !x.is_empty() && !x.ends_with(|c: char| c.is_ascii_digit() || c == '.'))
                .unwrap_or(&s);
            let (num, mult) = match s.chars().last()? {
                'k' => (&s[..s.len() - 1], 1024f64),
                'm' => (&s[..s.len() - 1], 1024f64 * 1024.0),
                'g' => (&s[..s.len() - 1], 1024f64 * 1024.0 * 1024.0),
                'b' => (&s[..s.len() - 1], 1f64),
                _ => (s, 1f64),
            };
            num.trim().parse::<f64>().ok()? * mult
        }
        _ => return None,
    };
    (bytes.is_finite() && bytes >= 0.0).then_some((bytes / (1024.0 * 1024.0)) as u64)
}

fn parse_cpus(v: &Value) -> Option<f64> {
    let c = match v {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse().ok()?,
        _ => return None,
    };
    (c.is_finite() && c >= 0.0).then_some(c)
}

/// Info: (20261219 - Luphia) 各服務在 compose 宣告的記憶體與 CPU（`mem_limit`／`cpus` 或 `deploy.resources.limits`，兩者皆有取較小值）
pub fn declared_limits(compose: &ValidatedCompose) -> Vec<Declared> {
    let min_opt = |a: Option<f64>, b: Option<f64>| match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, y) => x.or(y),
    };
    compose
        .services
        .iter()
        .map(|name| {
            let svc = &compose.doc["services"][name.as_str()];
            let lim = svc.get("deploy").and_then(|d| d.get("resources")).and_then(|r| r.get("limits"));
            let mem = min_opt(
                svc.get("mem_limit").and_then(parse_memory_mb).map(|x| x as f64),
                lim.and_then(|l| l.get("memory")).and_then(parse_memory_mb).map(|x| x as f64),
            )
            .map(|x| x as u64);
            let cpus = min_opt(
                svc.get("cpus").and_then(parse_cpus),
                lim.and_then(|l| l.get("cpus")).and_then(parse_cpus),
            );
            Declared {
                service: name.clone(),
                memory_mb: mem,
                cpus,
            }
        })
        .collect()
}

/// Info: (20261219 - Luphia) 環境的 compose project 名稱
pub fn project(env_id: &str) -> String {
    format!("caloud-env-{env_id}")
}

/// Info: (20261219 - Luphia) M4 的環境只接受 image（建置在 M6）
pub fn check_image_only(compose: &ValidatedCompose) -> Result<(), String> {
    for name in &compose.services {
        let svc = &compose.doc["services"][name.as_str()];
        if svc.get("build").is_some() {
            return Err(format!("service `{name}`：目前環境只支援 image，建置將在之後開放。"));
        }
        if svc.get("image").and_then(Value::as_str).is_none() {
            return Err(format!("service `{name}`：請指定 image。"));
        }
    }
    if compose.services.len() > MAX_SERVICES {
        return Err(format!("一個環境最多 {MAX_SERVICES} 個 service。"));
    }
    Ok(())
}

/// Info: (20261219 - Luphia) 服務名稱與固定 IP（依 compose 中的順序）
pub fn service_ips(compose: &ValidatedCompose, net: &EnvNet) -> Vec<(String, Ipv4Addr)> {
    compose
        .services
        .iter()
        .enumerate()
        .filter_map(|(i, s)| net.service_ip(i).map(|ip| (s.clone(), ip)))
        .collect()
}

/// Info: (20261226 - Luphia) FR-CI-11 僅移除一次性任務自己的固定位址。保留網路隔離與相依服務的位址。
pub fn release_override(overlay: &str, service: &str) -> Result<String, String> {
    let mut doc: Value = serde_yaml::from_str(overlay).map_err(|e| e.to_string())?;
    let addr = doc
        .get_mut("services")
        .and_then(|v| v.get_mut(service))
        .and_then(|v| v.get_mut("networks"))
        .and_then(|v| v.get_mut(NET_KEY))
        .and_then(Value::as_mapping_mut)
        .ok_or_else(|| format!("找不到發布服務 {service} 的環境網路"))?;
    if addr.remove("ipv4_address").is_none() {
        return Err("缺少原始服務位址".into());
    }
    serde_yaml::to_string(&doc).map_err(|e| e.to_string())
}

fn overriding(v: Value) -> Value {
    Value::Tagged(Box::new(TaggedValue {
        tag: Tag::new("override"),
        value: v,
    }))
}

/// Info: (20261219 - Luphia) 產生環境的 override：gVisor、只接環境網路、固定 IP、名稱解析、資源上限
pub fn env_override(env_id: &str, compose: &ValidatedCompose, net: &EnvNet, limits: Limits) -> Result<String, String> {
    env_override_with(env_id, compose, net, limits, &[])
}

/// Info: (20261219 - Luphia) 同 [`env_override`]，並在 `inject` 列出的服務加上 `environment: [名稱…]`（只有名稱，值由
/// Info: (20261219 - Luphia) `docker compose` 的行程環境變數提供，ADR 0019）
pub fn env_override_with(
    env_id: &str,
    compose: &ValidatedCompose,
    net: &EnvNet,
    limits: Limits,
    inject: &[(String, Vec<String>)],
) -> Result<String, String> {
    env_override_limits(env_id, compose, net, limits, &[], inject)
}

/// Info: (20261219 - Luphia) 同 [`env_override_with`]，`per_service` 列出的服務改用各自的上限（ADR 0025）
pub fn env_override_limits(
    env_id: &str,
    compose: &ValidatedCompose,
    net: &EnvNet,
    limits: Limits,
    per_service: &[(String, Limits)],
    inject: &[(String, Vec<String>)],
) -> Result<String, String> {
    env_override_slot(env_id, compose, net, limits, per_service, inject, None)
}

/// Info: (20261219 - Luphia) 藍綠（ADR 0031）：服務名稱與 IP；`slot_b` 為建置的服務時，它們改用 slot B 的 IP
pub fn slot_ips(compose: &ValidatedCompose, net: &EnvNet, slot_b: Option<&[String]>) -> Vec<(String, Ipv4Addr)> {
    compose
        .services
        .iter()
        .enumerate()
        .filter_map(|(i, s)| {
            let b = slot_b.is_some_and(|built| built.contains(s));
            if b { net.service_ip_b(i) } else { net.service_ip(i) }.map(|ip| (s.clone(), ip))
        })
        .collect()
}

/// Info: (20261219 - Luphia) 同 [`env_override_limits`]。`slot_b` 有值時產生 slot B 的 override（ADR 0031）：只含這些建置的服務、
/// Info: (20261219 - Luphia) 使用 slot B 的 IP、接上主專案已建立的環境網路（external）
pub fn env_override_slot(
    env_id: &str,
    compose: &ValidatedCompose,
    net: &EnvNet,
    limits: Limits,
    per_service: &[(String, Limits)],
    inject: &[(String, Vec<String>)],
    slot_b: Option<&[String]>,
) -> Result<String, String> {
    check_image_only(compose)?;
    let ips = slot_ips(compose, net, slot_b);
    let hosts: Vec<Value> = ips.iter().map(|(n, ip)| Value::String(format!("{n}:{ip}"))).collect();
    let mut services = Mapping::new();
    for (name, ip) in ips.iter().filter(|(n, _)| slot_b.is_none_or(|b| b.contains(n))) {
        let orig = compose.doc["services"][name.as_str()].as_mapping().cloned().unwrap_or_default();
        let mut svc = Mapping::new();
        let limits = per_service.iter().find(|(s, _)| s == name).map(|(_, l)| *l).unwrap_or(limits);
        let gpu = compose.gpu_services.contains(name);
        // Info: (20261219 - Luphia) 原本的 deploy.resources.limits 由 mem_limit／cpus 取代，避免兩者不一致（ADR 0025）
        let had_limits = orig
            .get("deploy")
            .and_then(|d| d.get("resources"))
            .and_then(|r| r.get("limits"))
            .is_some();
        if gpu || had_limits {
            svc.insert("deploy".into(), deploy_override(gpu, had_limits));
        }
        if gpu {
            svc.insert("runtime".into(), RUNTIME_GPU.into());
            // Info: (20261219 - Luphia) ADR 0047：只掛分到的那張卡
            svc.insert(
                "devices".into(),
                Value::Sequence(vec![gpu_device(limits.gpu.map(|(i, _)| i)).into()]),
            );
        } else {
            svc.insert("runtime".into(), RUNTIME.into());
        }
        let mut addr = Mapping::new();
        addr.insert("ipv4_address".into(), ip.to_string().into());
        let mut nets = Mapping::new();
        nets.insert(NET_KEY.into(), Value::Mapping(addr));
        // Info: (20261219 - Luphia) 不論原本接哪些網路，一律只接環境網路
        svc.insert("networks".into(), overriding(Value::Mapping(nets)));
        svc.insert("extra_hosts".into(), Value::Sequence(hosts.clone()));
        svc.insert("dns".into(), overriding(Value::Sequence(vec![])));
        svc.insert("volumes".into(), Value::Sequence(vec!["./resolv.conf:/etc/resolv.conf:ro".into()]));
        svc.insert("mem_limit".into(), format!("{}m", limits.memory_mb).into());
        svc.insert("cpus".into(), limits.cpus.into());
        svc.insert("pids_limit".into(), u64::from(limits.pids).into());
        if !orig.contains_key("restart") {
            svc.insert("restart".into(), "unless-stopped".into());
        }
        let mut labels = Mapping::new();
        labels.insert("io.caloud.env".into(), env_id.into());
        if slot_b.is_some() {
            labels.insert("io.caloud.slot".into(), "b".into());
        }
        svc.insert("labels".into(), Value::Mapping(labels));
        let mut env: Vec<Value> = inject
            .iter()
            .find(|(s, _)| s == name)
            .map(|(_, n)| n.iter().map(|n| Value::String(n.clone())).collect())
            .unwrap_or_default();
        if let Some((_, mb)) = limits.gpu.filter(|_| gpu) {
            env.push(Value::String(format!("{GPU_MEMORY_VAR}={mb}")));
        }
        if !env.is_empty() {
            svc.insert("environment".into(), Value::Sequence(env));
        }
        services.insert(name.as_str().into(), Value::Mapping(svc));
    }
    let mut opts = Mapping::new();
    opts.insert("com.docker.network.bridge.name".into(), net.bridge().into());
    let mut ipam_cfg = Mapping::new();
    ipam_cfg.insert("subnet".into(), net.subnet().into());
    ipam_cfg.insert("gateway".into(), net.gateway().to_string().into());
    let mut ipam = Mapping::new();
    ipam.insert("config".into(), Value::Sequence(vec![Value::Mapping(ipam_cfg)]));
    let mut env_net = Mapping::new();
    env_net.insert("name".into(), project(env_id).into());
    if slot_b.is_some() {
        env_net.insert("external".into(), true.into());
    } else {
        env_net.insert("driver".into(), "bridge".into());
        env_net.insert("driver_opts".into(), Value::Mapping(opts));
        env_net.insert("ipam".into(), Value::Mapping(ipam));
    }
    let mut networks = Mapping::new();
    networks.insert(NET_KEY.into(), Value::Mapping(env_net));
    let mut root = Mapping::new();
    root.insert("services".into(), Value::Mapping(services));
    root.insert("networks".into(), Value::Mapping(networks));
    serde_yaml::to_string(&Value::Mapping(root)).map_err(|e| e.to_string())
}

/// Info: (20261219 - Luphia) slot B 的 compose 專案名稱（ADR 0031）
pub fn project_b(env_id: &str) -> String {
    format!("{}-b", project(env_id))
}

/// Info: (20261219 - Luphia) slot B 的基礎 compose（ADR 0031）：只留建置的服務；`depends_on`、`links` 只保留同為建置的服務；
/// Info: (20261219 - Luphia) 具名 volume 指向主專案的 volume（external），兩個 slot 共用資料；不帶頂層 networks
pub fn slot_b_compose(env_id: &str, compose: &ValidatedCompose, built: &[String]) -> Result<String, String> {
    let mut root = Mapping::new();
    let mut services = Mapping::new();
    for name in compose.services.iter().filter(|s| built.contains(s)) {
        let mut svc = compose.doc["services"][name.as_str()].as_mapping().cloned().unwrap_or_default();
        match svc.get_mut("depends_on") {
            Some(Value::Sequence(list)) => list.retain(|v| v.as_str().is_some_and(|d| built.iter().any(|b| b == d))),
            Some(Value::Mapping(m)) => m.retain(|k, _| k.as_str().is_some_and(|d| built.iter().any(|b| b == d))),
            _ => {}
        }
        if let Some(Value::Sequence(list)) = svc.get_mut("links") {
            list.retain(|v| {
                v.as_str()
                    .map(|l| l.split(':').next().unwrap_or(l))
                    .is_some_and(|d| built.iter().any(|b| b == d))
            });
        }
        services.insert(name.as_str().into(), Value::Mapping(svc));
    }
    root.insert("services".into(), Value::Mapping(services));
    if let Some(vols) = compose.doc.get("volumes").and_then(Value::as_mapping) {
        let mut out = Mapping::new();
        for (k, v) in vols {
            let Some(key) = k.as_str() else { continue };
            let name = v
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("{}_{key}", project(env_id)));
            let mut ext = Mapping::new();
            ext.insert("external".into(), true.into());
            ext.insert("name".into(), name.into());
            out.insert(key.into(), Value::Mapping(ext));
        }
        root.insert("volumes".into(), Value::Mapping(out));
    }
    for key in ["configs", "secrets"] {
        if let Some(v) = compose.doc.get(key) {
            root.insert(key.into(), v.clone());
        }
    }
    serde_yaml::to_string(&Value::Mapping(root)).map_err(|e| e.to_string())
}

/// Info: (20261219 - Luphia) 環境的 resolv.conf（外部 DNS）
pub fn resolv_conf(dns: &[String]) -> String {
    let mut s: String = dns.iter().map(|d| format!("nameserver {d}\n")).collect();
    s.push_str("options ndots:0\n");
    s
}

/// Info: (20261227 - Luphia) FR-ENV-21 只有獨立的 GPU 映像服務可以不參與驗證並單例交接。
pub const GPU_SINGLETON: &str = "gpu_singleton";

/// Info: (20261227 - Luphia) FR-ENV-21 控制面與 Runner 共用相同的服務清單。
pub fn singletons(c: &ValidatedCompose, public: &str) -> Result<Vec<String>, String> {
    let services = &c.doc["services"];
    let mut names = Vec::new();
    for name in &c.services {
        let svc = &services[name.as_str()];
        let Some(flag) = svc.get("x-caloud").and_then(|x| x.get(GPU_SINGLETON)) else {
            continue;
        };
        if flag.as_bool() == Some(false) {
            continue;
        }
        let dependent = c.services.iter().any(|other| {
            let spec = &services[other.as_str()];
            let dep = &spec["depends_on"];
            dep.get(name.as_str()).is_some()
                || dep
                    .as_sequence()
                    .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(name.as_str())))
                || spec["links"].as_sequence().is_some_and(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .any(|s| s.split(':').next() == Some(name.as_str()))
                })
        });
        if flag.as_bool() != Some(true) || !c.gpu_services.contains(name) || name == public || svc.get("build").is_some() || dependent {
            return Err(format!("{name} 的 gpu_singleton 僅適用於沒有其他服務依賴的非入口 GPU 映像服務"));
        }
        names.push(name.clone());
    }
    Ok(names)
}

/// Info: (20261227 - Luphia) FR-CI-04 先移除單例再生成驗證容器與測試沙箱，避免取得正式節點的顯卡。
pub fn verification_compose(mut c: ValidatedCompose, names: &[String]) -> Result<String, String> {
    let map = c.doc["services"].as_mapping_mut().ok_or("缺少 services")?;
    for name in names {
        map.remove(name.as_str());
    }
    serde_yaml::to_string(&c.doc).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_env_21_singleton_excludes_only_optional_gpu() {
        let y = "services:\n  web: {image: w}\n  node:\n    image: n\n    depends_on: [web]\n    deploy: {resources: {reservations: {devices: [{capabilities: [gpu]}]}}}\n    x-caloud: {gpu_singleton: true}\n";
        let parse = |s: &str| crate::validate_with(s, crate::Policy::platform(0)).unwrap();
        let c = parse(y);
        // Info: (20270101 - Luphia) FR-ENV-21 驗證環境排除單例，正式環境保留整卡。
        assert_eq!(gpu_memory(&c).unwrap(), vec![("node".into(), None)]);
        assert!(singletons(&c, "node").is_err());
        assert!(singletons(&parse(&y.replace("image: n", "build: .")), "web").is_err());
        let names = singletons(&c, "web").unwrap();
        assert_eq!(names, ["node"]);
        let projected = parse(&verification_compose(c, &names).unwrap());
        assert_eq!(projected.services, ["web"]);
        assert!(projected.gpu_services.is_empty());
        for dep in ["[node]", "{node: {condition: service_started}}"] {
            let y = y
                .replace("    depends_on: [web]\n", "")
                .replace("image: w", &format!("image: w, depends_on: {dep}"));
            assert!(singletons(&parse(&y), "web").is_err());
        }
    }

    use crate::policy::{validate_with, Policy};

    // Info: (20261219 - Luphia) FR-OPS-11、ADR 0015
    #[test]
    fn env_net_layout() {
        let n = EnvNet::new(0).unwrap();
        assert_eq!(n.subnet(), "10.240.0.0/24");
        assert_eq!(n.gateway(), Ipv4Addr::new(10, 240, 0, 1));
        assert_eq!(n.bridge(), "cld0");
        assert_eq!(n.service_ip(0), Some(Ipv4Addr::new(10, 240, 0, 10)));
        let n = EnvNet::new(300).unwrap();
        assert_eq!(n.subnet(), "10.241.44.0/24");
        assert_eq!(n.bridge(), "cld12c");
        let last = EnvNet::new(MAX_INDEX).unwrap();
        assert_eq!(last.subnet(), "10.255.255.0/24");
        assert!(last.bridge().len() <= 15);
        assert_eq!(last.service_ip(MAX_SERVICES - 1), Some(Ipv4Addr::new(10, 255, 255, 131)));
        assert_eq!(last.service_ip(MAX_SERVICES), None);
        assert_eq!(last.service_ip_b(0), Some(Ipv4Addr::new(10, 255, 255, 132)));
        assert_eq!(last.service_ip_b(MAX_SERVICES - 1), Some(Ipv4Addr::new(10, 255, 255, 253)));
        assert!(EnvNet::new(MAX_INDEX + 1).is_none());
        assert!(PROBE_INDEXES.iter().all(|i| *i > MAX_ALLOC_INDEX));
    }

    // Info: (20261219 - Luphia) FR-OPS-11、ADR 0015：gVisor、只接環境網路、固定 IP、名稱解析
    // Info: (20261219 - Luphia) ADR 0031：slot B 只含建置的服務、用 slot B 的 IP、接主專案的網路與 volume
    #[test]
    fn slot_b_compose_and_override() {
        let y = "services:\n  db:\n    image: postgres:16\n    volumes: [pg:/var/lib/postgresql/data]\n  web:\n    image: caloud-env/k2m9xq7a/web:1\n    depends_on: [db, worker]\n    volumes: [objects:/data]\n  worker:\n    image: caloud-env/k2m9xq7a/worker:1\n    depends_on:\n      db: {condition: service_healthy}\nvolumes:\n  pg: {}\n  objects: {name: shared-objects}\n";
        let c = validate_with(y, Policy::platform(0)).unwrap();
        let built = vec!["web".to_string(), "worker".to_string()];
        let base: Value = serde_yaml::from_str(&slot_b_compose("k2m9xq7a", &c, &built).unwrap()).unwrap();
        assert!(base["services"].get("db").is_none());
        assert_eq!(
            base["services"]["web"]["depends_on"],
            serde_yaml::from_str::<Value>("[worker]").unwrap()
        );
        assert!(base["services"]["worker"]["depends_on"].as_mapping().unwrap().is_empty());
        assert_eq!(base["volumes"]["pg"]["name"], "caloud-env-k2m9xq7a_pg");
        assert_eq!(base["volumes"]["objects"]["name"], "shared-objects");
        assert_eq!(base["volumes"]["objects"]["external"], true);
        let net = EnvNet::new(3).unwrap();
        let o: Value =
            serde_yaml::from_str(&env_override_slot("k2m9xq7a", &c, &net, Limits::default(), &[], &[], Some(&built)).unwrap()).unwrap();
        assert!(o["services"].get("db").is_none());
        assert_eq!(o["services"]["web"]["networks"]["caloud_env"]["ipv4_address"], "10.240.3.133");
        assert_eq!(o["networks"]["caloud_env"]["external"], true);
        assert_eq!(o["networks"]["caloud_env"]["name"], "caloud-env-k2m9xq7a");
        let hosts: Vec<&str> = o["services"]["web"]["extra_hosts"]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(hosts, ["db:10.240.3.10", "web:10.240.3.133", "worker:10.240.3.134"]);
        assert_eq!(o["services"]["web"]["labels"]["io.caloud.slot"], "b");
        assert_eq!(project_b("k2m9xq7a"), "caloud-env-k2m9xq7a-b");
        // Info: (20261219 - Luphia) slot A：與原本相同
        let a: Value = serde_yaml::from_str(&env_override_limits("k2m9xq7a", &c, &net, Limits::default(), &[], &[]).unwrap()).unwrap();
        assert_eq!(a["services"]["web"]["networks"]["caloud_env"]["ipv4_address"], "10.240.3.11");
        assert!(a["networks"]["caloud_env"].get("external").is_none());
    }

    #[test]
    fn override_isolates_environment() {
        let y = "services:\n  web:\n    image: nginx:1.27\n    networks: [front]\n  db:\n    image: postgres:16\n    restart: always\nnetworks:\n  front: {}\n";
        let c = validate_with(y, Policy::platform(0)).unwrap();
        let o = env_override("k2m9xq7a4tz1", &c, &EnvNet::new(5).unwrap(), Limits::default()).unwrap();
        // Info: (20261219 - Luphia) ADR 0019：只有指定的服務加上變數名稱，不含值
        // Info: (20261226 - Luphia) FR-CI-11 臨時容器沿用隔離策略，不重用服務 IP。
        let job = release_override(&o, &c.services[0]).unwrap();
        assert!(job.contains("!override") && job.contains("runsc"));
        assert_eq!(job.matches("ipv4_address").count() + 1, o.matches("ipv4_address").count());
        assert!(release_override(&o, "not-a-service").is_err());
        let inj = env_override_with(
            "k2m9xq7a4tz1",
            &c,
            &EnvNet::new(5).unwrap(),
            Limits::default(),
            &[("web".to_string(), vec!["SESSION_SECRET".to_string()])],
        )
        .unwrap();
        let d: Value = serde_yaml::from_str(&inj).unwrap();
        assert_eq!(d["services"]["web"]["environment"][0], "SESSION_SECRET");
        assert!(d["services"]["db"].get("environment").is_none());
        assert!(!o.contains("environment"));
        let doc: Value = serde_yaml::from_str(&o).unwrap();
        let web = &doc["services"]["web"];
        assert_eq!(web["runtime"], "runsc");
        assert_eq!(web["mem_limit"], "1024m");
        assert_eq!(web["restart"], "unless-stopped");
        assert!(doc["services"]["db"].get("restart").is_none(), "保留原本的 restart");
        assert!(o.contains("networks: !override"), "{o}");
        assert!(o.contains("ipv4_address: 10.240.5.10"));
        assert!(o.contains("ipv4_address: 10.240.5.11"));
        assert!(o.contains("web:10.240.5.10") && o.contains("db:10.240.5.11"));
        assert!(o.contains("./resolv.conf:/etc/resolv.conf:ro"));
        assert_eq!(doc["networks"]["caloud_env"]["name"], "caloud-env-k2m9xq7a4tz1");
        assert_eq!(
            doc["networks"]["caloud_env"]["driver_opts"]["com.docker.network.bridge.name"],
            "cld5"
        );
        assert_eq!(doc["networks"]["caloud_env"]["ipam"]["config"][0]["subnet"], "10.240.5.0/24");
        assert_eq!(
            service_ips(&c, &EnvNet::new(5).unwrap()),
            vec![
                ("web".to_string(), Ipv4Addr::new(10, 240, 5, 10)),
                ("db".to_string(), Ipv4Addr::new(10, 240, 5, 11))
            ]
        );

        let b = validate_with("services:\n  web:\n    build: .\n", Policy::platform(0)).unwrap();
        assert!(env_override("x1x1x1", &b, &EnvNet::new(0).unwrap(), Limits::default())
            .unwrap_err()
            .contains("image"));
        assert_eq!(resolv_conf(&["1.1.1.1".into()]), "nameserver 1.1.1.1\noptions ndots:0\n");
        assert!(!needs_gpu(&c));
    }

    // Info: (20261219 - Luphia) ADR 0022：只有宣告 GPU 的服務用 runsc-gpu，宣告改為 CDI 裝置
    #[test]
    fn gpu_services_use_nvproxy_runtime() {
        let y = "services:\n  infer:\n    image: x\n    deploy: {resources: {limits: {cpus: '2'}, reservations: {devices: [{capabilities: [gpu], device_ids: ['3']}]}}}\n  web:\n    image: y\n";
        let c = validate_with(y, Policy::platform(0)).unwrap();
        assert!(needs_gpu(&c));
        let o = env_override("g1g1g1g1", &c, &EnvNet::new(1).unwrap(), Limits::default()).unwrap();
        let d: Value = serde_yaml::from_str(&o).unwrap();
        assert_eq!(d["services"]["infer"]["runtime"], RUNTIME_GPU);
        assert_eq!(d["services"]["web"]["runtime"], RUNTIME);
        assert!(d["services"]["web"].get("deploy").is_none());
        assert!(o.contains("devices: !reset []"), "{o}");
        assert_eq!(d["services"]["infer"]["devices"][0], GPU_DEVICE);
        assert!(d["services"]["web"].get("devices").is_none());
        assert!(declares_gpu(y) && !declares_gpu("services: {web: {image: y}}") && !declares_gpu("::"));
    }

    // Info: (20261219 - Luphia) FR-ENV-21：顯示記憶體宣告、只掛分到的卡並注入配置量
    #[test]
    fn gpu_memory_declaration_and_single_card() {
        let y = "services:\n  llm:\n    image: x\n    environment: [A=1]\n    deploy: {resources: {reservations: {devices: [{capabilities: [gpu]}]}}}\n    x-caloud: {gpu_memory: 12g}\n  tts:\n    image: x\n    deploy: {resources: {reservations: {devices: [{capabilities: [gpu]}]}}}\n  web:\n    image: y\n    x-caloud: {gpu_memory: 4g}\n";
        let c = validate_with(y, Policy::platform(0)).unwrap();
        assert_eq!(gpu_memory(&c).unwrap(), vec![("llm".into(), Some(12_288)), ("tts".into(), None)]);
        let bad = y.replace("12g", "lots");
        assert!(gpu_memory(&validate_with(&bad, Policy::platform(0)).unwrap())
            .unwrap_err()
            .contains("llm"));
        let small = y.replace("12g", "100m");
        assert!(gpu_memory(&validate_with(&small, Policy::platform(0)).unwrap())
            .unwrap_err()
            .contains("256"));
        let per = vec![(
            "llm".to_string(),
            Limits {
                gpu: Some((1, 12_288)),
                ..Limits::default()
            },
        )];
        let o = env_override_slot(
            "g1g1g1g1",
            &c,
            &EnvNet::new(1).unwrap(),
            Limits::default(),
            &per,
            &[("llm".into(), vec!["SECRET".into()])],
            None,
        )
        .unwrap();
        let d: Value = serde_yaml::from_str(&o).unwrap();
        assert_eq!(d["services"]["llm"]["devices"][0], "caloud.dev/gpu=1");
        assert_eq!(d["services"]["llm"]["environment"][0], "SECRET");
        assert_eq!(d["services"]["llm"]["environment"][1], "CALOUD_GPU_MEMORY_MB=12288");
        // Info: (20261219 - Luphia) 沒有分卡資訊的 GPU 服務維持全部的卡、不注入
        assert_eq!(d["services"]["tts"]["devices"][0], GPU_DEVICE);
        assert!(d["services"]["tts"].get("environment").is_none());
        // Info: (20261219 - Luphia) 非 GPU 服務即使有分卡資訊也不掛
        let per = vec![(
            "web".to_string(),
            Limits {
                gpu: Some((0, 1)),
                ..Limits::default()
            },
        )];
        let o = env_override_slot("g1g1g1g1", &c, &EnvNet::new(1).unwrap(), Limits::default(), &per, &[], None).unwrap();
        let d: Value = serde_yaml::from_str(&o).unwrap();
        assert!(d["services"]["web"].get("devices").is_none() && d["services"]["web"].get("environment").is_none());
    }

    // Info: (20261219 - Luphia) ADR 0025：compose 宣告的資源、各服務的上限
    #[test]
    fn declared_and_per_service_limits() {
        let mb = |s: &str| parse_memory_mb(&Value::String(s.into()));
        assert_eq!(mb("12g"), Some(12288));
        assert_eq!(mb("1.5G"), Some(1536));
        assert_eq!(mb("512m"), Some(512));
        assert_eq!(mb("512mb"), Some(512));
        assert_eq!(mb("2048k"), Some(2));
        assert_eq!(mb("1073741824"), Some(1024));
        assert_eq!(parse_memory_mb(&Value::Number(2147483648u64.into())), Some(2048));
        assert_eq!(mb("x"), None);
        assert_eq!(mb("-1g"), None);
        let y = "services:\n  infer:\n    image: x\n    mem_limit: 12g\n    cpus: 4\n    deploy: {resources: {limits: {memory: 8G, cpus: '6'}}}\n  web:\n    image: y\n";
        let c = validate_with(y, Policy::platform(0)).unwrap();
        let d = declared_limits(&c);
        assert_eq!(
            d,
            vec![
                Declared {
                    service: "infer".into(),
                    memory_mb: Some(8192),
                    cpus: Some(4.0)
                },
                Declared {
                    service: "web".into(),
                    memory_mb: None,
                    cpus: None
                },
            ]
        );
        let big = Limits {
            cpus: 4.0,
            memory_mb: 8192,
            pids: 512,
            gpu: None,
        };
        let o = env_override_limits(
            "l1l1l1l1",
            &c,
            &EnvNet::new(2).unwrap(),
            Limits::default(),
            &[("infer".into(), big)],
            &[],
        )
        .unwrap();
        let v: Value = serde_yaml::from_str(&o).unwrap();
        assert_eq!(v["services"]["infer"]["mem_limit"], "8192m");
        assert_eq!(v["services"]["infer"]["cpus"], 4.0);
        assert_eq!(v["services"]["web"]["mem_limit"], "1024m");
        assert!(o.contains("limits: !reset {}"), "原本的 deploy.resources.limits 移除：{o}");
        assert!(v["services"]["web"].get("deploy").is_none());
    }
}
