//! DevEco Code 内置模型通道（华为 codeGenie MaaS）适配。
//!
//! 静态提取自 @deveco/deveco-code 0.2.6：
//! - 对话：`POST https://cn.devecostudio.huawei.com/sse/codeGenie/maas/v2/chat/completions`
//!   （模型只放在请求体 `model` 字段，路径里不带模型段）
//! - 凭据：`GET /authrouter/auth/api/jwToken/check`，头 `refresh: false|true` + `jwtToken`
//!   （官方客户端用的是 GET；POST 会被网关回 401/124002）
//!   返回 `{status, userInfo:{accessToken, refreshToken, nationalCode, realName}}`
//!
//! 账号有三种导入方式：
//! 1. 华为账号网页登录：浏览器走 `console/DevEcoIDE/apply`，tempToken 回跳本机，
//!    宿主捕获或用户粘贴 `http://127.0.0.1:<port>/callback?tempToken=...`，
//!    插件换 JWT → access（不用装本机程序）。
//! 2. 粘贴 JWT：可一直自动续期。
//! 3. 粘贴 access：一次性。
//!
//! 网页登录选 `appid=1004`（DevEco Studio 的 IDE 入口）：它的回跳是 GET query，
//! tempToken 会留在地址栏。`appid=1008`（DevEco Code）那一支是表单 POST，
//! 地址栏什么都没有、WASM 也收不到，所以不用它。

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use agent2api_wasm_sdk::{self as sdk, http, json, state::Scope, sse::SseDecoder, Error, Result, Value};
use sha2::{Digest, Sha256};

sdk::export_provider!(handle);

mod import;

const PROVIDER: &str = "deveco";
const LABEL: &str = "DevEco Code";
const MAAS: &str = "https://cn.devecostudio.huawei.com/sse/codeGenie/maas/v2";
const JWT_CHECK: &str = "https://cn.devecostudio.huawei.com/authrouter/auth/api/jwToken/check";
const TEMP_CHECK: &str = "https://cn.devecostudio.huawei.com/authrouter/auth/api/temptoken/check";
const USAGE_QUOTA: &str = "https://cn.devecostudio.huawei.com/sse/codeGenie/queryUsageQuota";
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const ORIGIN: &str = "https://cn.devecostudio.huawei.com";
/// 网页登录用 DevEco Studio 的 IDE appid：它的回跳是 GET，tempToken 在地址栏里。
const WEB_APPID: &str = "1004";
const LOGIN_KEY: &str = "deveco.web";
const MODELS_KEY: &str = "deveco.models";
/// 模型目录缓存一天；添加账号后的第一次 `models.list` 会自动拉远程目录。
const MODELS_TTL_MS: i64 = 24 * 60 * 60 * 1000;
const LOGIN_TTL_MS: i64 = 10 * 60 * 1000;
const DEFAULT_MODEL: &str = "GLM-5.3-DevEco";
const UPSTREAM_MODELS: [(&str, &str); 3] = [
    ("GLM-5.3-DevEco", "GLM-5.3"),
    ("DeepSeek-V4.1-Flash-DevEco", "DeepSeek-V4.1-Flash-1017"),
    ("Qwen3.5-397B-DevEco", "Qwen3_5_397B_A17B_w8a8_single"),
];
/// 官方 DevEco Code TUI 0.2.6（build agent）的静态系统提示词：
/// `You are DevEco Code...`（14454 字）+ `\n` + `# ArkTS / ArkUI codegen rules`（13405 字），
/// 共 27860 字。2026-12-26 用本地模拟 provider 让官方 TUI 打出完整请求体核对：
/// `messages[0].content` 的前 27860 字与本常量逐字一致，
/// SHA-256 = baee23faaaf2d235f48b273c209add644a040f5d1d25b64557309a62a3a0d092。
const OFFICIAL_SYSTEM_PROMPT: &str = concat!(
    include_str!("deveco_system.txt"),
    "\n",
    include_str!("deveco_arkts_rules.txt")
);
const CHAT_UA: &str = "deveco/0.2.6";
/// 官方 0.2.6 对话请求的 UA：ai-sdk 在 `deveco/0.2.6` 后追加 provider-utils / bun 版本（2026-12-17 实测抓包）。
const CHAT_COMPLETIONS_UA: &str = "deveco/0.2.6 ai-sdk/provider-utils/4.0.23 runtime/bun/1.4.2";
/// 官方会话 / 消息 ID 用的 base62 字母表（0-9A-Za-z）。
const BASE62: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const EXIT_QUEUE: &str = "https://cn.devecostudio.huawei.com/sse/codeGenie/exitSessionQueue";
const MAX_ERROR_BYTES: usize = 256 * 1024;
const MAX_MODEL_LEN: usize = 96;
/// access 的寿命没有随响应下发；按客户端习惯保守估 30 分钟，提前 5 分钟换。
const ACCESS_TTL_MS: i64 = 30 * 60 * 1000;
const ACCESS_LEAD_MS: i64 = 5 * 60 * 1000;

fn model_row_caps(id: &str, name: &str, tools: bool, reasoning: bool, images: bool) -> Value {
    json!({
        "id": id,
        "name": name,
        "supportsToolCall": tools,
        "supportsReasoning": reasoning,
        "supportsImages": images
    })
}

fn default_models() -> Vec<Value> {
    vec![
        model_row_caps("GLM-5.3-DevEco", "GLM-5.3-DevEco", true, true, false),
        model_row_caps(
            "DeepSeek-V4.1-Flash-DevEco",
            "DeepSeek-V4.1-Flash-DevEco",
            true,
            true,
            true,
        ),
        model_row_caps(
            "Qwen3.5-397B-DevEco",
            "Qwen3.5-397B-DevEco",
            false,
            true,
            true,
        ),
    ]
}

/// 登录后按服务端 modelConfig 动态刷新模型表；失败时退回内置三条。
fn fetch_models(access: &str) -> Result<(Vec<Value>, i64)> {
    let url = "https://cn.devecostudio.huawei.com/codeGenie/modelConfig?localVersion=0&pluginVersion=CLI.0.2.6";
    let headers = json!({
        "accept": "*/*",
        "content-type": "application/json",
        "user-agent": CHAT_UA,
        "authorization": format!("Bearer {access}")
    });
    let response = http::open("GET", url, headers, None).map_err(transport)?;
    if !(200..300).contains(&response.status) {
        return Err(Error::http(response.status, "模型目录读取失败").with_code("deveco_model_list"));
    }
    let bytes = response.bytes(MAX_ERROR_BYTES).map_err(transport)?;
    let body: Value = serde_json::from_slice(&bytes)
        .map_err(|_| Error::http(502, "模型目录没有返回 JSON").with_code("deveco_model_list"))?;
    let mut models = Vec::new();
    if let Some(groups) = body["body"]["inner_models"].as_array() {
        for group in groups {
            let Some(configs) = group["model_configs"].as_array() else {
                continue;
            };
            for config in configs {
                let Some(id) = config["model_id"].as_str().filter(|id| !id.is_empty()) else {
                    continue;
                };
                let tools = config["tool_call_mode"].as_str() == Some("tool_calls");
                let reasoning = config["thinking_mode"].as_str() == Some("on");
                let images = config["input_modalities"]
                    .as_array()
                    .is_some_and(|items| items.iter().any(|item| item.as_str() == Some("image")));
                models.push(model_row_caps(id, id, tools, reasoning, images));
            }
        }
    }
    if models.is_empty() {
        return Err(Error::http(502, "服务端 modelConfig 没有返回任何模型").with_code("deveco_model_empty"));
    }
    Ok((models, sdk::now()))
}

/// 读当前账号的模型缓存（账号作用域）。没有账号或缓存过期时返回 None。
fn cached_models() -> Option<(Vec<Value>, i64)> {
    let snapshot = sdk::state::get(Scope::Account, MODELS_KEY, 1).ok()?;
    if !snapshot.compatible {
        return None;
    }
    let refreshed_at = snapshot.value["refreshed_at"].as_i64().unwrap_or(0);
    if refreshed_at <= 0 || sdk::now().saturating_sub(refreshed_at) > MODELS_TTL_MS {
        return None;
    }
    let models = snapshot.value["models"]
        .as_array()?
        .iter()
        .filter(|model| model["id"].as_str().is_some_and(|id| !id.is_empty()))
        .cloned()
        .collect::<Vec<_>>();
    (!models.is_empty()).then_some((models, refreshed_at))
}

