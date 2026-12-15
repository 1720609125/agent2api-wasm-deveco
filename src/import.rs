//! 凭据文件导入：解析 DevEco Studio / DevEco Code 本机凭据库与用户导出的 JSON。
//!
//! 官方客户端的凭据是三层加密（见 `tools/decrypt-token.mjs`）：
//! 随机 KEK（明文 `keys/kek-v1.bin`）→ 加密 DEK（`token.dek`）→ DEK 加密
//! `auth.json` 里的 access/refresh 与 `token.enc` 里的 jwtToken，算法 AES-256-GCM。
//! 用户可以两种方式导入：
//! - `tools/decrypt-token.mjs --json` 导出的明文 JSON（jwtToken / accessToken）；
//! - `tools/decrypt-token.mjs --bundle` 导出的密文配置包（kek / token.dek /
//!   token.enc / auth.json 都在一个 JSON 里），插件在本地离线解密，
//!   文件里不出现明文令牌。

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use agent2api_wasm_sdk::{Error, Result, Value};
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use base64::Engine as _;

/// 文本凭据上限：本机导出的 JSON / 单个 jwtToken 都远小于它。
pub const MAX_TEXT: usize = 64 * 1024;

const BUNDLE_FORMAT: &str = "deveco-config-bundle";

/// 一次导入里能拿到的凭据。
#[derive(Debug, Default, PartialEq)]
pub struct Imported {
    /// 长期登录 JWT：有它就能自动续 access。
    pub jwt: Option<String>,
    /// 一次性 access（约 30 分钟）。
    pub access: Option<String>,
    /// 服务端顺带给的刷新令牌，没有也不影响 jwToken/check 续期。
    pub refresh: Option<String>,
}

impl Imported {
    fn is_empty(&self) -> bool {
        self.jwt.is_none() && self.access.is_none()
    }
}

fn bad(message: impl Into<String>) -> Error {
    Error::http(400, message.into()).with_code("deveco_import_invalid")
}

fn clean(value: &str) -> String {
    value.trim().trim_start_matches('\u{feff}').trim().to_string()
}

fn token_like(value: &str) -> Option<String> {
    let text = clean(value);
    let text = text
        .strip_prefix("Bearer ")
        .or_else(|| text.strip_prefix("bearer "))
        .map(clean)
        .unwrap_or(text);
    if text.is_empty() || text.len() > 8192 {
        return None;
    }
    if text.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return None;
    }
    Some(text)
}

fn b64(text: &str) -> Option<Vec<u8>> {
    STANDARD
        .decode(text.trim())
        .or_else(|_| STANDARD_NO_PAD.decode(text.trim()))
        .ok()
}

fn decrypt_field(field: &Value, key: &[u8], what: &str) -> Result<Vec<u8>> {
    let ciphertext = ["ciphertext", "encryptedDek", "data", "value"]
        .iter()
        .find_map(|name| field[*name].as_str())
        .ok_or_else(|| bad(format!("{what} 缺少密文字段")))?;
    let iv = field["iv"]
        .as_str()
        .ok_or_else(|| bad(format!("{what} 缺少 iv")))?;
    let tag = field["authTag"]
        .as_str()
        .or_else(|| field["tag"].as_str())
        .ok_or_else(|| bad(format!("{what} 缺少 authTag")))?;
    let ciphertext = b64(ciphertext).ok_or_else(|| bad(format!("{what} 密文不是合法 Base64")))?;
    let iv = b64(iv).ok_or_else(|| bad(format!("{what}.iv 不是合法 Base64")))?;
    let tag = b64(tag).ok_or_else(|| bad(format!("{what}.authTag 不是合法 Base64")))?;
    if iv.len() != 12 || tag.len() != 16 {
        return Err(bad(format!("{what} 的 iv / authTag 长度不对")));
    }
    let cipher =
        Aes256Gcm::new_from_slice(key).map_err(|_| bad(format!("{what} 的密钥长度不对")))?;
    let mut message = ciphertext;
    message.extend_from_slice(&tag);
    cipher
        .decrypt(Nonce::from_slice(&iv), message.as_ref())
        .map_err(|_| bad(format!("{what} 解密失败：密钥与密文不匹配")))
}

fn utf8(bytes: Vec<u8>, what: &str) -> Result<String> {
    let text = String::from_utf8(bytes).map_err(|_| bad(format!("{what} 不是 UTF-8 文本")))?;
    Ok(clean(&text))
}

