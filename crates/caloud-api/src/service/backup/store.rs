//! Info: (20261231 - Luphia) FR-ENV-06 僅實作 S3 版本化物件的條件寫入、指定版本讀取與清理。
//! Info: (20261231 - Luphia) 簽署依 AWS SigV4，輸入只接受平台生成的 ASCII 路徑，無任意 URL 或轉址。
pub(super) mod sts;
use super::{sha, Checked};
use std::sync::Arc;
use sts::{Role, Sessions, StsProfile};
use zeroize::{Zeroize, Zeroizing};
const REQUEST_SECONDS: u64 = 90;
use reqwest::{header::HeaderValue, Client, Method, Response, StatusCode, Url};
use ring::hmac;
use serde::{Deserialize, Serialize};
use std::{net::IpAddr, time::Duration};
use time::OffsetDateTime;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Credential {
    access: String,
    secret: String,
}

impl Drop for Credential {
    fn drop(&mut self) {
        self.access.zeroize();
        self.secret.zeroize();
    }
}

/// Info: (20261231 - Luphia) FR-ENV-06 項目不實作 Debug，禁止經錯誤訊息取得憑證。
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Destination {
    pub(super) endpoint: String,
    pub(super) bucket: String,
    pub(super) region: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    write: Option<Credential>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    read: Option<Credential>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retire: Option<Credential>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sts: Option<String>,
    offsite: bool,
}

const STORE: &str = "STORE_UNAVAILABLE";
const VERSION: &str = "VERSION_REQUIRED";
const CORRUPT: &str = "OBJECT_MISMATCH";
const CONFIG: &str = "STORE_INVALID";

pub(super) fn dns_label(s: &str) -> bool {
    (1..=63).contains(&s.len())
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

fn public_addr(ip: IpAddr) -> bool {
    crate::oauth::public_ip(ip)
        && match ip {
            IpAddr::V4(v) => !v.is_documentation() && v.octets()[0] < 224 && !matches!(v.octets(), [198, 18..=19, _, _] | [192, 88, 99, _]),
            IpAddr::V6(v) => v.segments()[0] & 0xe000 == 0x2000 && !matches!(v.segments(), [0x2002, ..] | [0x2001, 0..=0x1ff | 0xdb8, ..]),
        }
}

// Info: (20261231 - Luphia) FR-ENV-06 本機測試替身綁定本次測試工作，正式執行檔沒有 HTTP 路徑。
#[cfg(test)]
tokio::task_local! { pub(super) static LOCAL_STORE: u16; }

impl Destination {
    pub(super) fn identifier(&self) -> String {
        sha(format!("{}\n{}\n{}", self.endpoint, self.region, self.bucket))
    }

    fn host(&self) -> Checked<&str> {
        let url = Url::parse(&self.endpoint).map_err(|_| CONFIG)?;
        let host = self.endpoint.strip_prefix("https://").ok_or(CONFIG)?;
        if !self.offsite
            || url.domain() != Some(host)
            || host.len() > 253
            || !host.contains('.')
            || !host.split('.').all(dns_label)
            || !dns_label(&self.region)
            || self.bucket.len() < 3
            || self.bucket.len() > 63
            || !self.bucket.split('.').all(dns_label)
            || self.bucket.parse::<IpAddr>().is_ok()
        {
            return Err(CONFIG);
        }
        if self.sts.is_some() {
            if self.write.is_some() || self.read.is_some() || self.retire.is_some() {
                return Err(CONFIG);
            }
            return Ok(host);
        }
        let credentials = [
            self.write.as_ref().ok_or(CONFIG)?,
            self.read.as_ref().ok_or(CONFIG)?,
            self.retire.as_ref().ok_or(CONFIG)?,
        ];
        for (i, c) in credentials.iter().enumerate() {
            if !(3..=128).contains(&c.access.len())
                || !c.access.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                || !(8..=256).contains(&c.secret.len())
                || !c.secret.bytes().all(|b| b.is_ascii_graphic())
                || credentials[..i]
                    .iter()
                    .any(|prior| prior.access == c.access || prior.secret == c.secret)
            {
                return Err(CONFIG);
            }
        }
        Ok(host)
    }

    pub(super) fn authorize(&self, profile: Option<&StsProfile>) -> Checked<()> {
        self.host()?;
        match (profile, &self.sts) {
            (Some(p), Some(_)) if p.matches(self) => Ok(()),
            (None, None) => Ok(()),
            _ => Err(CONFIG),
        }
    }

    pub(super) async fn connect(self, profile: Option<Arc<StsProfile>>, grant: Grant) -> Checked<Store> {
        self.authorize(profile.as_deref())?;
        let host = self.host()?;
        let sessions = match profile {
            Some(p) => Some(Sessions::new(p).await?),
            None => None,
        };
        #[cfg(test)]
        if host == "storage.example.org" || sessions.is_some() {
            if let Ok(port) = LOCAL_STORE.try_with(|p| *p) {
                return Ok(Store {
                    destination: self,
                    client: local_client()?,
                    origin: format!("http://127.0.0.1:{port}"),
                    sessions,
                    grant,
                });
            }
        }
        let client = secure_client(host, REQUEST_SECONDS).await?;
        let origin = self.endpoint.clone();
        Ok(Store {
            destination: self,
            origin,
            client,
            sessions,
            grant,
        })
    }
}

#[cfg(test)]
fn local_client() -> Checked<Client> {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .no_proxy()
        .timeout(Duration::from_secs(6))
        .build()
        .map_err(|_| STORE)
}

async fn secure_client(host: &str, timeout: u64) -> Checked<Client> {
    let addrs: Vec<_> = tokio::time::timeout(Duration::from_secs(8), tokio::net::lookup_host((host, 443)))
        .await
        .map_err(|_| STORE)?
        .map_err(|_| STORE)?
        .collect();
    if addrs.is_empty() || addrs.iter().any(|a| !public_addr(a.ip())) {
        return Err(CONFIG);
    }
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .https_only(true)
        .retry(reqwest::retry::never())
        .no_proxy()
        .resolve_to_addrs(host, &addrs)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(timeout))
        .build()
        .map_err(|_| STORE)?;
    Ok(client)
}