fn remember_models(models: &[Value], refreshed_at: i64) {
    if models.is_empty() {
        return;
    }
    let Ok(snapshot) = sdk::state::get(Scope::Account, MODELS_KEY, 1) else {
        return;
    };
    let _ = sdk::state::compare_exchange(
        Scope::Account,
        MODELS_KEY,
        1,
        snapshot.revision,
        json!({ "models": models, "refreshed_at": refreshed_at }),
        7 * 24 * 60 * 60 * 1000,
    );
}

fn model_payload(models: Vec<Value>, refreshed_at: i64, remote: bool) -> Value {
    let count = models.len();
    json!({
        "models": models,
        "refreshed": remote,
        "count": count,
        "meta": { "remote": remote, "refreshed_at": refreshed_at }
    })
}

/// 添加账号后宿主第一次取模型清单时自动拉远程目录；失败不阻断账号添加。
fn load_models() -> Value {
    if let Some((models, refreshed_at)) = cached_models() {
        return model_payload(models, refreshed_at, true);
    }
    match ensure(false).and_then(|access| fetch_models(&access)) {
        Ok((models, refreshed_at)) => {
            remember_models(&models, refreshed_at);
            model_payload(models, refreshed_at, true)
        }
        Err(error) => {
            let models = default_models();
            json!({
                "models": models,
                "refreshed": false,
                "count": models.len(),
                "message": format!("自动获取模型失败，已保留内置清单：{}", error.message),
                "meta": { "remote": false, "refreshed_at": 0 }
            })
        }
    }
}

fn metadata() -> Value {
    use sdk::error_rules::{attach, class};
    let meta = json!({
        "id": PROVIDER,
        "label": LABEL,
        "order": 120,
        "capabilities": {
            "chat": true, "stateful": false, "refresh": true, "model_refresh": true,
            "usage": true, "checkin": false, "claims": false, "web_login": true,
            "sse_model_rewrite": false, "sse_strip_newline_chunks": false,
            "anonymous_default_session": false, "system_proxy_when_unset": false,
            "refresh_uses_account": true, "supports_default_model": true,
            "env_credentials": false
        },
        "login_methods": [
            { "kind": "browser", "button": "华为账号网页登录",
              "hint": "打开华为登录页；回跳地址收不到就把整条地址粘回来" },
            {
                "kind": "token",
                "label": "粘贴 JwtToken",
                "placeholder": "三段式 JWT，例如 eyJhbGciOi...",
                "extra_fields": []
            },
            {
                "kind": "token",
                "label": "粘贴 AccessToken",
                "placeholder": "Bearer 后面那串，例如 eyJhbGciOi...",
                "extra_fields": []
            }
        ],
        "account_features": {
            "identifier": ["uid"],
            "long_lived": false,
            "usage": true
        },
        "default_models": default_models()
    });
    attach(
        meta,
        vec![
            class("rate_limit", &[429], &["deveco_quota_limited"]),
            class("auth", &[401, 403], &["deveco_token_rejected"]),
            class("unsupported", &[451], &["deveco_region_blocked"]),
            class("transient", &[500, 502, 503, 504], &[]),
        ],
        vec![],
    )
}

/// 只允许字母、数字、点、下划线和横线：它要进 URL 路径。
fn model_segment(raw: &str) -> Result<String> {
    let model = raw.trim();
    if model.is_empty() {
        return Ok("GLM-5.3".to_string());
    }
    if let Some((_, upstream)) = UPSTREAM_MODELS.iter().find(|(exposed, _)| *exposed == model) {
        return Ok((*upstream).to_string());
    }
    if model.len() > MAX_MODEL_LEN
        || !model
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
    {
        return Err(Error::http(400, "模型名只能是字母、数字、点、下划线或横线"));
    }
    Ok(model.to_string())
}

fn access_token(secret: &Value) -> Result<String> {
    let token = secret["access"]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| Error::http(401, "DevEco Code 账号缺少 access token，请重新导入"))?;
    if token.len() > 8192 {
        return Err(Error::http(401, "access token 过长，请确认复制的是令牌本身"));
    }
    Ok(token.to_string())
}

fn stored_jwt(secret: &Value) -> Option<String> {
    secret["jwt"]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn tail(token: &str) -> String {
    token.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect()
}

fn identity_of(value: &str) -> String {
    format!("deveco-{}", &format!("{:x}", Sha256::digest(value.as_bytes()))[..16])
}

/// 拿 JWT 换一对新令牌。refresh=true 时由服务端顺带续期 JWT 自身。
fn exchange(jwt: &str, refresh: bool) -> Result<Value> {
    exchange_with(jwt, refresh, json!({}))
}

fn exchange_with(jwt: &str, refresh: bool, extra: Value) -> Result<Value> {
    let mut headers = json!({
        "accept": "application/json",
        "accept-language": "zh-CN",
        "lang": "zh-CN",
        "user-agent": UA,
        "refresh": if refresh { "true" } else { "false" },
        "jwtToken": jwt
    });
    if let Some(extra) = extra.as_object() {
        for (key, value) in extra {
            headers[key] = value.clone();
        }
    }
    let response = http::open("GET", JWT_CHECK, headers, None).map_err(transport)?;
    let status = response.status;
    let bytes = response.bytes(MAX_ERROR_BYTES).map_err(transport)?;
    if !(200..300).contains(&status) {
        let text = String::from_utf8_lossy(&bytes);
        let snippet: String = text.trim().chars().take(160).collect();
        let detail = if snippet.is_empty() {
            String::new()
        } else {
            format!("：{snippet}")
        };
        return Err(Error::http(status, format!("DevEco 登录校验返回 HTTP {status}{detail}"))
            .with_code("deveco_jwt_rejected"));
    }
    let body: Value = serde_json::from_slice(&bytes)
        .map_err(|_| Error::http(502, "DevEco 登录校验没有返回 JSON").with_code("deveco_jwt_rejected"))?;
    if body["status"].as_bool() != Some(true) {
        return Err(Error::http(
            401,
            body["message"].as_str().unwrap_or("DevEco 拒绝了这个 JWT，请重新登录后再粘贴"),
        )
        .with_code("deveco_jwt_rejected"));
    }
    let info = &body["userInfo"];
    let access = info["accessToken"]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| Error::http(502, "登录校验没给 accessToken").with_code("deveco_jwt_rejected"))?;
    let country = info["nationalCode"].as_str().unwrap_or("").trim().to_uppercase();
    if !country.is_empty() && country != "CN" {
        return Err(Error::http(451, "DevEco Code 只对中国区华为账号开放").with_code("deveco_region_blocked"));
    }
    Ok(json!({
        "access": access,
        "jwt": jwt,
        "refreshToken": info["refreshToken"].as_str().unwrap_or(""),
        "realName": info["realName"].as_bool().unwrap_or(false),
        "country": country,
        "rotatedAt": sdk::now()
    }))
}

fn transport(error: Error) -> Error {
    match error.code.as_deref() {
        Some("timeout") => Error::http(504, "DevEco Code 请求超时").with_code("timeout"),
        Some("aborted") => Error::http(499, "DevEco Code 请求已取消").with_code("aborted"),
        Some("forbidden") => Error::http(403, "请求缺少主程序授权").with_code("forbidden"),
        _ => Error::http(502, "DevEco Code 网络请求失败，请检查代理或稍后重试")
            .with_code("deveco_transport"),
    }
}

fn normalize(params: &Value) -> Result<Value> {
    let source = &params["source"];
    let imported = match source["kind"].as_str() {
        Some("manual") => {
            let payload = &source["payload"];
            let raw = [
                "credentialJson",
                "jwtToken",
                "jwt",
                "accessToken",
                "access",
                "token",
                "credential",
            ]
            .iter()
            .find_map(|key| payload[*key].as_str().filter(|value| !value.trim().is_empty()))
            .ok_or_else(|| {
                Error::http(400, "请粘贴 DevEco 的 jwtToken、access token 或凭据文件内容")
            })?;
            import::from_text(raw)
        }
        Some("file_text") => import::from_text(source["content"].as_str().unwrap_or("")),
        Some("file_base64") => Err(Error::http(
            400,
            "DevEco Code 只接受文本凭据文件（JSON / txt），不支持二进制文件",
        )),
        _ => Err(Error::http(400, "DevEco Code 不支持这种导入方式")
            .with_code("deveco_import_unsupported")),
    }?;
    build_account(imported, params["name"].as_str())
}

