//! Info: (20261231 - Luphia) FR-ENV-06 物件依版本取回。控制面只在記憶體中處理有上限的片段。
use super::{
    sha,
    store::{Object, Store},
    Checked, DB, KEY, STALE,
};
use caloud_core::{db::Db, now, secret::MasterKey};
use ring::{
    digest::{Context, SHA256},
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const BLOCK: usize = 4 << 20;
pub(super) const MAX: u64 = 2304 << 20;
const INVALID: &str = "OBJECT_MISMATCH";
const IO: &str = "STREAM_FAILED";

// Info: (20270101 - Luphia) FR-ENV-06 僅據量測上限估算，決策前仍需評估費率、試寫與實際來源變動。
pub(super) fn estimate(stream: u64) -> Option<serde_json::Value> {
    if stream == 0 || stream > MAX {
        return None;
    }
    let chunk = BLOCK as u64;
    let full = stream / chunk;
    let tail = stream % chunk;
    // Info: (20270101 - Luphia) 與 MasterKey::seal 的 v1:、12 位元組 nonce、16 位元組標記和標準 Base64 對齊。
    let sealed = |bytes: u64| 3 + 4 * (bytes + 28).div_ceil(3);
    let bytes = full * sealed(chunk) + if tail > 0 { sealed(tail) } else { 0 } + super::store::MAX_OBJECT as u64;
    Some(serde_json::json!({"objects": stream.div_ceil(chunk) + 1, "encrypted_bytes": bytes, "read_twice_bytes": 2 * bytes}))
}

/// Info: (20261231 - Luphia) FR-ENV-06 同一組識別用於索引、分段和擷取回執。包含目的地與實際線上設定。
#[derive(Serialize, Deserialize, PartialEq, Eq, Clone)]
pub(super) struct Scope {
    pub id: String,
    pub project: String,
    pub owner: String,
    pub env: String,
    pub node: String,
    pub revision: String,
    pub fingerprint: String,
    pub storage: String,
}

impl Scope {
    pub(super) fn binding(&self) -> Checked<String> {
        Ok(sha(serde_json::to_vec(self).map_err(|_| INVALID)?))
    }
}

// Info: (20261231 - Luphia) FR-ENV-06 工作容器的有界首行，沒有檔名、環境值或金鑰。
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Receipt {
    pub scope: Scope,
    pub index: String,
    pub manifest: String,
    pub captured: i64,
    pub volumes: i64,
    pub entries: i64,
    pub bytes: i64,
    pub started: i64,
    pub finished: i64,
}

impl Receipt {
    pub fn seal(&self, recovery: &MasterKey, id: &str) -> Checked<(i64, String)> {
        let data = serde_json::to_vec(self).map_err(|_| INVALID)?;
        let seal = recovery.seal("backup-verified", id, &data).map_err(|_| KEY)?;
        Ok((self.finished, seal))
    }
}

#[derive(Serialize, Deserialize)]
struct Header(String, i64, usize, u64, u64, String, String);

impl Header {
    fn parse(data: &[u8], count: usize, after: i64) -> Checked<Self> {
        let end = data.iter().take(512).position(|b| *b == b'\n').ok_or(INVALID)?;
        let h: Self = serde_json::from_slice(&data[..end]).map_err(|_| INVALID)?;
        if h.0 != "caloud-backup-v1"
            || h.1 < after - 60
            || h.1 > now() + 60
            || h.2 != count
            || h.3 < count as u64
            || h.3 > 50000
            || h.4 > 2 << 30
            || [&h.5, &h.6]
                .iter()
                .any(|v| v.len() != 64 || !v.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(INVALID);
        }
        Ok(h)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    scope: Scope,
    volumes: Vec<String>,
    header: Header,
    parts: Vec<Object>,
    size: u64,
    sha256: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    wrapped: String,
    inventory: String,
}

pub(super) struct Archive<'a> {
    pub db: &'a Db,
    pub master: &'a MasterKey,
    pub recovery: &'a MasterKey,
    pub store: &'a Store,
    pub scope: Scope,
}

pub(super) struct Draft {
    manifest: Manifest,
    key: MasterKey,
    wrapped: String,
}

impl Draft {
    pub fn matches(&self, bytes: u64, hash: &str) -> bool {
        self.manifest.size == bytes && self.manifest.sha256 == hash
    }

    pub fn volumes(&self) -> Vec<String> {
        self.manifest.volumes.clone()
    }

    pub fn evidence(&self, sealed: &str, started: i64) -> Checked<Receipt> {
        let h = &self.manifest.header;
        Ok(Receipt {
            scope: self.manifest.scope.clone(),
            index: sha(sealed),
            manifest: sha(serde_json::to_vec(&self.manifest).map_err(|_| INVALID)?),
            captured: h.1,
            volumes: h.2 as i64,
            entries: h.3 as i64,
            bytes: h.4 as i64,
            started,
            finished: now(),
        })
    }
}

fn data_key(raw: &mut [u8]) -> Checked<MasterKey> {
    let key = MasterKey::from_bytes(raw).map_err(|_| KEY);
    raw.fill(0);
    key
}

impl Archive<'_> {
    async fn record(&self, part: u32, payload: Vec<u8>) -> Checked<Object> {
        let id = &self.scope.id;
        let object = self.store.put(id, part, payload).await?;
        let protected = self
            .master
            .seal("backup-object", &format!("{id}/{part}"), object.version.as_bytes())
            .map_err(|_| KEY)?;
        sqlx::query("INSERT INTO backup_objects(job,part,sealed_version) VALUES(?,?,?)")
            .bind(id)
            .bind(i64::from(part))
            .bind(protected)
            .execute(self.db)
            .await
            .map_err(|_| DB)?;
        Ok(object)
    }

    pub async fn capture<R: AsyncRead + Unpin>(&self, input: &mut R, volumes: Vec<String>, started: i64) -> Checked<Draft> {
        let binding = self.scope.binding()?;
        let mut raw = [0; 32];
        SystemRandom::new().fill(&mut raw).map_err(|_| KEY)?;
        let wrapped = self.recovery.seal("backup-key", &binding, &raw).map_err(|_| KEY)?;
        let key = data_key(&mut raw)?;
        let mut buf = vec![0; BLOCK];
        let mut size = 0u64;
        let mut header = None;
        let mut hash = Context::new(&SHA256);
        let mut parts = Vec::new();
        loop {
            let mut len = 0;
            while len < buf.len() {
                let n = input.read(&mut buf[len..]).await.map_err(|_| IO)?;
                if n == 0 {
                    break;
                }
                len += n;
            }
            if len == 0 {
                break;
            }
            let data = &buf[..len];
            size += len as u64;
            if size > MAX {
                return Err("SIZE_LIMIT");
            }
            if parts.is_empty() {
                let h = Header::parse(data, volumes.len(), started)?;
                let update = sqlx::query(
                    "UPDATE backup_jobs SET phase='uploading',captured_at=?,volumes=?,entries=?,logical_bytes=?
                     WHERE id=? AND phase='capturing' AND lease_until>?",
                )
                .bind(h.1)
                .bind(h.2 as i64)
                .bind(h.3 as i64)
                .bind(h.4 as i64)
                .bind(&self.scope.id)
                .bind(now())
                .execute(self.db)
                .await
                .map_err(|_| DB)?;
                if update.rows_affected() != 1 {
                    return Err(STALE);
                }
                header = Some(h);
            }
            hash.update(data);
            let part = parts.len() as u32 + 1;
            let sealed = key.seal("backup-chunk", &format!("{binding}/{part}"), data).map_err(|_| KEY)?;
            parts.push(self.record(part, sealed.into_bytes()).await?);
            let update = sqlx::query("UPDATE backup_jobs SET bytes_done=? WHERE id=? AND phase='uploading' AND lease_until>?")
                .bind(size as i64)
                .bind(&self.scope.id)
                .bind(now())
                .execute(self.db)
                .await
                .map_err(|_| DB)?;
            if update.rows_affected() != 1 {
                return Err(STALE);
            }
            if len < BLOCK {
                break;
            }
        }
        let manifest = Manifest {
            scope: self.scope.clone(),
            volumes,
            header: header.ok_or(IO)?,
            parts,
            size,
            sha256: hex::encode(hash.finish().as_ref()),
        };
        Ok(Draft { manifest, key, wrapped })
    }

    // Info: (20261231 - Luphia) FR-ENV-06 只有來源已結束並核對整流摘要後才能提交第 0 號索引。
    pub async fn seal(&self, draft: Draft) -> Checked<String> {
        let binding = self.scope.binding()?;
        let content = serde_json::to_vec(&draft.manifest).map_err(|_| INVALID)?;
        let envelope = Envelope {
            wrapped: draft.wrapped,
            inventory: draft.key.seal("backup-manifest", &binding, &content).map_err(|_| KEY)?,
        };
        let index = self.record(0, serde_json::to_vec(&envelope).map_err(|_| INVALID)?).await?;
        let sealed = self
            .master
            .seal("backup-receipt", &binding, &serde_json::to_vec(&index).map_err(|_| INVALID)?)
            .map_err(|_| KEY)?;
        let update = sqlx::query("UPDATE backup_jobs SET sealed_index=?,fingerprint=? WHERE id=? AND phase='uploading' AND lease_until>?")
            .bind(&sealed)
            .bind(&self.scope.fingerprint)
            .bind(&self.scope.id)
            .bind(now())
            .execute(self.db)
            .await
            .map_err(|_| DB)?;
        if update.rows_affected() != 1 {
            return Err(STALE);
        }
        Ok(sealed)
    }

    pub async fn reopen(&self, receipt: &str) -> Checked<Draft> {
        let binding = self.scope.binding()?;
        let idx: Object =
            serde_json::from_slice(&self.master.open("backup-receipt", &binding, receipt).map_err(|_| INVALID)?).map_err(|_| INVALID)?;
        if idx.part != 0 {
            return Err(INVALID);
        }
        let data = self.store.get(&self.scope.id, &idx).await?;
        let envelope: Envelope = serde_json::from_slice(&data).map_err(|_| INVALID)?;
        let mut raw = self.recovery.open("backup-key", &binding, &envelope.wrapped).map_err(|_| KEY)?;
        let key = data_key(&mut raw)?;
        let decoded = key.open("backup-manifest", &binding, &envelope.inventory).map_err(|_| INVALID)?;
        let manifest: Manifest = serde_json::from_slice(&decoded).map_err(|_| INVALID)?;
        if manifest.scope != self.scope
            || manifest.volumes.is_empty()
            || manifest.volumes.len() != manifest.header.2
            || manifest.size > MAX
            || manifest.size == 0
            || manifest.parts.len() as u64 != manifest.size.div_ceil(BLOCK as u64)
            || manifest.parts.iter().enumerate().any(|(i, p)| p.part as usize != i + 1)
        {
            return Err(INVALID);
        }
        Ok(Draft {
            manifest,
            key,
            wrapped: envelope.wrapped,
        })
    }

    pub async fn restore<W: AsyncWrite + Unpin>(&self, d: &Draft, job: &str, out: &mut W) -> Checked<()> {
        let binding = self.scope.binding()?;
        let mut hash = Context::new(&SHA256);
        let mut size = 0u64;
        for part in &d.manifest.parts {
            let payload = self.store.get(&self.scope.id, part).await?;
            let clear = d
                .key
                .open(
                    "backup-chunk",
                    &format!("{binding}/{}", part.part),
                    std::str::from_utf8(&payload).map_err(|_| INVALID)?,
                )
                .map_err(|_| INVALID)?;
            if clear.len() as u64 != (d.manifest.size - size).min(BLOCK as u64) {
                return Err(INVALID);
            }
            hash.update(&clear);
            size += clear.len() as u64;
            let update = sqlx::query("UPDATE backup_jobs SET bytes_done=? WHERE id=? AND phase='restoring' AND lease_until>?")
                .bind(size as i64)
                .bind(job)
                .bind(now())
                .execute(self.db)
                .await
                .map_err(|_| DB)?;
            if update.rows_affected() != 1 {
                return Err(STALE);
            }
            out.write_all(&clear).await.map_err(|_| IO)?;
        }
        if !d.matches(size, &hex::encode(hash.finish().as_ref())) {
            return Err(INVALID);
        }
        out.shutdown().await.map_err(|_| IO)
    }
}
