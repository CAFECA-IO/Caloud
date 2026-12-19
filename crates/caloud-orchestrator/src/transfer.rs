//! Info: (20261219 - Luphia) volume 傳輸的共用部分（ADR 0049），以及控制面主機上系統服務 volume 的匯出（FR-OPS-30，ADR 0054）。
//!
//! Info: (20261219 - Luphia) - 清單腳本與摘要：agent（`caloud-runner::transfer`）與控制面共用，兩端算出的摘要才能比對
//! Info: (20261219 - Luphia) - [`HostVolumes`]：控制面在主機上以輔助容器查詢、匯出系統服務的具名 volume；agent 不經過這裡
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::process::Command;

/// Info: (20261219 - Luphia) 輔助容器的預設映像；正式環境以 digest 指定（`CALOUD_HELPER_IMAGE`）
pub const HELPER_IMAGE: &str = "debian:bookworm-slim";

const BUF: usize = 256 * 1024;
const PROGRESS_EVERY: Duration = Duration::from_secs(2);

/// Info: (20261219 - Luphia) 輔助容器的 shell 腳本：檔案清單（目錄與連結不比對大小與修改時間）與內容雜湊，以 C 語系排序
pub const MANIFEST_SCRIPT: &str = "cd /data && { \
find . -xdev -type d -printf 'd %m %U:%G %p\\n'; \
find . -xdev -type f -printf 'f %m %U:%G %s %Ts %p\\n'; \
find . -xdev -type l -printf 'l %U:%G %p -> %l\\n'; \
find . -xdev ! -type d ! -type f ! -type l -printf 'o %y %m %U:%G %p\\n'; \
} | LC_ALL=C sort && find . -xdev -type f -print0 | LC_ALL=C sort -z | xargs -0 -r sha256sum";

/// Info: (20261219 - Luphia) 由清單輸出算出（檔案數、位元組數、摘要）
pub fn summarize_manifest(out: &str) -> (u64, u64, String) {
    let mut files = 0;
    let mut bytes = 0;
    for l in out.lines() {
        if let Some(rest) = l.strip_prefix("f ") {
            files += 1;
            bytes += rest.split(' ').nth(2).and_then(|x| x.parse::<u64>().ok()).unwrap_or(0);
        }
    }
    let digest = ring::digest::digest(&ring::digest::SHA256, out.as_bytes());
    (files, bytes, hex::encode(digest.as_ref()))
}

/// Info: (20261219 - Luphia) compose 檔裡的 volume 名稱是否可以放進 docker 的 volume 名稱與指令參數
pub fn valid_volume_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= 64 && key.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// Info: (20261219 - Luphia) 匯出用的 tar 指令（輔助容器內）：增量格式的完整快照，接收端以 `--listed-incremental=/dev/null` 解開（同 ADR 0049）。
/// Info: (20261219 - Luphia) 快照檔寫在容器內的暫存路徑，用完即丟。
const EXPORT_SCRIPT: &str = "tar --create --file=- --numeric-owner --sparse --listed-incremental=/tmp/caloud.snar --level=0 -C /data .";
/// Info: (20261219 - Luphia) 空的封存：送給接收端（level 0 會先清空）即清空目標 volume
const EMPTY_SCRIPT: &str = "mkdir -p /e && tar --create --file=- --listed-incremental=/tmp/caloud.snar --level=0 -C /e .";
/// Info: (20261219 - Luphia) 大小（位元組）與檔案數，各一行
const SIZE_SCRIPT: &str = "du -sb /data | cut -f1; find /data -xdev -type f | wc -l";

/// Info: (20261219 - Luphia) 控制面主機上，系統服務（compose 專案 `caloud-<id 前 12 碼>`）的具名 volume。
/// Info: (20261219 - Luphia) 只接受標籤屬於該 compose 專案的 volume；輔助容器一律 `--network none`、來源唯讀、不記 log。
#[derive(Debug, Clone)]
pub struct HostVolumes {
    pub docker_bin: String,
    pub helper_image: String,
}

impl HostVolumes {
    /// Info: (20261219 - Luphia) docker 的 volume 名稱：`<compose 專案>_<名稱>`
    pub fn name(project: &str, key: &str) -> String {
        format!("{project}_{key}")
    }