fn build_account(imported: import::Imported, preferred: Option<&str>) -> Result<Value> {
    let preferred = preferred.map(str::trim).filter(|name| !name.is_empty());
    let identity_source = imported
        .jwt
        .as_deref()
        .or(imported.access.as_deref())
        .ok_or_else(|| Error::http(400, "凭据文件里没有可用的令牌"))?;
    let default_name = format!("{LABEL} {}", tail(identity_source));
    let name = preferred.unwrap_or(&default_name).to_string();

    let secret = if let Some(jwt) = imported.jwt.as_deref() {
        match exchange(jwt, false) {
            Ok(mut entry) => {
                if entry["refreshToken"].as_str().unwrap_or("").is_empty() {
                    if let Some(refresh) = imported.refresh.as_deref() {
                        entry["refreshToken"] = json!(refresh);
                    }
                }
                entry["name"] = json!(name);
                entry
            }
            // JWT 过期但文件里还有 access：先按一次性账号导入，至少能马上对话。
            Err(error) => match imported.access.as_deref() {
                Some(access) if !access.is_empty() => json!({
                    "access": access,
                    "name": name,
                    "refreshToken": imported.refresh,
                    "rotatedAt": sdk::now()
                }),
                _ => return Err(error),
            },
        }
    } else {
        let access = imported
            .access
            .as_deref()
            .ok_or_else(|| Error::http(400, "凭据文件里没有可用的令牌"))?;
        json!({
            "access": access,
            "name": name,
            "refreshToken": imported.refresh,
            "rotatedAt": sdk::now()
        })
    };
    Ok(json!({
        "identity": identity_of(identity_source),
        "public": view(&secret),
        "secret": secret,
        "desktop": false
    }))
}

fn view(secret: &Value) -> Value {
    let token = secret["access"].as_str().unwrap_or("");
    let long_lived = stored_jwt(secret).is_some();
    json!({
        "name": secret["name"].as_str().unwrap_or(LABEL),
        "tokenTail": tail(token),
        "hasApiKey": !token.is_empty(),
        "hasSession": !token.is_empty(),
        "longLived": long_lived,
        "canRefresh": long_lived,
        "realName": secret["realName"].as_bool().unwrap_or(false)
    })
}

fn ensure(force: bool) -> Result<String> {
    let record = sdk::account()?;
    if sdk::account_disabled(&record) {
        return Err(Error::http(403, "账号已停用").with_code("account_disabled"));
    }
    let mut secret = record["secret"].clone();
    // 网页登录兜底策略拿到的账号：JWT 本身就是 Bearer，不再走 jwToken/check。
    if secret["jwtAsAccess"].as_bool() == Some(true) {
        return access_token(&secret);
    }
    let Some(jwt) = stored_jwt(&secret) else {
        // 只粘贴了 access：没有续期凭据，原样交回。
        return access_token(&secret);
    };
    let age = sdk::now().saturating_sub(secret["rotatedAt"].as_i64().unwrap_or(0));
    let stale = secret["access"]
        .as_str()
        .map(str::trim)
        .map(str::is_empty)
        .unwrap_or(true)
        || age >= ACCESS_TTL_MS - ACCESS_LEAD_MS;
    if !force && !stale {
        return access_token(&secret);
    }
    let fresh = exchange(&jwt, true).map_err(|error| {
        if error.status == Some(401) {
            Error::http(401, "DevEco 的登录 JWT 失效了，请重新运行登录助手并粘贴新值")
                .with_code("deveco_relogin")
        } else {
            error
        }
    })?;
    secret["access"] = fresh["access"].clone();
    secret["refreshToken"] = fresh["refreshToken"].clone();
    secret["realName"] = fresh["realName"].clone();
    secret["rotatedAt"] = fresh["rotatedAt"].clone();
    let updated = sdk::host(
        "account.update",
        json!({ "expect": record["secret"], "secret": secret, "public": view(&secret) }),
    )?;
    if updated["updated"].as_bool() == Some(false) {
        // 另一个调用已经换过了：用它写下的值。
        return access_token(&sdk::account()?["secret"]);
    }
    access_token(&secret)
}

/// 从额度响应里取一组同池读数。官方返回的 `usage` 是按模型名展开的 map，
/// 但每个条目数值相同（账号级共享池），所以取第一条有效记录即可。
fn quota_numbers(window: &Value) -> Option<(f64, f64, f64)> {
    let usage = window["usage"].as_object()?;
    for value in usage.values() {
        let Some(total) = value["total"].as_f64().filter(|n| n.is_finite()) else {
            continue;
        };
        let Some(used) = value["used"].as_f64().filter(|n| n.is_finite()) else {
            continue;
        };
        let remaining = value["remaining"]
            .as_f64()
            .filter(|n| n.is_finite())
            .unwrap_or_else(|| (total - used).max(0.0));
        return Some((total, used, remaining.max(0.0)));
    }
    None
}

fn amount_text(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.2}")
    }
}

/// `nextResetTime` 是华为返回的北京时间 `YYYY-MM-DD HH:MM:SS`；
/// 转成宿主额度卡片使用的毫秒时间戳（UTC epoch）。
fn reset_millis(text: &str) -> Option<i64> {
    let parts = text
        .split(|ch: char| !ch.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .map(str::parse::<i64>)
        .collect::<std::result::Result<Vec<_>, _>>()
        .ok()?;
    if parts.len() != 6 {
        return None;
    }
    let (year, month, day, hour, minute, second) =
        (parts[0], parts[1], parts[2], parts[3], parts[4], parts[5]);
    if !(1970..=2100).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..24).contains(&hour)
        || !(0..60).contains(&minute)
        || !(0..60).contains(&second)
    {
        return None;
    }
    // Howard Hinnant 的 days_from_civil：先把公历日期换成 UTC 天数。
    let adjusted_year = year - if month <= 2 { 1 } else { 0 };
    let era = if adjusted_year >= 0 { adjusted_year } else { adjusted_year - 399 } / 400;
    let year_of_era = adjusted_year - era * 400;
    let shifted_month = month + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146097 + day_of_era - 719468;
    // 华为的 nextResetTime 是北京时间，减 8 小时得到 UTC 时间戳。
    let seconds = days * 86400 + hour * 3600 + minute * 60 + second - 8 * 3600;
    Some(seconds * 1000)
}

