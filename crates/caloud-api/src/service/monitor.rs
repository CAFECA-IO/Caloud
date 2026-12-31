//! Info: (20261220 - Luphia) FR-OPS-39 每個正式環境共用一份探測、流量與容器快照，頁面讀取不觸發 Docker。
use crate::{
    error::{ApiError, ApiResult},
    AppState,
};
use caloud_core::{
    agent::{EnvService, GpuAssign, GpuSample},
    model::Project,
    now,
};
use caloud_proxy::routes::Traffic;
use futures_util::{stream, StreamExt, TryStreamExt};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(sqlx::FromRow)]
struct Target {
    project: String,
    compose: String,
    subdomain: String,
    node: String,
    hostname: String,
    public_ip: String,
    public_port: i64,
    running_commit: Option<String>,
    services: String,
    gpus: String,
}
pub fn spawn(s: AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(30));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            if let Err(e) = sample(&s).await {
                tracing::warn!(error=?e,"project monitor failed")
            }
        }
    });
}
pub async fn sample(s: &AppState) -> ApiResult<()> {
    let mut traffic = s.routes.take_traffic();
    let targets: Vec<Target> = sqlx::query_as(
        "SELECT project,compose,subdomain,node,hostname,public_ip,public_port,running_commit,services,gpus FROM environments
 WHERE kind='production' AND project IS NOT NULL AND status='running' AND public_ip IS NOT NULL",
    )
    .fetch_all(&s.db)
    .await?;
    let jobs = targets.into_iter().map(|t| {
        let addr = format!("{}:{}", t.public_ip, t.public_port);
        let counts = traffic.remove(&(t.node.clone(), format!("http://{addr}"))).unwrap_or_default();
        async move {
            if let Err(e) = collect(s, &t, addr, counts).await {
                tracing::warn!(error=?e,project=%t.project,"project sample failed")
            }
        }
    });
    stream::iter(jobs).buffer_unordered(16).collect::<Vec<_>>().await;
    sqlx::query("DELETE FROM project_samples WHERE at < ?")
        .bind(now() - 604800)
        .execute(&s.db)
        .await?;
    Ok(())
}
// Info: (20270101 - Luphia) FR-OPS-39、FR-ENV-21 卡號與預留量以本環境排程為準，不採用 Runner 自報的配額。
fn assigned_memory(cards: &[GpuAssign], raw: &Value) -> Value {
    let mut reserved = std::collections::BTreeMap::<u32, u64>::new();
    for card in cards {
        let amount = reserved.entry(card.index).or_default();
        *amount = amount.saturating_add(card.memory_mb);
    }
    let mut samples = std::collections::HashMap::new();
    for row in raw.as_array().into_iter().flatten() {
        if let Ok(sample) = serde_json::from_value::<GpuSample>(row.clone()) {
            if reserved.contains_key(&sample.index) {
                samples.entry(sample.index).or_insert_with(|| sample.validated());
            }
        }
    }
    Value::Array(
        reserved
            .into_iter()
            .map(|(index, reserved_mib)| {
                let sample = samples.get(&index);
                json!({"index": index,"reserved_mib": reserved_mib,
            "used_mib":sample.and_then(|s|s.used_mib),"total_mib":sample.and_then(|s|s.total_mib),
            "utilization_pct":sample.and_then(|s|s.utilization_pct)})
            })
            .collect(),
    )
}

