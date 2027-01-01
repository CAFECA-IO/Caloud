//! Info: (20261219 - Luphia) 帶資料遷移的資料傳輸（FR-OPS-23，[ADR 0049](../../../docs/adr/0049-stateful-migration.md)）。
//!
//! Info: (20261219 - Luphia) 控制面先以 `transfer` 登記一次傳輸（`id` 同時是一次性憑證），之後：
//! Info: (20261219 - Luphia) - 經控制面轉送：控制面在通道開 `XFER <id>` stream，[`Transfers::serve_stream`] 在這條 stream 上送出或收下資料；
//! Info: (20261219 - Luphia) - 同網段直傳：接收端在 `lan_addr` 開暫時的埠（只接受指定來源的一次連線，TLS 自簽憑證、指紋經控制面交給送出端），
//! Info: (20261219 - Luphia)   送出端連上、核對指紋並出示 `id` 後傳輸。
//!
//! Info: (20261219 - Luphia) volume 以一次性的輔助容器（`--network none`、送出端唯讀）執行 GNU tar `--listed-incremental`：
//! Info: (20261219 - Luphia) level 0 為完整快照，level 1 只含變更並記錄刪除。建置的映像以 `docker save`／`docker load` 傳送。
//! Info: (20261219 - Luphia) 兩端都回報位元組數與資料流的 SHA-256，由控制面比對；檔案清單摘要另以 `manifest` 計算。
use caloud_core::agent::{valid_env_id, AgentMsg, SizedItem, TransferItem, TransferRole, TransferSpec};
use caloud_core::tunnel::{read_line, write_line};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::mpsc::UnboundedSender;

/// Info: (20261219 - Luphia) 輔助容器的映像：需要 GNU tar、findutils、coreutils（`runner-setup.sh` 預先拉取並固定 digest）
pub use caloud_orchestrator::transfer::HELPER_IMAGE;
mod backup;
pub(crate) fn supports_borg() -> bool {
    !backup::READER.is_empty()
}

/// Info: (20261219 - Luphia) 直傳的接收端最多等多久
const LISTEN_WAIT: Duration = Duration::from_secs(600);
const PROGRESS_EVERY: Duration = Duration::from_secs(2);
const BUF: usize = 256 * 1024;

#[derive(Debug, Clone)]
pub struct TransferConfig {
    pub docker_bin: String,
    pub iptables_bin: String,
    pub helper_image: String,
    /// Info: (20261219 - Luphia) 增量快照（`.snar`）的目錄：`<目錄>/<環境>/<volume>.snar`
    pub state_dir: PathBuf,
    /// Info: (20261219 - Luphia) 直傳的接收端位址；None 時不能直傳
    pub lan_addr: Option<IpAddr>,
}

/// Info: (20261219 - Luphia) 已登記的傳輸與回報結果的通道
type Pending = (TransferSpec, UnboundedSender<AgentMsg>);

/// Info: (20261219 - Luphia) 已登記、等待 stream 的傳輸；clone 共用同一份狀態
#[derive(Clone)]
pub struct Transfers {
    cfg: Arc<TransferConfig>,
    pending: Arc<Mutex<HashMap<String, Pending>>>,
    tasks: Arc<Mutex<HashMap<String, tokio::task::AbortHandle>>>,
    checks: Arc<Mutex<HashMap<String, tokio::sync::oneshot::Sender<()>>>>,
}

fn done(id: &str, bytes: u64, sha256: String, error: Option<String>) -> AgentMsg {
    AgentMsg::TransferDone {
        id: id.into(),
        bytes,
        sha256,
        error,
    }
}

/// Info: (20261219 - Luphia) compose 為環境建立的 volume 名稱：`caloud-env-<環境>_<名稱>`
fn volume_key<'a>(env_id: &str, volume: &'a str) -> Result<&'a str, String> {
    let key = volume
        .strip_prefix(&format!("caloud-env-{env_id}_"))
        .ok_or("只能傳輸這個環境的 volume。")?;
    if key.is_empty() || key.len() > 64 || !key.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')) {
        return Err("volume 名稱格式錯誤。".into());
    }
    Ok(key)
}

/// Info: (20261219 - Luphia) 只接受這個環境建置的映像，格式 `caloud-env/<環境>/<服務>:<標籤>`
fn check_image(env_id: &str, image: &str) -> Result<(), String> {
    let rest = image
        .strip_prefix(&format!("caloud-env/{env_id}/"))
        .ok_or("只能傳輸這個環境建置的映像。")?;
    let ok = |s: &str| !s.is_empty() && s.len() <= 128 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    match rest.split_once(':') {
        Some((svc, tag)) if ok(svc) && ok(tag) => Ok(()),
        _ => Err("映像名稱格式錯誤。".into()),
    }
}

/// Info: (20261219 - Luphia) 登記前的檢查（不信任內容格式，即使來自控制面）
pub fn validate(spec: &TransferSpec, now: i64) -> Result<(), String> {
    if spec.id.len() < 32 || spec.id.len() > 64 || !spec.id.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("傳輸 ID 格式錯誤。".into());
    }
    if !valid_env_id(&spec.env_id) {
        return Err("環境 ID 格式錯誤。".into());
    }
    if spec.expires_at <= now {
        return Err("傳輸已逾時。".into());
    }
    match &spec.item {
        TransferItem::Volume { name, level } => {
            volume_key(&spec.env_id, name)?;
            if *level > 1 {
                return Err("level 只能是 0 或 1。".into());
            }
        }
        TransferItem::Image { image } => check_image(&spec.env_id, image)?,
        TransferItem::Backup { .. } | TransferItem::MeasureBackup { .. } | TransferItem::VerifyBackup { .. } => backup::check(spec)?,
    }
    match &spec.role {
        TransferRole::SendDirect { addr, fingerprint } => {
            addr.parse::<SocketAddr>().map_err(|_| "直傳位址格式錯誤。")?;
            if fingerprint.len() != 64 || !fingerprint.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err("憑證指紋格式錯誤。".into());
            }
        }
        TransferRole::ReceiveDirect { allow_from } => {
            allow_from.parse::<IpAddr>().map_err(|_| "來源位址格式錯誤。")?;
        }
        _ => {}
    }
    Ok(())
}

