//! 全部上游 HTTP 调用。请求只落在 `wasm.json` 声明的精确 origins 内。

use agent2api_wasm_sdk::{self as sdk, http, json, Error, Result, Value};

// 渠道约定：API 请求统一走官方 Windows PC 桌面渠道头（`base_headers`：`windows-client` +
// `1.31.1` + TodayDesktop UA，不带外网 Origin/Referer），不使用 Android 头。网页版前端不存在的 `/registry/devices` 不再调用，`X-Device-Id`
// 使用与网页版 localStorage 一致的本地稳定 `web_<uuid>`。

use crate::{errors, util, Region};

pub const MAX_RESPONSE: usize = 4 * 1024 * 1024;
/// Today 单条 canonical 消息请求体硬限。
pub const BODY_LIMIT: usize = 1024 * 1024;
const REQUEST_TIMEOUT_MS: u64 = 30_000;

pub struct Reply {
    pub status: u16,
    pub body: Value,
}

pub fn headers(region: Region, token: Option<&str>, device: &str, json_body: bool) -> Value {
    base_headers(
        region,
        token,
        device,
        json_body,
        crate::region::CLIENT_CAPABILITIES,
    )
}

pub fn model_headers(region: Region, token: &str, device: &str) -> Value {
    base_headers(
        region,
        Some(token),
        device,
        false,
        crate::region::MODEL_SERVICES_CAPABILITIES,
    )
}

fn base_headers(
    region: Region,
    token: Option<&str>,
    device: &str,
    json_body: bool,
    capabilities: &str,
) -> Value {
    // 官方 Windows PC 桌面渠道头（CDP 线上抓包逐字核对）：X-Client-Platform=windows-client、
    // X-App-Version=1.31.1、TodayDesktop UA，Origin/Referer 为本地回环域 http://today-desktop.localhost。
    let mut headers = json!({
        "accept": "application/json",
        "accept-language": region.accept_language(),
        "origin": crate::region::DESKTOP_ORIGIN,
        "referer": crate::region::DESKTOP_REFERER,
        "x-app-version": crate::region::APP_VERSION,
        "x-client-capabilities": capabilities,
        "x-client-platform": crate::region::CLIENT_PLATFORM,
        "x-device-id": device,
        "x-timezone": region.timezone(),
        "user-agent": crate::region::USER_AGENT
    });
    if let Some(token) = token.filter(|token| !token.is_empty()) {
        headers["authorization"] = json!(format!("Bearer {token}"));
    }
    if json_body {
        headers["content-type"] = json!("application/json");
    }
    headers
}

fn read(region: Region, response: http::Response, secrets: &[&str]) -> Result<Reply> {
    let status = response.status;
    let bytes = response
        .bytes(MAX_RESPONSE)
        .map_err(|error| errors::transport_error(error, region))?;
    let body = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => {
            let mut text = String::from_utf8_lossy(&bytes).to_string();
            for secret in secrets.iter().filter(|secret| !secret.is_empty()) {
                text = text.replace(secret, "[凭据已隐藏]");
            }
            json!({ "message": text.chars().take(4096).collect::<String>() })
        }
    };
    Ok(Reply { status, body })
}

/// 发送请求并读取 JSON；不判断业务成功，由 `ok` 统一判定。
pub fn request_raw(
    region: Region,
    method: &str,
    url: &str,
    headers: Value,
    body: Option<&Value>,
    secrets: &[&str],
) -> Result<Reply> {
    if let Some(body) = body {
        if http::json_exceeds(body, BODY_LIMIT)? {
            return Err(Error::http(
                413,
                format!("{} 请求正文超过 Today 单条消息 1 MiB 上限", region.label()),
            )
            .with_code("plugin_request_too_large"));
        }
    }
    let response = http::open_timeout(method, url, headers, body, REQUEST_TIMEOUT_MS)
        .map_err(|error| errors::transport_error(error, region))?;
    read(region, response, secrets)
}

pub fn ok(region: Region, reply: Reply, secrets: &[&str]) -> Result<Value> {
    if !(200..300).contains(&reply.status) || errors::business_error(&reply.body) {
        let status = if (400..600).contains(&reply.status) {
            reply.status
        } else {
            502
        };
        let mut error = errors::http_error(region, status, &reply.body);
        errors::redact(&mut error, secrets);
        return Err(error);
    }
    Ok(reply.body)
}