fn encoded(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'~') {
            out.push(b as char)
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn mac(key: &[u8], data: &str) -> hmac::Tag {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), data.as_bytes())
}

struct Signing<'a> {
    method: &'a Method,
    path: &'a str,
    query: &'a str,
    host: &'a str,
    hash: &'a str,
    date: &'a str,
    region: &'a str,
}

impl Signing<'_> {
    fn authorization(&self, c: &Credential, token: Option<&str>) -> String {
        let day = &self.date[..8];
        let scope = format!("{day}/{}/s3/aws4_request", self.region);
        let conditional = self.method == Method::PUT;
        let names = if conditional {
            "host;if-none-match;x-amz-content-sha256;x-amz-date"
        } else {
            "host;x-amz-content-sha256;x-amz-date"
        };
        let header = if conditional { "if-none-match:*\n" } else { "" };
        let names = if token.is_some() {
            format!("{names};x-amz-security-token")
        } else {
            names.to_owned()
        };
        let security = Zeroizing::new(token.map(|s| format!("x-amz-security-token:{s}\n")).unwrap_or_default());
        let request = Zeroizing::new(format!(
            "{}\n{}\n{}\nhost:{}\n{}x-amz-content-sha256:{}\nx-amz-date:{}\n{}\n{}\n{}",
            self.method,
            self.path,
            self.query,
            self.host,
            header,
            self.hash,
            self.date,
            security.as_str(),
            names,
            self.hash
        ));
        let to_sign = format!("AWS4-HMAC-SHA256\n{}\n{scope}\n{}", self.date, sha(request.as_bytes()));
        let key = Zeroizing::new(format!("AWS4{}", c.secret));
        let k_date = mac(key.as_bytes(), day);
        let k_region = mac(k_date.as_ref(), self.region);
        let k_service = mac(k_region.as_ref(), "s3");
        let k_signing = mac(k_service.as_ref(), "aws4_request");
        let sig = hex::encode(mac(k_signing.as_ref(), &to_sign).as_ref());
        format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={names}, Signature={sig}",
            c.access
        )
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Object {
    pub part: u32,
    pub version: String,
    pub size: usize,
    pub digest: String,
}

// Info: (20270101 - Luphia) FR-ENV-06 一條連線一種用途。重驗不許寫入，正常備份不能刪除任何版本。
pub(super) enum Grant {
    Probe(String),
    Capture(String),
    Verify(String),
    Retire,
}

impl Grant {
    fn permits(&self, role: Role, id: &str, part: u32) -> bool {
        match self {
            Self::Probe(marker) => id == marker && part == 0,
            Self::Capture(job) => id == job && role != Role::Retire,
            Self::Verify(origin) => id == origin && role == Role::Read,
            Self::Retire => role == Role::Retire,
        }
    }
}