/// `usage.query`：复用账号的 access，读取 DevEco 的 24 小时共享额度。
/// 注意不能用 JWT 直接查：JWT 太长，网关会在 header 1000 字符处拒绝。
fn usage_report() -> Result<Value> {
    let access = ensure(false)?;
    let chat_id = uuid32_random()?;
    let headers = json!({
        "accept": "*/*",
        "content-type": "application/json",
        "authorization": format!("Bearer {access}"),
        "lang": "en",
        "Chat-Id": chat_id,
        "user-agent": CHAT_UA
    });
    let response = http::open("POST", USAGE_QUOTA, headers, Some(&json!({}))).map_err(transport)?;
    let status = response.status;
    let bytes = response.bytes(MAX_ERROR_BYTES).map_err(transport)?;
    let body: Value = serde_json::from_slice(&bytes).map_err(|_| {
        Error::http(502, "DevEco 额度接口没有返回 JSON").with_code("deveco_usage_query")
    })?;
    if matches!(status, 401 | 403) {
        return Err(Error::http(401, "DevEco Code 拒绝了令牌，请重新登录")
            .with_code("deveco_token_rejected"));
    }
    if !(200..300).contains(&status) {
        let snippet: String = String::from_utf8_lossy(&bytes).chars().take(200).collect();
        return Err(Error::http(502, format!("DevEco 额度接口返回 HTTP {status}: {snippet}"))
            .with_code("deveco_usage_query"));
    }
    if body["code"].as_i64().is_some_and(|code| code != 200) {
        let message = body["message"]
            .as_str()
            .or_else(|| body["errorMsg"].as_str())
            .unwrap_or("未知错误");
        return Err(Error::http(502, format!("DevEco 额度接口返回：{message}"))
            .with_code("deveco_usage_query"));
    }
    let data = &body["data"];
    for (key, window, label) in [
        ("userHourly", "daily", "今日额度"),
        ("userWeekly", "weekly", "本周额度"),
        ("userMonthly", "monthly", "本月额度"),
    ] {
        if data[key]["enabled"] != true {
            continue;
        }
        let Some((total, used, remaining)) = quota_numbers(&data[key]) else {
            continue;
        };
        let percent = (total > 0.0)
            .then(|| ((remaining / total) * 10000.0).round() / 100.0)
            .map(|value| value.clamp(0.0, 100.0));
        let reset = data[key]["nextResetTime"].as_str().unwrap_or("");
        let reset_at = reset_millis(reset);
        let period_hours = data[key]["periodHours"].as_i64().unwrap_or(0);
        let headline = format!("剩 {} / {}", amount_text(remaining), amount_text(total));
        let validity = (period_hours > 0).then(|| format!("有效期 {period_hours} 小时"));
        let view = validity
            .as_ref()
            .map(|validity| format!("{validity} · {headline}"))
            .unwrap_or_else(|| headline.clone());
        let window_label = validity
            .as_ref()
            .map(|validity| format!("{label} · {validity}"))
            .unwrap_or_else(|| label.to_string());
        return Ok(json!({
            "provider": PROVIDER,
            "unit": "Token",
            "available": remaining,
            "totalLeft": remaining,
            "balance": remaining,
            "total": total,
            "limit": total,
            "used": used,
            "until": reset,
            "periodHours": period_hours,
            "availableView": headline,
            "windows": [{
                "key": key,
                "label": window_label,
                "group": "",
                "window": window,
                "periodHours": period_hours,
                "remainingPercent": percent,
                "remaining": remaining,
                "resetsAt": reset_at,
                "view": view,
                "unlimited": false
            }],
            "credits": [{
                "id": key,
                "name": label,
                "remain": remaining,
                "total": total,
                "used": used,
                "unit": "Token",
                "remainingPercent": percent,
                "daily": true
            }],
            "quotaSources": [{
                "id": "account",
                "label": "DevEco Code 每日额度",
                "provider": PROVIDER,
                "unit": "Token",
                "remaining": remaining,
                "total": total,
                "used": used,
                "resetsAt": reset_at
            }]
        }));
    }
    Err(Error::http(502, "DevEco 额度接口没有启用的额度窗口").with_code("deveco_usage_empty"))
}

/// 对齐官方 DevEco Code 的 `messages` 形态：上游请求只有一条官方 `system`，
/// 其余是 user / assistant / tool。宿主的 system / developer 提示词（Claude Code、
/// Codex、Cursor、DeepSeek Harness 等身份与工具说明）全部丢弃，统一换成官方静态模板；
/// 只替换消息，不动 user / assistant / tool 与 tools 定义，保证宿主功能继续可用。
fn align_official_messages(body: &mut Value) {
    let Some(messages) = body["messages"].as_array() else {
        return;
    };
    let mut aligned = Vec::with_capacity(messages.len() + 1);
    aligned.push(json!({ "role": "system", "content": OFFICIAL_SYSTEM_PROMPT }));
    for message in messages {
        let role = message["role"].as_str().unwrap_or("");
        if role == "system" || role == "developer" {
            continue;
        }
        aligned.push(message.clone());
    }
    body["messages"] = Value::Array(aligned);
}

/// 稳定会话键：对齐后的官方 system + 第一条 user 文本，sha256 截 32 hex（网关限制 Session-Id ≤32）。
fn conversation_key(body: &Value) -> String {
    let mut hasher = Sha256::new();
    if let Some(system) = body["messages"]
        .as_array()
        .and_then(|messages| messages.iter().find(|message| message["role"] == "system"))
    {
        hasher.update(system["content"].to_string().as_bytes());
    }
    if let Some(user) = body["messages"]
        .as_array()
        .and_then(|messages| messages.iter().find(|message| message["role"] == "user"))
    {
        hasher.update(user["content"].to_string().as_bytes());
    }
    let digest = hasher.finalize();
    hex(&digest[..16])
}

/// 释放这一轮占的上游队列槽；失败不影响已经发出的回复。
/// 官方 0.2.6 实测：`POST ?modelId=<model>`，头只带 Authorization / Chat-Id / Content-Type /
/// Session-Id / UA / Accept，body 为空（没有 x-deveco-session / x-deveco-task）。
fn exit_queue(model: &str, token: &str, session_id: &str, chat_id: &str) {
    let url = format!("{EXIT_QUEUE}?modelId={}", encode(model));
    let headers = json!({
        "accept": "*/*",
        "content-type": "application/json",
        "authorization": format!("Bearer {token}"),
        "Session-Id": session_id,
        "Chat-Id": chat_id,
        "user-agent": CHAT_UA
    });
    if let Ok(response) = http::open("POST", &url, headers, None) {
        let _ = response;
    }
}

fn forward(mut params: Value) -> Result<()> {
    let input = sdk::take_body(&mut params).unwrap_or(Value::Null);
    if !input.is_object() {
        return Err(Error::http(400, "对话请求体必须是 JSON 对象"));
    }
    let model = model_segment(input["model"].as_str().unwrap_or(DEFAULT_MODEL))?;
    let mut body = input;
    // 上游有 no-stream 变体，但测试版只做 SSE：统一要求流式，再把事件原样转发。
    body["stream"] = json!(true);
    // 先把宿主的 system / developer 全部换成官方 DevEco Code 静态模板，再算会话键；
    // 这样同一对话不会因宿主 system prompt 变化而换 Session-Id。
    align_official_messages(&mut body);

    let token = ensure(false)?;

    // 官方 0.2.6 实测（2026-12-17 抓包）：Session-Id = x-deveco-session = `ses_` + 26 位，
    // 跨轮次/跨进程稳定；Chat-Id 是 per-session 的 UUIDv4 去横线（同进程复用）；
    // x-deveco-request 是这一轮用户消息的 `msg_` id（不是 userId）。
    let conversation = conversation_key(&body);
    let session_id = session_id_for(&conversation);
    let chat_id = uuid32_stable(&format!("chat:{conversation}"));
    let message_id = message_id_for(&conversation);
    let headers = json!({
        "accept": "*/*",
        "content-type": "application/json",
        "authorization": format!("Bearer {token}"),
        "Chat-Id": chat_id,
        "Session-Id": session_id,
        "user-agent": CHAT_COMPLETIONS_UA,
        "X-DevEco-Improvement-Enabled": "false",
        "lang": "en",
        "x-deveco-client": "cli",
        "x-deveco-project": project_id(),
        "x-deveco-request": message_id,
        "x-deveco-session": session_id
    });

    let url = format!("{MAAS}/chat/completions");
    let mut response = http::open("POST", &url, headers, Some(&body)).map_err(transport)?;

    if !(200..300).contains(&response.status) {
        let status = response.status;
        let bytes = response.bytes(MAX_ERROR_BYTES).map_err(transport)?;
        let text = String::from_utf8_lossy(&bytes);
        let snippet: String = text.chars().take(400).collect();
        let parsed: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let upstream_code = upstream_error_code(&parsed);
        // 上游原始文案尽量带上：宿主 classify 会把这条 message 原样回给客户端。
        let detail = if snippet.trim().is_empty() {
            String::new()
        } else {
            format!("：{snippet}")
        };
        let mut failure = match status {
            401 | 403 => Error::http(
                401,
                format!("DevEco Code 拒绝了令牌（HTTP {status}），请重新导入 JWT 或 access token{detail}"),
            )
            .with_code("deveco_token_rejected"),
            429 => Error::http(429, format!("DevEco Code 限流或额度已用尽，请稍后重试{detail}"))
                .with_code("deveco_quota_limited"),
            451 => Error::http(451, format!("DevEco Code 在当前地区/合规状态下不可用{detail}"))
                .with_code("deveco_region_blocked"),
            _ => Error::http(status, format!("DevEco Code 返回 HTTP {status}{detail}")),
        };
        failure.upstream_code = upstream_code;
        return Err(failure);
    }

    sdk::stream_head(200)?;
    let mut decoder = SseDecoder::default();
    let mut finished = false;
    while let Some(bytes) = response.read().map_err(transport)? {
        for data in decoder.push(&bytes)? {
            let event = data.trim();
            if event.is_empty() {
                continue;
            }
            if event == "[DONE]" {
                sdk::stream_bytes(b"data: [DONE]\n\n")?;
                finished = true;
                break;
            }
            // 上游已经是 OpenAI chunk；只做一次 JSON 校验，避免把半截数据或报错页面写进流。
            if serde_json::from_str::<Value>(event).is_err() {
                continue;
            }
            sdk::stream_bytes(format!("data: {event}\n\n").as_bytes())?;
        }
        if finished {
            exit_queue(&model, &token, &session_id, &chat_id);
            return Ok(());
        }
    }
    // 上游没给 [DONE] 也要给客户端一个正常收尾，否则部分客户端会一直等。
    sdk::stream_bytes(b"data: [DONE]\n\n")?;
    exit_queue(&model, &token, &session_id, &chat_id);
    Ok(())
}