/// 面向 API 的 JSON 请求：自动附带客户端头、判定业务错误。
pub fn request_json(
    region: Region,
    method: &str,
    path: &str,
    token: &str,
    device: &str,
    body: Option<&Value>,
    model_services: bool,
) -> Result<Value> {
    let mut headers = if model_services {
        model_headers(region, token, device)
    } else {
        headers(region, Some(token), device, body.is_some())
    };
    if body.is_some() {
        headers["content-type"] = json!("application/json");
    }
    let reply = request_raw(region, method, &region.api(path), headers, body, &[token])?;
    ok(region, reply, &[token])
}

pub fn get(region: Region, path: &str, token: &str, device: &str) -> Result<Value> {
    request_json(region, "GET", path, token, device, None, false)
}

// ── 鉴权 ──────────────────────────────────────────────────────────────

/// Cookie → Bearer。国内站先 web 再 auth，国际站先 auth 再 web；
/// 401/403 继续尝试下一个地址，全部失败才判定 cookie 失效。
pub fn exchange_token(region: Region, cookie: &str) -> Result<(String, i64)> {
    let jar = cookie.trim();
    if jar.is_empty() || !jar.contains('=') {
        return Err(Error::http(400, "没有可用的会话 cookie").with_code(errors::CREDENTIAL_EXPIRED));
    }
    let body = json!({ "audience": region.audience(), "expiresIn": 3600 });
    let mut last: Option<Error> = None;
    for url in region.token_urls() {
        let headers = json!({
            "accept": "application/json",
            "content-type": "application/json",
            "accept-language": region.accept_language(),
            "origin": crate::region::DESKTOP_ORIGIN,
            "referer": crate::region::DESKTOP_REFERER,
            "user-agent": crate::region::USER_AGENT,
            "x-app-version": crate::region::APP_VERSION,
            "x-client-platform": crate::region::CLIENT_PLATFORM,
            "cookie": jar
        });
        let reply = match request_raw(region, "POST", &url, headers, Some(&body), &[jar]) {
            Ok(reply) => reply,
            Err(error) => {
                last = Some(error);
                continue;
            }
        };
        if matches!(reply.status, 401 | 403) {
            last = Some(
                Error::http(401, "会话 cookie 已失效，请重新登录")
                    .with_code(errors::CREDENTIAL_EXPIRED),
            );
            continue;
        }
        if !(200..300).contains(&reply.status) || errors::business_error(&reply.body) {
            let mut error = errors::http_error(
                region,
                if (400..600).contains(&reply.status) {
                    reply.status
                } else {
                    502
                },
                &reply.body,
            );
            errors::redact(&mut error, &[jar]);
            last = Some(error);
            continue;
        }
        let token = reply.body["token"]
            .as_str()
            .or_else(|| reply.body.pointer("/data/token").and_then(Value::as_str))
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .map(str::to_string);
        let Some(token) = token else {
            last =
                Some(Error::http(502, "Today AI 换票响应里没有 token").with_code("protocol_error"));
            continue;
        };
        let expires = reply.body["expiresAt"]
            .as_str()
            .or_else(|| {
                reply
                    .body
                    .pointer("/data/expiresAt")
                    .and_then(Value::as_str)
            })
            .and_then(util::rfc3339_ms)
            .or_else(|| util::jwt_expiry_ms(&token))
            .unwrap_or_else(|| sdk::now() + 3_600_000);
        return Ok((token, expires));
    }
    let mut error = last.unwrap_or_else(|| {
        Error::http(401, "Today AI 换取 token 失败").with_code(errors::CREDENTIAL_EXPIRED)
    });
    errors::redact(&mut error, &[jar]);
    if !errors::is_auth_failure(&error) && error.status == Some(502) {
        return Err(error);
    }
    Err(Error::http(401, "Today AI 会话 cookie 已失效，请重新登录")
        .with_code(errors::CREDENTIAL_EXPIRED))
}

fn auth_headers(region: Region) -> Value {
    json!({
        "accept": "application/json",
        "content-type": "application/json",
        "origin": region.web_base(),
        "referer": format!("{}/login", region.web_base()),
        "user-agent": crate::region::USER_AGENT
    })
}

