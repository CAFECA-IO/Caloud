//! Info: (20261219 - Luphia) 容器 log（FR-APP-19）：一個 compose 專案的容器清單與依時間合併的 log。
//!
//! Info: (20261219 - Luphia) Runner 的專案環境（docs/06 §6.1 `LOGS`）與控制面的系統服務共用。
//! Info: (20261219 - Luphia) `docker logs --timestamps` 的 stdout／stderr 分開讀取，依時間合併後只留最後 `tail` 行。
use caloud_core::agent::{docker_time_ms, ContainerInfo, ContainerLogs, LogLine};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

/// Info: (20261219 - Luphia) 單行上限（位元組），超過的截斷
const MAX_LINE: usize = 8 * 1024;
/// Info: (20261219 - Luphia) 一次回應的 log 總量上限（位元組）
const MAX_BYTES: usize = 4 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(20);

/// Info: (20261219 - Luphia) `docker inspect` 的欄位（以 tab 分隔）
const INSPECT_FORMAT: &str = "{{.Id}}\t{{index .Config.Labels \"com.docker.compose.service\"}}\t{{.Name}}\t{{.State.Status}}\t{{.RestartCount}}\t{{.State.ExitCode}}\t{{.State.OOMKilled}}\t{{.State.StartedAt}}\t{{index .Config.Labels \"com.docker.compose.oneoff\"}}";