/// 把可能是「JSON 字符串 / JSON 对象 / 明文」的字段统一成 JSON 值。
fn maybe_json(value: &Value) -> Value {
    match value {
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.starts_with('{') || trimmed.starts_with('[') {
                serde_json::from_str(trimmed).unwrap_or_else(|_| value.clone())
            } else {
                value.clone()
            }
        }
        other => other.clone(),
    }
}

fn token_from(value: &Value) -> Option<String> {
    value.as_str().and_then(token_like)
}

/// 解析文本凭据：用户导出的 JSON、官方 auth.json 的明文副本、或直接一串令牌。
pub fn from_text(content: &str) -> Result<Imported> {
    let text = clean(content);
    if text.is_empty() {
        return Err(bad("没有读取到凭据内容"));
    }
    if text.len() > MAX_TEXT {
        return Err(bad("凭据内容过长"));
    }
    if text.starts_with('{') || text.starts_with('[') {
        let value: Value =
            serde_json::from_str(&text).map_err(|_| bad("凭据 JSON 格式无效"))?;
        return from_json(&value);
    }
    // 支持 `jwtToken=...` / `accessToken: ...` 这种一行一个字段的文本。
    if text.contains('=') || text.contains(':') {
        let mut imported = Imported::default();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once(['=', ':']) else {
                continue;
            };
            let key = key.trim().to_ascii_lowercase();
            let Some(value) = token_like(value) else {
                continue;
            };
            if key.contains("jwt") || key.contains("login") {
                imported.jwt = Some(value);
            } else if key.contains("refresh") {
                imported.refresh = Some(value);
            } else if key.contains("access") || key.contains("token") {
                imported.access = Some(value);
            }
        }
        if imported.is_empty() {
            return Err(bad("文本里没有 jwtToken / accessToken 字段"));
        }
        return Ok(imported);
    }
    let token = token_like(&text).ok_or_else(|| bad("没有读取到有效的令牌"))?;
    if is_jwt(&token) {
        Ok(Imported { jwt: Some(token), ..Imported::default() })
    } else {
        Ok(Imported { access: Some(token), ..Imported::default() })
    }
}

fn from_json(value: &Value) -> Result<Imported> {
    if value.is_array() || value.get("accounts").is_some() {
        return Err(bad(
            "这是多账号导出文件：请逐个选择单个凭据文件后再添加",
        ));
    }
    if value["format"].as_str() == Some(BUNDLE_FORMAT) {
        return from_bundle(value);
    }
    let root = value.get("credentials").unwrap_or(value);
    let mut imported = Imported::default();
    for key in ["jwtToken", "jwt_token", "jwt", "loginToken"] {
        if let Some(token) = root.get(key).and_then(token_from) {
            imported.jwt = Some(token);
            break;
        }
    }
    for key in ["accessToken", "access_token", "access", "token", "bearer"] {
        if let Some(token) = root.get(key).and_then(token_from) {
            imported.access = Some(token);
            break;
        }
    }
    for key in ["refreshToken", "refresh_token", "refresh"] {
        if let Some(token) = root.get(key).and_then(token_from) {
            imported.refresh = Some(token);
            break;
        }
    }
    if imported.is_empty() {
        let deveco = root.get("deveco").unwrap_or(root);
        let encrypted = ["access", "refresh"]
            .iter()
            .any(|key| deveco.get(*key).and_then(|field| field.get("ciphertext")).is_some());
        if root.get("deveco").is_some() || encrypted {
            return Err(bad(
                "这是官方加密的 auth.json，单独导入解不开；请运行 tools/decrypt-token.mjs --bundle 生成配置包，再选择那个 JSON",
            ));
        }
        if let Some(nested) = root.get("data").filter(|data| data.is_object()) {
            return from_json(nested);
        }
        return Err(bad("凭据 JSON 里没有 jwtToken / accessToken 字段"));
    }
    Ok(imported)
}