pub(super) struct Store {
    sessions: Option<Sessions>,
    grant: Grant,
    destination: Destination,
    client: Client,
    origin: String,
}

fn version(response: &Response) -> Checked<String> {
    response
        .headers()
        .get("x-amz-version-id")
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty() && *v != "null" && v.len() <= 1024 && v.bytes().all(|c| c.is_ascii_graphic()))
        .map(String::from)
        .ok_or(VERSION)
}

pub(super) const MAX_OBJECT: usize = 8 * 1024 * 1024;

impl Store {
    async fn request(&self, id: &str, part: u32, op: Method, version: Option<&str>, body: Vec<u8>) -> Checked<Response> {
        if id.len() != 32
            || !id.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            || version.is_some_and(|v| v.is_empty() || v == "null" || v.len() > 1024 || !v.bytes().all(|c| c.is_ascii_graphic()))
        {
            return Err(CONFIG);
        }
        let d = &self.destination;
        let path = format!("/{}/caloud/v1/{id}/{part:08}", d.bucket);
        let mut url = Url::parse(&format!("{}{path}", self.origin)).map_err(|_| CONFIG)?;
        let query = version.map(|v| format!("versionId={}", encoded(v))).unwrap_or_default();
        if !query.is_empty() {
            url.set_query(Some(&query));
        }
        let host = url.host_str().ok_or(CONFIG)?;
        let host_port = url.port().map(|p| format!("{host}:{p}"));
        let host = host_port.as_deref().unwrap_or(host);
        let now = OffsetDateTime::now_utc();
        let date = format!(
            "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
            now.year(),
            now.month() as u8,
            now.day(),
            now.hour(),
            now.minute(),
            now.second()
        );
        let digest = sha(&body);
        let (role, c) = match (&op, version) {
            (&Method::PUT, None) => (Role::Write, &d.write),
            (&Method::GET, Some(_)) => (Role::Read, &d.read),
            (&Method::DELETE, Some(_)) => (Role::Retire, &d.retire),
            _ => return Err(CONFIG),
        };
        if !self.grant.permits(role, id, part) {
            return Err(CONFIG);
        }
        let signing = Signing {
            method: &op,
            path: &path,
            query: &query,
            host,
            hash: &digest,
            date: &date,
            region: &d.region,
        };
        let (sig, token) = if let Some(sessions) = &self.sessions {
            let (sig, token) = sessions.sign(role, id, part, version, &signing).await?;
            (sig, Some(token))
        } else {
            (signing.authorization(c.as_ref().ok_or(CONFIG)?, None), None)
        };
        let mut auth = HeaderValue::from_str(&sig).map_err(|_| CONFIG)?;
        auth.set_sensitive(true);
        let mut r = self
            .client
            .request(op.clone(), url)
            .header("x-amz-date", date)
            .header("x-amz-content-sha256", digest)
            .header(reqwest::header::AUTHORIZATION, auth);
        if let Some(token) = token {
            r = r.header("x-amz-security-token", token);
        }
        if op == Method::PUT {
            r = r.header(reqwest::header::IF_NONE_MATCH, "*").body(body);
        }
        r.send().await.map_err(|_| STORE)
    }

    pub(super) async fn put(&self, id: &str, part: u32, body: Vec<u8>) -> Checked<Object> {
        if body.len() > MAX_OBJECT {
            return Err("SIZE_LIMIT");
        }
        let digest = sha(&body);
        let size = body.len();
        let reply = self.request(id, part, Method::PUT, None, body).await?;
        if reply.status() != StatusCode::OK {
            return Err(STORE);
        }
        Ok(Object {
            part,
            version: version(&reply)?,
            size,
            digest,
        })
    }

    pub(super) async fn get(&self, id: &str, object: &Object) -> Checked<Vec<u8>> {
        if object.size > MAX_OBJECT {
            return Err(CORRUPT);
        }
        let mut reply = self
            .request(id, object.part, Method::GET, Some(&object.version), Vec::new())
            .await?;
        if reply.status() != StatusCode::OK
            || version(&reply)? != object.version
            || reply.content_length().is_some_and(|sz| sz != object.size as u64)
        {
            return Err(CORRUPT);
        }
        let mut bytes = Vec::with_capacity(object.size);
        while let Some(chunk) = reply.chunk().await.map_err(|_| STORE)? {
            if chunk.len() > object.size - bytes.len() {
                return Err(CORRUPT);
            }
            bytes.extend_from_slice(&chunk);
        }
        if bytes.len() != object.size || sha(&bytes) != object.digest {
            return Err(CORRUPT);
        }
        Ok(bytes)
    }