fn otp_cookie(
    region: Region,
    reply: &Reply,
    response_headers: &[(String, String)],
) -> Result<String> {
    let mut cookie = util::cookie_from_headers(response_headers);
    if cookie.is_empty() {
        if let Some(token) = reply.body["token"]
            .as_str()
            .or_else(|| reply.body.pointer("/data/token").and_then(Value::as_str))
            .filter(|token| !token.is_empty())
        {
            cookie = format!("better-auth.session_token={token}");
        }
    }
    if cookie.is_empty() {
        return Err(Error::http(
            502,
            format!("{} 验证码已通过，但响应里没有会话 cookie", region.label()),
        )
        .with_code("protocol_error"));
    }
    Ok(cookie)
}

/// 面向 auth 域的登录请求；返回原始 Reply 与多值响应头。
fn auth_request(
    region: Region,
    path: &str,
    body: &Value,
    secret: &str,
) -> Result<(Reply, Vec<(String, String)>)> {
    let url = region.auth(path);
    if http::json_exceeds(body, 64 * 1024)? {
        return Err(Error::http(400, "登录请求格式无效"));
    }
    let response = http::open_timeout(
        "POST",
        &url,
        auth_headers(region),
        Some(body),
        REQUEST_TIMEOUT_MS,
    )
    .map_err(|error| errors::transport_error(error, region))?;
    let headers = response.headers_raw.clone();
    let reply = read(region, response, &[secret])?;
    Ok((reply, headers))
}

pub fn send_phone_otp(region: Region, phone: &str) -> Result<()> {
    let (reply, _) = auth_request(
        region,
        "/api/auth/phone-number/send-otp",
        &json!({ "phoneNumber": phone }),
        phone,
    )?;
    if reply.status == 429 {
        let mut error =
            Error::http(429, "验证码发送过于频繁，请稍后再试").with_code("sms_resend_wait");
        error.reset_at = Some(sdk::now() + 60_000);
        return Err(error);
    }
    ok(region, reply, &[phone]).map(|_| ())
}

pub fn verify_phone_otp(region: Region, phone: &str, code: &str) -> Result<String> {
    let (reply, headers) = auth_request(
        region,
        "/api/auth/phone-number/verify",
        &json!({ "phoneNumber": phone, "code": code }),
        code,
    )?;
    if reply.status >= 400 {
        let mut error = errors::http_error(region, reply.status, &reply.body);
        errors::redact(&mut error, &[phone, code]);
        if matches!(reply.status, 400 | 401 | 403 | 422) {
            error.code = Some("today_otp_rejected".into());
        }
        return Err(error);
    }
    otp_cookie(region, &reply, &headers)
}

pub fn send_email_otp(region: Region, email: &str) -> Result<()> {
    let (reply, _) = auth_request(
        region,
        "/api/auth/email-otp/send-verification-otp",
        &json!({ "email": email, "type": "sign-in" }),
        email,
    )?;
    if reply.status == 429 {
        let mut error =
            Error::http(429, "验证码发送过于频繁，请稍后再试").with_code("sms_resend_wait");
        error.reset_at = Some(sdk::now() + 60_000);
        return Err(error);
    }
    ok(region, reply, &[email]).map(|_| ())
}

pub fn verify_email_otp(region: Region, email: &str, otp: &str) -> Result<String> {
    let (reply, headers) = auth_request(
        region,
        "/api/auth/sign-in/email-otp",
        &json!({ "email": email, "otp": otp }),
        otp,
    )?;
    if reply.status >= 400 {
        let mut error = errors::http_error(region, reply.status, &reply.body);
        errors::redact(&mut error, &[email, otp]);
        if matches!(reply.status, 400 | 401 | 403 | 422) {
            error.code = Some("today_otp_rejected".into());
        }
        return Err(error);
    }
    otp_cookie(region, &reply, &headers)
}

// ── 账号 ──────────────────────────────────────────────────────────────

pub fn me(region: Region, token: &str, device: &str) -> Result<Value> {
    let payload = get(region, "/v1/users/me", token, device)?;
    Ok(if payload["data"].is_object() {
        payload["data"].clone()
    } else {
        payload
    })
}

// ── 套餐 / 额度 / 模型档位（官方桌面端与网页版共用接口） ───────────────────────────────

// 以下 `/v1/pricing/*` 与 `/v1/model-services/*` 均为官方桌面端内置前端与网页版实际调用的接口，
// 统一走 `base_headers`（官方 PC 桌面渠道头），
// 不再混用 Android 头，也不调用网页版没有的 `/registry/devices`。