/// 密文配置包：`decrypt-token.mjs --bundle` 的产物，结构与本机 config 目录一致。
fn from_bundle(root: &Value) -> Result<Imported> {
    let kek = root["kek"]
        .as_str()
        .and_then(b64)
        .ok_or_else(|| bad("配置包缺少 kek（Base64）"))?;
    if kek.len() != 32 {
        return Err(bad("配置包里的 kek 长度不是 32 字节"));
    }
    let dek_file = root
        .get("dek")
        .filter(|value| value.is_object())
        .ok_or_else(|| bad("配置包缺少 token.dek"))?;
    let dek = decrypt_field(dek_file, &kek, "token.dek")?;
    if dek.len() != 32 {
        return Err(bad("token.dek 解出来的密钥长度不是 32 字节"));
    }
    let mut imported = Imported::default();
    if let Some(token_file) = root.get("token").filter(|value| value.is_object()) {
        let jwt = utf8(decrypt_field(token_file, &dek, "token.enc")?, "token.enc")?;
        imported.jwt = token_like(&jwt);
    }
    if let Some(auth) = root.get("auth").filter(|value| value.is_object()) {
        let deveco = auth.get("deveco").unwrap_or(auth);
        if let Some(access) = deveco.get("access").map(maybe_json) {
            imported.access = match &access {
                Value::Object(_) => {
                    let text = utf8(decrypt_field(&access, &dek, "auth.json access")?, "access")?;
                    token_like(&text)
                }
                other => token_from(other),
            };
        }
        if let Some(refresh) = deveco.get("refresh").map(maybe_json) {
            imported.refresh = match &refresh {
                Value::Object(_) => {
                    let text = utf8(decrypt_field(&refresh, &dek, "auth.json refresh")?, "refresh")?;
                    token_like(&text)
                }
                other => token_from(other),
            };
        }
    }
    if imported.is_empty() {
        return Err(bad("配置包里没有解出 jwtToken 或 access，客户端可能还没登录"));
    }
    Ok(imported)
}

fn is_jwt(text: &str) -> bool {
    let mut parts = text.split('.');
    matches!(
        (parts.next(), parts.next(), parts.next()),
        (Some(head), Some(body), Some(sign))
            if head.starts_with("eyJ") && !body.is_empty() && !sign.is_empty()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes_gcm::aead::Aead;

    fn seal(key: &[u8], plain: &str) -> Value {
        seal_bytes(key, plain.as_bytes())
    }

    fn seal_bytes(key: &[u8], plain: &[u8]) -> Value {
        let cipher = Aes256Gcm::new_from_slice(key).expect("key");
        let iv = [7u8; 12];
        let mut message = cipher
            .encrypt(Nonce::from_slice(&iv), plain)
            .expect("encrypt");
        let tag = message.split_off(message.len() - 16);
        agent2api_wasm_sdk::json!({
            "ciphertext": STANDARD.encode(message),
            "iv": STANDARD.encode(iv),
            "authTag": STANDARD.encode(tag)
        })
    }

    const JWT: &str = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjMifQ.signature";

    #[test]
    fn text_json_bundle_keeps_jwt() {
        let imported = from_text(r#"{"jwtToken":"eyJ.a.b","accessToken":"acc"}"#).expect("json");
        assert_eq!(imported.jwt.as_deref(), Some("eyJ.a.b"));
        assert_eq!(imported.access.as_deref(), Some("acc"));
    }

    #[test]
    fn text_raw_jwt_is_jwt() {
        let imported = from_text(JWT).expect("jwt");
        assert_eq!(imported.jwt.as_deref(), Some(JWT));
        assert!(imported.access.is_none());
    }

    #[test]
    fn official_auth_json_points_to_bundle() {
        let error = from_text(r#"{"deveco":{"access":{"ciphertext":"x","iv":"y","authTag":"z"}}}"#)
            .expect_err("should fail");
        assert!(error.message.contains("--bundle"));
    }

    #[test]
    fn encrypted_bundle_recovers_tokens() {
        let kek = [3u8; 32];
        let dek = [9u8; 32];
        let mut dek_file = seal_bytes(&kek, &dek);
        // token.dek 的密文字段名是 encryptedDek。
        dek_file["encryptedDek"] = dek_file["ciphertext"].clone();
        let token_file = seal(&dek, JWT);
        let auth = agent2api_wasm_sdk::json!({
            "deveco": {
                "access": serde_json::to_string(&seal(&dek, "access-token-123")).expect("json"),
                "refresh": seal(&dek, "refresh-token-456")
            }
        });
        let bundle = agent2api_wasm_sdk::json!({
            "format": BUNDLE_FORMAT,
            "kek": STANDARD.encode(kek),
            "dek": dek_file,
            "token": token_file,
            "auth": auth
        });
        let imported = from_text(&bundle.to_string()).expect("bundle");
        assert_eq!(imported.jwt.as_deref(), Some(JWT));
        assert_eq!(imported.access.as_deref(), Some("access-token-123"));
        assert_eq!(imported.refresh.as_deref(), Some("refresh-token-456"));
    }
}
