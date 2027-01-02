//! Info: (20270101 - Luphia) FR-ENV-06 每次作業獨立管理 STS 換發。工作負載檔只交給區域 STS。
use super::super::{Access, BackupIdentity};
use super::{sha, Checked, Credential, Destination, CONFIG};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use caloud_core::secret::read_private_file;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{path::PathBuf, sync::Arc};
use time::{format_description::well_known::Rfc3339, OffsetDateTime};
use tokio::sync::Mutex;
use zeroize::{Zeroize, Zeroizing};

pub(crate) const FAILED: &str = "STS_UNAVAILABLE";
const INVALID: &str = "STS_CONFIG";
const REGION: &str = "ap-east-2";
const HOST: &str = "sts.ap-east-2.amazonaws.com";
const S3: &str = "https://s3.ap-east-2.amazonaws.com";
const WINDOW: i64 = 900;
const RESERVE: i64 = 120 + super::REQUEST_SECONDS as i64;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    bucket: String,
    issuer: String,
    subject: String,
    audience: String,
    write: String,
    read: String,
    retire: String,
}

pub struct StsProfile {
    policy: Policy,
    token: PathBuf,
    pin: String,
    local: Option<Arc<BackupIdentity>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Role {
    Write,
    Read,
    Retire,
}

impl Role {
    fn purpose(self) -> &'static str {
        match self {
            Self::Write => "write",
            Self::Read => "read",
            Self::Retire => "retire",
        }
    }
}

fn visible(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && s.bytes().all(|c| c.is_ascii_graphic())
}

fn role_parts(arn: &str) -> Checked<(&str, &str)> {
    let (account, name) = arn
        .strip_prefix("arn:aws:iam::")
        .and_then(|s| s.split_once(":role/"))
        .ok_or(INVALID)?;
    if account.len() != 12
        || !account.bytes().all(|c| c.is_ascii_digit())
        || !visible(name, 64)
        || !name.bytes().all(|c| c.is_ascii_alphanumeric() || b"+=,.@_-".contains(&c))
    {
        return Err(INVALID);
    }
    Ok((account, name))
}

impl StsProfile {
    /// Info: (20270102 - Luphia) FR-ENV-06 可以先只發布驗章資料。啟用儲存時不可回退到固定憑證。
    pub fn from_env(access: &Access, local: Option<Arc<BackupIdentity>>) -> Checked<Option<Self>> {
        use std::env::var_os;
        let (profile, token) = match (var_os("CALOUD_BACKUP_STS_FILE"), var_os("CALOUD_BACKUP_TOKEN_FILE")) {
            (None, None) if local.is_none() || !access.needs_storage() => return Ok(None),
            (Some(p), Some(t)) if p != t => (PathBuf::from(p), PathBuf::from(t)),
            _ => return Err(INVALID),
        };
        let config = read_private_file(&profile, 8192).map_err(|_| INVALID)?;
        let mut approved = Self::parse(&config, token)?;
        let p = &approved.policy;
        if let Some(key) = &local {
            if !key.matches(&p.issuer, &p.subject, &p.audience) {
                return Err(INVALID);
            }
        } else if std::env::var("CALOUD_PUBLIC_ORIGIN")
            .is_ok_and(|origin| p.issuer.starts_with(&format!("{}/backup-identity/", origin.trim_end_matches('/'))))
        {
            return Err(INVALID);
        }
        approved.local = local;
        if access.needs_storage() {
            access.destination(&sha(format!("{S3}\n{REGION}\n{}", approved.policy.bucket)))?;
        }
        // Info: (20270101 - Luphia) FR-ENV-06 只驗證來源檔與宣告。啟動及純量測都不呼叫 STS。
        approved.identity(caloud_core::now())?;
        Ok(Some(approved))
    }