pub fn pricing_status(region: Region, token: &str, device: &str) -> Result<Value> {
    let payload = get(region, "/v1/pricing/status", token, device)?;
    let data = &payload["data"];
    Ok(if data["status"].is_object() {
        data["status"].clone()
    } else {
        data.clone()
    })
}

pub fn pricing_resets(region: Region, token: &str, device: &str) -> Result<Value> {
    let payload = get(region, "/v1/pricing/resets", token, device)?;
    Ok(payload["data"].clone())
}

/// 模型目录：`GET /v1/model-services/catalog`（桌面端与网页版共用接口，统一走 PC 桌面渠道头）。
pub fn model_services_catalog(region: Region, token: &str, device: &str) -> Result<Value> {
    request_json(
        region,
        "GET",
        "/v1/model-services/catalog",
        token,
        device,
        None,
        true,
    )
}

pub fn model_services_selection(region: Region, token: &str, device: &str) -> Result<Value> {
    request_json(
        region,
        "GET",
        "/v1/model-services/selection",
        token,
        device,
        None,
        true,
    )
}

/// 上游当前真实选中的官方/自定义档位 optionId（`data.selection.optionId`）。
pub fn current_model_services_option(
    region: Region,
    token: &str,
    device: &str,
) -> Result<Option<String>> {
    let payload = model_services_selection(region, token, device)?;
    Ok(payload
        .pointer("/data/selection/optionId")
        .and_then(Value::as_str)
        .or_else(|| payload.pointer("/selection/optionId").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string))
}

/// 自定义模型配置列表，最多拉 5 页。
pub fn custom_model_configs(region: Region, token: &str, device: &str) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..5 {
        let path = match &cursor {
            Some(cursor) => format!(
                "/v1/model-services/custom-models/configs?limit=20&cursor={}",
                util::encode_uri_component(cursor)
            ),
            None => "/v1/model-services/custom-models/configs?limit=20".to_string(),
        };
        let payload = request_json(region, "GET", &path, token, device, None, true)?;
        let data = payload["data"].clone();
        if let Some(rows) = data["items"].as_array() {
            items.extend(rows.iter().cloned());
        }
        let next = data["paging"]["nextCursor"].as_str().map(str::to_string);
        if data["paging"]["hasMore"] != true {
            break;
        }
        match next {
            Some(next) if !next.is_empty() && cursor.as_deref() != Some(next.as_str()) => {
                cursor = Some(next)
            }
            _ => break,
        }
    }
    Ok(items)
}

/// Web 原生切档请求体（官方网页版 `select` 实现：`{optionId}`，自定义模型附 `providerId`，
/// 不带 App 特有的 `type: "official"`）。已在两站真实账号实测 200 生效。
fn selection_body(option_id: &str, provider_id: &str) -> Value {
    let mut body = json!({ "optionId": option_id });
    if !provider_id.is_empty() {
        body["providerId"] = json!(provider_id);
    }
    body
}

/// 切档：`PUT /v1/model-services/selection`（官方 PC 桌面渠道头 + `{optionId, providerId?}`）。
pub fn put_model_services_selection(
    region: Region,
    token: &str,
    device: &str,
    option_id: &str,
    provider_id: &str,
) -> Result<()> {
    let reply = request_json(
        region,
        "PUT",
        "/v1/model-services/selection",
        token,
        device,
        Some(&selection_body(option_id, provider_id)),
        true,
    )?;
    if let Some(returned) = reply
        .pointer("/data/selection/optionId")
        .and_then(Value::as_str)
        .or_else(|| reply.pointer("/selection/optionId").and_then(Value::as_str))
    {
        if !returned.trim().is_empty() && returned.trim() != option_id {
            return Err(Error::http(
                502,
                format!("上游模型切档未生效：期望 {option_id}，实际仍为 {returned}"),
            )
            .with_code("option_mismatch"));
        }
    }
    Ok(())
}

pub fn put_model_option(region: Region, token: &str, device: &str, option_id: &str) -> Result<()> {
    request_json(
        region,
        "PUT",
        "/v1/pricing/model-option",
        token,
        device,
        Some(&json!({ "optionId": option_id })),
        false,
    )
    .map(|_| ())
}