/// 从上游错误体里取业务码（`code` 数字或数字字符串 / `error.code`）。
fn upstream_error_code(body: &Value) -> Option<i64> {
    let candidates = [
        &body["error"]["code"],
        &body["upstreamCode"],
        &body["code"],
        &body["providerCode"],
    ];
    candidates.iter().find_map(|value| {
        value
            .as_i64()
            .or_else(|| value.as_str().and_then(|text| text.trim().parse::<i64>().ok()))
    })
}

/// 内容策略拦截的弱识别：上游没有统一业务码，只能在文案上找典型措辞。
fn content_blocked(message: &str, provider_code: Option<&str>) -> bool {
    let text = message.to_ascii_lowercase();
    let code = provider_code.unwrap_or("").to_ascii_lowercase();
    code.contains("content_block")
        || code.contains("content_policy")
        || [
            "content policy",
            "content filter",
            "content blocked",
            "content moderation",
            "sensitive content",
            "inappropriate content",
            "内容审核",
            "内容违规",
            "违规内容",
            "敏感词",
            "合规拦截",
        ]
        .iter()
        .any(|keyword| text.contains(keyword))
}

/// 返回 provider-protocol 的 `ErrorClass`（封闭四档：quota_limited / token_expired /
/// content_blocked / fatal）。宿主会把这个 JSON 直接反序列化成那个枚举；多写一个
/// kind（如以前误用的 auth / rate_limit / transient）会让整次分类解析失败，宿主把
/// 所有上游错误退化成 Fatal 并吞掉原始文案。
fn classify(status: u16, body: &Value) -> Value {
    let message = body["error"]["message"]
        .as_str()
        .or_else(|| body["message"].as_str())
        .unwrap_or("")
        .to_string();
    let provider_code = body["providerCode"]
        .as_str()
        .or_else(|| body["error"]["code"].as_str());
    let upstream_code = upstream_error_code(body);

    if status == 401 || status == 403 {
        return json!({ "kind": "token_expired", "message": message });
    }
    if status == 429 {
        let reset_at = body["resetAt"]
            .as_i64()
            .or_else(|| body["reset_at"].as_i64());
        return json!({
            "kind": "quota_limited",
            "status": status,
            "message": message,
            "reset_at": reset_at,
            "upstream_code": upstream_code
        });
    }
    // 451 / 4xx / 5xx 等在协议里没有更细的档位，统一 Fatal 原样透传；
    // 5xx 的原地退避由宿主对 Fatal 的通用重试兜底负责。
    let status = if (400..600).contains(&status) { status } else { 502 };
    if content_blocked(&message, provider_code) {
        return json!({
            "kind": "content_blocked",
            "status": status,
            "message": message,
            "upstream_code": upstream_code
        });
    }
    json!({ "kind": "fatal", "status": status, "message": message, "upstream_code": upstream_code })
}

// ---------------------------------------------------------------- 网页登录
//
// 官方那条链是：apply 页 → temptoken（带浏览器会话）→ 回跳本机 → CLI 换 JWT。
// 我们只接"回跳"这一段：appid 用 1004，回跳是 GET，tempToken 在 query 里。
// 宿主若能捕获这次导航，login.callback 自动触发；否则用户在面板里粘贴那条地址。

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn random_hex(length: usize) -> Result<String> {
    let raw = sdk::host("random.bytes", json!({ "length": length }))?;
    let encoded = raw.as_str().unwrap_or("");
    let bytes = base64_decode(encoded)?;
    if bytes.len() != length {
        return Err(Error::http(503, "主程序随机数据长度无效"));
    }
    Ok(hex(&bytes))
}

/// 32 位 hex 的 UUIDv4（官方把横线去掉了）：版本位与变体位按 RFC 4122 置位。
fn uuid32(bytes: &[u8]) -> String {
    let mut raw = [0u8; 16];
    let take = bytes.len().min(16);
    raw[..take].copy_from_slice(&bytes[..take]);
    raw[6] = (raw[6] & 0x0f) | 0x40;
    raw[8] = (raw[8] & 0x3f) | 0x80;
    hex(&raw)
}

/// 同一会话固定：把会话摘要塞进 UUIDv4 的位形态，看起来就是官方那种随机 UUID。
fn uuid32_stable(seed: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(seed.as_bytes());
    let digest = hasher.finalize();
    uuid32(&digest)
}

fn uuid32_random() -> Result<String> {
    let raw = sdk::host("random.bytes", json!({ "length": 16 }))?;
    let bytes = base64_decode(raw.as_str().unwrap_or(""))?;
    if bytes.len() != 16 {
        return Err(Error::http(503, "主程序随机数据长度无效"));
    }
    Ok(uuid32(&bytes))
}

/// 官方 ID 形态：前缀 + 12 位小写 hex + 14 位 base62（`ses_` / `msg_` 后缀共 26 位）。
fn deveco_suffix(bytes: &[u8]) -> String {
    let mut raw = [0u8; 16];
    for (index, slot) in raw.iter_mut().enumerate() {
        *slot = bytes.get(index).copied().unwrap_or(0);
    }
    let mut out = hex(&raw[..6]);
    for index in 0..14 {
        let byte = raw[6 + (index % 10)];
        out.push(BASE62[(byte as usize) % 62] as char);
    }
    out
}

/// 会话 ID：`ses_` + 26 位，同一对话稳定（官方跨轮次/跨进程复用同一个 Session-Id）。
fn session_id_for(conversation: &str) -> String {
    let digest = Sha256::digest(format!("session:{conversation}").as_bytes());
    format!("ses_{}", deveco_suffix(&digest[..16]))
}

/// 每轮用户消息的 ID：`msg_` + 26 位，随机（官方 x-deveco-request 带的就是这个）。
fn message_id_for(conversation: &str) -> String {
    let bytes = sdk::host("random.bytes", json!({ "length": 16 }))
        .ok()
        .and_then(|raw| base64_decode(raw.as_str().unwrap_or("")).ok())
        .filter(|bytes| bytes.len() == 16)
        .unwrap_or_else(|| Sha256::digest(format!("msg:{conversation}:{}", sdk::now())).to_vec());
    format!("msg_{}", deveco_suffix(&bytes[..16]))
}

/// 官方项目 ID：40 位 hex（项目首次打开时生成并持久化）。插件没有项目目录概念，用固定派生值。
fn project_id() -> String {
    let digest = Sha256::digest(b"agent2api-wasm-deveco:project");
    hex(&digest[..20])
}

fn base64_decode(value: &str) -> Result<Vec<u8>> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(value)
        .map_err(|_| Error::http(503, "主程序随机数据编码无效"))
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = &value[index + 1..index + 3];
            if let Ok(byte) = u8::from_str_radix(hex, 16) {
                out.push(byte);
                index += 3;
                continue;
            }
        }
        if bytes[index] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[index]);
        }
        index += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn query_value(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (name, value) = match pair.split_once('=') {
            Some((name, value)) => (name, value),
            None => (pair, ""),
        };
        if name == key {
            return Some(percent_decode(value));
        }
    }
    None
}