    pub(in crate::service::backup) fn parse(input: &str, token: PathBuf) -> Checked<Self> {
        let policy: Policy = serde_json::from_str(input).map_err(|_| INVALID)?;
        let p = &policy;
        let url = reqwest::Url::parse(&p.issuer).map_err(|_| INVALID)?;
        let roles = [&p.write, &p.read, &p.retire];
        let account = role_parts(&p.write)?.0;
        for (index, arn) in roles.iter().enumerate() {
            if role_parts(arn)?.0 != account || roles[..index].iter().any(|prior| prior.eq_ignore_ascii_case(arn)) {
                return Err(INVALID);
            }
        }
        if !token.is_absolute()
            || !(3..=63).contains(&p.bucket.len())
            || !p.bucket.split('.').all(super::dns_label)
            || p.bucket.parse::<std::net::IpAddr>().is_ok()
            || !visible(&p.issuer, 255)
            || url.scheme() != "https"
            || url.domain().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.port().is_some()
            || !visible(&p.subject, 255)
            || !visible(&p.audience, 255)
        {
            return Err(INVALID);
        }
        let pin = sha(serde_json::to_vec(&policy).map_err(|_| INVALID)?);
        Ok(Self {
            policy,
            token,
            pin,
            local: None,
        })
    }

    pub(in crate::service::backup) fn describe(&self, v: &mut Value) {
        v["endpoint"] = json!(S3);
        v["region"] = json!(REGION);
        v["bucket"] = json!(self.policy.bucket);
        v["sts"] = json!(self.pin);
    }

    pub(super) fn matches(&self, target: &Destination) -> bool {
        target.sts.as_ref() == Some(&self.pin) && target.region == REGION && target.endpoint == S3 && target.bucket == self.policy.bucket
    }

    fn arn(&self, role: Role) -> &str {
        match role {
            Role::Write => &self.policy.write,
            Role::Read => &self.policy.read,
            Role::Retire => &self.policy.retire,
        }
    }