// ── 会话 ──────────────────────────────────────────────────────────────

#[derive(Debug)]
pub struct Accepted {
    pub conversation_id: String,
    pub thread_id: String,
    pub task_id: String,
}

/// 发送一条 canonical 消息：`conversation_id` 非空时追加到既有独立任务会话，
/// 否则以 `target: { type: "new_task", surface: "task_panel" }` 新建独立任务会话。
pub fn append_message(
    region: Region,
    token: &str,
    device: &str,
    client_message_id: &str,
    body: &Value,
    conversation_id: &str,
    task_id: &str,
) -> Result<Accepted> {
    let mut request = json!({ "clientMessageId": client_message_id, "body": body });
    if conversation_id.is_empty() {
        request["target"] = json!({ "type": "new_task", "surface": "task_panel" });
    } else {
        request["isMainChat"] = json!(false);
        request["conversationId"] = json!(conversation_id);
        if !task_id.is_empty() {
            request["taskId"] = json!(task_id);
        }
    }
    let payload = request_json(
        region,
        "POST",
        "/v1/messages",
        token,
        device,
        Some(&request),
        false,
    )?;
    accepted(&payload, conversation_id, task_id)
}

fn pick_text(values: &[Option<&str>]) -> Option<String> {
    values
        .iter()
        .copied()
        .flatten()
        .map(str::trim)
        .find(|value| !value.is_empty())
        .map(str::to_string)
}

/// 从 `POST /v1/messages` 响应提取会话/线程/任务标识。
/// 实测国内站 202 响应字段直接平铺在顶层（`threadId` / `taskId` / `conversationId` /
/// `canonicalMessage{...}`），部分场景则用 `{data: {...}}` 包裹，两种形状都兼容。
pub fn accepted(payload: &Value, known_conversation: &str, known_task: &str) -> Result<Accepted> {
    let data = if payload["data"].is_object() {
        &payload["data"]
    } else {
        payload
    };
    let canonical = &data["canonicalMessage"];
    let conversation_id = pick_text(&[
        data["conversationId"].as_str(),
        canonical["conversationId"].as_str(),
        data["message"]["conversationId"].as_str(),
        payload["conversationId"].as_str(),
        Some(known_conversation),
    ])
    .unwrap_or_default();
    let thread_id = pick_text(&[
        data["threadId"].as_str(),
        canonical["threadId"].as_str(),
        data["message"]["threadId"].as_str(),
        payload["threadId"].as_str(),
    ])
    .unwrap_or_default();
    if conversation_id.is_empty() {
        return Err(Error::http(
            502,
            "Today AI 未返回独立会话标识（conversationId），无法精确轮询回复",
        )
        .with_code("protocol_error"));
    }
    let task_id = pick_text(&[
        data["taskId"].as_str(),
        canonical["taskId"].as_str(),
        data["message"]["taskId"].as_str(),
        payload["taskId"].as_str(),
        Some(known_task),
    ])
    .unwrap_or_default();
    Ok(Accepted {
        conversation_id,
        thread_id,
        task_id,
    })
}

pub struct Page {
    pub items: Vec<Value>,
}