async fn stats(s: &AppState, t: &Target) -> anyhow::Result<Value> {
    let cards: Vec<GpuAssign> = serde_json::from_str(&t.gpus)?;
    let gpu = cards.iter().map(|g| g.index.to_string()).collect::<Vec<_>>().join(",");
    let line = format!("STATS {} {}", t.subdomain, if gpu.is_empty() { "-" } else { &gpu });
    let mut stream = s.tunnels.open_line(&t.node, &line, Duration::from_secs(12)).await?.take(256 * 1024);
    let mut buf = vec![];
    stream.read_to_end(&mut buf).await?;
    let mut data: Value = serde_json::from_slice(&buf)?;
    anyhow::ensure!(data["containers"].is_array(), "missing stats");
    data["gpu_memory"] = assigned_memory(&cards, &data["gpu_memory"]);
    Ok(data)
}
// Info: (20261220 - Luphia) FR-OPS-39 沿用 Edge 所使用的通道，只讀 HTTP 狀態碼。
async fn probe(s: &AppState, t: &Target, addr: &str) -> bool {
    // Info: (20261229 - Luphia) FR-OPS-44
    match caloud_core::db::HttpMode::parse(&t.compose) {
        None => return false,
        Some(caloud_core::db::HttpMode::Default) => {}
        Some(mode) => return super::deploy::probe_mode(&s.tunnels, Some(&t.node), addr, &t.hostname, mode).await,
    }
    let job = async {
        let mut io = s.tunnels.dial(Some(&t.node), addr).await.ok()?;
        io.write_all(
            format!(
                "GET / HTTP/1.1\r\nHost: {}\r\nUser-Agent: Caloud-Monitor\r\nConnection: close\r\n\r\n",
                t.hostname
            )
            .as_bytes(),
        )
        .await
        .ok()?;
        let mut buf = [0; 12];
        io.read_exact(&mut buf).await.ok()?;
        let code = std::str::from_utf8(&buf).ok()?.split_whitespace().nth(1)?.parse::<u16>().ok()?;
        Some(buf.starts_with(b"HTTP/") && (200..500).contains(&code))
    };
    matches!(tokio::time::timeout(Duration::from_secs(8), job).await, Ok(Some(true)))
}
fn transition(prev: i64, down: bool, ok: bool) -> (i64, bool) {
    let n = if ok { prev.max(0) + 1 } else { prev.min(0) - 1 };
    (n, n <= -3 || (down && n < 3))
}
async fn collect(s: &AppState, t: &Target, addr: String, traffic: Traffic) -> ApiResult<()> {
    let (ok, result) = tokio::join!(probe(s, t, &addr), tokio::time::timeout(Duration::from_secs(15), stats(s, t)));
    let at = now();
    let last: Option<(i64, bool, Option<String>)> = sqlx::query_as(
        "SELECT streak,down,stats FROM project_samples WHERE project=? AND env=? AND revision IS ? AND at>? ORDER BY at DESC LIMIT 1",
    )
    .bind(&t.project)
    .bind(&t.subdomain)
    .bind(&t.running_commit)
    .bind(at - 90)
    .fetch_optional(&s.db)
    .await?;
    let (n, down, prev) = last.unwrap_or_default();
    let (streak, down) = transition(n, down, ok);
    // Info: (20261220 - Luphia) FR-OPS-39 舊 Runner 或通道失敗時仍可保存 HTTP 探測，容器標示未知。
    let mut snapshot = match result {
        Ok(Ok(v)) => v,
        _ => Value::Null,
    };
    let old: Value = prev.and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default();
    let services: Vec<EnvService> = serde_json::from_str(&t.services).unwrap_or_default();
    let missing = snapshot.is_null();
    if missing {
        snapshot = json!({});
    }
    snapshot["expected"] = json!(services.iter().map(|s| &s.name).collect::<Vec<_>>());
    let incomplete = snapshot["containers"].as_array().is_some_and(|items| {
        items.is_empty()
            || services.iter().any(|svc| !items.iter().any(|c| c["service"] == svc.name))
            || items.iter().any(|c| {
                c["state"] != "running"
                    || c["health"] == "unhealthy"
                    || c["health"] == "starting"
                    || c["oom"] == true
                    || old["containers"].as_array().is_some_and(|rows| {
                        rows.iter()
                            .any(|p| p["name"] == c["name"] && p["restarts"].as_u64() < c["restarts"].as_u64())
                    })
            })
    });
    let bad = traffic.total() >= 20 && (traffic.errors * 100 >= traffic.total() * 5 || traffic.p95().is_some_and(|x| x > 2000));
    let health = if down {
        "down"
    } else if !ok || incomplete || bad {
        "degraded"
    } else if missing {
        "unknown"
    } else {
        "healthy"
    };
    let stored=sqlx::query("INSERT INTO project_samples(project,at,env,revision,ok,health,streak,down,traffic,stats)
 SELECT ?,?,?,?,?,?,?,?,?,? WHERE EXISTS(SELECT 1 FROM environments WHERE subdomain=? AND project=? AND node=? AND status='running' AND running_commit IS ?)")
 .bind(&t.project).bind(at).bind(&t.subdomain).bind(&t.running_commit).bind(ok).bind(health).bind(streak).bind(down)
 .bind(json!([traffic.errors,traffic.bins]).to_string()).bind(snapshot.to_string())
 .bind(&t.subdomain).bind(&t.project).bind(&t.node).bind(&t.running_commit).execute(&s.db).await?;
    if stored.rows_affected() == 1 {
        super::recovery::check(s, &t.project, &snapshot, streak, at).await?;
    }
    Ok(())
}

#[derive(Default)]
struct Bucket {
    n: u64,
    ok: u64,
    http: Traffic,
    usage: [(f64, u64); 3],
}
impl Bucket {
    fn add(&mut self, ok: bool, http: &Traffic, usage: [Option<f64>; 3]) {
        self.n += 1;
        self.ok += u64::from(ok);
        self.http.merge(http);
        for ((sum, count), x) in self.usage.iter_mut().zip(usage) {
            if let Some(v) = x {
                *sum += v;
                *count += 1;
            }
        }
    }
    fn value(&self) -> Value {
        let requests = self.http.total();
        let [cpu, memory, gpu] = self.usage.map(|(sum, n)| if n > 0 { Some(sum / n as f64) } else { None });
        json!({"samples":self.n,"availability":if self.n>0 {Some(100.*self.ok as f64/self.n as f64)} else {None},
 "requests":requests,"p95":self.http.p95(),"error_rate":if requests>0 {Some(100.*self.http.errors as f64/requests as f64)} else {None},"cpu":cpu,"memory":memory,"gpu":gpu})
    }
}
fn average(iter: impl Iterator<Item = f64>) -> Option<f64> {
    let (sum, n) = iter.fold((0., 0), |(s, n), x| (s + x, n + 1));
    (n > 0).then(|| sum / f64::from(n))
}
fn usage(stats: &Value) -> [Option<f64>; 3] {
    let items = stats["containers"].as_array().map(Vec::as_slice).unwrap_or_default();
    let cpu = items.iter().filter_map(|c| c["cpu"].as_f64()).reduce(|a, b| a + b);
    [
        cpu,
        average(items.iter().filter_map(|c| c["memory"].as_f64())),
        stats["gpu"].as_array().and_then(|a| average(a.iter().filter_map(Value::as_f64))),
    ]
}

fn eta(mut values: Vec<i64>, start: i64, at: i64) -> Value {
    values.retain(|n| *n > 0);
    values.sort_unstable();
    let n = values.len();
    if n < 5 {
        return json!({"samples":n});
    }
    let low = start + values[n.div_ceil(2) - 1];
    let high = start + values[(n * 9).div_ceil(10) - 1];
    json!({"samples":n,"low":low,"high":high,"delayed":at>high})
}
#[derive(sqlx::FromRow)]
struct Active {
    test: Option<String>,
    id: String,
    status: String,
    stage: Option<String>,
    commit_sha: String,
    started: i64,
    deploy_after: bool,
    settings: Option<String>,
    times: String,
}
// Info: (20261227 - Luphia) FR-CI-12 依保留的輸出區分重新建置與晉升，未知路徑不推算。
const DEPLOY_SAMPLES: &str = "
SELECT finished_at-COALESCE(json_extract(phase_times,?1),created_at) FROM deployments
 WHERE project=?2 AND env=?3 AND strategy IS ?4 AND status='success' AND finished_at IS NOT NULL
 AND image_route>0 AND image_route=(SELECT image_route FROM deployments WHERE id=?6)
 AND (?5='fetch' OR json_extract(phase_times,?1) IS NOT NULL) ORDER BY created_at DESC LIMIT 20";

// Info: (20261227 - Luphia) FR-CI-12 同節點同版已通過才算重驗，排除 PR 與不同的發布方式。
const VERIFY_SAMPLES: &str = "
WITH cohort AS (
 SELECT v.*, EXISTS(SELECT 1 FROM verifications prev WHERE prev.project=v.project AND prev.node IS v.node
 AND prev.settings IS v.settings AND prev.commit_sha=v.commit_sha AND prev.status='passed' AND prev.trigger!='pr'
 AND prev.finished_at<=v.created_at AND prev.id!=v.id) retry
 FROM verifications v WHERE project=?5 AND settings IS ?6 AND trigger!='pr' AND deploy_after=?1
 AND node IS (SELECT node FROM verifications WHERE id=?7) AND (status='passed' OR id=?7)
)
SELECT (CASE WHEN ?1 THEN (SELECT d.finished_at FROM deployments d WHERE d.project=v.project AND d.commit_sha=v.commit_sha
 AND d.env=?2 AND d.strategy IS ?3 AND d.status='success' AND d.created_at BETWEEN v.finished_at AND v.finished_at+120
 ORDER BY d.created_at LIMIT 1) ELSE v.finished_at END) - json_extract(stage_times,?4) AS duration
 FROM cohort v WHERE status='passed' AND retry=(SELECT retry FROM cohort WHERE id=?7)
 AND duration IS NOT NULL ORDER BY created_at DESC LIMIT 20";

async fn progress(s: &AppState, p: &Project, env: &str) -> ApiResult<Value> {
    let dep: Option<Active> = sqlx::query_as(
        "SELECT id,status,CASE WHEN status='in_progress' THEN
            (SELECT stage FROM environments WHERE subdomain=deployments.env)
            ELSE stage END stage,commit_sha,created_at started,1 deploy_after,strategy settings,phase_times times,NULL test
         FROM deployments WHERE project=? AND env=? ORDER BY created_at DESC,rowid DESC LIMIT 1",
    )
    .bind(&p.id)
    .bind(env)
    .fetch_optional(&s.db)
    .await?;
    let run: Option<Active> = sqlx::query_as(
        "SELECT id,status,COALESCE(stage,(SELECT key FROM json_each(verifications.stages) WHERE value='failed' LIMIT 1)) stage,
            commit_sha,COALESCE(started_at,created_at) started,deploy_after,settings,stage_times times,json_extract(stages,'$.test') test
         FROM verifications WHERE project=? AND trigger!='pr' ORDER BY created_at DESC,rowid DESC LIMIT 1",
    )
    .bind(&p.id)
    .fetch_optional(&s.db)
    .await?;
    let deploying = dep.as_ref().is_some_and(|d| {
        d.status == "in_progress"
            || run
                .as_ref()
                .is_none_or(|v| v.started <= d.started && !matches!(v.status.as_str(), "queued" | "running"))
    });
    let strategy = dep.as_ref().and_then(|d| d.settings.as_deref());
    let Some(a) = (if deploying { dep.as_ref() } else { run.as_ref() }) else {
        return Ok(Value::Null);
    };
    let mut result = json!({"id":a.id,"status":a.status,"stage":a.stage,"commit":a.commit_sha,"started":a.started,"deploy":deploying,"auto":a.deploy_after,"test":a.test});
    if !deploying && matches!(a.status.as_str(), "failed" | "error" | "queued" | "running") {
        let issue: Option<(String, String, String, i64, i64, i64)> = sqlx::query_as(
            "WITH failures AS (
               SELECT v.id,i.stage,CASE WHEN i.rule='start/failed' AND i.detail LIKE '%pool overlaps with other one on this address space%'
                 THEN 'infra/network_pool_overlap' ELSE i.rule END cause,v.created_at,v.rowid seq,i.severity
               FROM verifications v JOIN verification_issues i ON i.verification=v.id
               WHERE v.project=?1 AND v.commit_sha=?2 AND v.trigger!='pr' AND v.status IN ('failed','error')
                 AND i.severity IN ('blocker','high') AND v.rowid>COALESCE((SELECT MAX(rowid) FROM verifications
                   WHERE project=?1 AND commit_sha=?2 AND trigger!='pr' AND status='passed'),0)
             ), latest AS (SELECT * FROM failures ORDER BY seq DESC,severity,cause LIMIT 1)
             SELECT l.id,l.stage,l.cause,MIN(f.created_at),MAX(f.created_at),COUNT(DISTINCT f.id)
             FROM latest l JOIN failures f ON l.stage=f.stage AND l.cause=f.cause GROUP BY l.id,l.stage,l.cause",
        )
        .bind(&p.id)
        .bind(&a.commit_sha)
        .fetch_optional(&s.db)
        .await?;
        if let Some((id, stage, rule, first, last, count)) = issue {
            // Info: (20261226 - Luphia) FR-CI-11 同一執行的一個議題列出所有不同的阻擋原因。
            let causes:Vec<(String,String,String)>=sqlx::query_as(
                "SELECT DISTINCT stage,rule,title FROM verification_issues WHERE verification=? AND severity IN ('blocker','high') ORDER BY stage,rule,title"
            ).bind(&id).fetch_all(&s.db).await?;
            let causes: Vec<_> = causes
                .into_iter()
                .map(|(stage, rule, title)| json!({"stage":stage,"rule":rule,"title":title}))
                .collect();
            result["issue"] = json!({"id":id,"stage":stage,"rule":rule,"last":last,"first":first,"count":count,"causes":causes});
        }
    }
    if !matches!(a.status.as_str(), "running" | "in_progress") {
        return Ok(result);
    }
    let times: Value = serde_json::from_str(&a.times).unwrap_or_default();
    let stage = a.stage.as_deref().unwrap_or("fetch");
    let start = if deploying {
        times[stage].as_i64()
    } else {
        times[stage][0].as_i64()
    }
    .unwrap_or(a.started);
    let values: Vec<i64> = if deploying {
        sqlx::query_scalar(DEPLOY_SAMPLES)
            .bind(format!("$.{stage}"))
            .bind(&p.id)
            .bind(env)
            .bind(strategy)
            .bind(stage)
            .bind(&a.id)
            .fetch_all(&s.db)
            .await?
    } else {
        sqlx::query_scalar(VERIFY_SAMPLES)
            .bind(a.deploy_after)
            .bind(env)
            .bind(strategy)
            .bind(format!("$.{stage}[0]"))
            .bind(&p.id)
            .bind(&a.settings)
            .bind(&a.id)
            .fetch_all(&s.db)
            .await?
    };
    result["eta"] = eta(values, start, now());
    Ok(result)
}
pub async fn snapshot(s: &AppState, p: &Project) -> ApiResult<Value> {
    let env = super::deploy::production(s, &p.id).await?;
    let sub = env.as_ref().map(|e| e.subdomain.as_str()).unwrap_or_default();
    let last: Option<(i64, String, Option<String>)> =
        sqlx::query_as("SELECT at,health,revision FROM project_samples WHERE project=? AND env=? ORDER BY at DESC LIMIT 1")
            .bind(&p.id)
            .bind(sub)
            .fetch_optional(&s.db)
            .await?;
    let (at, state, revision) = last.unwrap_or_default();
    let health = match env.as_ref() {
        None => "none",
        Some(e) if e.status == "paused" => "paused",
        Some(e) if e.status == "failed" => "down",
        Some(e) if e.status != "running" || now() - at > 90 || revision != e.running_commit => "unknown",
        _ => &state,
    };
    let end = now();
    let hourly: Vec<(i64, i64, i64, i64, i64, Option<i64>)> = sqlx::query_as(
        "SELECT (?1-at)/3600,COUNT(*),SUM(ok),SUM(health!='unknown'),
         MAX(CASE health WHEN 'down' THEN 3 WHEN 'degraded' THEN 2 ELSE 1 END),
         MAX(CASE WHEN health IN ('down','degraded') THEN at END)
         FROM project_samples WHERE project=?2 AND at>?1-86400 AND at<=?1 GROUP BY 1",
    )
    .bind(end)
    .bind(&p.id)
    .fetch_all(&s.db)
    .await?;
    let mut history = ["unknown"; 24];
    let (mut total, mut passed) = (0, 0);
    let mut last_incident = None;
    for (bin, count, ok, valid, worst, last) in hourly {
        total += count;
        passed += ok;
        last_incident = last_incident.max(last);
        history[23 - bin as usize] = match worst {
            3 => "down",
            2 => "degraded",
            _ if valid >= 96 => "healthy",
            _ => "unknown",
        };
    }
    let availability = if total > 0 {
        Some(100. * passed as f64 / total as f64)
    } else {
        None
    };
    Ok(
        json!({"at":at,"health":health,"live":env.as_ref().and_then(|e|e.running_commit.as_ref()),"availability":availability,"history":history,"last_incident":last_incident,"release":progress(s,p,sub).await?}),
    )
}
pub async fn detail(s: &AppState, p: &Project, hours: i64) -> ApiResult<Value> {
    if !matches!(hours, 1 | 24 | 168) {
        return Err(ApiError::BadRequest("監控範圍必須是 1、24 或 168 小時。".into()));
    }
    let mut result = snapshot(s, p).await?;
    let end = now();
    let begin = end - hours * 3600;
    let mut groups: [Bucket; 48] = std::array::from_fn(|_| Bucket::default());
    let mut total = Bucket::default();
    let mut rows = sqlx::query_as::<_, (i64, bool, String, Option<String>, String, Option<String>, bool)>(
        "SELECT at,ok,traffic,stats,health,revision,down FROM project_samples WHERE project=? AND at>? AND at<=? ORDER BY at",
    )
    .bind(&p.id)
    .bind(begin)
    .bind(end)
    .fetch(&s.db);
    let mut matrix = super::health::Matrix::default();
    let mut changes = Vec::new();
    let mut last = None;
    let mut containers = Value::Null;
    let mut gpu_memory = Vec::new();
    let mut trends = std::collections::HashMap::<String, [Bucket; 48]>::new();
    let mut counters = std::collections::HashMap::new();
    let mut restarts = std::collections::HashMap::<String, u64>::new();
    while let Some((at, ok, traffic, stats, health, revision, down)) = rows.try_next().await? {
        let (errors, bins) = serde_json::from_str(&traffic).unwrap_or_default();
        let http = Traffic { errors, bins };
        let stats: Value = stats.and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default();
        let values = usage(&stats);
        total.add(ok, &http, values);
        let index = ((at - begin - 1) * 48 / (hours * 3600)).clamp(0, 47) as usize;
        let bad = http.total() >= 20 && (http.errors * 100 >= http.total() * 5 || http.p95().is_some_and(|x| x > 2000));
        matrix.sample(
            at,
            index / 2,
            revision.as_deref(),
            if down {
                3
            } else if !ok || bad {
                2
            } else {
                1
            },
            &stats,
            at > end - 900 && revision.as_deref() == result["live"].as_str(),
        );
        groups[index].add(ok, &http, values);
        if last.as_ref() != Some(&health) {
            changes.push(json!({"at":at,"health":health,"previous":last,"commit":revision}));
            last = Some(health);
        }
        if let Some(items) = stats["containers"].as_array() {
            for c in items {
                let name = c["name"].as_str().unwrap_or_default().to_string();
                let buckets = trends
                    .entry(name.clone())
                    .or_insert_with(|| std::array::from_fn(|_| Bucket::default()));
                buckets[index].add(ok, &Traffic::default(), [c["cpu"].as_f64(), c["memory"].as_f64(), None]);
                let n = c["restarts"].as_u64().unwrap_or(0);
                if let Some(old) = counters.insert(name.clone(), n) {
                    *restarts.entry(name).or_default() += n.checked_sub(old).unwrap_or(n);
                }
            }
        }
        if Some(at) == result["at"].as_i64() {
            containers = stats["containers"].clone();
            // Info: (20270101 - Luphia) FR-OPS-39 不把舊版本或過期的整卡讀值當成即時數據。
            if at > end - 90 && revision.as_deref() == result["live"].as_str() {
                gpu_memory = stats["gpu_memory"].as_array().cloned().unwrap_or_default();
            }
        }
    }
    if let Some(items) = containers.as_array_mut() {
        for c in items {
            let name = c["name"].as_str().unwrap_or_default();
            let delta = restarts.get(name).copied();
            let points = trends.get(name).map(|bins| {
                bins.iter()
                    .map(|b| {
                        let v = b.value();
                        json!({"cpu":v["cpu"],"memory":v["memory"]})
                    })
                    .collect::<Vec<_>>()
            });
            if let Some(obj) = c.as_object_mut() {
                obj.remove("id");
                obj.remove("recoverable");
            }
            c["restart_delta"] = json!(delta);
            c["points"] = json!(points);
        }
    }
    let latest = if matches!(result["health"].as_str(), Some("none" | "paused" | "unknown")) {
        0
    } else {
        result["at"].as_i64().unwrap_or_default()
    };
    result["matrix"] = matrix.finish(hours * 5, latest);
    result["window_start"] = begin.into();
    result["window_end"] = end.into();
    result["actions"]=json!(sqlx::query_as::<_,(i64,String)>("SELECT at,action FROM audit_log WHERE target=? AND at>? AND (action LIKE 'project_%' OR action='verification_done') ORDER BY at DESC,id DESC LIMIT 100").bind(&p.id).bind(begin).fetch_all(&s.db).await?);
    result["recovery"] = super::recovery::view(s, p).await?;
    result["containers"] = containers;
    result["gpu_memory"] = Value::Array(if latest > 0 { gpu_memory } else { vec![] });
    result["events"] = Value::Array(changes.into_iter().rev().take(30).collect());
    result["points"] = Value::Array(groups.iter().map(Bucket::value).collect());
    result["summary"] = total.value();
    result["coverage"] = json!((total.n as f64 * 100. / (hours * 120) as f64).min(100.));
    result["hours"] = hours.into();
    Ok(result)
}
pub async fn output(s: &AppState, id: &str, run: &str) -> ApiResult<Value> {
    let rows: Vec<(i64, String, String, i64)> = sqlx::query_as(
        "SELECT l.id,l.stage,l.line,l.at FROM release_output l JOIN deployments d ON d.id=l.run
         WHERE d.project=? AND d.id=? ORDER BY l.id LIMIT 500",
    )
    .bind(id)
    .bind(run)
    .fetch_all(&s.db)
    .await?;
    Ok(Value::Array(
        rows.into_iter()
            .map(|(id, stage, line, at)| json!({"id":id,"stage":stage,"line":line,"at":at}))
            .collect(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    // Info: (20270101 - Luphia) FR-OPS-39、FR-ENV-21 測試同卡合計、舊 Runner、越界、額外欄位與越權卡號。
    #[test]
    fn memory_only_exposes_project_cards_and_scheduled_reservations() {
        let cards = [
            GpuAssign {
                service: "a".into(),
                index: 0,
                memory_mb: 8192,
            },
            GpuAssign {
                service: "b".into(),
                index: 0,
                memory_mb: 32768,
            },
            GpuAssign {
                service: "c".into(),
                index: 2,
                memory_mb: 2048,
            },
        ];
        let raw = json!([{"index":0,"reserved_mib":1,"used_mib":48096,"total_mib":49140,"utilization_pct":100,"process":"private"},
            {"index":1,"used_mib":100},{"index":0,"used_mib":0},{"index":2,"used_mib":5000,"total_mib":4096,"utilization_pct":102}]);
        assert_eq!(
            assigned_memory(&cards, &raw),
            json!([
                {"index":0,"reserved_mib":40960,"used_mib":48096,"total_mib":49140,"utilization_pct":100},
                {"index":2,"reserved_mib":2048,"used_mib":null,"total_mib":4096,"utilization_pct":null}
            ])
        );
        assert_eq!(assigned_memory(&[], &raw), json!([]));
        let legacy = assigned_memory(&cards, &Value::Null);
        assert_eq!(legacy[0]["reserved_mib"], 40960);
        assert!(legacy[0]["used_mib"].is_null());
    }

    // Info: (20261220 - Luphia) FR-OPS-39 中斷與恢復均需三筆，無流量無分位數。
    #[test]
    fn outage_and_recovery() {
        let mut state = (0, false);
        for (ok, expected) in [
            (false, false),
            (false, false),
            (false, true),
            (true, true),
            (true, true),
            (true, false),
        ] {
            state = transition(state.0, state.1, ok);
            assert_eq!(state.1, expected);
        }
        let mut b = Bucket::default();
        assert!(b.value()["error_rate"].is_null());
        assert!(b.value()["p95"].is_null());
        let mut h = Traffic::default();
        for _ in 0..19 {
            h.record(112, false)
        }
        h.record(6000, true);
        b.add(true, &h, [None; 3]);
        assert_eq!(b.value()["p95"], 125);
        assert_eq!(b.value()["error_rate"], 5.);
    }
    // Info: (20261220 - Luphia) FR-OPS-39 短樣本不估，逾時不顯示虛假倒數。
    #[test]
    fn estimate_uses_completed_samples() {
        assert!(eta(vec![5; 4], 100, 103)["low"].is_null());
        let v = eta(vec![6, 2, 4, 8, 9], 100, 110);
        assert_eq!(v["low"], 106);
        assert_eq!(v["high"], 109);
        assert_eq!(v["delayed"], true);
    }

    // Info: (20261227 - Luphia) FR-CI-12 重驗不混入首次驗證，晉升不混入重新建置。
    #[tokio::test]
    async fn release_cohorts() {
        let db = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql(r#"
        CREATE TABLE deployments(id,project,env,strategy,status,created_at,finished_at,phase_times,commit_sha);
        CREATE TABLE release_output(run,stage,line);
        CREATE TABLE verifications(id,project,node,settings,commit_sha,status,trigger,deploy_after,created_at,finished_at,stage_times);
        INSERT INTO deployments VALUES ('a','p','prod',NULL,'success',1,101,'{}','x'),('b','p','prod',NULL,'success',2,7,'{}','x');
        INSERT INTO release_output VALUES ('a','build','▶ 建置 web → img'),('b','build','▶ web · 晉升已驗證映像 sha256:b'),('c','build','▶ web · 晉升已驗證映像 sha256:c');
        INSERT INTO deployments VALUES ('c','p','prod',NULL,'in_progress',3,NULL,'{}','x');
        INSERT INTO verifications VALUES ('a','p','n',NULL,'x','passed','push',0,1,101,'{"build":[1]}'),
        ('b','p','n',NULL,'x','passed','manual',0,102,110,'{"build":[102]}'),
        ('c','p','n',NULL,'x','running','manual',0,111,NULL,'{}');
        "#).execute(&db).await.unwrap();
        sqlx::raw_sql(include_str!("../../../caloud-core/migrations/0039_image_route.sql"))
            .execute(&db)
            .await
            .unwrap();
        sqlx::raw_sql("DELETE FROM release_output; INSERT INTO release_output VALUES ('a','build','▶ web · 晉升已驗證映像 sha256:x');")
            .execute(&db)
            .await
            .unwrap();
        let deploy: Vec<i64> = sqlx::query_scalar(DEPLOY_SAMPLES)
            .bind("$.fetch")
            .bind("p")
            .bind("prod")
            .bind(None::<String>)
            .bind("fetch")
            .bind("c")
            .fetch_all(&db)
            .await
            .unwrap();
        assert_eq!(deploy, [5]);
        let verify: Vec<i64> = sqlx::query_scalar(VERIFY_SAMPLES)
            .bind(false)
            .bind("prod")
            .bind(None::<String>)
            .bind("$.build[0]")
            .bind("p")
            .bind(None::<String>)
            .bind("c")
            .fetch_all(&db)
            .await
            .unwrap();
        assert_eq!(verify, [8]);
    }
}