/// Info: (20261219 - Luphia) 執行 docker，回傳 (stdout, stderr)
async fn run(docker: &str, args: &[&str]) -> anyhow::Result<(Vec<u8>, Vec<u8>)> {
    let out = tokio::time::timeout(
        TIMEOUT,
        Command::new(docker).args(args).stdin(Stdio::null()).kill_on_drop(true).output(),
    )
    .await
    .map_err(|_| anyhow::anyhow!("docker {} timed out", args.first().unwrap_or(&"")))??;
    if !out.status.success() {
        anyhow::bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok((out.stdout, out.stderr))
}

/// Info: (20261219 - Luphia) `docker inspect` 的一行 → (容器 ID, 資訊)；一次性容器（發布前任務）略過
fn parse_inspect(line: &str) -> Option<(String, ContainerInfo)> {
    let f: Vec<&str> = line.split('\t').collect();
    if f.len() < 8 || f.get(8).is_some_and(|o| o.eq_ignore_ascii_case("true")) {
        return None;
    }
    Some((
        f[0].to_string(),
        ContainerInfo {
            service: f[1].to_string(),
            name: f[2].trim_start_matches('/').to_string(),
            state: f[3].to_string(),
            restarts: f[4].parse().unwrap_or(0),
            exit_code: f[5].parse().unwrap_or(0),
            oom_killed: f[6] == "true",
            started_at: docker_time_ms(f[7]),
        },
    ))
}

/// Info: (20261219 - Luphia) `docker logs --timestamps` 的輸出 → log 行
fn parse_logs(service: &str, raw: &[u8], stderr: bool, out: &mut Vec<LogLine>) {
    for l in String::from_utf8_lossy(raw).lines() {
        let (ts, text) = l.split_once(' ').unwrap_or((l, ""));
        let Some(at) = docker_time_ms(ts) else { continue };
        let mut line = text.trim_end_matches('\r').to_string();
        if line.len() > MAX_LINE {
            let mut cut = MAX_LINE;
            while !line.is_char_boundary(cut) {
                cut -= 1;
            }
            line.truncate(cut);
            line.push('…');
        }
        out.push(LogLine {
            service: service.to_string(),
            at,
            stderr,
            line,
        });
    }
}

/// Info: (20261219 - Luphia) 依時間合併後只留最後 `tail` 行、總量不超過上限；回傳是否截掉了較早的部分
fn keep_tail(lines: &mut Vec<LogLine>, tail: usize) -> bool {
    lines.sort_by_key(|l| l.at);
    let mut cut = lines.len().saturating_sub(tail);
    let mut bytes: usize = lines[cut..].iter().map(|l| l.line.len() + 32).sum();
    while bytes > MAX_BYTES && cut < lines.len() {
        bytes -= lines[cut].line.len() + 32;
        cut += 1;
    }
    lines.drain(..cut);
    cut > 0
}

/// Info: (20261219 - Luphia) compose 專案 `project` 的容器與 log；`service` 為 None 時讀取全部容器
pub async fn collect(docker: &str, project: &str, service: Option<&str>, tail: u32, since: Option<i64>) -> anyhow::Result<ContainerLogs> {
    let found = inventory(docker, project).await?;
    collect_from(docker, found, service, tail, since).await
}

// Info: (20261220 - Luphia) FR-APP-19、FR-OPS-39 與監控使用相同的作用中容器清單。
pub async fn collect_from(
    docker: &str,
    found: Vec<(String, ContainerInfo)>,
    service: Option<&str>,
    tail: u32,
    since: Option<i64>,
) -> anyhow::Result<ContainerLogs> {
    let tail_s = tail.to_string();
    let since = since.map(|s| s.to_string());
    let mut lines = Vec::new();
    for (id, c) in found.iter().filter(|(_, c)| service.is_none_or(|s| s == c.service)) {
        let mut a = vec!["logs", "--timestamps", "--tail", tail_s.as_str()];
        if let Some(s) = &since {
            a.extend(["--since", s.as_str()]);
        }
        a.push(id);
        // Info: (20261219 - Luphia) 單一容器讀取失敗（例如剛被移除）不影響其他容器
        if let Ok((o, e)) = run(docker, &a).await {
            parse_logs(&c.service, &o, false, &mut lines);
            parse_logs(&c.service, &e, true, &mut lines);
        }
    }
    let truncated = keep_tail(&mut lines, tail as usize);
    Ok(ContainerLogs {
        containers: found.into_iter().map(|(_, c)| c).collect(),
        lines,
        truncated,
    })
}

// Info: (20261220 - Luphia) FR-OPS-39 監控與容器紀錄共用 compose 範圍，不收集一次性任務。
pub async fn inventory(docker: &str, project: &str) -> anyhow::Result<Vec<(String, ContainerInfo)>> {
    let filter = format!("label=com.docker.compose.project={project}");
    let (ids, _) = run(docker, &["ps", "-a", "-q", "--no-trunc", "--filter", &filter]).await?;
    let ids: Vec<String> = String::from_utf8_lossy(&ids).split_whitespace().map(str::to_string).collect();
    if ids.is_empty() {
        return Ok(vec![]);
    }
    let mut args = vec!["inspect", "--format", INSPECT_FORMAT];
    args.extend(ids.iter().map(String::as_str));
    let (out, _) = run(docker, &args).await?;
    let mut found: Vec<(String, ContainerInfo)> = String::from_utf8_lossy(&out).lines().filter_map(parse_inspect).collect();
    found.sort_by(|a, b| a.1.service.cmp(&b.1.service).then(a.1.name.cmp(&b.1.name)));

    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Info: (20261219 - Luphia) FR-APP-19
    #[test]
    fn parses_inspect_and_skips_one_off_containers() {
        let (id, c) =
            parse_inspect("abc\tworker\t/caloud-env-k2m9xq7a-worker-1\trestarting\t3\t137\ttrue\t2026-12-18T06:02:06.5Z\t").unwrap();
        assert_eq!(id, "abc");
        assert_eq!(
            c,
            ContainerInfo {
                service: "worker".into(),
                name: "caloud-env-k2m9xq7a-worker-1".into(),
                state: "restarting".into(),
                restarts: 3,
                exit_code: 137,
                oom_killed: true,
                started_at: Some(1_797_573_726_500),
            }
        );
        assert!(
            parse_inspect("abc\tweb\t/x\texited\t0\t0\tfalse\t0001-01-01T00:00:00Z\tTrue").is_none(),
            "發布前任務"
        );
        assert!(parse_inspect("garbage").is_none());
    }

    // Info: (20261219 - Luphia) FR-APP-19
    #[test]
    fn merges_streams_by_time_and_keeps_tail() {
        let mut lines = Vec::new();
        parse_logs(
            "web",
            b"2026-12-18T06:02:01.000Z ready\r\n2026-12-18T06:02:03.000Z GET / 200\nno timestamp\n",
            false,
            &mut lines,
        );
        parse_logs("web", b"2026-12-18T06:02:02.000Z warn: slow\n", true, &mut lines);
        assert_eq!(lines.len(), 3, "沒有時間的行略過");
        assert!(!keep_tail(&mut lines, 10));
        let text: Vec<&str> = lines.iter().map(|l| l.line.as_str()).collect();
        assert_eq!(text, ["ready", "warn: slow", "GET / 200"]);
        assert!(lines[1].stderr);
        assert!(keep_tail(&mut lines, 2));
        assert_eq!(lines[0].line, "warn: slow");
        // Info: (20261219 - Luphia) 過長的行截斷在字元邊界
        let long = format!("2026-12-18T06:02:04Z {}", "字".repeat(4000));
        parse_logs("web", long.as_bytes(), false, &mut lines);
        assert!(lines.last().unwrap().line.len() <= MAX_LINE + 3 && lines.last().unwrap().line.ends_with('…'));
    }
}