/// 历史读取；`after` 游标可能含 `+`/`=`，必须 URL 转义。
/// 有真实 `conversation_id` 时按会话查，否则拉主会话（`isMainChat=true`）。
pub fn history(
    region: Region,
    token: &str,
    device: &str,
    conversation_id: &str,
    after: Option<&str>,
    limit: usize,
) -> Result<Page> {
    let mut path = if conversation_id.is_empty() {
        format!("/v1/conversations/messages?isMainChat=true&limit={limit}")
    } else {
        format!(
            "/v1/conversations/messages?conversationId={}&limit={limit}",
            util::encode_uri_component(conversation_id)
        )
    };
    if let Some(after) = after.filter(|after| !after.is_empty()) {
        path.push_str("&after=");
        path.push_str(&util::encode_uri_component(after));
    }
    let payload = request_json(region, "GET", &path, token, device, None, false)?;
    let data = payload["data"].clone();
    let items = data["items"]
        .as_array()
        .or_else(|| data["messages"].as_array())
        .cloned()
        .unwrap_or_default();
    Ok(Page { items })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exchange_failures_only_end_in_credential_expired() {
        let error = exchange_token(Region::Cn, "").unwrap_err();
        assert_eq!(error.status, Some(400));
        let error = exchange_token(Region::Cn, "not-a-cookie").unwrap_err();
        assert_eq!(error.code.as_deref(), Some(errors::CREDENTIAL_EXPIRED));
    }

    #[test]
    fn history_path_escapes_cursor_and_conversation() {
        let region = Region::Cn;
        let cursor = "a+b=c/ d";
        let path = format!(
            "/v1/conversations/messages?conversationId={}&limit=50&after={}",
            util::encode_uri_component("conv/1"),
            util::encode_uri_component(cursor)
        );
        assert_eq!(
            region.api(&path),
            "https://api.todayai.cn/v1/conversations/messages?conversationId=conv%2F1&limit=50&after=a%2Bb%3Dc%2F%20d"
        );
    }

    #[test]
    fn api_headers_match_official_pc_desktop_identity() {
        let h = headers(Region::Cn, Some("tok"), "web_dev_1", true);
        assert_eq!(h["authorization"], "Bearer tok");
        assert_eq!(h["x-client-platform"], "windows-client");
        assert_eq!(h["x-app-version"], "1.31.1");
        assert_eq!(h["user-agent"], crate::region::USER_AGENT);
        assert_eq!(h["origin"], "http://today-desktop.localhost");
        assert_eq!(h["referer"], "http://today-desktop.localhost/");
        assert_eq!(h["x-device-id"], "web_dev_1");
        assert_eq!(h["content-type"], "application/json");
        assert!(h.get("X-User-Id").is_none());
        assert!(h.get("x-user-id").is_none());

        let mh = model_headers(Region::Cn, "tok", "web_dev_1");
        assert_eq!(mh["user-agent"], crate::region::USER_AGENT);
        assert_eq!(mh["x-client-platform"], "windows-client");
        assert!(mh["x-client-capabilities"]
            .as_str()
            .unwrap()
            .contains("pricing.model_options.v2"));
    }

    #[test]
    fn accepted_parses_cn_flat_202_response() {
        // 国内站实测 202 响应：字段平铺在顶层，无 data 外层包裹。
        let flat = accepted(
            &json!({
                "threadId": "th-1", "messageId": "m-1", "clientMessageId": "cm-1",
                "taskId": "task-1", "conversationId": "conv-1",
                "canonicalMessage": {
                    "id": "m-1", "conversationId": "conv-1", "threadId": "th-1", "taskId": "task-1"
                },
                "isDuplicate": false
            }),
            "",
            "",
        )
        .unwrap();
        assert_eq!(flat.conversation_id, "conv-1");
        assert_eq!(flat.thread_id, "th-1");
        assert_eq!(flat.task_id, "task-1");
    }

    #[test]
    fn accepted_handles_wrapped_payload_and_known_conversation() {
        let wrapped = accepted(
            &json!({"data":{"canonicalMessage":{"conversationId":"conv-2","taskId":"task-2"}}}),
            "",
            "",
        )
        .unwrap();
        assert_eq!(wrapped.conversation_id, "conv-2");
        assert_eq!(wrapped.task_id, "task-2");

        // 追加消息时已知会话，响应未回 conversationId：沿用已知会话，绝不把 threadId 当会话 ID。
        let reuse = accepted(
            &json!({"threadId":"th-9","taskId":"task-9"}),
            "conv-known",
            "task-known",
        )
        .unwrap();
        assert_eq!(reuse.conversation_id, "conv-known");
        assert_eq!(reuse.thread_id, "th-9");
        assert_eq!(reuse.task_id, "task-9");

        // 既无会话也无已知会话时明确报错，不回退到 threadId 冒充 conversationId。
        let err = accepted(&json!({"threadId":"th-only"}), "", "").unwrap_err();
        assert_eq!(err.status, Some(502));
    }

    #[test]
    fn selection_body_uses_web_native_option_id_without_type() {
        let official = selection_body("model.glm-5.4", "");
        assert_eq!(official["optionId"], "model.glm-5.4");
        assert_eq!(official.as_object().unwrap().len(), 1);
        assert!(official.get("type").is_none());

        let custom = selection_body("custom.x", "provider-1");
        assert_eq!(custom["optionId"], "custom.x");
        assert_eq!(custom["providerId"], "provider-1");
        assert_eq!(custom.as_object().unwrap().len(), 2);
        assert!(custom.get("type").is_none());
    }
}