    fn identity(&self, now: i64) -> Checked<Zeroizing<String>> {
        // Info: (20270101 - Luphia) FR-ENV-06 避免錯送其他用途的檔案。簽章、授權及信任政策由 STS 核對。
        #[derive(Deserialize)]
        struct Claims {
            iss: String,
            sub: String,
            aud: Value,
            exp: i64,
            nbf: Option<i64>,
        }
        let token = read_private_file(&self.token, 20001).map_err(|_| FAILED)?;
        if let Some(key) = &self.local {
            key.verify(&token, now).ok_or(FAILED)?;
            return Ok(token);
        }
        let mut parts = token.split('.');
        let (Some(header), Some(payload), Some(sig), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
            return Err(FAILED);
        };
        if token.len() > 20000
            || [header, payload, sig]
                .iter()
                .any(|p| p.is_empty() || !p.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')))
        {
            return Err(FAILED);
        }
        let decoded = Zeroizing::new(URL_SAFE_NO_PAD.decode(payload).map_err(|_| FAILED)?);
        let c: Claims = serde_json::from_slice(&decoded).map_err(|_| FAILED)?;
        let p = &self.policy;
        if c.iss != p.issuer
            || c.sub != p.subject
            || (c.aud != p.audience && c.aud != json!([p.audience]))
            || c.exp <= now + 30
            || c.nbf.is_some_and(|n| n > now)
        {
            return Err(FAILED);
        }
        Ok(token)
    }
}

// Info: (20270101 - Luphia) FR-ENV-06 IAM 與工作階段政策交集。清理只能對單一鍵和精確版本。
fn scope(role: Role, bucket: &str, id: &str, part: u32, version: Option<&str>) -> Checked<String> {
    let prefix = format!("arn:aws:s3:::{bucket}/caloud/v1/{id}/");
    let statement = match (role, version) {
        (Role::Write, None) => json!({"Effect":"Allow","Action":"s3:PutObject","Resource":format!("{prefix}*"),
            "Condition":{"StringEquals":{"s3:if-none-match":"*"}}}),
        (Role::Read, Some(_)) => json!({"Effect":"Allow","Action":"s3:GetObjectVersion","Resource":format!("{prefix}*")}),
        (Role::Retire, Some(v)) if v.bytes().all(|c| c.is_ascii_alphanumeric() || b"+=/_-.".contains(&c)) => {
            json!({"Effect":"Allow","Action":"s3:DeleteObjectVersion","Resource":format!("{prefix}{part:08}"),
                "Condition":{"StringEquals":{"s3:VersionId":v}}})
        }
        _ => return Err(CONFIG),
    };
    Ok(json!({"Version":"2012-10-17","Statement":[statement]}).to_string())
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Wire {
    access_key_id: String,
    secret_access_key: String,
    session_token: String,
    expiration: String,
}
impl Drop for Wire {
    fn drop(&mut self) {
        self.access_key_id.zeroize();
        self.secret_access_key.zeroize();
        self.session_token.zeroize();
    }
}

struct Session {
    scope: String,
    credential: Credential,
    token: Zeroizing<String>,
    expires: i64,
    issued: i64,
    created: std::time::Instant,
}

impl Session {
    fn usable(&self, policy: &str, now: i64) -> bool {
        self.scope == policy
            && now >= self.issued
            && self.expires - now > RESERVE
            && self.created.elapsed().as_secs() < (self.expires - self.issued - RESERVE).max(0) as u64
    }
}

// Info: (20270101 - Luphia) FR-ENV-06 禁止 DTD、重複回應、深層巢狀與被替換的角色。
fn decode(raw: &[u8], profile: &StsProfile, role: Role, name: &str, scope: String, now: i64) -> Checked<Session> {
    use quick_xml::{events::Event, Reader};
    #[derive(Deserialize)]
    struct Response {
        #[serde(rename = "AssumeRoleWithWebIdentityResult")]
        result: ResultBody,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct ResultBody {
        credentials: Wire,
        assumed_role_user: User,
        audience: String,
        provider: String,
        subject_from_web_identity_token: String,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct User {
        arn: String,
    }

    let mut xml = Reader::from_reader(raw);
    let mut depth = 0;
    let mut root = false;
    loop {
        match xml.read_event().map_err(|_| FAILED)? {
            Event::Start(e) if depth < 6 => {
                if depth == 0 {
                    if root || e.name().as_ref() != b"AssumeRoleWithWebIdentityResponse" {
                        return Err(FAILED);
                    }
                    root = true;
                }
                depth += 1;
            }
            Event::End(_) if depth > 0 => depth -= 1,
            Event::Text(t) if depth > 0 || t.iter().all(u8::is_ascii_whitespace) => {}
            Event::GeneralRef(_) | Event::Empty(_) if depth > 0 => {}
            Event::Decl(_) if !root => {}
            Event::Eof if root && depth == 0 => break,
            _ => return Err(FAILED),
        }
    }
    let resp: Response = quick_xml::de::from_reader(raw).map_err(|_| FAILED)?;
    let r = resp.result;
    let (account, role_name) = role_parts(profile.arn(role))?;
    let p = &profile.policy;
    let mut w = r.credentials;
    let expires = OffsetDateTime::parse(&w.expiration, &Rfc3339).map_err(|_| FAILED)?.unix_timestamp();
    // Info: (20270102 - Luphia) FR-ENV-06 AWS IAM 聯合身分可回傳提供者 ARN，帳戶與完整路徑都必須相同。
    let provider_matches = r.provider == p.issuer
        || p.issuer
            .strip_prefix("https://")
            .is_some_and(|issuer| r.provider == format!("arn:aws:iam::{account}:oidc-provider/{issuer}"));
    if r.assumed_role_user.arn != format!("arn:aws:sts::{account}:assumed-role/{role_name}/{name}")
        || r.audience != p.audience
        || !provider_matches
        || r.subject_from_web_identity_token != p.subject
        || !visible(&w.access_key_id, 128)
        || !w.access_key_id.starts_with("ASIA")
        || !w.access_key_id.bytes().all(|c| c.is_ascii_alphanumeric())
        || !visible(&w.secret_access_key, 256)
        || !visible(&w.session_token, 32768)
        || expires <= now + RESERVE
        || expires > now + WINDOW + 30
    {
        return Err(FAILED);
    }
    Ok(Session {
        scope,
        expires,
        created: std::time::Instant::now(),
        issued: now,
        credential: Credential {
            access: std::mem::take(&mut w.access_key_id),
            secret: std::mem::take(&mut w.secret_access_key),
        },
        token: Zeroizing::new(std::mem::take(&mut w.session_token)),
    })
}

pub(super) struct Sessions {
    profile: Arc<StsProfile>,
    client: Client,
    origin: String,
    cache: [Mutex<Option<Session>>; 3],
}

impl Sessions {
    pub(super) async fn new(profile: Arc<StsProfile>) -> Checked<Self> {
        #[cfg(test)]
        if let Ok(port) = LOCAL_STS.try_with(|p| *p) {
            return Ok(Self {
                client: super::local_client()?,
                profile,
                origin: format!("http://127.0.0.1:{port}/"),
                cache: Default::default(),
            });
        }
        let client = super::secure_client(HOST, 20).await.map_err(|_| FAILED)?;
        Ok(Self {
            client,
            profile,
            origin: format!("https://{HOST}/"),
            cache: Default::default(),
        })
    }

    async fn assume(&self, role: Role, id: &str, policy: String) -> Checked<Session> {
        let token = self.profile.identity(now())?;
        let name = format!("caloud-{}-{id}", role.purpose());
        let mut response = self
            .client
            .post(&self.origin)
            .form(&[
                ("Action", "AssumeRoleWithWebIdentity"),
                ("Version", "2011-06-15"),
                ("RoleArn", self.profile.arn(role)),
                ("RoleSessionName", name.as_str()),
                ("WebIdentityToken", token.as_str()),
                ("DurationSeconds", "900"),
                ("Policy", &policy),
            ])
            .send()
            .await
            .map_err(|_| FAILED)?;
        drop(token);
        const MAX: usize = 65536;
        if response.status() != reqwest::StatusCode::OK || response.content_length().is_some_and(|n| n > MAX as u64) {
            return Err(FAILED);
        }
        let mut data = Zeroizing::new(Vec::with_capacity(MAX));
        while let Some(chunk) = response.chunk().await.map_err(|_| FAILED)? {
            if data.len() + chunk.len() > MAX {
                return Err(FAILED);
            }
            data.extend_from_slice(&chunk);
        }
        decode(&data, &self.profile, role, &name, policy, now())
    }

    pub(super) async fn sign(
        &self,
        role: Role,
        id: &str,
        part: u32,
        version: Option<&str>,
        sign: &super::Signing<'_>,
    ) -> Checked<(String, reqwest::header::HeaderValue)> {
        let policy = scope(role, &self.profile.policy.bucket, id, part, version)?;
        let mut slot = self.cache[role as usize].lock().await;
        if !slot.as_ref().is_some_and(|s| s.usable(&policy, now())) {
            slot.take();
            *slot = Some(self.assume(role, id, policy.clone()).await?);
        }
        let session = slot.as_ref().filter(|s| s.usable(&policy, now())).ok_or(FAILED)?;
        let mut header = reqwest::header::HeaderValue::from_str(&session.token).map_err(|_| FAILED)?;
        header.set_sensitive(true);
        Ok((sign.authorization(&session.credential, Some(&session.token)), header))
    }
}

fn now() -> i64 {
    #[cfg(test)]
    if let Ok(value) = TEST_NOW.try_with(|v| v.load(std::sync::atomic::Ordering::SeqCst)) {
        return value;
    }
    caloud_core::now()
}

#[cfg(test)]
tokio::task_local! {
    pub(in crate::service::backup) static LOCAL_STS:u16;
    pub(in crate::service::backup) static TEST_NOW:Arc<std::sync::atomic::AtomicI64>;
}

// Info: (20270101 - Luphia) FR-ENV-06 回應必須對應唯一角色和預期工作負載。
#[cfg(test)]
mod tests {
    use super::super::{tests::dest, Signing};
    use super::*;
    use reqwest::Method;

    fn fixture() -> Value {
        json!({"issuer":"https://id.example.org","subject":"backup","audience":"storage","bucket":"caloud-backups",
            "write":"arn:aws:iam::123456789012:role/Put","read":"arn:aws:iam::123456789012:role/Get","retire":"arn:aws:iam::123456789012:role/Delete"})
    }
    #[test]
    fn rejects_role_confusion_and_unknown_inputs() {
        let parse = |v: Value| StsProfile::parse(&v.to_string(), "/private/test".into());
        assert!(parse(fixture()).is_ok());
        for (key, value) in [
            ("region", "us-east-1"),
            ("endpoint", "https://other.example.com"),
            ("issuer", "http://id.example.com"),
            ("issuer", "https://name:pw@example.org"),
            ("subject", ""),
            ("bucket", "../other"),
            ("read", "arn:aws:iam::123456789012:role/pUT"),
            ("retire", "arn:aws:iam::000000000001:role/Delete"),
            ("write", "arn:aws:iam::123456789012:role/*"),
            ("write", "arn:aws:iam::123456789012:user/n"),
        ] {
            let mut v = fixture();
            v[key] = json!(value);
            assert!(parse(v).is_err());
        }
        assert!(dest().authorize(Some(&parse(fixture()).unwrap())).is_err());
        for bad in ["v*", "v$", "v{}", "v?", "v "] {
            assert!(scope(Role::Retire, "b", "i", 1, Some(bad)).is_err());
        }
    }

    #[test]
    fn validate_sts_xml_and_expiry() {
        let p = StsProfile::parse(&fixture().to_string(), "/private/test".into()).unwrap();
        let raw = r#"<AssumeRoleWithWebIdentityResponse xmlns="https://sts.amazonaws.com/doc/2011-06-15/"><AssumeRoleWithWebIdentityResult>
        <Provider>https://id.example.org</Provider><SubjectFromWebIdentityToken>backup</SubjectFromWebIdentityToken><Audience>storage</Audience>
        <AssumedRoleUser><Arn>arn:aws:sts::123456789012:assumed-role/Get/lab</Arn></AssumedRoleUser>
        <Credentials><AccessKeyId>ASIATESTONLY11111111</AccessKeyId><SecretAccessKey>test-only-secret</SecretAccessKey><SessionToken>s+t/1==</SessionToken><Expiration>2027-01-01T00:15:00Z</Expiration></Credentials>
        </AssumeRoleWithWebIdentityResult><ResponseMetadata><RequestId>request</RequestId></ResponseMetadata></AssumeRoleWithWebIdentityResponse>"#;
        let at = 1798761600;
        let check = |xml: &str, now| decode(xml.as_bytes(), &p, Role::Read, "lab", "scope".into(), now);
        let s = check(raw, at).unwrap();
        let arn = "arn:aws:iam::123456789012:oidc-provider/id.example.org";
        let response = raw.replace("https://id.example.org", arn);
        assert!(check(&response, at).is_ok());
        for other in [
            arn.replace("123456789012", "234567890123"),
            format!("{arn}/other"),
            format!("{arn}.example"),
        ] {
            assert!(check(&response.replace(arn, &other), at).is_err());
        }
        let mut nested = fixture();
        nested["issuer"] = json!("https://id.example.org/backup-identity/key-id");
        let nested = StsProfile::parse(&nested.to_string(), "/private/test".into()).unwrap();
        let nested_check = |xml: &str| decode(xml.as_bytes(), &nested, Role::Read, "lab", "scope".into(), at);
        assert!(nested_check(&response).is_err());
        assert!(nested_check(&response.replace(arn, &format!("{arn}/backup-identity/key-id"))).is_ok());
        assert!(nested_check(&response.replace(arn, &format!("{arn}/backup-identity/key-ID"))).is_err());
        assert!(s.usable("scope", at + 689));
        assert!(!s.usable("scope", at + 690));
        assert!(!s.usable("other", at));
        assert!(!s.usable("scope", at - 1));
        assert!(check(raw, at + 690).is_err() && check(raw, at - 31).is_err());
        for bad in [
            format!("<!DOCTYPE a>{raw}"),
            format!("{raw}{raw}"),
            raw.replace("backup", "other"),
            raw.replace("storage", "wrong"),
            raw.replace("/Get/", "/Put/"),
            raw.replace("123456789012", "234567890123"),
            raw.replace("id.example", "other.example"),
            raw.replace("lab", "bad"),
            raw.replace("s+t/1==", ""),
            raw.replace("</Audience>", "</Audience><Audience>storage</Audience>"),
            raw.replace("ASIATEST", "AKIATEST"),
        ] {
            assert!(check(&bad, at).is_err());
        }
    }

    // Info: (20270101 - Luphia) FR-ENV-06 由本機 botocore S3SigV4Auth 對固定測試值計算。
    #[test]
    fn temporary_signatures_match_botocore() {
        let path = format!("/caloud-backups/caloud/v1/{}/00000001", "a".repeat(32));
        for (method, sig) in [
            (Method::PUT, "ee2e33e51a8c41bc1cdba2ddbb8416a3fdc4cbe5dfbb25f7b7ce134b906abc9e"),
            (Method::GET, "449c72c6cd2451afd340d6c8bf32b7c09f6e7f44f48d5580b8d1460946cdc277"),
            (Method::DELETE, "ce7d98573eb6485f69d4183fa2c65de7215e627f00e827e7ac766ee214f24440"),
        ] {
            let signed = Signing {
                method: &method,
                path: &path,
                query: if method == Method::PUT { "" } else { "versionId=a%2B%2F%3D" },
                host: "s3.ap-east-2.amazonaws.com",
                hash: &sha([]),
                date: "20261231T010203Z",
                region: REGION,
            }
            .authorization(dest().write.as_ref().unwrap(), Some("Test+session/t="));
            assert!(signed.ends_with(sig));
        }
    }
}