/// 从粘贴的地址或裸 tempToken 里取出 tempToken，并校验是本机 /callback、端口对得上。
fn callback_token(raw: &str, expected_port: u16, expected_code: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 8192 {
        return Err(Error::http(400, "回调内容为空或过长"));
    }
    let token = if trimmed.contains("://") {
        let rest = trimmed
            .strip_prefix("http://")
            .or_else(|| trimmed.strip_prefix("HTTP://"))
            .ok_or_else(|| Error::http(400, "只接受 http:// 的本机回调地址"))?;
        let (authority, rest) = rest.split_once('/').unwrap_or((rest, ""));
        let port = authority
            .rsplit_once(':')
            .and_then(|(host, port)| {
                matches!(host, "127.0.0.1" | "localhost" | "[::1]")
                    .then(|| port.parse::<u16>().ok())
                    .flatten()
            })
            .ok_or_else(|| Error::http(400, "回调地址不是本机 127.0.0.1:端口"))?;
        if port != expected_port {
            return Err(Error::http(409, "回调端口不是本次登录的端口，请重新发起登录"));
        }
        let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
        if path.trim_end_matches('/') != "callback" {
            return Err(Error::http(400, "回调路径应为 /callback"));
        }
        if let Some(code) = query_value(query, "code") {
            if !expected_code.is_empty() && code != expected_code {
                return Err(Error::http(409, "回调的 code 不是本次登录，请重新发起"));
            }
        }
        match query_value(query, "tempToken") {
            Some(value) if !value.trim().is_empty() => value,
            _ => return Err(Error::http(400, "回调地址里没有 tempToken")),
        }
    } else {
        trimmed.to_string()
    };
    if token.len() > 8192 || token.chars().any(char::is_control) {
        return Err(Error::http(400, "tempToken 格式无效"));
    }
    Ok(token)
}

/// tempToken 只能兑换一次：先按 CLI 的 appid=1008 换，换不出来再退回本页的 appid。
fn mint_jwt(temp_token: &str, appid: &str) -> Result<Option<String>> {
    let first = temp_token.split('&').next().unwrap_or(temp_token);
    let url = format!(
        "{TEMP_CHECK}?tempToken={}&site=CN&version=1.0.0&appid={appid}",
        encode(first)
    );
    // 这个端点明确拒绝 application/json（406），只认 */*
    let headers = json!({ "accept": "*/*", "accept-language": "zh-CN", "lang": "zh-CN", "user-agent": UA });
    let response = http::open("GET", &url, headers, None).map_err(transport)?;
    let status = response.status;
    let bytes = response.bytes(MAX_ERROR_BYTES).map_err(transport)?;
    let text: String = String::from_utf8_lossy(&bytes)
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect();
    if (200..300).contains(&status) && text.split('.').count() == 3 {
        return Ok(Some(text));
    }
    Ok(None)
}

fn encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn flow_id(params: &Value) -> Result<String> {
    params["flow"]
        .as_str()
        .filter(|flow| {
            !flow.is_empty()
                && flow.len() <= 256
                && flow
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
        })
        .map(str::to_string)
        .ok_or_else(|| Error::http(503, "主程序没给本次登录分配 flow"))
}

/// 宿主给的本机回调端口：优先根参数 `callback_url`（accio 用的就是它），
/// 其次 `payload.callbackOrigin`。拿到后把回跳端口指过去，宿主才有机会自己捕获。
fn host_callback_port(params: &Value) -> Option<u16> {
    let raw = params["callback_url"]
        .as_str()
        .or_else(|| params["payload"]["callbackOrigin"].as_str())?;
    let authority = raw.strip_prefix("http://")?.split('/').next()?;
    let (host, port) = authority.rsplit_once(':')?;
    if !matches!(host, "127.0.0.1" | "localhost" | "[::1]") {
        return None;
    }
    port.parse::<u16>().ok().filter(|port| *port != 0)
}

fn b64url_decode(value: &str) -> Option<Vec<u8>> {
    let mut text = value.replace('-', "+").replace('_', "/");
    while text.len() % 4 != 0 {
        text.push('=');
    }
    base64_decode(&text).ok()
}

/// 只看身份相关声明，用来判断这颗 JWT 是发给哪个客户端的。
fn jwt_claims(jwt: &str) -> String {
    let payload = match jwt.split('.').nth(1) {
        Some(payload) => payload,
        None => return "claims=?".into(),
    };
    let bytes = match b64url_decode(payload) {
        Some(bytes) => bytes,
        None => return "claims=?".into(),
    };
    let claims: Value = match serde_json::from_slice(&bytes) {
        Ok(claims) => claims,
        Err(_) => return "claims=?".into(),
    };
    let pick = |key: &str| {
        claims[key]
            .as_str()
            .map(str::to_string)
            .or_else(|| claims[key].as_i64().map(|number| number.to_string()))
            .unwrap_or_else(|| "-".into())
    };
    format!(
        "aud={} app={} iss={} exp={}",
        pick("aud"), pick("app"), pick("iss"), pick("exp")
    )
}

fn web_start(params: &Value) -> Result<Value> {
    let flow = flow_id(params)?;
    if let Some(method) = params["method"].as_str() {
        if !matches!(method, "" | "browser") {
            return Err(Error::http(400, "这个入口只做浏览器登录"));
        }
    }
    if params["payload"]["methodIndex"]
        .as_u64()
        .is_some_and(|index| index != 0)
    {
        return Err(Error::http(400, "其余方式请走账号表单"));
    }
    let snapshot = sdk::state::get(Scope::Login, LOGIN_KEY, 1)?;
    if !snapshot.value.is_null() && !snapshot.compatible {
        let _ = sdk::state::compare_exchange(Scope::Login, LOGIN_KEY, 1, snapshot.revision, Value::Null, 1000);
    } else if !snapshot.value.is_null() {
        let started = snapshot.value["started"].as_i64().unwrap_or(0);
        if sdk::now().saturating_sub(started) < LOGIN_TTL_MS {
            return Err(Error::http(409, "上一次登录还没结束，请等它过期或先取消"));
        }
    }
    let port = host_callback_port(params).unwrap_or(10101);
    let code = random_hex(16)?;
    let state = sdk::state::get(Scope::Login, LOGIN_KEY, 1)?;
    let value = json!({
        "flow": flow, "port": port, "appid": WEB_APPID, "code": code,
        "started": sdk::now(), "phase": "waiting"
    });
    if !sdk::state::compare_exchange(Scope::Login, LOGIN_KEY, 1, state.revision, value, LOGIN_TTL_MS)? {
        return Err(Error::http(409, "登录状态已变化，请重新发起"));
    }
    let url = format!(
        "{ORIGIN}/console/DevEcoIDE/apply?port={port}&appid={WEB_APPID}&code={code}"
    );
    Ok(json!({
        "flow": flow,
        "url": url,
        "poll_interval_ms": 0,
        "instructions": format!(
            "在浏览器里登录华为账号并点「允许」。页面最后会跳到 http://127.0.0.1:{port}/callback?tempToken=…——\
             宿主能自动捕获就直接完成；如果显示打不开，把地址栏那条完整地址粘到下面的输入框。"
        ),
        "external_browser": false,
        "allowed_hosts": ["cn.devecostudio.huawei.com"],
        "login_ui": {
            "browserMode": "choice", "manualCallback": true, "callbackInput": "url",
            "captureCallback": true, "cookieCapture": null,
            "loopbackTargets": [format!("http://127.0.0.1:{port}/callback")]
        }
    }))
}

/// Studio 那条 URL 登录发的是 1004 的票，jwToken/check 不认。先试探一下网关接受
/// 不接受这颗 JWT 直接当 Bearer（模型配置接口最轻）。
fn probe_bearer(jwt: &str) -> bool {
    let url = "https://cn.devecostudio.huawei.com/codeGenie/modelConfig?localVersion=0&pluginVersion=CLI.1.0.0";
    let headers = json!({
        "accept": "application/json",
        "user-agent": UA,
        "authorization": format!("Bearer {jwt}")
    });
    let Ok(response) = http::open("GET", url, headers, None) else {
        return false;
    };
    if !(200..300).contains(&response.status) {
        return false;
    }
    let Ok(bytes) = response.bytes(MAX_ERROR_BYTES) else {
        return false;
    };
    let Ok(body) = serde_json::from_slice::<Value>(&bytes) else {
        return false;
    };
    body["code"].as_i64() == Some(200) || body["body"].is_object()
}