pub use caloud_orchestrator::transfer::{summarize_manifest, MANIFEST_SCRIPT};

impl Transfers {
    pub fn new(cfg: TransferConfig) -> Self {
        Self {
            cfg: Arc::new(cfg),
            pending: Arc::default(),
            tasks: Arc::default(),
            checks: Arc::default(),
        }
    }

    pub fn config(&self) -> &TransferConfig {
        &self.cfg
    }

    /// Info: (20261219 - Luphia) `transfer`：檢查後登記；直傳立即開始監聽或連線。錯誤以 `transfer_done` 回報
    pub fn register(&self, spec: TransferSpec, tx: UnboundedSender<AgentMsg>) {
        if let Err(e) = validate(&spec, caloud_core::now()) {
            let _ = tx.send(done(&spec.id, 0, String::new(), Some(e)));
            return;
        }
        let id = spec.id.clone();
        let wait = Duration::from_secs((spec.expires_at - caloud_core::now()).clamp(1, 3600) as u64);
        let me = self.clone();
        let task = match spec.role.clone() {
            TransferRole::Send | TransferRole::Receive => {
                self.pending.lock().unwrap().insert(id.clone(), (spec, tx.clone()));
                let id2 = id.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(wait).await;
                    me.tasks.lock().unwrap().remove(&id2);
                    if me.pending.lock().unwrap().remove(&id2).is_some() {
                        let _ = tx.send(done(&id2, 0, String::new(), Some("等待傳輸逾時。".into())));
                    }
                })
            }
            TransferRole::ReceiveDirect { allow_from } => tokio::spawn(async move {
                let r = me
                    .receive_direct(&spec, allow_from.parse().unwrap_or(IpAddr::from([0, 0, 0, 0])), &tx)
                    .await;
                if let Err(e) = r {
                    let _ = tx.send(done(&spec.id, 0, String::new(), Some(e)));
                }
                me.tasks.lock().unwrap().remove(&spec.id);
            }),
            TransferRole::SendDirect { addr, fingerprint } => tokio::spawn(async move {
                let r = me.send_direct(&spec, &addr, &fingerprint, &tx).await;
                if let Err(e) = r {
                    let _ = tx.send(done(&spec.id, 0, String::new(), Some(e)));
                }
                me.tasks.lock().unwrap().remove(&spec.id);
            }),
        };
        self.tasks.lock().unwrap().insert(id, task.abort_handle());
    }

    /// Info: (20261219 - Luphia) `cancel_transfer`
    pub fn cancel(&self, id: &str) {
        self.pending.lock().unwrap().remove(id);
        if let Some(signal) = self.checks.lock().unwrap().remove(id) {
            let _ = signal.send(());
        }
        if let Some(t) = self.tasks.lock().unwrap().remove(id) {
            t.abort();
        }
    }

    /// Info: (20261219 - Luphia) 通道上的 `XFER <id>`：只能用一次；未登記或已使用回 `ERR`
    pub async fn serve_stream<S: AsyncRead + AsyncWrite + Unpin>(&self, id: &str, mut s: S) -> std::io::Result<()> {
        // Info: (20261231 - Luphia) FR-ENV-06 先登記串流取消訊號再釋放等候鎖，取消不能落在兩階段之間。
        let found = self.pending.lock().unwrap().remove(id).map(|(spec, tx)| {
            let check = backup::ActiveCheck::begin(self, &spec);
            (spec, tx, check)
        });
        let Some((spec, tx, check)) = found.filter(|(sp, _, _)| matches!(sp.role, TransferRole::Send | TransferRole::Receive)) else {
            return write_line(&mut s, "ERR unknown transfer").await;
        };
        if let Some(t) = self.tasks.lock().unwrap().remove(id) {
            t.abort();
        }
        write_line(&mut s, "OK").await?;
        let result = if let Some(mut live) = check {
            tokio::select! {
                biased;
                _ = &mut live.stop => Err("BACKUP_CANCELLED".into()),
                result = self.run(&spec,&mut s,&tx) => result,
            }
        } else {
            self.run(&spec, &mut s, &tx).await
        };
        let (bytes, sha, err) = match result {
            Ok((b, h)) => (b, h, None),
            Err(e) => (0, String::new(), Some(e)),
        };
        let _ = s.shutdown().await;
        let _ = tx.send(done(id, bytes, sha, err));
        Ok(())
    }

    /// Info: (20261219 - Luphia) 依角色送出或收下；回傳（位元組數, SHA-256）
    async fn run<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        spec: &TransferSpec,
        io: &mut S,
        tx: &UnboundedSender<AgentMsg>,
    ) -> Result<(u64, String), String> {
        if matches!(
            spec.item,
            TransferItem::Backup { .. } | TransferItem::MeasureBackup { .. } | TransferItem::VerifyBackup { .. }
        ) {
            return tokio::time::timeout(Duration::from_secs(3600), self.backup_stream(spec, io, tx))
                .await
                .map_err(|_| "BACKUP_TIMEOUT".to_owned())?;
        }
        if spec.role.sends() {
            // Info: (20261219 - Luphia) 只寫不讀：經 yamux 時要處理對方的 window update（見 WriteOnly）
            self.export(spec, &mut caloud_core::tunnel::WriteOnly(io), tx).await
        } else {
            self.import(spec, io, tx).await
        }
    }

    fn snar(&self, env_id: &str) -> PathBuf {
        self.cfg.state_dir.join(env_id)
    }

    /// Info: (20261219 - Luphia) 送出：輔助容器（或 `docker save`）的 stdout → `out`
    async fn export<W: AsyncWrite + Unpin>(
        &self,
        spec: &TransferSpec,
        out: &mut W,
        tx: &UnboundedSender<AgentMsg>,
    ) -> Result<(u64, String), String> {
        let mut cmd = Command::new(&self.cfg.docker_bin);
        match &spec.item {
            TransferItem::Volume { name, level } => {
                self.check_volume_label(&spec.env_id, name).await?;
                let dir = self.snar(&spec.env_id);
                tokio::fs::create_dir_all(&dir).await.map_err(|e| e.to_string())?;
                let snar = format!("{name}.snar");
                if *level == 0 {
                    let _ = tokio::fs::remove_file(dir.join(&snar)).await;
                }
                cmd.args(["run", "--rm", "-i", "--network", "none", "--log-driver", "none", "-v"])
                    .arg(format!("{name}:/data:ro"))
                    .arg("-v")
                    .arg(format!("{}:/snar", dir.display()))
                    .arg(&self.cfg.helper_image)
                    .args(["tar", "--create", "--file=-", "--numeric-owner", "--sparse"])
                    .arg(format!("--listed-incremental=/snar/{snar}"));
                if *level == 0 {
                    cmd.arg("--level=0");
                }
                cmd.args(["-C", "/data", "."]);
            }
            TransferItem::Image { image } => {
                cmd.args(["save", image]);
            }
            _ => return Err("INVALID_TRANSFER_KIND".into()),
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn().map_err(|e| format!("無法執行 docker：{e}"))?;
        let mut stdout = child.stdout.take().ok_or("沒有 stdout")?;
        let stderr = tail(child.stderr.take());
        let r = pump(&spec.id, &mut stdout, out, tx).await;
        let status = child.wait().await.map_err(|e| e.to_string())?;
        let err = stderr.await.unwrap_or_default();
        let (bytes, sha) = r.map_err(|e| format!("傳送中斷：{e}"))?;
        out.flush().await.map_err(|e| e.to_string())?;
        if !status.success() {
            return Err(format!("匯出失敗：{}", err.trim()));
        }
        Ok((bytes, sha))
    }

    /// Info: (20261219 - Luphia) 收下：`input` → 輔助容器（或 `docker load`）的 stdin
    async fn import<R: AsyncRead + Unpin>(
        &self,
        spec: &TransferSpec,
        input: &mut R,
        tx: &UnboundedSender<AgentMsg>,
    ) -> Result<(u64, String), String> {
        let mut cmd = Command::new(&self.cfg.docker_bin);
        match &spec.item {
            TransferItem::Volume { name, level } => {
                let key = volume_key(&spec.env_id, name)?;
                self.ensure_volume(&spec.env_id, name, key).await?;
                // Info: (20261219 - Luphia) level 0：先清空，保證與來源相同；level 1 依增量資訊套用刪除
                let script = format!(
                    "{}tar --extract --file=- --numeric-owner --listed-incremental=/dev/null -C /data",
                    if *level == 0 { "find /data -mindepth 1 -delete && " } else { "" }
                );
                cmd.args(["run", "--rm", "-i", "--network", "none", "--log-driver", "none", "-v"])
                    .arg(format!("{name}:/data"))
                    .arg(&self.cfg.helper_image)
                    .args(["sh", "-c", &script]);
            }
            TransferItem::Image { .. } => {
                cmd.arg("load");
            }
            _ => return Err("INVALID_TRANSFER_KIND".into()),
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn().map_err(|e| format!("無法執行 docker：{e}"))?;
        let mut stdin = child.stdin.take().ok_or("沒有 stdin")?;
        let stdout = tail(child.stdout.take());
        let stderr = tail(child.stderr.take());
        let r = pump(&spec.id, input, &mut stdin, tx).await;
        let _ = stdin.shutdown().await;
        drop(stdin);
        let status = child.wait().await.map_err(|e| e.to_string())?;
        let out = stdout.await.unwrap_or_default();
        let err = stderr.await.unwrap_or_default();
        let (bytes, sha) = r.map_err(|e| format!("接收中斷：{e}"))?;
        if !status.success() {
            return Err(format!("匯入失敗：{}", err.trim()));
        }
        if let TransferItem::Image { image } = &spec.item {
            // Info: (20261219 - Luphia) docker load 可能載入其他標籤：只接受預期的映像
            let loaded: Vec<&str> = out
                .lines()
                .filter_map(|l| l.strip_prefix("Loaded image: "))
                .map(str::trim)
                .collect();
            if loaded != [image.as_str()] {
                for other in loaded.iter().filter(|x| **x != image) {
                    let _ = self.docker(&["rmi", "-f", other]).await;
                }
                return Err(format!("載入的映像與預期不同：{}", loaded.join("、")));
            }
        }
        Ok((bytes, sha))
    }

    async fn docker(&self, args: &[&str]) -> Result<String, String> {
        let out = tokio::time::timeout(
            Duration::from_secs(120),
            Command::new(&self.cfg.docker_bin)
                .args(args)
                .stdin(Stdio::null())
                .kill_on_drop(true)
                .output(),
        )
        .await
        .map_err(|_| format!("docker {} 逾時", args.first().unwrap_or(&"")))?
        .map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Info: (20261219 - Luphia) 送出端：volume 必須存在且屬於這個環境的 compose 專案
    async fn check_volume_label(&self, env_id: &str, name: &str) -> Result<(), String> {
        volume_key(env_id, name)?;
        let label = self
            .docker(&[
                "volume",
                "inspect",
                "--format",
                "{{index .Labels \"com.docker.compose.project\"}}",
                name,
            ])
            .await
            .map_err(|_| format!("找不到 volume `{name}`。"))?;
        if label.trim() != format!("caloud-env-{env_id}") {
            return Err(format!("volume `{name}` 不屬於這個環境。"));
        }
        Ok(())
    }

    /// Info: (20261219 - Luphia) 接收端：沒有就以 compose 的標籤建立，之後 `docker compose up` 會沿用
    async fn ensure_volume(&self, env_id: &str, name: &str, key: &str) -> Result<(), String> {
        if self.check_volume_label(env_id, name).await.is_ok() {
            return Ok(());
        }
        self.docker(&[
            "volume",
            "create",
            "--label",
            &format!("com.docker.compose.project=caloud-env-{env_id}"),
            "--label",
            &format!("com.docker.compose.volume={key}"),
            name,
        ])
        .await
        .map_err(|e| format!("無法建立 volume：{e}"))?;
        self.check_volume_label(env_id, name).await
    }

    /// Info: (20261219 - Luphia) `inspect`：環境的 volume 與建置映像大小
    pub async fn inspect(&self, env_id: &str) -> Result<(Vec<SizedItem>, Vec<SizedItem>), String> {
        if !valid_env_id(env_id) {
            return Err("環境 ID 格式錯誤。".into());
        }
        let vols: Vec<String> = self
            .docker(&[
                "volume",
                "ls",
                "-q",
                "--filter",
                &format!("label=com.docker.compose.project=caloud-env-{env_id}"),
            ])
            .await?
            .lines()
            .map(str::trim)
            .filter(|v| volume_key(env_id, v).is_ok())
            .map(str::to_string)
            .collect();
        let mut volumes = Vec::new();
        if !vols.is_empty() {
            let mut args: Vec<String> = ["run", "--rm", "--network", "none", "--log-driver", "none"]
                .map(String::from)
                .to_vec();
            for v in &vols {
                args.push("-v".into());
                args.push(format!("{v}:/v/{v}:ro"));
            }
            args.push(self.cfg.helper_image.clone());
            args.extend(["du", "-sb"].map(String::from));
            args.extend(vols.iter().map(|v| format!("/v/{v}")));
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let out = self.docker(&refs).await?;
            for l in out.lines() {
                let mut it = l.split_whitespace();
                if let (Some(b), Some(p)) = (it.next(), it.next()) {
                    if let Some(name) = p.strip_prefix("/v/") {
                        volumes.push(SizedItem {
                            name: name.into(),
                            bytes: b.parse().unwrap_or(0),
                        });
                    }
                }
            }
        }
        let imgs: Vec<String> = self
            .docker(&[
                "image",
                "ls",
                "--format",
                "{{.Repository}}:{{.Tag}}",
                "--filter",
                &format!("reference=caloud-env/{env_id}/*"),
            ])
            .await?
            .lines()
            .map(str::trim)
            .filter(|i| check_image(env_id, i).is_ok())
            .map(str::to_string)
            .collect();
        let mut images = Vec::new();
        for i in imgs {
            let size = self.docker(&["image", "inspect", "--format", "{{.Size}}", &i]).await?;
            images.push(SizedItem {
                name: i,
                bytes: size.trim().parse().unwrap_or(0),
            });
        }
        Ok((volumes, images))
    }

    /// Info: (20261219 - Luphia) `manifest`：volume 的檔案清單摘要（兩端各算一次由控制面比對）
    pub async fn manifest(&self, env_id: &str, volume: &str) -> Result<(u64, u64, String), String> {
        self.check_volume_label(env_id, volume).await?;
        let out = tokio::time::timeout(
            Duration::from_secs(3600),
            Command::new(&self.cfg.docker_bin)
                .args(["run", "--rm", "--network", "none", "--log-driver", "none", "-v"])
                .arg(format!("{volume}:/data:ro"))
                .arg(&self.cfg.helper_image)
                .args(["sh", "-c", MANIFEST_SCRIPT])
                .stdin(Stdio::null())
                .kill_on_drop(true)
                .output(),
        )
        .await
        .map_err(|_| "清單計算逾時。".to_string())?
        .map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(format!("清單計算失敗：{}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        Ok(summarize_manifest(&String::from_utf8_lossy(&out.stdout)))
    }

    // Info: (20261219 - Luphia) ───────────── 同網段直傳 ─────────────

    async fn receive_direct(&self, spec: &TransferSpec, allow_from: IpAddr, tx: &UnboundedSender<AgentMsg>) -> Result<(), String> {
        let ip = self.cfg.lan_addr.ok_or("這個節點沒有網段位址，不能直傳。")?;
        let listener = tokio::net::TcpListener::bind((ip, 0))
            .await
            .map_err(|e| format!("無法開啟接收埠：{e}"))?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        let (acceptor, fingerprint) = self_signed_acceptor()?;
        let rule = FirewallRule::open(&self.cfg.iptables_bin, allow_from, addr.port(), &spec.id).await;
        let _ = tx.send(AgentMsg::TransferListening {
            id: spec.id.clone(),
            addr: addr.to_string(),
            fingerprint,
        });
        let deadline = Instant::now() + LISTEN_WAIT;
        let result = loop {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                break Err("等待直傳連線逾時。".to_string());
            };
            let (sock, peer) = match tokio::time::timeout(left, listener.accept()).await {
                Ok(Ok(x)) => x,
                Ok(Err(e)) => break Err(e.to_string()),
                Err(_) => break Err("等待直傳連線逾時。".to_string()),
            };
            // Info: (20261219 - Luphia) 只接受指定來源；其他連線直接關閉，繼續等
            if peer.ip() != allow_from {
                tracing::warn!(%peer, "transfer connection from unexpected address");
                continue;
            }
            let Ok(Ok(mut tls)) = tokio::time::timeout(Duration::from_secs(10), acceptor.accept(sock)).await else {
                continue;
            };
            match tokio::time::timeout(Duration::from_secs(10), read_line(&mut tls)).await {
                Ok(Ok(line)) if line == spec.id => {}
                _ => continue,
            }
            break self.import(spec, &mut tls, tx).await;
        };
        rule.close().await;
        let (bytes, sha, err) = match result {
            Ok((b, h)) => (b, h, None),
            Err(e) => (0, String::new(), Some(e)),
        };
        let _ = tx.send(done(&spec.id, bytes, sha, err));
        Ok(())
    }

    async fn send_direct(&self, spec: &TransferSpec, addr: &str, fingerprint: &str, tx: &UnboundedSender<AgentMsg>) -> Result<(), String> {
        let addr: SocketAddr = addr.parse().map_err(|_| "直傳位址格式錯誤。")?;
        let sock = tokio::time::timeout(Duration::from_secs(10), tokio::net::TcpStream::connect(addr))
            .await
            .map_err(|_| "連不到接收端（逾時）。".to_string())?
            .map_err(|e| format!("連不到接收端：{e}"))?;
        let connector = pinned_connector(fingerprint)?;
        let name = rustls_pki_types::ServerName::try_from("caloud-transfer").map_err(|e| e.to_string())?;
        let mut tls = connector.connect(name, sock).await.map_err(|e| format!("TLS 失敗：{e}"))?;
        write_line(&mut tls, &spec.id).await.map_err(|e| e.to_string())?;
        let (bytes, sha, err) = match self.export(spec, &mut tls, tx).await {
            Ok((b, h)) => (b, h, None),
            Err(e) => (0, String::new(), Some(e)),
        };
        let _ = tls.shutdown().await;
        let _ = tx.send(done(&spec.id, bytes, sha, err));
        Ok(())
    }
}

/// Info: (20261219 - Luphia) 從 `r` 複製到 `w`，計算 SHA-256 並定時回報進度
async fn pump<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    id: &str,
    r: &mut R,
    w: &mut W,
    tx: &UnboundedSender<AgentMsg>,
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
            let _ = tx.send(AgentMsg::TransferProgress {
                id: id.into(),
                bytes: total,
            });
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
            if all.len() > 64 * 1024 {
                all.drain(..all.len() - 4096);
            }
        }
        let s = String::from_utf8_lossy(&all).into_owned();
        s.chars().rev().take(4096).collect::<Vec<_>>().into_iter().rev().collect()
    })
}