    pub(super) async fn retire(&self, id: &str, part: u32, expected: &str) -> Checked<()> {
        let reply = self.request(id, part, Method::DELETE, Some(expected), Vec::new()).await?;
        if reply.status() != StatusCode::NO_CONTENT || version(&reply)? != expected {
            return Err(STORE);
        }
        Ok(())
    }

    // Info: (20261231 - Luphia) FR-ENV-06 寫入非機密測試物件，確認條件寫入、版本讀回及精確清理都生效。
    pub(super) async fn probe(&self) -> Checked<()> {
        let Grant::Probe(id) = &self.grant else { return Err(CONFIG) };
        let id = id.to_owned();
        let marker = b"caloud-storage-test".to_vec();
        let object = self.put(&id, 0, marker.clone()).await?;
        let check = async {
            let reply = self.request(&id, 0, Method::PUT, None, marker.clone()).await?;
            if reply.status() != StatusCode::PRECONDITION_FAILED {
                return Err(VERSION);
            }
            if self.get(&id, &object).await? != marker {
                return Err(CORRUPT);
            }
            Ok(())
        }
        .await;
        self.retire(&id, 0, &object.version).await?;
        check
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    // Info: (20261231 - Luphia) FR-ENV-06 禁止目標帶路徑、內網、帳密、未核准費用或共用帳號。
    pub(in crate::service::backup) fn dest() -> Destination {
        let cred = |i| Credential {
            access: format!("key{i}"),
            secret: format!("secret00{i}"),
        };
        Destination {
            endpoint: "https://storage.example.org".into(),
            bucket: "caloud-backups".into(),
            region: "us-east-1".into(),
            write: Some(cred(1)),
            read: Some(cred(2)),
            retire: Some(cred(3)),
            sts: None,
            offsite: true,
        }
    }
    // Info: (20261231 - Luphia) FR-ENV-06 與 botocore S3SigV4Auth 的固定測試向量逐一比對，含指定版本的 URL 編碼。
    #[test]
    fn storage_signing_interoperates() {
        let path = format!("/caloud-backups/caloud/v1/{}/00000001", "a".repeat(32));
        for (method, query, signature) in [
            (Method::PUT, "", "abec95f3b4160385309dc7e68b23dae4f26caeadbf27e8ff77fab6dca57134a8"),
            (
                Method::GET,
                "versionId=a%2B%2F%3D",
                "269a479c4788ec991e44e22beee703262d478b47686c23046cb7905e5f3461a3",
            ),
            (
                Method::DELETE,
                "versionId=a%2B%2F%3D",
                "1fddaf38bc3d7a6e6d6cdb5801a74c43d969b6030fc6f205e03b2e37bee78462",
            ),
        ] {
            let signed = Signing {
                method: &method,
                path: &path,
                query,
                host: "storage.example.org",
                hash: &sha([]),
                date: "20261231T010203Z",
                region: "us-east-1",
            }
            .authorization(dest().write.as_ref().unwrap(), None);
            assert_eq!(signed.split("Signature=").last().unwrap(), signature);
        }
    }

    #[test]
    fn reject_unsafe_targets() {
        let mut target = dest();
        assert!(target.host().is_ok());
        for bad in [
            "https://localhost",
            "https://127.0.0.1",
            "https://x.test:3000",
            "https://x.test/?key",
            "https://key@x.test",
            "https://x.test.",
            "http://x.test",
            "https://x.test/..",
        ] {
            target.endpoint = bad.into();
            assert!(target.host().is_err());
        }
        let mut target = dest();
        target.read.as_mut().unwrap().secret = target.write.as_ref().unwrap().secret.clone();
        assert!(target.host().is_err());
        for ip in [
            "127.0.0.1",
            "10.0.0.1",
            "100.64.0.1",
            "::ffff:127.0.0.1",
            "169.254.169.254",
            "fd00::1",
            "::1",
            "2001:db8::1",
            "64:ff9b::1",
        ] {
            assert!(!public_addr(ip.parse().unwrap()));
        }
        assert!(public_addr("8.8.8.8".parse().unwrap()));
        assert_eq!(encoded("v.A+b/%1="), "v.A%2Bb%2F%251%3D");
    }
}