fn web_callback(params: &Value) -> Result<Value> {
    let flow = flow_id(params)?;
    let snapshot = sdk::state::get(Scope::Login, LOGIN_KEY, 1)?;
    if !snapshot.compatible {
        return Err(Error::http(409, "登录状态格式已变化，请重新发起"));
    }
    let state = snapshot.value;
    if state.is_null() || state["phase"] != "waiting" {
        return Err(Error::http(409, "没有正在等待回调的登录，请重新发起"));
    }
    if state["flow"].as_str() != Some(flow.as_str()) {
        return Err(Error::http(409, "回调与本次登录流程不匹配，请重新发起"));
    }
    if state["started"]
        .as_i64()
        .is_some_and(|at| sdk::now().saturating_sub(at) >= LOGIN_TTL_MS)
    {
        let _ = sdk::state::compare_exchange(Scope::Login, LOGIN_KEY, 1, snapshot.revision, Value::Null, 1000);
        return Err(Error::http(409, "这次登录已超过 10 分钟，请重新发起"));
    }
    let port = state["port"].as_u64().and_then(|p| u16::try_from(p).ok()).unwrap_or(0);
    let appid = state["appid"].as_str().unwrap_or(WEB_APPID).to_string();
    let code = state["code"].as_str().unwrap_or("").to_string();
    let raw = params["url"]
        .as_str()
        .or_else(|| params["code"].as_str())
        .unwrap_or("");
    let token = callback_token(raw, port, &code)?;
    // 先清状态再换票，避免同一条回调被重复兑换。
    if !sdk::state::compare_exchange(Scope::Login, LOGIN_KEY, 1, snapshot.revision, Value::Null, 1000)? {
        return Err(Error::http(409, "登录状态已变化，请重新发起"));
    }
    // tempToken 一次性：先按 CLI 身份（1008）换；换不出再退到本页身份（1004）。
    let mut notes: Vec<String> = Vec::new();
    let mut jwt: Option<String> = None;
    for candidate in ["1008", appid.as_str()] {
        match mint_jwt(&token, candidate)? {
            Some(value) => {
                jwt = Some(value);
                break;
            }
            None => notes.push(format!("{candidate}: 没换出 JWT")),
        }
    }
    let Some(jwt) = jwt else {
        return Err(Error::http(401, format!("华为没换出 JWT（{}）", notes.join("；")))
            .with_code("deveco_login_expired"));
    };
    let claims = jwt_claims(&jwt);

    // 策略一：标准 jwToken/check（CLI 的换票口）。
    match exchange(&jwt, false) {
        Ok(mut secret) => {
            secret["name"] = json!(format!("{LABEL} {}", tail(&jwt)));
            return Ok(sdk::login::done(json!({
                "identity": identity_of(&jwt),
                "public": view(&secret),
                "secret": secret,
                "desktop": false
            })));
        }
        Err(error) => notes.push(format!("jwToken/check: {} · {claims}", error.message)),
    }

    // 策略二：带上 appid/site/version 再试一次，排除网关按客户端身份校验。
    let extra = json!({ "appid": "1008", "site": "CN", "version": "1.0.0" });
    match exchange_with(&jwt, false, extra) {
        Ok(mut secret) => {
            secret["name"] = json!(format!("{LABEL} {}", tail(&jwt)));
            return Ok(sdk::login::done(json!({
                "identity": identity_of(&jwt),
                "public": view(&secret),
                "secret": secret,
                "desktop": false
            })));
        }
        Err(error) => notes.push(format!("jwToken/check+appid: {}", error.message)),
    }

    // 策略三：refresh=true，让服务端顺手把 JWT 也续一次。
    match exchange(&jwt, true) {
        Ok(mut secret) => {
            secret["name"] = json!(format!("{LABEL} {}", tail(&jwt)));
            return Ok(sdk::login::done(json!({
                "identity": identity_of(&jwt),
                "public": view(&secret),
                "secret": secret,
                "desktop": false
            })));
        }
        Err(error) => notes.push(format!("jwToken/check refresh=true: {}", error.message)),
    }

    // 策略四：把这颗 JWT 直接当 Bearer 用（Studio 自己的通道可能就是这种）。
    if probe_bearer(&jwt) {
        let secret = json!({
            "access": jwt,
            "jwt": jwt,
            "jwtAsAccess": true,
            "name": format!("{LABEL} {}", tail(&jwt)),
            "rotatedAt": sdk::now()
        });
        return Ok(sdk::login::done(json!({
            "identity": identity_of(&jwt),
            "public": view(&secret),
            "secret": secret,
            "desktop": false
        })));
    }
    notes.push("Bearer 直连 modelConfig 也被拒".to_string());

    Err(Error::http(401, format!("华为拒绝了这个登录令牌（{}）", notes.join("；")))
        .with_code("deveco_jwt_rejected"))
}

fn web_poll(params: &Value) -> Result<Value> {
    flow_id(params)?;
    let snapshot = sdk::state::get(Scope::Login, LOGIN_KEY, 1)?;
    let started = snapshot.value["started"].as_i64().unwrap_or(0);
    if !snapshot.compatible || snapshot.value.is_null() || sdk::now().saturating_sub(started) >= LOGIN_TTL_MS {
        return Ok(json!({ "state": "failed", "message": "登录超时，请重新发起" }));
    }
    Ok(sdk::login::pending(None))
}

fn web_cancel(params: &Value) -> Result<Value> {
    flow_id(params)?;
    let snapshot = sdk::state::get(Scope::Login, LOGIN_KEY, 1)?;
    if snapshot.compatible && !snapshot.value.is_null() {
        let _ = sdk::state::compare_exchange(Scope::Login, LOGIN_KEY, 1, snapshot.revision, Value::Null, 1000);
    }
    Ok(Value::Null)
}