/// Info: (20261219 - Luphia) 這次傳輸的自簽憑證；回傳（acceptor, 憑證 SHA-256 hex）
fn self_signed_acceptor() -> Result<(tokio_rustls::TlsAcceptor, String), String> {
    let key = rcgen::KeyPair::generate().map_err(|e| e.to_string())?;
    let cert = rcgen::CertificateParams::new(vec!["caloud-transfer".to_string()])
        .map_err(|e| e.to_string())?
        .self_signed(&key)
        .map_err(|e| e.to_string())?;
    let der = cert.der().clone();
    let fingerprint = hex::encode(ring::digest::digest(&ring::digest::SHA256, der.as_ref()).as_ref());
    let key = rustls_pki_types::PrivateKeyDer::Pkcs8(rustls_pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()));
    let mut cfg = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_single_cert(vec![der], key)
        .map_err(|e| e.to_string())?;
    // Info: (20261219 - Luphia) 接收端不送 TLS 1.3 session ticket：送出端只寫不讀，未讀的 ticket 留在送出端的 socket，
    // Info: (20261219 - Luphia) 關閉時 Linux 會送 RST，接收端還沒讀完就收到「Connection reset by peer」
    cfg.send_tls13_tickets = 0;
    Ok((tokio_rustls::TlsAcceptor::from(Arc::new(cfg)), fingerprint))
}

