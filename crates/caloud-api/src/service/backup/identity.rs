//! Info: (20270102 - Luphia) FR-ENV-06 只發佈啟動時指定的驗章公鑰。私鑰與簽發程序留在主機端。
use super::{store::dns_label, Checked};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use caloud_core::secret::read_private_file;
use ring::{digest, signature};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{env, path::Path};
use zeroize::Zeroizing;

const INVALID: &str = "BACKUP_PUBLIC_JWK_INVALID";
const AUDIENCE: &str = "sts.amazonaws.com";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PublicRsa {
    kty: String,
    n: String,
    e: String,
}

/// Info: (20270102 - Luphia) FR-ENV-06 從固定三欄的 JWK 建立公開資料，不保存原始檔案或權杖。
pub struct BackupIdentity {
    kid: String,
    modulus: Vec<u8>,
    issuer: String,
    subject: String,
    discovery: Value,
    jwks: Value,
}

impl BackupIdentity {
    /// Info: (20270102 - Luphia) FR-ENV-06 未設定時沿用外部身分提供者。只採用部署時的控制面網址。
    pub fn from_env() -> Checked<Option<Self>> {
        let Some(path) = env::var_os("CALOUD_BACKUP_PUBLIC_JWK_FILE") else {
            return Ok(None);
        };
        let raw = read_private_file(Path::new(&path), 2048).map_err(|_| INVALID)?;
        let origin = env::var("CALOUD_PUBLIC_ORIGIN").map_err(|_| INVALID)?;
        Self::parse(&origin, &raw).map(Some)
    }

    pub(super) fn parse(origin: &str, raw: &str) -> Checked<Self> {
        let url = reqwest::Url::parse(origin).map_err(|_| INVALID)?;
        let host = url.domain().ok_or(INVALID)?;
        if origin != format!("https://{host}") || !host.contains('.') || !host.split('.').all(dns_label) {
            return Err(INVALID);
        }
        let key: PublicRsa = serde_json::from_str(raw).map_err(|_| INVALID)?;
        let modulus = B64.decode(&key.n).map_err(|_| INVALID)?;
        if key.kty != "RSA" || key.e != "AQAB" || modulus.len() != 384 || modulus[0] < 128 || modulus[383] & 1 == 0 {
            return Err(INVALID);
        }

        // Info: (20270102 - Luphia) FR-ENV-06 RFC 7638 僅依必要欄位的字典序計算，輸入欄位順序不影響指紋。
        let canonical = format!(r#"{{"e":"AQAB","kty":"RSA","n":"{}"}}"#, key.n);
        let kid = B64.encode(digest::digest(&digest::SHA256, canonical.as_bytes()));
        let issuer = format!("{origin}/backup-identity/{kid}");
        if issuer.len() > 255 {
            return Err(INVALID);
        }
        let subject = format!("caloud:backup:{kid}");
        let discovery = json!({
            "issuer": issuer, "jwks_uri": format!("{issuer}/jwks.json"),
            "response_types_supported": ["id_token"], "subject_types_supported": ["public"],
            "id_token_signing_alg_values_supported": ["RS256"]
        });
        let jwks = json!({"keys":[{"kty":"RSA","alg":"RS256","use":"sig","kid":kid,"n":key.n,"e":"AQAB"}]});
        Ok(Self {
            kid,
            modulus,
            issuer,
            subject,
            discovery,
            jwks,
        })
    }

    pub(crate) fn document(&self, path: &str) -> Option<&Value> {
        let suffix = path.strip_prefix("/backup-identity/")?.strip_prefix(&self.kid)?;
        match suffix {
            "/.well-known/openid-configuration" => Some(&self.discovery),
            "/jwks.json" => Some(&self.jwks),
            _ => None,
        }
    }

    pub(super) fn matches(&self, issuer: &str, subject: &str, audience: &str) -> bool {
        issuer == self.issuer && subject == self.subject && audience == AUDIENCE
    }

    // Info: (20270102 - Luphia) FR-ENV-06 本機供應的權杖禁止額外宣告及可覆寫受眾的 azp，先驗簽再核對時效。
    pub(super) fn verify(&self, token: &str, now: i64) -> Option<()> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Header {
            alg: String,
            typ: String,
            kid: String,
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Claims {
            iss: String,
            sub: String,
            aud: String,
            iat: i64,
            nbf: i64,
            exp: i64,
        }
        let (input, sig) = token.rsplit_once('.')?;
        let (header, claims) = input.split_once('.')?;
        let key = signature::RsaPublicKeyComponents {
            n: self.modulus.as_slice(),
            e: &[1, 0, 1],
        };
        key.verify(&signature::RSA_PKCS1_2048_8192_SHA256, input.as_bytes(), &B64.decode(sig).ok()?)
            .ok()?;
        let h: Header = serde_json::from_slice(&B64.decode(header).ok()?).ok()?;
        let body = Zeroizing::new(B64.decode(claims).ok()?);
        let c: Claims = serde_json::from_slice(&body).ok()?;
        (h.alg == "RS256"
            && h.typ == "JWT"
            && h.kid == self.kid
            && self.matches(&c.iss, &c.sub, &c.aud)
            && c.nbf == c.iat
            && c.iat <= now
            && c.exp > now.checked_add(30)?
            && c.exp <= c.iat.checked_add(600)?)
        .then_some(())
    }
}