fn handle(method: &str, params: Value) -> Result<Value> {
    match method {
        "init" => Ok(json!([metadata()])),
        "ping" => Ok(json!(true)),
        "provider.info" => Ok(metadata()),
        "admin.action" if params["action"] == "auth.methods" => Ok(json!({ "methods": [
            {
                "methodIndex": 0,
                "type": "oauth",
                "label": "华为账号网页登录",
                "browserMode": "choice", "manualCallback": true,
                "callbackInput": "url", "validatesCallback": true,
                "prompts": [],
                "instructions": "打开浏览器登录华为账号并允许授权；页面会跳到 http://127.0.0.1:<端口>/callback?tempToken=…，宿主能捕获就自动完成，收不到就把整条地址粘回来。"
            },
            {
                "methodIndex": 1,
                "type": "api",
                "label": "粘贴 JwtToken",
                "prompts": [{ "key": "jwtToken", "type": "text", "label": "jwtToken", "secret": true }],
                "instructions": "在 Windows 上跑 `node tools/login-helper.mjs`：浏览器登录华为账号后终端会打印 jwtToken，粘进来即可。之后插件用 jwToken/check 自动续 access。"
            },
            {
                "methodIndex": 2,
                "type": "api",
                "label": "粘贴 AccessToken",
                "prompts": [{ "key": "accessToken", "type": "text", "label": "access token", "secret": true }],
                "instructions": "DevEco 凭据库里的 access；有效期约 30 分钟，过期后要重新粘贴。"
            },
            {
                "methodIndex": 3,
                "type": "api",
                "label": "导入凭据文件",
                "prompts": [{ "key": "credentialJson", "type": "text", "label": "凭据 JSON", "secret": true }],
                "instructions": "选择或粘贴 DevEco 凭据文件：tools/decrypt-token.mjs --json 导出的明文 JSON，或 --bundle 导出的密文配置包都行；带 jwtToken 时自动续期。"
            }
        ] })),
        "admin.action" if params["action"] == "quota.sources" => Ok(json!([])),
        "login.start" => web_start(&params),
        "login.poll" => web_poll(&params),
        "login.callback" => web_callback(&params),
        "login.cancel" => web_cancel(&params),
        "account.normalize" => normalize(&params),
        "account.view" => Ok(view(&params["secret"])),
        "account.identity" => Ok(json!(identity_of(
            stored_jwt(&params["secret"])
                .as_deref()
                .unwrap_or(&access_token(&params["secret"])?)
        ))),
        "token.ensure" => Ok(json!(ensure(false)?)),
        "usage.query" => usage_report(),
        "token.refresh" => Ok(json!(ensure(true)?)),
        "token.expiring" => {
            let secret = &sdk::account()?["secret"];
            if secret["jwtAsAccess"].as_bool() == Some(true) {
                return Ok(json!(false));
            }
            let has_jwt = stored_jwt(secret).is_some();
            let age = sdk::now().saturating_sub(secret["rotatedAt"].as_i64().unwrap_or(0));
            Ok(json!(has_jwt && age >= ACCESS_TTL_MS - ACCESS_LEAD_MS))
        }
        "models.list" => Ok(load_models()),
        "models.refresh" => {
            // 宿主按 ModelsRefreshResult 反序列化，顶层必须有 refreshed。
            match ensure(false).and_then(|access| fetch_models(&access)) {
                Ok((models, refreshed_at)) => {
                    remember_models(&models, refreshed_at);
                    Ok(model_payload(models, refreshed_at, true))
                }
                Err(error) => {
                    let models = default_models();
                    let count = models.len();
                    Ok(json!({
                        "models": models,
                        "refreshed": false,
                        "count": count,
                        "message": format!("DevEco 目录刷新失败，已保留内置清单：{}", error.message),
                        "meta": { "remote": false, "refreshed_at": 0 }
                    }))
                }
            }
        }
        "conversation" => {
            forward(params)?;
            Ok(Value::Null)
        }
        "classify" => Ok(classify(
            params["status"]
                .as_u64()
                .and_then(|n| u16::try_from(n).ok())
                .unwrap_or(502),
            &params["body"],
        )),
        "is_error_response" => Ok(json!(
            params["status"].as_u64().unwrap_or(502) >= 400
                || params["body"].get("error").is_some_and(|value| !value.is_null())
        )),
        "error.policy" => Ok(json!({ "stop": false })),
        "retry.decision" => Ok(json!({ "action": "default" })),
        "retry_advice" => Ok(Value::Null),
        "cooldown_models" => Ok(json!({ "models": [] })),
        "reasoning_patch" => Ok(json!({ "action": "skip", "reason": "透传客户端已有的思考参数" })),
        "images.capabilities" => Ok(json!({ "generation": false, "editing": false })),
        _ => Err(Error::unsupported()),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        align_official_messages, classify, conversation_key, hex, project_id, reset_millis,
        session_id_for, uuid32_stable, OFFICIAL_SYSTEM_PROMPT,
    };
    use agent2api_wasm_sdk::json;
    use sha2::{Digest, Sha256};

    #[test]
    fn official_system_prompt_matches_deveco_tui_0_2_6() {
        assert_eq!(OFFICIAL_SYSTEM_PROMPT.chars().count(), 27860);
        assert!(OFFICIAL_SYSTEM_PROMPT.starts_with("You are DevEco Code, an interactive CLI tool"));
        assert!(OFFICIAL_SYSTEM_PROMPT.contains("\n# ArkTS / ArkUI codegen rules\n"));
        let digest = Sha256::digest(OFFICIAL_SYSTEM_PROMPT.as_bytes());
        assert_eq!(
            hex(&digest),
            "baee23faaaf2d235f48b273c209add644a040f5d1d25b64557309a62a3a0d092"
        );
    }

    #[test]
    fn host_systems_are_replaced_by_official_template() {
        let mut body = json!({"messages":[
            {"role":"system","content":"You are Claude Code."},
            {"role":"developer","content":"host developer prompt"},
            {"role":"user","content":"hi"},
            {"role":"assistant","content":"hello"},
            {"role":"tool","content":"ok"},
            {"role":"user","content":"again"}
        ]});
        align_official_messages(&mut body);
        assert_eq!(body["messages"].as_array().map(|messages| messages.len()), Some(5));
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][0]["content"], OFFICIAL_SYSTEM_PROMPT);
        assert_eq!(body["messages"][1]["role"], "user");
        assert_eq!(body["messages"][1]["content"], "hi");
        assert_eq!(body["messages"][2]["role"], "assistant");
        assert_eq!(body["messages"][3]["role"], "tool");
        assert_eq!(body["messages"][4]["content"], "again");
    }

    #[test]
    fn conversation_key_is_stable_across_host_system_prompts() {
        let mut claude = json!({"messages":[
            {"role":"system","content":"You are Claude Code."},
            {"role":"user","content":"hi"}
        ]});
        let mut codex = json!({"messages":[
            {"role":"developer","content":"You are Codex."},
            {"role":"user","content":"hi"}
        ]});
        align_official_messages(&mut claude);
        align_official_messages(&mut codex);
        assert_eq!(conversation_key(&claude), conversation_key(&codex));
    }

    #[test]
    fn continuation_keeps_session_and_new_chat_gets_new_id() {
        let turn1 = json!({"messages":[
            {"role":"system","content":"sys"},
            {"role":"user","content":"hi"}
        ]});
        let turn2 = json!({"messages":[
            {"role":"system","content":"sys"},
            {"role":"user","content":"hi"},
            {"role":"assistant","content":"hello"},
            {"role":"user","content":"again"}
        ]});
        let fresh = json!({"messages":[
            {"role":"system","content":"sys"},
            {"role":"user","content":"other"}
        ]});
        let sid1 = session_id_for(&conversation_key(&turn1));
        let sid2 = session_id_for(&conversation_key(&turn2));
        let sid3 = session_id_for(&conversation_key(&fresh));
        assert_eq!(sid1, sid2);
        assert_ne!(sid1, sid3);
        assert_eq!(uuid32_stable(&format!("chat:{}", conversation_key(&turn1))),
                   uuid32_stable(&format!("chat:{}", conversation_key(&turn2))));
    }

    #[test]
    fn reset_time_converts_beijing_midnight() {
        assert_eq!(reset_millis("2026-12-14 00:00:00"), Some(1797177600000));
    }

    #[test]
    fn chat_ids_look_like_uuid_v4() {
        let id = uuid32_stable("chat:abc");
        assert_eq!(id.len(), 32);
        assert!(id.chars().all(|ch| ch.is_ascii_hexdigit()));
        assert_eq!(&id[12..13], "4");
        assert!(matches!(&id[16..17], "8" | "9" | "a" | "b"));
        assert_eq!(id, uuid32_stable("chat:abc"));
    }

    #[test]
    fn session_ids_match_official_shape() {
        let id = session_id_for("abc");
        assert!(id.starts_with("ses_"));
        assert_eq!(id.len(), 30);
        let suffix = &id[4..];
        assert!(suffix[..12]
            .chars()
            .all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase()));
        assert!(suffix[12..].chars().all(|ch| ch.is_ascii_alphanumeric()));
        assert_eq!(id, session_id_for("abc"));
        assert_ne!(id, session_id_for("other"));
    }

    #[test]
    fn project_id_is_40_hex() {
        let id = project_id();
        assert_eq!(id.len(), 40);
        assert!(id.chars().all(|ch| ch.is_ascii_hexdigit()));
    }

    #[test]
    fn classify_emits_only_closed_error_class_kinds() {
        let token = classify(401, &json!({ "message": "token expired" }));
        assert_eq!(token["kind"], "token_expired");
        assert_eq!(token["message"], "token expired");

        let quota = classify(
            429,
            &json!({ "message": "slow down", "upstreamCode": 4291200, "resetAt": 1900000000000i64 }),
        );
        assert_eq!(quota["kind"], "quota_limited");
        assert_eq!(quota["status"], 429);
        assert_eq!(quota["message"], "slow down");
        assert_eq!(quota["reset_at"], 1900000000000i64);

        let blocked = classify(400, &json!({ "message": "blocked by content policy" }));
        assert_eq!(blocked["kind"], "content_blocked");
        assert_eq!(blocked["status"], 400);

        let transient = classify(503, &json!({ "message": "upstream down", "code": 503001 }));
        assert_eq!(transient["kind"], "fatal");
        assert_eq!(transient["status"], 503);
        assert_eq!(transient["upstream_code"], 503001);

        let unsupported = classify(451, &json!({ "message": "region blocked" }));
        assert_eq!(unsupported["kind"], "fatal");
        assert_eq!(unsupported["status"], 451);
    }
}