/// Info: (20261219 - Luphia) 只接受指紋相符的憑證（不使用 CA）
#[derive(Debug)]
struct Pinned {
    fingerprint: Vec<u8>,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl rustls::client::danger::ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &rustls_pki_types::CertificateDer<'_>,
        _intermediates: &[rustls_pki_types::CertificateDer<'_>],
        _server_name: &rustls_pki_types::ServerName<'_>,
        _ocsp: &[u8],
        _now: rustls_pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let got = ring::digest::digest(&ring::digest::SHA256, end_entity.as_ref());
        // Info: (20261219 - Luphia) 指紋是公開資訊，一般比較即可
        if got.as_ref() == self.fingerprint.as_slice() {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General("憑證指紋不符".into()))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls_pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls_pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

fn pinned_connector(fingerprint: &str) -> Result<tokio_rustls::TlsConnector, String> {
    let fp = hex::decode(fingerprint).map_err(|_| "憑證指紋格式錯誤。")?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Pinned { fingerprint: fp, provider }))
        .with_no_client_auth();
    Ok(tokio_rustls::TlsConnector::from(Arc::new(cfg)))
}

/// Info: (20261219 - Luphia) 直傳時暫時放行的防火牆規則（`INPUT` 第一條，加註傳輸 ID）；加不上時照樣嘗試（主機可能沒有擋）
struct FirewallRule {
    bin: String,
    args: Option<Vec<String>>,
}