    async fn docker(&self, args: &[&str], wait: Duration) -> Result<String, String> {
        let out = tokio::time::timeout(
            wait,
            Command::new(&self.docker_bin)
                .args(args)
                .stdin(Stdio::null())
                .kill_on_drop(true)
                .output(),
        )
        .await
        .map_err(|_| format!("docker {} 逾時", args.first().unwrap_or(&"")))?
        .map_err(|e| format!("無法執行 docker：{e}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Info: (20261219 - Luphia) volume 必須存在，而且屬於這個 compose 專案
    pub async fn check(&self, project: &str, key: &str) -> Result<String, String> {
        if !valid_volume_key(key) {
            return Err(format!("volume 名稱 `{key}` 格式錯誤。"));
        }
        let name = Self::name(project, key);
        let label = self
            .docker(
                &[
                    "volume",
                    "inspect",
                    "--format",
                    "{{index .Labels \"com.docker.compose.project\"}}",
                    &name,
                ],
                Duration::from_secs(60),
            )
            .await
            .map_err(|_| format!("找不到 volume `{key}`。"))?;
        if label.trim() != project {
            return Err(format!("volume `{key}` 不屬於這個系統服務。"));
        }
        Ok(name)
    }

    fn helper(&self, name: &str, interactive: bool) -> Vec<String> {
        let mut a: Vec<String> = ["run", "--rm"].map(String::from).to_vec();
        if interactive {
            a.push("-i".into());
        }
        a.extend(["--network", "none", "--log-driver", "none", "-v"].map(String::from));
        a.push(format!("{name}:/data:ro"));
        a.push(self.helper_image.clone());
        a
    }

    /// Info: (20261219 - Luphia) （位元組數, 檔案數）
    pub async fn size(&self, project: &str, key: &str) -> Result<(u64, u64), String> {
        let name = self.check(project, key).await?;
        let mut args = self.helper(&name, false);
        args.extend(["sh", "-c", SIZE_SCRIPT].map(String::from));
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = self.docker(&refs, Duration::from_secs(600)).await?;
        let mut nums = out.lines().map(|l| l.trim().parse::<u64>().unwrap_or(0));
        Ok((nums.next().unwrap_or(0), nums.next().unwrap_or(0)))
    }

    /// Info: (20261219 - Luphia) 檔案清單摘要：（檔案數, 位元組數, 摘要），與 agent 的 `manifest` 相同的算法
    pub async fn manifest(&self, project: &str, key: &str) -> Result<(u64, u64, String), String> {
        let name = self.check(project, key).await?;
        let mut args = self.helper(&name, false);
        args.extend(["sh", "-c", MANIFEST_SCRIPT].map(String::from));
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = self
            .docker(&refs, Duration::from_secs(3600))
            .await
            .map_err(|e| format!("清單計算失敗：{e}"))?;
        Ok(summarize_manifest(&out))
    }

    /// Info: (20261219 - Luphia) 把 volume 的 tar 串流寫進 `out`；回傳（位元組數, SHA-256）。`progress` 約每 2 秒收到累計位元組數，回傳 false 即中止
    pub async fn export<W: AsyncWrite + Unpin>(
        &self,
        project: &str,
        key: &str,
        out: &mut W,
        progress: impl FnMut(u64) -> bool,
    ) -> Result<(u64, String), String> {
        let name = self.check(project, key).await?;
        let mut args = self.helper(&name, true);
        args.extend(["sh", "-c", EXPORT_SCRIPT].map(String::from));
        self.stream(args, out, progress).await
    }

    /// Info: (20261219 - Luphia) 把空的封存寫進 `out`（清空目標 volume 用）
    pub async fn export_empty<W: AsyncWrite + Unpin>(&self, out: &mut W) -> Result<(u64, String), String> {
        let args: Vec<String> = [
            "run",
            "--rm",
            "-i",
            "--network",
            "none",
            "--log-driver",
            "none",
            &self.helper_image,
            "sh",
            "-c",
            EMPTY_SCRIPT,
        ]
        .map(String::from)
        .to_vec();
        self.stream(args, out, |_| true).await
    }

    async fn stream<W: AsyncWrite + Unpin>(
        &self,
        args: Vec<String>,
        out: &mut W,
        mut progress: impl FnMut(u64) -> bool,
    ) -> Result<(u64, String), String> {
        let mut child = Command::new(&self.docker_bin)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("無法執行 docker：{e}"))?;
        let mut stdout = child.stdout.take().ok_or("沒有 stdout")?;
        let stderr = tail(child.stderr.take());
        let r = pump(&mut stdout, out, &mut progress).await;
        if r.is_err() {
            let _ = child.start_kill();
        }
        let status = child.wait().await.map_err(|e| e.to_string())?;
        let err = stderr.await.unwrap_or_default();
        let (bytes, sha) = r.map_err(|e| format!("傳送中斷：{e}"))?;
        if !status.success() {
            return Err(format!("匯出失敗：{}", err.trim()));
        }
        Ok((bytes, sha))
    }
}

async fn pump<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    r: &mut R,
    w: &mut W,
    progress: &mut impl FnMut(u64) -> bool,
) -> std::io::Result<(u64, String)> {
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = vec![0u8; BUF];
    let mut total = 0u64;
    let mut last = Instant::now();
    loop {
        let n = r.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
        w.write_all(&buf[..n]).await?;
        total += n as u64;
        if last.elapsed() >= PROGRESS_EVERY {
            last = Instant::now();
            if !progress(total) {
                return Err(std::io::Error::other("已取消"));
            }
        }
    }
    w.flush().await?;
    Ok((total, hex::encode(ctx.finish().as_ref())))
}

/// Info: (20261219 - Luphia) 讀完子程序的輸出，保留最後 4 KB（錯誤訊息用）
fn tail<R: AsyncRead + Unpin + Send + 'static>(r: Option<R>) -> tokio::task::JoinHandle<String> {
    tokio::spawn(async move {
        let Some(mut r) = r else { return String::new() };
        let mut all = Vec::new();
        let mut buf = [0u8; 4096];
        while let Ok(n) = r.read(&mut buf).await {
            if n == 0 {
                break;
            }
            all.extend_from_slice(&buf[..n]);
            if all.len() > 8192 {
                all.drain(..all.len() - 4096);
            }
        }
        String::from_utf8_lossy(&all).into_owned()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Info: (20261219 - Luphia) FR-OPS-23：清單摘要只算一般檔案的數量與大小
    #[test]
    fn manifest_summary_counts_regular_files() {
        let out = "d 755 0:0 .\nf 600 1000:1000 12 1797000000 ./keys/a\nf 644 0:0 30 1797000001 ./b\nl 0:0 ./c -> b\nabc  ./b\n";
        let (files, bytes, digest) = summarize_manifest(out);
        assert_eq!((files, bytes), (2, 42));
        assert_eq!(digest.len(), 64);
        assert_ne!(digest, summarize_manifest("d 755 0:0 .\n").2);
        assert_eq!(summarize_manifest("d 755 0:0 .\n").0, 0);
    }

    // Info: (20261219 - Luphia) FR-OPS-30：volume 名稱只接受安全的字元；docker 的名稱為 <compose 專案>_<名稱>
    #[test]
    fn volume_names_are_checked() {
        assert!(valid_volume_key("chain3") && valid_volume_key("pg-data_1.bak"));
        for bad in ["", "a/b", "a b", "../x", "a:b", "$(id)", &"x".repeat(65)] {
            assert!(!valid_volume_key(bad), "{bad}");
        }
        assert_eq!(HostVolumes::name("caloud-e716f80cdce1", "chain3"), "caloud-e716f80cdce1_chain3");
    }

    // Info: (20261219 - Luphia) FR-OPS-30：匯出把子程序的輸出原封寫出，並回傳位元組數與 SHA-256；不屬於這個專案的 volume 不匯出
    #[tokio::test]
    async fn export_streams_and_refuses_foreign_volumes() {
        let dir = std::env::temp_dir().join(format!("caloud-hv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("docker.sh");
        std::fs::write(
            &bin,
            "#!/bin/sh\ncase \"$*\" in 'volume inspect'*caloud-aaa_data) echo caloud-aaa;; 'volume inspect'*caloud-aaa_other) echo caloud-bbb;; \
             'volume inspect'*) exit 1;; *'tar --create'*) printf 'tar-bytes';; *'du -sb'*) echo 9; echo 2;; esac\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let hv = HostVolumes {
            docker_bin: bin.display().to_string(),
            helper_image: "helper".into(),
        };
        let mut out = Vec::new();
        let (n, sha) = hv.export("caloud-aaa", "data", &mut out, |_| true).await.unwrap();
        assert_eq!((n, out.as_slice()), (9, b"tar-bytes".as_slice()));
        assert_eq!(sha, hex::encode(ring::digest::digest(&ring::digest::SHA256, b"tar-bytes").as_ref()));
        assert_eq!(hv.size("caloud-aaa", "data").await.unwrap(), (9, 2));
        let e = hv.export("caloud-aaa", "other", &mut out, |_| true).await.unwrap_err();
        assert!(e.contains("不屬於這個系統服務"), "{e}");
        let e = hv.size("caloud-aaa", "missing").await.unwrap_err();
        assert!(e.contains("找不到 volume"), "{e}");
        assert!(hv.check("caloud-aaa", "a/b").await.is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