impl FirewallRule {
    fn rule(from: IpAddr, port: u16, id: &str) -> Vec<String> {
        [
            "INPUT",
            "-p",
            "tcp",
            "-s",
            &from.to_string(),
            "--dport",
            &port.to_string(),
            "-m",
            "comment",
            "--comment",
            &format!("caloud-xfer-{}", &id[..id.len().min(16)]),
            "-j",
            "ACCEPT",
        ]
        .map(String::from)
        .to_vec()
    }

    async fn open(bin: &str, from: IpAddr, port: u16, id: &str) -> Self {
        let rule = Self::rule(from, port, id);
        let mut args = vec!["-I".to_string()];
        args.push(rule[0].clone());
        args.push("1".into());
        args.extend(rule[1..].iter().cloned());
        let ok = Command::new(bin)
            .args(&args)
            .stdin(Stdio::null())
            .output()
            .await
            .is_ok_and(|o| o.status.success());
        if !ok {
            tracing::warn!("could not add firewall rule for direct transfer");
        }
        Self {
            bin: bin.into(),
            args: ok.then_some(rule),
        }
    }

    async fn close(self) {
        if let Some(rule) = self.args {
            let mut args = vec!["-D".to_string()];
            args.extend(rule);
            let _ = Command::new(&self.bin).args(&args).stdin(Stdio::null()).output().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use caloud_core::agent::TransferItem;

    const ID: &str = "0123456789abcdef0123456789abcdef";

    fn spec(item: TransferItem, role: TransferRole) -> TransferSpec {
        TransferSpec {
            id: ID.into(),
            env_id: "k2m9xq7a".into(),
            item,
            role,
            expires_at: caloud_core::now() + 60,
        }
    }

    fn vol(level: u8) -> TransferItem {
        TransferItem::Volume {
            name: "caloud-env-k2m9xq7a_db-data".into(),
            level,
        }
    }

    // Info: (20261219 - Luphia) FR-OPS-23：只接受這個環境的 volume 與建置映像、格式正確的 ID 與直傳參數
    #[test]
    fn validates_specs() {
        let now = caloud_core::now();
        assert!(validate(&spec(vol(0), TransferRole::Send), now).is_ok());
        assert!(validate(&spec(vol(2), TransferRole::Send), now).is_err());
        let other = TransferItem::Volume {
            name: "caloud-env-other123_db".into(),
            level: 0,
        };
        assert!(validate(&spec(other, TransferRole::Send), now).unwrap_err().contains("這個環境"));
        let bad = TransferItem::Volume {
            name: "caloud-env-k2m9xq7a_../etc".into(),
            level: 0,
        };
        assert!(validate(&spec(bad, TransferRole::Send), now).is_err());
        let img = |s: &str| TransferItem::Image { image: s.into() };
        assert!(validate(&spec(img("caloud-env/k2m9xq7a/web:abc123"), TransferRole::Receive), now).is_ok());
        assert!(validate(&spec(img("postgres:17"), TransferRole::Receive), now).is_err());
        assert!(validate(&spec(img("caloud-env/k2m9xq7a/web"), TransferRole::Receive), now).is_err());
        let mut s = spec(vol(0), TransferRole::Send);
        s.id = "short".into();
        assert!(validate(&s, now).is_err());
        s = spec(vol(0), TransferRole::Send);
        s.expires_at = now - 1;
        assert!(validate(&s, now).unwrap_err().contains("逾時"));
        let direct = TransferRole::SendDirect {
            addr: "10.1.2.3:4567".into(),
            fingerprint: "ab".repeat(32),
        };
        assert!(validate(&spec(vol(1), direct), now).is_ok());
        let bad_fp = TransferRole::SendDirect {
            addr: "10.1.2.3:4567".into(),
            fingerprint: "zz".into(),
        };
        assert!(validate(&spec(vol(1), bad_fp), now).is_err());
        let bad_from = TransferRole::ReceiveDirect { allow_from: "nope".into() };
        assert!(validate(&spec(vol(1), bad_from), now).is_err());
    }

    // Info: (20261219 - Luphia) FR-OPS-23：清單摘要只依內容；檔案數與位元組數只算一般檔案
    #[test]
    fn summarizes_manifest() {
        let out = "d 755 0:0 .\nf 644 999:999 12 1700000000 ./a.txt\nl 0:0 ./b -> a.txt\nf 600 0:0 30 1700000001 ./c\n";
        let (files, bytes, digest) = summarize_manifest(out);
        assert_eq!((files, bytes), (2, 42));
        assert_eq!(digest.len(), 64);
        assert_eq!(summarize_manifest(out).2, digest);
        assert_ne!(summarize_manifest(&out.replace("644", "640")).2, digest);
    }

    /// Info: (20261219 - Luphia) 假 docker：`run … tar --create` 輸出 volume 檔案內容，`run … sh -c … tar --extract` 把 stdin 寫到目標檔；
    /// Info: (20261219 - Luphia) `volume inspect` 回 compose 標籤
    #[cfg(unix)]
    fn fake(dir: &std::path::Path) -> TransferConfig {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(dir).unwrap();
        let p = dir.join("docker.sh");
        std::fs::write(
            &p,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{d}/docker.log'\ncase \"$*\" in\n\
                 'volume inspect'*) case \"$*\" in *caloud-env-k2m9xq7a_*) echo caloud-env-k2m9xq7a;; *) exit 1;; esac;;\n\
                 *'tar --create'*) cat '{d}/source.bin';;\n\
                 *'tar --extract'*) cat > '{d}/dest.bin';;\n\
                 'load') cat > '{d}/image.tar'; echo 'Loaded image: caloud-env/k2m9xq7a/web:abc123';;\n\
                 esac\nexit 0\n",
                d = dir.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        TransferConfig {
            docker_bin: p.display().to_string(),
            iptables_bin: "/bin/true".into(),
            helper_image: HELPER_IMAGE.into(),
            state_dir: dir.join("xfer"),
            lan_addr: Some(IpAddr::from([127, 0, 0, 1])),
        }
    }

    /// Info: (20261219 - Luphia) 一條 yamux stream：控制面端（client，已送出 `XFER` 行）與 agent 端（server，已讀掉該行），同正式環境的通道
    async fn yamux_stream() -> (tokio_yamux::StreamHandle, tokio_yamux::StreamHandle) {
        use futures_util::StreamExt;
        let (c, a) = tokio::io::duplex(64 * 1024);
        let mut client = tokio_yamux::Session::new_client(c, tokio_yamux::Config::default());
        let mut control = client.control();
        tokio::spawn(async move { while let Some(Ok(_)) = client.next().await {} });
        let (tx, rx) = tokio::sync::oneshot::channel();
        let mut server = tokio_yamux::Session::new_server(a, tokio_yamux::Config::default());
        tokio::spawn(async move {
            let mut tx = Some(tx);
            while let Some(Ok(s)) = server.next().await {
                if let Some(tx) = tx.take() {
                    let _ = tx.send(s);
                }
            }
        });
        let mut ctrl = control.open_stream().await.unwrap();
        caloud_core::tunnel::write_line(&mut ctrl, &format!("XFER {ID}")).await.unwrap();
        let mut agent = rx.await.unwrap();
        assert_eq!(read_line(&mut agent).await.unwrap(), format!("XFER {ID}"));
        (ctrl, agent)
    }

    async fn wait_done(rx: &mut tokio::sync::mpsc::UnboundedReceiver<AgentMsg>) -> (u64, String, Option<String>) {
        loop {
            match tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.unwrap().unwrap() {
                AgentMsg::TransferDone { bytes, sha256, error, .. } => return (bytes, sha256, error),
                _ => continue,
            }
        }
    }

    // Info: (20261219 - Luphia) FR-OPS-23：經控制面轉送——兩端各一條 stream，資料與雜湊一致；ID 只能用一次
    #[cfg(unix)]
    #[tokio::test]
    async fn relays_volume_between_two_nodes() {
        let base = std::env::temp_dir().join(format!("caloud-xfer-relay-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let data: Vec<u8> = (0..700_000u32).map(|i| (i % 251) as u8).collect();
        let src = Transfers::new(fake(&base.join("a")));
        let dst = Transfers::new(fake(&base.join("b")));
        std::fs::write(base.join("a/source.bin"), &data).unwrap();
        let (tx_a, mut rx_a) = tokio::sync::mpsc::unbounded_channel();
        let (tx_b, mut rx_b) = tokio::sync::mpsc::unbounded_channel();
        src.register(spec(vol(0), TransferRole::Send), tx_a);
        dst.register(spec(vol(0), TransferRole::Receive), tx_b);
        // Info: (20261219 - Luphia) 控制面的角色：經真正的 yamux 通道各開一條 stream，接在一起（資料大於 yamux 視窗 256 KiB，2026-12-18 曾停在一個視窗）
        let (mut a_ctrl, a_agent) = yamux_stream().await;
        let (mut b_ctrl, b_agent) = yamux_stream().await;
        let s2 = src.clone();
        let d2 = dst.clone();
        tokio::spawn(async move { s2.serve_stream(ID, a_agent).await });
        tokio::spawn(async move { d2.serve_stream(ID, b_agent).await });
        assert_eq!(read_line(&mut a_ctrl).await.unwrap(), "OK");
        assert_eq!(read_line(&mut b_ctrl).await.unwrap(), "OK");
        let mut b_ctrl = caloud_core::tunnel::WriteOnly(b_ctrl);
        tokio::time::timeout(Duration::from_secs(10), tokio::io::copy(&mut a_ctrl, &mut b_ctrl))
            .await
            .expect("轉送停住了")
            .unwrap();
        b_ctrl.shutdown().await.unwrap();
        let a = wait_done(&mut rx_a).await;
        let b = wait_done(&mut rx_b).await;
        assert_eq!(a.2, None);
        assert_eq!(b.2, None, "{b:?}");
        assert_eq!((a.0, &a.1), (b.0, &b.1), "兩端雜湊一致");
        assert_eq!(a.0, data.len() as u64);
        assert_eq!(std::fs::read(base.join("b/dest.bin")).unwrap(), data);
        let log = std::fs::read_to_string(base.join("a/docker.log")).unwrap();
        assert!(
            log.contains("caloud-env-k2m9xq7a_db-data:/data:ro") && log.contains("--level=0") && log.contains("--network none"),
            "{log}"
        );
        let log_b = std::fs::read_to_string(base.join("b/docker.log")).unwrap();
        assert!(
            log_b.contains("find /data -mindepth 1 -delete") && log_b.contains("--listed-incremental=/dev/null"),
            "{log_b}"
        );
        // Info: (20261219 - Luphia) 已使用的 ID 不能再用
        let (mut c, agent) = tokio::io::duplex(1024);
        src.serve_stream(ID, agent).await.unwrap();
        assert!(read_line(&mut c).await.unwrap().starts_with("ERR"));
    }

    // Info: (20261219 - Luphia) FR-OPS-23：同網段直傳——接收端只接受指定來源、TLS 指紋相符、出示 ID 後才收資料
    #[cfg(unix)]
    #[tokio::test]
    async fn direct_transfer_with_pinned_tls() {
        let base = std::env::temp_dir().join(format!("caloud-xfer-direct-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let data: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 256) as u8).collect();
        let src = Transfers::new(fake(&base.join("a")));
        let dst = Transfers::new(fake(&base.join("b")));
        std::fs::write(base.join("a/source.bin"), &data).unwrap();
        let (tx_b, mut rx_b) = tokio::sync::mpsc::unbounded_channel();
        dst.register(
            spec(
                vol(1),
                TransferRole::ReceiveDirect {
                    allow_from: "127.0.0.1".into(),
                },
            ),
            tx_b,
        );
        let (addr, fp) = match tokio::time::timeout(Duration::from_secs(5), rx_b.recv()).await.unwrap().unwrap() {
            AgentMsg::TransferListening { addr, fingerprint, .. } => (addr, fingerprint),
            m => panic!("{m:?}"),
        };
        // Info: (20261219 - Luphia) 指紋不符：送出端拒絕
        let (tx_bad, mut rx_bad) = tokio::sync::mpsc::unbounded_channel();
        let mut bad = spec(
            vol(1),
            TransferRole::SendDirect {
                addr: addr.clone(),
                fingerprint: "00".repeat(32),
            },
        );
        bad.id = "f".repeat(32);
        src.register(bad, tx_bad);
        assert!(wait_done(&mut rx_bad).await.2.unwrap().contains("TLS"));
        // Info: (20261219 - Luphia) 正確的指紋與 ID
        let (tx_a, mut rx_a) = tokio::sync::mpsc::unbounded_channel();
        src.register(spec(vol(1), TransferRole::SendDirect { addr, fingerprint: fp }), tx_a);
        let a = wait_done(&mut rx_a).await;
        let b = wait_done(&mut rx_b).await;
        assert_eq!((a.2.as_deref(), b.2.as_deref()), (None, None));
        assert_eq!((a.0, a.1), (b.0, b.1));
        assert_eq!(std::fs::read(base.join("b/dest.bin")).unwrap(), data);
        let log_b = std::fs::read_to_string(base.join("b/docker.log")).unwrap();
        assert!(!log_b.contains("-mindepth 1 -delete"), "level 1 不清空：{log_b}");
    }

    /// Info: (20261219 - Luphia) 用本機的 GNU tar／find 跑輔助容器裡的同一組指令（沒有 GNU 工具時略過，例如 macOS）
    #[cfg(unix)]
    fn gnu_tools() -> bool {
        let tar = std::process::Command::new("tar").arg("--version").output();
        let find = std::process::Command::new("find")
            .args([".", "-maxdepth", "0", "-printf", "x"])
            .output();
        tar.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("GNU tar")) && find.is_ok_and(|o| o.status.success())
    }

    #[cfg(unix)]
    fn sh(script: &str) -> String {
        let o = std::process::Command::new("sh").args(["-c", script]).output().unwrap();
        assert!(o.status.success(), "{script}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).into_owned()
    }

    // Info: (20261219 - Luphia) FR-OPS-23：預同步（level 0）＋最後同步（level 1，含刪除與修改）後，兩端清單摘要相同
    #[cfg(unix)]
    #[test]
    fn incremental_tar_roundtrip_keeps_manifest() {
        if !gnu_tools() {
            eprintln!("skip: GNU tar/find not available");
            return;
        }
        let base = std::env::temp_dir().join(format!("caloud-xfer-tar-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (a, b) = (base.join("a"), base.join("b"));
        std::fs::create_dir_all(a.join("sub")).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("keep.txt"), "keep").unwrap();
        std::fs::write(a.join("gone.txt"), "gone").unwrap();
        std::fs::write(a.join("sub/db.bin"), vec![7u8; 100_000]).unwrap();
        std::os::unix::fs::symlink("keep.txt", a.join("link")).unwrap();
        let snar = base.join("x.snar");
        let manifest =
            |dir: &std::path::Path| summarize_manifest(&sh(&MANIFEST_SCRIPT.replace("cd /data", &format!("cd '{}'", dir.display())))).2;
        let tar = |level0: bool| {
            sh(&format!(
                "tar --create --file='{f}' --numeric-owner --sparse --listed-incremental='{snar}' {l} -C '{a}' .",
                f = base.join("t.tar").display(),
                snar = snar.display(),
                l = if level0 { "--level=0" } else { "" },
                a = a.display()
            ));
            sh(&format!(
                "tar --extract --file='{f}' --numeric-owner --listed-incremental=/dev/null -C '{b}'",
                f = base.join("t.tar").display(),
                b = b.display()
            ));
        };
        tar(true);
        assert_eq!(manifest(&a), manifest(&b), "level 0");
        // Info: (20261219 - Luphia) 服務照常運作時的變更：新增、修改、刪除
        std::fs::remove_file(a.join("gone.txt")).unwrap();
        std::fs::write(a.join("sub/db.bin"), vec![9u8; 120_000]).unwrap();
        std::fs::write(a.join("new.txt"), "new").unwrap();
        assert_ne!(manifest(&a), manifest(&b));
        tar(false);
        assert_eq!(manifest(&a), manifest(&b), "level 1 套用刪除與修改");
        assert!(!b.join("gone.txt").exists());
    }

    // Info: (20261219 - Luphia) FR-OPS-23：映像只接受預期的標籤
    #[cfg(unix)]
    #[tokio::test]
    async fn image_load_must_match() {
        let base = std::env::temp_dir().join(format!("caloud-xfer-img-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dst = Transfers::new(fake(&base));
        for (image, ok) in [("caloud-env/k2m9xq7a/web:abc123", true), ("caloud-env/k2m9xq7a/api:abc123", false)] {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let mut s = spec(TransferItem::Image { image: image.into() }, TransferRole::Receive);
            s.id = if ok { ID.into() } else { "e".repeat(32) };
            let id = s.id.clone();
            dst.register(s, tx);
            let (mut c, agent) = tokio::io::duplex(1024);
            let d2 = dst.clone();
            tokio::spawn(async move { d2.serve_stream(&id, agent).await });
            assert_eq!(read_line(&mut c).await.unwrap(), "OK");
            c.write_all(b"tar-bytes").await.unwrap();
            c.shutdown().await.unwrap();
            let r = wait_done(&mut rx).await;
            assert_eq!(r.2.is_none(), ok, "{image}: {r:?}");
        }
        let log = std::fs::read_to_string(base.join("docker.log")).unwrap();
        assert!(
            log.contains("rmi -f caloud-env/k2m9xq7a/web:abc123"),
            "載入了非預期的映像要移除：{log}"
        );
    }
}
