use crate::traits::{BrokerAdapter, BrokerError, CaptchaChallenge, SessionState};
use async_trait::async_trait;
use cheetah_core::{
    Account, ActiveOrder, ActiveOrderStatus, BrokerEndpointConfig, BrokerKind, BrokerProtocol,
    LatencyResult, OrderRequest, OrderResult, OrderSide, OrderValidity,
};
use chrono::Utc;
use reqwest::{header, redirect, Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::RwLock;
use std::time::{Duration, Instant};
use uuid::Uuid;

const CHALLENGE_TTL: Duration = Duration::from_secs(300);

#[derive(Debug, Serialize)]
struct GenericLoginPayload<'a> {
    username: &'a str,
    password: &'a str,
    captcha: Option<&'a str>,
}

#[derive(Debug, Deserialize)]
struct GenericLoginResponse {
    token: Option<String>,
    access_token: Option<String>,
    buying_power: Option<i64>,
    bourse_code: Option<String>,
    requires_captcha: Option<bool>,
    captcha_image: Option<String>,
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TadbirEnvelope<T> {
    #[serde(rename = "Data")]
    data: Option<T>,
    #[serde(rename = "IsSuccessfull")]
    is_successful: Option<bool>,
    #[serde(rename = "MessageDesc")]
    message_desc: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TadbirCaptchaData {
    #[serde(rename = "Captcha")]
    captcha: Option<String>,
    #[serde(rename = "CaptchaKey")]
    captcha_key: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TadbirLoginData {
    #[serde(rename = "UserName")]
    user_name: Option<String>,
    #[serde(rename = "Token")]
    token: Option<String>,
    #[serde(rename = "MustChangePasswordPeriodic")]
    must_change_password_periodic: Option<bool>,
    #[serde(rename = "MustChangePassword")]
    must_change_password: Option<bool>,
    #[serde(rename = "ActiveSms")]
    active_sms: Option<bool>,
    #[serde(rename = "ActiveOtp")]
    active_otp: Option<bool>,
    #[serde(rename = "PhoneNumber")]
    phone_number: Option<String>,
}

#[derive(Debug, Clone)]
struct PendingTadbirChallenge {
    captcha_key: Option<String>,
    otp_guid: Option<String>,
    contact_point: Option<String>,
    cookies: Vec<(String, String)>,
    created_at: Instant,
}

/// Deterministic queue/orderbook row estimation for dry-run testing.
pub fn compute_simulated_queue(order_id: &str, price: i64) -> (u8, u32, u32) {
    let mut hash: u32 = 2166136261;
    for b in order_id.as_bytes() {
        hash ^= *b as u32;
        hash = hash.wrapping_mul(16777619);
    }
    hash ^= (price as u32).wrapping_mul(2654435761);
    let row = ((hash % 5) + 1) as u8;
    let total = 80 + (hash % 420);
    let pos = 1 + ((hash >> 8) % total);
    (row, pos, total)
}

pub fn active_order_from_result(res: &OrderResult, symbol_name: &str) -> ActiveOrder {
    let oid = res
        .broker_order_id
        .clone()
        .unwrap_or_else(|| res.id.clone());
    let (row, pos, total) = compute_simulated_queue(&oid, res.price);
    ActiveOrder {
        order_id: oid,
        account_id: res.account_id.clone(),
        account_title: res.account_title.clone(),
        broker: res.broker,
        symbol_isin: res.symbol_isin.clone(),
        symbol_name: symbol_name.to_string(),
        side: res.side,
        price: res.price,
        quantity: res.quantity,
        filled_quantity: 0,
        order_book_row: Some(row),
        queue_position: Some(pos),
        queue_total: Some(total),
        status: if res.success {
            ActiveOrderStatus::Open
        } else {
            ActiveOrderStatus::Rejected
        },
        dry_run: res.dry_run,
        updated_at: Utc::now(),
    }
}

/// Builds protocol-specific order submission JSON for all 5 Iranian brokerage platform families.
pub fn build_order_payload(protocol: BrokerProtocol, order: &OrderRequest) -> Value {
    match protocol {
        BrokerProtocol::TadbirOnlinePlus => {
            let side_code = match order.side {
                OrderSide::Buy => 65,
                OrderSide::Sell => 66,
            };
            let validity_code = match order.validity {
                OrderValidity::Day => 74,
                OrderValidity::GoodTillCancel => 68,
                OrderValidity::FillAndKill => 69,
            };
            json!({
                "isin": order.symbol_isin,
                "orderSide": side_code,
                "orderCount": order.quantity,
                "orderPrice": order.price,
                "orderValidity": validity_code,
                "FinancialProviderId": 1,
                "IsSymbolCautionAgreement": true,
                "CautionAgreementSelected": true,
                "IsSymbolSepahAgreement": true,
                "SepahAgreementSelected": true,
                "shortSellIsEnabled": false
            })
        }
        BrokerProtocol::ExirRayan => {
            let side_str = match order.side {
                OrderSide::Buy => "SIDE_BUY",
                OrderSide::Sell => "SIDE_SELL",
            };
            let validity_str = match order.validity {
                OrderValidity::Day => "VALIDITY_TYPE_DAY",
                OrderValidity::GoodTillCancel => "VALIDITY_TYPE_GOOD_TILL_CANCEL",
                OrderValidity::FillAndKill => "VALIDITY_TYPE_FILL_AND_KILL",
            };
            json!({
                "insMaxLcode": order.symbol_isin,
                "side": side_str,
                "orderType": "ORDER_TYPE_LIMIT",
                "quantity": order.quantity,
                "price": order.price,
                "validityType": validity_str,
                "coreType": "c",
                "hasUnderCautionAgreement": true
            })
        }
        BrokerProtocol::MofidEasyTrader => {
            let side_num = match order.side {
                OrderSide::Buy => 0,
                OrderSide::Sell => 1,
            };
            let validity_code = match order.validity {
                OrderValidity::Day => 74,
                OrderValidity::GoodTillCancel => 68,
                OrderValidity::FillAndKill => 69,
            };
            json!({
                "symbolIsin": order.symbol_isin,
                "price": order.price,
                "quantity": order.quantity,
                "side": side_num,
                "validityType": validity_code,
                "orderFrom": 34
            })
        }
        BrokerProtocol::AgahAsa => {
            let side_num = match order.side {
                OrderSide::Buy => 1,
                OrderSide::Sell => 2,
            };
            let validity_num = match order.validity {
                OrderValidity::Day => 1,
                OrderValidity::GoodTillCancel => 2,
                OrderValidity::FillAndKill => 3,
            };
            json!({
                "isin": order.symbol_isin,
                "side": side_num,
                "price": order.price,
                "quantity": order.quantity,
                "validity": validity_num
            })
        }
        BrokerProtocol::GenericRest => {
            let side_str = match order.side {
                OrderSide::Buy => "BUY",
                OrderSide::Sell => "SELL",
            };
            json!({
                "isin": order.symbol_isin,
                "symbol": order.symbol_name,
                "side": side_str,
                "price": order.price,
                "quantity": order.quantity
            })
        }
    }
}

/// Builds protocol-specific order edit JSON.
pub fn build_edit_payload(
    protocol: BrokerProtocol,
    order_id: &str,
    new_price: i64,
    new_quantity: i64,
) -> Value {
    match protocol {
        BrokerProtocol::TadbirOnlinePlus => json!({
            "orderId": order_id,
            "orderPrice": new_price,
            "orderCount": new_quantity
        }),
        BrokerProtocol::ExirRayan => json!({
            "id": order_id,
            "price": new_price,
            "quantity": new_quantity
        }),
        BrokerProtocol::MofidEasyTrader | BrokerProtocol::AgahAsa | BrokerProtocol::GenericRest => {
            json!({
                "orderId": order_id,
                "order_id": order_id,
                "price": new_price,
                "quantity": new_quantity
            })
        }
    }
}

/// Extracts buying power across Tadbir, Exir, EasyTrader, and Agah response shapes.
pub fn parse_buying_power_value(v: &Value) -> Option<i64> {
    let keys = [
        "buyingPower",
        "BuyingPower",
        "RealPower",
        "realPower",
        "purchasePower",
        "PurchasePower",
        "AccountRemain",
        "remain",
        "Remain",
    ];
    for k in keys {
        if let Some(num) = v.get(k).and_then(|x| x.as_i64().or_else(|| x.as_f64().map(|f| f as i64))) {
            return Some(num);
        }
    }
    for wrapper in ["data", "Data", "result", "Result"] {
        if let Some(sub) = v.get(wrapper) {
            if let Some(found) = parse_buying_power_value(sub) {
                return Some(found);
            }
        }
    }
    None
}

/// Extracts active orders array across common Iranian OMS responses.
pub fn parse_active_orders_value(v: &Value, account: &Account) -> Vec<ActiveOrder> {
    let arr = v
        .as_array()
        .or_else(|| v.get("data").and_then(|x| x.as_array()))
        .or_else(|| v.get("Data").and_then(|x| x.as_array()))
        .or_else(|| v.get("orders").and_then(|x| x.as_array()))
        .or_else(|| v.get("items").and_then(|x| x.as_array()));
    let Some(items) = arr else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let oid = item
            .get("orderId")
            .or_else(|| item.get("order_id"))
            .or_else(|| item.get("id"))
            .and_then(|x| {
                x.as_str()
                    .map(str::to_string)
                    .or_else(|| x.as_i64().map(|n| n.to_string()))
            })
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let isin = item
            .get("isin")
            .or_else(|| item.get("insMaxLcode"))
            .or_else(|| item.get("symbolIsin"))
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let sym = item
            .get("symbol")
            .or_else(|| item.get("symbolName"))
            .and_then(|x| x.as_str())
            .unwrap_or(&isin)
            .to_string();
        let price = item
            .get("price")
            .or_else(|| item.get("orderPrice"))
            .and_then(|x| x.as_i64())
            .unwrap_or(0);
        let qty = item
            .get("quantity")
            .or_else(|| item.get("orderCount"))
            .and_then(|x| x.as_i64())
            .unwrap_or(0);
        let side = match item.get("side").or_else(|| item.get("orderSide")) {
            Some(s) if s.as_i64() == Some(66) || s.as_i64() == Some(2) || s.as_str() == Some("SIDE_SELL") => OrderSide::Sell,
            _ => OrderSide::Buy,
        };
        let row = item
            .get("orderBookRow")
            .or_else(|| item.get("row"))
            .and_then(|x| x.as_u64())
            .map(|n| n as u8);
        let pos = item
            .get("queuePosition")
            .or_else(|| item.get("rank"))
            .and_then(|x| x.as_u64())
            .map(|n| n as u32);
        let total = item
            .get("queueTotal")
            .and_then(|x| x.as_u64())
            .map(|n| n as u32);

        out.push(ActiveOrder {
            order_id: oid,
            account_id: account.id.clone(),
            account_title: account.title.clone(),
            broker: account.broker,
            symbol_isin: isin,
            symbol_name: sym,
            side,
            price,
            quantity: qty,
            filled_quantity: 0,
            order_book_row: row,
            queue_position: pos,
            queue_total: total,
            status: ActiveOrderStatus::Open,
            dry_run: false,
            updated_at: Utc::now(),
        });
    }
    out
}

pub struct HttpBrokerAdapter {
    kind: BrokerKind,
    config: RwLock<BrokerEndpointConfig>,
    client: Client,
    no_redirect_client: Client,
    pending_challenges: RwLock<HashMap<String, PendingTadbirChallenge>>,
}

impl HttpBrokerAdapter {
    pub fn new(config: BrokerEndpointConfig) -> Self {
        let timeout = Duration::from_millis(config.timeout_ms.max(1000));
        let ua = "Alchimist/0.5 (Clean-Room Desktop Client)";
        let client = Client::builder()
            .tcp_nodelay(true)
            .pool_max_idle_per_host(32)
            .timeout(timeout)
            .user_agent(ua)
            .build()
            .unwrap_or_else(|_| Client::new());
        let no_redirect_client = Client::builder()
            .redirect(redirect::Policy::none())
            .tcp_nodelay(true)
            .pool_max_idle_per_host(8)
            .timeout(timeout)
            .user_agent(ua)
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            kind: config.broker,
            config: RwLock::new(config),
            client,
            no_redirect_client,
            pending_challenges: RwLock::new(HashMap::new()),
        }
    }

    pub fn update_config(&self, next: BrokerEndpointConfig) {
        if let Ok(mut guard) = self.config.write() {
            *guard = next;
        }
    }

    pub fn config(&self) -> BrokerEndpointConfig {
        self.config
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| BrokerEndpointConfig::default_for(self.kind))
    }

    fn join_url(base: &str, path: &str) -> String {
        format!(
            "{}/{}",
            base.trim_end_matches('/'),
            path.trim_start_matches('/')
        )
    }

    fn effective_api_base(cfg: &BrokerEndpointConfig) -> Result<String, BrokerError> {
        let base_trimmed = cfg.base_url.trim().trim_end_matches('/');
        let default_base = cfg.broker.default_base_url().trim_end_matches('/');
        let default_api = cfg.broker.default_api_base_url().trim_end_matches('/');
        let cfg_api = cfg
            .api_base_url
            .as_deref()
            .map(|s| s.trim().trim_end_matches('/'))
            .filter(|s| !s.is_empty());

        let chosen = if base_trimmed.is_empty() {
            cfg_api.unwrap_or("")
        } else if base_trimmed == default_base {
            cfg_api.unwrap_or(base_trimmed)
        } else if let Some(api) = cfg_api {
            if api != default_api {
                api
            } else {
                base_trimmed
            }
        } else {
            base_trimmed
        };

        if chosen.is_empty() {
            return Err(BrokerError::AuthFailed(format!(
                "آدرس سرور کارگزاری {} تنظیم نشده است. {}",
                cfg.broker.display_name_fa(),
                cfg.broker.auth_notes_fa()
            )));
        }
        Ok(chosen.to_string())
    }

    fn effective_web_login_base(cfg: &BrokerEndpointConfig) -> Result<String, BrokerError> {
        let base_trimmed = cfg.base_url.trim().trim_end_matches('/');
        let default_base = cfg.broker.default_base_url().trim_end_matches('/');
        let default_web = cfg.broker.default_web_login_url().trim_end_matches('/');
        let cfg_web = cfg
            .web_login_url
            .as_deref()
            .map(|s| s.trim().trim_end_matches('/'))
            .filter(|s| !s.is_empty());

        let chosen = if base_trimmed.is_empty() {
            cfg_web.unwrap_or("")
        } else if base_trimmed == default_base {
            cfg_web.unwrap_or(base_trimmed)
        } else if let Some(web) = cfg_web {
            if web != default_web {
                web
            } else {
                base_trimmed
            }
        } else {
            base_trimmed
        };

        if chosen.is_empty() {
            return Err(BrokerError::AuthFailed(format!(
                "آدرس ورود تحت وب کارگزاری {} تنظیم نشده است. {}",
                cfg.broker.display_name_fa(),
                cfg.broker.auth_notes_fa()
            )));
        }
        Ok(chosen.to_string())
    }

    fn effective_tadbir_login_path(cfg: &BrokerEndpointConfig) -> &str {
        let p = cfg.login_path.trim();
        if p.is_empty() || p == "/api/v1/auth/login" {
            "/Web/V2/Authenticate/Login"
        } else {
            p
        }
    }

    fn effective_tadbir_captcha_path(cfg: &BrokerEndpointConfig) -> &str {
        let p = cfg.captcha_path.trim();
        if p.is_empty() {
            "/Web/V1/Authenticate/GetCaptchaImage/Captcha"
        } else {
            p
        }
    }

    fn effective_tadbir_otp_path(cfg: &BrokerEndpointConfig) -> &str {
        let p = cfg.otp_path.trim();
        if p.is_empty() {
            "/Web/V2/Authenticate/CheckOTP"
        } else {
            p
        }
    }

    fn effective_tadbir_set_cookie_path(cfg: &BrokerEndpointConfig) -> &str {
        let p = cfg.set_cookie_path.trim();
        if p.is_empty() {
            "/Account/SetCookie"
        } else {
            p
        }
    }

    fn strip_data_uri_prefix(raw: &str) -> String {
        let trimmed = raw.trim();
        if trimmed.to_ascii_lowercase().starts_with("data:") {
            if let Some((_, b64)) = trimmed.split_once(',') {
                return b64.trim().to_string();
            }
        }
        trimmed.to_string()
    }

    fn collect_set_cookies(headers: &header::HeaderMap, jar: &mut Vec<(String, String)>) {
        for val in headers.get_all(header::SET_COOKIE) {
            if let Ok(raw) = val.to_str() {
                let first_pair = raw.split(';').next().unwrap_or("").trim();
                if let Some((name, value)) = first_pair.split_once('=') {
                    let name = name.trim();
                    let value = value.trim();
                    if !name.is_empty() {
                        if let Some(existing) = jar.iter_mut().find(|(k, _)| k == name) {
                            existing.1 = value.to_string();
                        } else {
                            jar.push((name.to_string(), value.to_string()));
                        }
                    }
                }
            }
        }
    }

    fn format_cookie_header(jar: &[(String, String)]) -> Option<String> {
        if jar.is_empty() {
            None
        } else {
            let joined: Vec<String> = jar.iter().map(|(k, v)| format!("{k}={v}")).collect();
            Some(joined.join("; "))
        }
    }

    fn is_oidc_or_spa(kind: BrokerKind) -> bool {
        matches!(
            kind,
            BrokerKind::MofidEasyTrader
                | BrokerKind::MofidTitan
                | BrokerKind::AgahWeb
                | BrokerKind::AgahOld
                | BrokerKind::FarabiHelium
                | BrokerKind::NahayatNeoTrader
                | BrokerKind::NahayatNahaRokh
                | BrokerKind::BidarTrader
        )
    }

    fn is_html_response(content_type: Option<&str>, body: &str) -> bool {
        if let Some(ct) = content_type {
            let lower = ct.to_ascii_lowercase();
            if lower.contains("text/html") || lower.contains("application/xhtml") {
                return true;
            }
        }
        let trimmed = body.trim_start();
        let lower_prefix: String = trimmed.chars().take(32).collect::<String>().to_ascii_lowercase();
        lower_prefix.starts_with("<!doctype")
            || lower_prefix.starts_with("<html")
            || lower_prefix.starts_with("<head")
            || lower_prefix.starts_with("<body")
    }

    fn extract_html_title(body: &str) -> Option<String> {
        let lower = body.to_ascii_lowercase();
        let start_tag = lower.find("<title")?;
        let gt_offset = lower[start_tag..].find('>')?;
        let content_start = start_tag + gt_offset + 1;
        let end_rel = lower[content_start..].find("</title>")?;
        let raw_title = body.get(content_start..content_start + end_rel)?.trim();
        let collapsed: String = raw_title.split_whitespace().collect::<Vec<_>>().join(" ");
        if collapsed.is_empty() {
            None
        } else {
            Some(collapsed)
        }
    }

    fn strip_html_tags(body: &str) -> String {
        let mut out = String::with_capacity(body.len().min(512));
        let mut in_tag = false;
        for ch in body.chars() {
            match ch {
                '<' => in_tag = true,
                '>' => {
                    in_tag = false;
                    out.push(' ');
                }
                _ if !in_tag => out.push(ch),
                _ => {}
            }
            if out.chars().count() >= 512 {
                break;
            }
        }
        out.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn clean_excerpt(body: &str, max_chars: usize) -> String {
        let title = Self::extract_html_title(body);
        let plain = Self::strip_html_tags(body);
        let combined = match title {
            Some(t) if !plain.is_empty() && plain != t => format!("{t}: {plain}"),
            Some(t) => t,
            None => plain,
        };
        combined.chars().take(max_chars).collect()
    }

    fn format_http_diagnostic(
        kind: BrokerKind,
        url: &str,
        status: StatusCode,
        content_type: Option<&str>,
        body: &str,
    ) -> String {
        let ct = content_type.unwrap_or("نامشخص");
        let excerpt = Self::clean_excerpt(body, 160);
        let mut msg = format!("HTTP {} از {} (نوع پاسخ: {})", status.as_u16(), url, ct);
        if !excerpt.is_empty() {
            msg.push_str(&format!(" — {excerpt}"));
        }
        if Self::is_oidc_or_spa(kind) {
            msg.push_str(
                " | راهنما: این کارگزاری از ورود مبتنی بر مرورگر/SSO (OIDC/SPA) استفاده می‌کند؛ لطفا از دکمه «ورود واقعی (مرورگر)» استفاده کنید.",
            );
        } else if kind.requires_custom_portal_url() {
            msg.push_str(
                " | راهنما: لطفا آدرس دقیق پرتال کارگزاری خود را در تنظیمات وارد کرده یا از دکمه «ورود واقعی (مرورگر)» استفاده کنید.",
            );
        } else {
            msg.push_str(&format!(" | {}", kind.auth_notes_fa()));
        }
        msg
    }

    fn extract_explicit_success(v: &Value) -> Option<bool> {
        let keys = [
            "success",
            "IsSuccessfull",
            "isSuccessfull",
            "isSuccessful",
            "isSuccess",
            "succeeded",
            "ok",
        ];
        for k in keys {
            if let Some(b) = v.get(k).and_then(|x| x.as_bool()) {
                return Some(b);
            }
        }
        for wrapper in ["data", "Data", "result", "Result"] {
            if let Some(sub) = v.get(wrapper) {
                if let Some(found) = Self::extract_explicit_success(sub) {
                    return Some(found);
                }
            }
        }
        None
    }

    fn extract_order_id(v: &Value) -> Option<String> {
        let keys = ["order_id", "orderId", "OrderId", "id", "Id"];
        for k in keys {
            if let Some(val) = v.get(k) {
                if let Some(s) = val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    return Some(s.to_string());
                }
                if let Some(n) = val.as_i64() {
                    return Some(n.to_string());
                }
            }
        }
        for wrapper in ["data", "Data", "result", "Result"] {
            if let Some(sub) = v.get(wrapper) {
                if let Some(found) = Self::extract_order_id(sub) {
                    return Some(found);
                }
            }
        }
        None
    }

    fn extract_message(v: &Value) -> Option<String> {
        let keys = [
            "MessageDesc",
            "messageDesc",
            "message",
            "Message",
            "error",
            "ErrorMessage",
        ];
        for k in keys {
            if let Some(s) = v.get(k).and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                return Some(s.to_string());
            }
        }
        for wrapper in ["data", "Data", "result", "Result"] {
            if let Some(sub) = v.get(wrapper) {
                if let Some(found) = Self::extract_message(sub) {
                    return Some(found);
                }
            }
        }
        None
    }

    fn parse_custom_header(raw: &str) -> Option<(&str, &str)> {
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("bearer ")
            || lower.starts_with("basicauthentication ")
            || lower.starts_with("basic ")
        {
            return None;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim();
            if !key.is_empty()
                && !key.contains(' ')
                && !key.eq_ignore_ascii_case("http")
                && !key.eq_ignore_ascii_case("https")
            {
                return Some((key, v.trim()));
            }
        }
        None
    }

    fn merge_cookie_headers(primary: Option<&str>, secondary: Option<&str>) -> Option<String> {
        let mut pairs: Vec<(String, String)> = Vec::new();
        for raw in [primary, secondary].into_iter().flatten() {
            for part in raw.split(';') {
                let trimmed = part.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Some((k, v)) = trimmed.split_once('=') {
                    let name = k.trim();
                    if name.is_empty() {
                        continue;
                    }
                    let pair = format!("{name}={}", v.trim());
                    if let Some(existing) = pairs.iter_mut().find(|(ek, _)| ek == name) {
                        existing.1 = pair;
                    } else {
                        pairs.push((name.to_string(), pair));
                    }
                } else if !pairs.iter().any(|(_, ev)| ev == trimmed) {
                    pairs.push((String::new(), trimmed.to_string()));
                }
            }
        }
        if pairs.is_empty() {
            None
        } else {
            Some(
                pairs
                    .into_iter()
                    .map(|(_, p)| p)
                    .collect::<Vec<_>>()
                    .join("; "),
            )
        }
    }

    fn attach_token_header(
        req: reqwest::RequestBuilder,
        protocol: BrokerProtocol,
        raw: &str,
        allow_header_split: bool,
    ) -> reqwest::RequestBuilder {
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("bearer ")
            || lower.starts_with("basicauthentication ")
            || lower.starts_with("basic ")
        {
            return req.header("Authorization", trimmed);
        }
        if allow_header_split {
            if let Some((key, val)) = Self::parse_custom_header(trimmed) {
                return req.header(key, val);
            }
        }
        match protocol {
            BrokerProtocol::TadbirOnlinePlus => {
                req.header("Authorization", format!("BasicAuthentication {trimmed}"))
            }
            _ => req.bearer_auth(trimmed),
        }
    }

    fn apply_auth(
        &self,
        mut req: reqwest::RequestBuilder,
        cfg: &BrokerEndpointConfig,
        session: &SessionState,
    ) -> reqwest::RequestBuilder {
        let base = Self::effective_api_base(cfg)
            .unwrap_or_else(|_| cfg.base_url.trim_end_matches('/').to_string());
        if !base.is_empty() {
            req = req
                .header("Origin", &base)
                .header("Referer", format!("{base}/"));
        }

        if cfg.protocol == BrokerProtocol::TadbirOnlinePlus {
            req = req.header("X-Requested-With", "XMLHttpRequest");
        }

        let base_cookie = session
            .cookie_header
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| cfg.cookie_header.as_deref().filter(|s| !s.trim().is_empty()));

        let custom_auth = cfg
            .custom_auth_header
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let custom_cookie = custom_auth.and_then(|raw| {
            Self::parse_custom_header(raw)
                .and_then(|(k, v)| k.eq_ignore_ascii_case("cookie").then_some(v))
        });

        if let Some(merged_cookie) = Self::merge_cookie_headers(base_cookie, custom_cookie) {
            req = req.header("Cookie", merged_cookie);
        }

        let active_token = session.token.trim();
        if !active_token.is_empty() && !active_token.starts_with("dry-token-") {
            return Self::attach_token_header(req, cfg.protocol, active_token, false);
        }

        if let Some(custom) = custom_auth {
            if custom_cookie.is_none() {
                return Self::attach_token_header(req, cfg.protocol, custom, true);
            }
        }

        req
    }

    fn get_pending_challenge(&self, account_id: &str) -> Option<PendingTadbirChallenge> {
        let guard = self.pending_challenges.read().ok()?;
        let item = guard.get(account_id)?;
        if item.created_at.elapsed() <= CHALLENGE_TTL {
            Some(item.clone())
        } else {
            None
        }
    }

    fn set_pending_challenge(&self, account_id: &str, challenge: PendingTadbirChallenge) {
        if let Ok(mut guard) = self.pending_challenges.write() {
            guard.insert(account_id.to_string(), challenge);
        }
    }

    fn clear_pending_challenge(&self, account_id: &str) {
        if let Ok(mut guard) = self.pending_challenges.write() {
            guard.remove(account_id);
        }
    }

    async fn fetch_tadbir_captcha_internal(
        &self,
        api_base: &str,
        cfg: &BrokerEndpointConfig,
        cookies: &mut Vec<(String, String)>,
    ) -> Result<(String, String), BrokerError> {
        let captcha_url = Self::join_url(api_base, Self::effective_tadbir_captcha_path(cfg));
        let mut req = self
            .client
            .get(&captcha_url)
            .header("Origin", api_base)
            .header("Referer", format!("{api_base}/"))
            .header("X-Requested-With", "XMLHttpRequest");
        if let Some(cookie_str) = Self::format_cookie_header(cookies) {
            req = req.header("Cookie", cookie_str);
        }

        let resp = req.send().await.map_err(|err| {
            BrokerError::AuthFailed(format!(
                "خطا در دریافت کپچا از {captcha_url}: {err} — {}",
                self.kind.auth_notes_fa()
            ))
        })?;
        let status = resp.status();
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        Self::collect_set_cookies(resp.headers(), cookies);
        let body = resp.text().await.unwrap_or_default();

        if !status.is_success() || Self::is_html_response(ct.as_deref(), &body) {
            return Err(BrokerError::AuthFailed(Self::format_http_diagnostic(
                self.kind,
                &captcha_url,
                status,
                ct.as_deref(),
                &body,
            )));
        }

        let env: TadbirEnvelope<TadbirCaptchaData> = serde_json::from_str(&body).map_err(|e| {
            BrokerError::Protocol(format!(
                "پاسخ غیرمنتظره دریافت کپچا از {captcha_url}: {e}"
            ))
        })?;
        if env.is_successful == Some(false) {
            return Err(BrokerError::AuthFailed(
                env.message_desc
                    .unwrap_or_else(|| "دریافت تصویر کپچا از سرور تدبیر ناموفق بود".into()),
            ));
        }
        let data = env.data.ok_or_else(|| {
            BrokerError::Protocol(format!("فیلد Data در پاسخ کپچای {captcha_url} وجود ندارد"))
        })?;
        let raw_img = data.captcha.unwrap_or_default();
        let key = data.captcha_key.unwrap_or_default();
        if raw_img.trim().is_empty() || key.trim().is_empty() {
            return Err(BrokerError::Protocol(
                "اطلاعات کپچا یا CaptchaKey از سرور تدبیر خالی است".into(),
            ));
        }
        Ok((Self::strip_data_uri_prefix(&raw_img), key))
    }

    async fn complete_tadbir_set_cookie(
        &self,
        web_base: &str,
        cfg: &BrokerEndpointConfig,
        account: &Account,
        data: &TadbirLoginData,
        token: &str,
        cookies: &mut Vec<(String, String)>,
    ) -> Result<SessionState, BrokerError> {
        let set_cookie_url = Self::join_url(web_base, Self::effective_tadbir_set_cookie_path(cfg));
        let mut req = self
            .no_redirect_client
            .post(&set_cookie_url)
            .header("Origin", web_base)
            .header("Referer", format!("{web_base}/"))
            .header("Content-Type", "application/json")
            .json(&json!({
                "UserName": data.user_name.as_deref().unwrap_or(&account.username),
                "Token": token,
                "MustChangePasswordPeriodic": data.must_change_password_periodic.unwrap_or(false),
            }));
        if let Some(cookie_str) = Self::format_cookie_header(cookies) {
            req = req.header("Cookie", cookie_str);
        }

        if let Ok(resp) = req.send().await {
            let status = resp.status();
            Self::collect_set_cookies(resp.headers(), cookies);
            if status.is_server_error() {
                let ct = resp
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                let body = resp.text().await.unwrap_or_default();
                return Err(BrokerError::Protocol(Self::format_http_diagnostic(
                    self.kind,
                    &set_cookie_url,
                    status,
                    ct.as_deref(),
                    &body,
                )));
            }
        }

        self.clear_pending_challenge(&account.id);
        Ok(SessionState {
            account_id: account.id.clone(),
            broker: self.kind,
            token: token.to_string(),
            cookie_header: Self::format_cookie_header(cookies),
            buying_power: account.buying_power,
            bourse_code: account.bourse_code.clone(),
            logged_in_at: Utc::now(),
            dry_run: false,
        })
    }

    async fn login_tadbir(
        &self,
        account: &Account,
        cfg: &BrokerEndpointConfig,
        manual_captcha: Option<&str>,
    ) -> Result<SessionState, BrokerError> {
        let api_base = Self::effective_api_base(cfg)?;
        let web_base = Self::effective_web_login_base(cfg)?;
        let manual_captcha = manual_captcha.map(str::trim).filter(|s| !s.is_empty());

        let pending = self.get_pending_challenge(&account.id);
        let mut cookies = pending
            .as_ref()
            .map(|p| p.cookies.clone())
            .unwrap_or_default();
        let mut captcha_key = pending.as_ref().and_then(|p| p.captcha_key.clone());

        if manual_captcha.is_none() {
            let failed_ip_url =
                Self::join_url(&api_base, "/Web/V2/Authenticate/GetFailedLoginIpAddress");
            let mut req = self
                .client
                .get(&failed_ip_url)
                .header("Origin", &api_base)
                .header("Referer", format!("{api_base}/"))
                .header("X-Requested-With", "XMLHttpRequest");
            if let Some(cookie_str) = Self::format_cookie_header(&cookies) {
                req = req.header("Cookie", cookie_str);
            }
            if let Ok(resp) = req.send().await {
                let status = resp.status();
                let ct = resp
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                Self::collect_set_cookies(resp.headers(), &mut cookies);
                let body = resp.text().await.unwrap_or_default();
                if status.is_success() && !Self::is_html_response(ct.as_deref(), &body) {
                    if let Ok(env) = serde_json::from_str::<TadbirEnvelope<bool>>(&body) {
                        if env.data == Some(true) {
                            let (img, ck) = self
                                .fetch_tadbir_captcha_internal(&api_base, cfg, &mut cookies)
                                .await?;
                            self.set_pending_challenge(
                                &account.id,
                                PendingTadbirChallenge {
                                    captcha_key: Some(ck),
                                    otp_guid: None,
                                    contact_point: None,
                                    cookies,
                                    created_at: Instant::now(),
                                },
                            );
                            return Err(BrokerError::CaptchaRequired {
                                captcha_image_base64: Some(img),
                                detail: "برای ورود به کارگزاری لطفا کد امنیتی (کپچا) را وارد کنید".into(),
                            });
                        }
                    }
                }
            }
        } else if captcha_key.is_none() {
            let (img, ck) = self
                .fetch_tadbir_captcha_internal(&api_base, cfg, &mut cookies)
                .await?;
            self.set_pending_challenge(
                &account.id,
                PendingTadbirChallenge {
                    captcha_key: Some(ck),
                    otp_guid: None,
                    contact_point: None,
                    cookies,
                    created_at: Instant::now(),
                },
            );
            return Err(BrokerError::CaptchaRequired {
                captcha_image_base64: Some(img),
                detail: "کد امنیتی قبلی منقضی شده است؛ لطفا کد جدید را وارد کنید".into(),
            });
        }

        let login_url = Self::join_url(&api_base, Self::effective_tadbir_login_path(cfg));
        let mut payload = json!({
            "UserName": account.username,
            "Password": account.password,
        });
        if let (Some(cap), Some(ck)) = (manual_captcha, captcha_key.as_deref()) {
            payload["Captcha"] = json!(cap);
            payload["CaptchaKey"] = json!(ck);
        }

        let mut req = self
            .client
            .post(&login_url)
            .header("Origin", &api_base)
            .header("Referer", format!("{api_base}/"))
            .header("X-Requested-With", "XMLHttpRequest")
            .json(&payload);
        if let Some(cookie_str) = Self::format_cookie_header(&cookies) {
            req = req.header("Cookie", cookie_str);
        }

        let resp = req.send().await.map_err(|err| {
            BrokerError::AuthFailed(format!(
                "خطا در اتصال به {login_url}: {err} — {}",
                self.kind.auth_notes_fa()
            ))
        })?;
        let status = resp.status();
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        Self::collect_set_cookies(resp.headers(), &mut cookies);
        let body = resp.text().await.unwrap_or_default();

        if !status.is_success() || Self::is_html_response(ct.as_deref(), &body) {
            return Err(BrokerError::AuthFailed(Self::format_http_diagnostic(
                self.kind,
                &login_url,
                status,
                ct.as_deref(),
                &body,
            )));
        }

        let env: TadbirEnvelope<TadbirLoginData> = serde_json::from_str(&body).map_err(|e| {
            BrokerError::Protocol(format!(
                "پاسخ غیرJSON از {login_url}: {e} — {}",
                Self::clean_excerpt(&body, 140)
            ))
        })?;

        if env.is_successful == Some(false) || env.data.is_none() {
            let detail = env
                .message_desc
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "ورود در سرور تدبیر ناموفق بود".into());
            let lower_detail = detail.to_ascii_lowercase();
            let is_captcha_challenge = lower_detail.contains("captcha")
                || detail.contains("کپچا")
                || detail.contains("کد امنیتی")
                || detail.contains("تصویر امنیتی");
            if is_captcha_challenge {
                if let Ok((img, new_ck)) = self
                    .fetch_tadbir_captcha_internal(&api_base, cfg, &mut cookies)
                    .await
                {
                    self.set_pending_challenge(
                        &account.id,
                        PendingTadbirChallenge {
                            captcha_key: Some(new_ck),
                            otp_guid: None,
                            contact_point: None,
                            cookies,
                            created_at: Instant::now(),
                        },
                    );
                    return Err(BrokerError::CaptchaRequired {
                        captcha_image_base64: Some(img),
                        detail,
                    });
                }
            }
            return Err(BrokerError::AuthFailed(format!(
                "{detail} (آدرس: {login_url})"
            )));
        }

        let data = env.data.expect("checked above");
        if data.must_change_password == Some(true) {
            return Err(BrokerError::AuthFailed(
                "کارگزاری تغییر کلمه عبور اجباری درخواست کرده است؛ لطفا از «ورود واقعی (مرورگر)» استفاده کنید.".into(),
            ));
        }

        let token = data
            .token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| BrokerError::AuthFailed("توکن نشست در پاسخ ورود تدبیر یافت نشد".into()))?
            .to_string();

        let active_sms = data.active_sms.unwrap_or(false);
        let active_otp = data.active_otp.unwrap_or(false);
        if active_sms || active_otp {
            let contact_point = if active_sms { "activesms" } else { "activeotp" };
            if active_otp && captcha_key.is_none() {
                if let Ok((_, silent_ck)) = self
                    .fetch_tadbir_captcha_internal(&api_base, cfg, &mut cookies)
                    .await
                {
                    captcha_key = Some(silent_ck);
                }
            }
            let dest = data.phone_number.clone();
            let detail = match dest.as_deref() {
                Some(phone) if !phone.trim().is_empty() => {
                    format!("کد تایید دو مرحله‌ای به {phone} ارسال شد")
                }
                _ => "لطفا کد تایید دو مرحله‌ای (OTP/پیامک) را وارد کنید".to_string(),
            };
            self.set_pending_challenge(
                &account.id,
                PendingTadbirChallenge {
                    captcha_key,
                    otp_guid: Some(token),
                    contact_point: Some(contact_point.to_string()),
                    cookies,
                    created_at: Instant::now(),
                },
            );
            return Err(BrokerError::OtpRequired {
                contact_point: contact_point.to_string(),
                destination: dest,
                detail,
            });
        }

        self.complete_tadbir_set_cookie(&web_base, cfg, account, &data, &token, &mut cookies)
            .await
    }
}

#[async_trait]
impl BrokerAdapter for HttpBrokerAdapter {
    fn kind(&self) -> BrokerKind {
        self.kind
    }

    async fn login(
        &self,
        account: &Account,
        manual_captcha: Option<&str>,
    ) -> Result<SessionState, BrokerError> {
        let cfg = self.config();
        let has_manual_session = !cfg.dry_run
            && (cfg
                .custom_auth_header
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
                || cfg
                    .cookie_header
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty()));

        if !has_manual_session
            && (account.username.trim().is_empty() || account.password.trim().is_empty())
        {
            return Err(BrokerError::AuthFailed(
                "نام کاربری و کلمه عبور هر دو الزامی هستند".into(),
            ));
        }

        if cfg.dry_run {
            let bp = if account.buying_power > 0 {
                account.buying_power
            } else {
                250_000_000
            };
            return Ok(SessionState {
                account_id: account.id.clone(),
                broker: self.kind,
                token: format!("dry-token-{}", Uuid::new_v4()),
                cookie_header: None,
                buying_power: bp,
                bourse_code: account
                    .bourse_code
                    .clone()
                    .or_else(|| Some("DRY-1001".to_string())),
                logged_in_at: Utc::now(),
                dry_run: true,
            });
        }

        if has_manual_session {
            let (manual_token, custom_cookie) = match cfg
                .custom_auth_header
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(raw) => match Self::parse_custom_header(raw) {
                    Some((k, v)) if k.eq_ignore_ascii_case("cookie") => {
                        (String::new(), Some(v.to_string()))
                    }
                    Some((k, v)) if k.eq_ignore_ascii_case("authorization") => {
                        (v.to_string(), None)
                    }
                    Some(_) => (String::new(), None),
                    None => (raw.to_string(), None),
                },
                None => (String::new(), None),
            };
            let merged_cookie = Self::merge_cookie_headers(
                cfg.cookie_header.as_deref(),
                custom_cookie.as_deref(),
            );
            let sess = SessionState {
                account_id: account.id.clone(),
                broker: self.kind,
                token: manual_token,
                cookie_header: merged_cookie,
                buying_power: account.buying_power,
                bourse_code: account.bourse_code.clone(),
                logged_in_at: Utc::now(),
                dry_run: false,
            };
            let bp = self.fetch_buying_power(&sess).await?;
            return Ok(SessionState {
                buying_power: bp,
                ..sess
            });
        }

        if cfg.protocol == BrokerProtocol::TadbirOnlinePlus {
            return self.login_tadbir(account, &cfg, manual_captcha).await;
        }

        let api_base = Self::effective_api_base(&cfg)?;
        let url = Self::join_url(&api_base, &cfg.login_path);
        let resp = self
            .client
            .post(&url)
            .header("Origin", &api_base)
            .header("Referer", format!("{api_base}/"))
            .json(&GenericLoginPayload {
                username: &account.username,
                password: &account.password,
                captcha: manual_captcha,
            })
            .send()
            .await
            .map_err(|err| {
                BrokerError::AuthFailed(format!(
                    "خطا در اتصال به {url}: {err} — {}",
                    self.kind.auth_notes_fa()
                ))
            })?;

        let status = resp.status();
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let mut cookies = Vec::new();
        Self::collect_set_cookies(resp.headers(), &mut cookies);
        let text = resp.text().await.unwrap_or_default();

        if !status.is_success() || Self::is_html_response(ct.as_deref(), &text) {
            return Err(BrokerError::AuthFailed(Self::format_http_diagnostic(
                self.kind,
                &url,
                status,
                ct.as_deref(),
                &text,
            )));
        }

        let parsed: GenericLoginResponse = serde_json::from_str(&text).map_err(|e| {
            BrokerError::Protocol(format!(
                "پاسخ غیرJSON از {url}: {e} — {}",
                Self::clean_excerpt(&text, 140)
            ))
        })?;

        if parsed.requires_captcha.unwrap_or(false) && manual_captcha.is_none() {
            return Err(BrokerError::CaptchaRequired {
                captcha_image_base64: parsed
                    .captcha_image
                    .map(|img| Self::strip_data_uri_prefix(&img)),
                detail: parsed
                    .message
                    .unwrap_or_else(|| "ورود به این کارگزاری نیازمند کد امنیتی است".into()),
            });
        }

        let token = parsed
            .token
            .or(parsed.access_token)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                BrokerError::AuthFailed(format!(
                    "توکن نشست در پاسخ {url} یافت نشد — {}",
                    self.kind.auth_notes_fa()
                ))
            })?;

        Ok(SessionState {
            account_id: account.id.clone(),
            broker: self.kind,
            token,
            cookie_header: Self::format_cookie_header(&cookies),
            buying_power: parsed.buying_power.unwrap_or(account.buying_power),
            bourse_code: parsed.bourse_code.or_else(|| account.bourse_code.clone()),
            logged_in_at: Utc::now(),
            dry_run: false,
        })
    }

    async fn fetch_captcha(&self, account_id: &str) -> Result<CaptchaChallenge, BrokerError> {
        let cfg = self.config();
        if cfg.protocol != BrokerProtocol::TadbirOnlinePlus {
            return Err(BrokerError::UnsupportedBroker);
        }
        let api_base = Self::effective_api_base(&cfg)?;
        let mut cookies = self
            .get_pending_challenge(account_id)
            .map(|p| p.cookies)
            .unwrap_or_default();
        let (img, ck) = self
            .fetch_tadbir_captcha_internal(&api_base, &cfg, &mut cookies)
            .await?;
        self.set_pending_challenge(
            account_id,
            PendingTadbirChallenge {
                captcha_key: Some(ck),
                otp_guid: None,
                contact_point: None,
                cookies,
                created_at: Instant::now(),
            },
        );
        Ok(CaptchaChallenge {
            captcha_image_base64: img,
            detail: "کد امنیتی جدید از کارگزاری دریافت شد".into(),
        })
    }

    async fn submit_otp(
        &self,
        account: &Account,
        otp_code: &str,
    ) -> Result<SessionState, BrokerError> {
        let cfg = self.config();
        if cfg.protocol != BrokerProtocol::TadbirOnlinePlus {
            return Err(BrokerError::UnsupportedBroker);
        }
        let otp_trimmed = otp_code.trim();
        if otp_trimmed.is_empty() {
            return Err(BrokerError::AuthFailed("کد تایید (OTP) خالی است".into()));
        }
        let pending = self.get_pending_challenge(&account.id).ok_or_else(|| {
            BrokerError::AuthFailed(
                "نشست کد تایید یافت نشد یا منقضی شده است؛ لطفا دوباره وارد شوید".into(),
            )
        })?;
        let otp_guid = pending.otp_guid.clone().ok_or_else(|| {
            BrokerError::AuthFailed("شناسه OtpGuid یافت نشد؛ لطفا دوباره وارد شوید".into())
        })?;

        let api_base = Self::effective_api_base(&cfg)?;
        let web_base = Self::effective_web_login_base(&cfg)?;
        let otp_url = Self::join_url(&api_base, Self::effective_tadbir_otp_path(&cfg));
        let contact_point = pending
            .contact_point
            .clone()
            .unwrap_or_else(|| "activesms".to_string());
        let mut cookies = pending.cookies.clone();

        let payload = json!({
            "UserName": account.username,
            "Password": account.password,
            "OtpValue": otp_trimmed,
            "ContactPoint": contact_point,
            "OtpGuid": otp_guid,
            "Captcha": "",
            "CaptchaKey": pending.captcha_key.clone().unwrap_or_default(),
        });

        let mut req = self
            .client
            .post(&otp_url)
            .header("Origin", &api_base)
            .header("Referer", format!("{api_base}/"))
            .header("X-Requested-With", "XMLHttpRequest")
            .json(&payload);
        if let Some(cookie_str) = Self::format_cookie_header(&cookies) {
            req = req.header("Cookie", cookie_str);
        }

        let resp = req.send().await.map_err(|err| {
            BrokerError::AuthFailed(format!("خطا در ارسال کد تایید به {otp_url}: {err}"))
        })?;
        let status = resp.status();
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        Self::collect_set_cookies(resp.headers(), &mut cookies);
        let body = resp.text().await.unwrap_or_default();

        if !status.is_success() || Self::is_html_response(ct.as_deref(), &body) {
            return Err(BrokerError::AuthFailed(Self::format_http_diagnostic(
                self.kind,
                &otp_url,
                status,
                ct.as_deref(),
                &body,
            )));
        }

        let env: TadbirEnvelope<TadbirLoginData> = serde_json::from_str(&body).map_err(|e| {
            BrokerError::Protocol(format!(
                "پاسخ غیرJSON در تایید OTP از {otp_url}: {e} — {}",
                Self::clean_excerpt(&body, 140)
            ))
        })?;

        if env.is_successful == Some(false) || env.data.is_none() {
            return Err(BrokerError::AuthFailed(
                env.message_desc
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "کد تایید دو مرحله‌ای نامعتبر است".into()),
            ));
        }

        let data = env.data.expect("checked above");
        let token = data
            .token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                BrokerError::AuthFailed("توکن نشست پس از تایید OTP دریافت نشد".into())
            })?
            .to_string();

        self.complete_tadbir_set_cookie(&web_base, &cfg, account, &data, &token, &mut cookies)
            .await
    }

    async fn fetch_buying_power(&self, session: &SessionState) -> Result<i64, BrokerError> {
        let cfg = self.config();
        if cfg.dry_run || session.dry_run {
            return Ok(session.buying_power);
        }
        let base = Self::effective_api_base(&cfg)?;
        let url = Self::join_url(&base, &cfg.remain_path);
        let resp = self
            .apply_auth(self.client.get(&url), &cfg, session)
            .send()
            .await?;
        let status = resp.status();
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = resp.text().await.unwrap_or_default();

        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(BrokerError::AuthFailed(format!(
                "نشست نامعتبر یا منقضی شده است (HTTP {} از {})",
                status.as_u16(),
                url
            )));
        }
        if !status.is_success() {
            return Err(BrokerError::Protocol(Self::format_http_diagnostic(
                self.kind,
                &url,
                status,
                ct.as_deref(),
                &body,
            )));
        }
        if Self::is_html_response(ct.as_deref(), &body) {
            return Err(BrokerError::AuthFailed(format!(
                "پاسخ HTML به جای JSON از {} دریافت شد (احتمالا ریدایرکت به صفحه ورود)",
                url
            )));
        }
        let val: Value = serde_json::from_str(&body).map_err(|_| {
            BrokerError::Protocol(format!(
                "پاسخ غیرJSON در دریافت قدرت خرید از {}: {}",
                url,
                Self::clean_excerpt(&body, 140)
            ))
        })?;
        let explicit_ok = Self::extract_explicit_success(&val);
        if explicit_ok == Some(false) {
            let msg = Self::extract_message(&val)
                .unwrap_or_else(|| "دریافت قدرت خرید توسط سرور رد شد".into());
            return Err(BrokerError::AuthFailed(msg));
        }
        match parse_buying_power_value(&val) {
            Some(bp) => Ok(bp),
            None if explicit_ok == Some(true) => Ok(session.buying_power),
            None => Err(BrokerError::Protocol(format!(
                "فیلد قدرت خرید یا تاییدیه معتبر در پاسخ {} یافت نشد: {}",
                url,
                Self::clean_excerpt(&body, 140)
            ))),
        }
    }

    async fn fetch_active_orders(
        &self,
        session: &SessionState,
        account: &Account,
    ) -> Result<Vec<ActiveOrder>, BrokerError> {
        let cfg = self.config();
        if cfg.dry_run || session.dry_run {
            return Ok(Vec::new());
        }
        let base = Self::effective_api_base(&cfg)?;
        let url = Self::join_url(&base, &cfg.orders_path);
        let resp = self
            .apply_auth(self.client.get(&url), &cfg, session)
            .send()
            .await?;
        let status = resp.status();
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = resp.text().await.unwrap_or_default();

        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(BrokerError::AuthFailed(format!(
                "نشست نامعتبر در دریافت سفارش‌ها (HTTP {} از {})",
                status.as_u16(),
                url
            )));
        }
        if !status.is_success() {
            return Err(BrokerError::Protocol(Self::format_http_diagnostic(
                self.kind,
                &url,
                status,
                ct.as_deref(),
                &body,
            )));
        }
        if Self::is_html_response(ct.as_deref(), &body) {
            return Err(BrokerError::AuthFailed(format!(
                "پاسخ HTML در دریافت سفارش‌ها از {} (احتمالا نشست منقضی شده است)",
                url
            )));
        }
        let val: Value = serde_json::from_str(&body).map_err(|_| {
            BrokerError::Protocol(format!(
                "پاسخ غیرJSON در دریافت سفارش‌ها از {}: {}",
                url,
                Self::clean_excerpt(&body, 140)
            ))
        })?;
        if Self::extract_explicit_success(&val) == Some(false) {
            let msg = Self::extract_message(&val)
                .unwrap_or_else(|| "دریافت سفارش‌های باز ناموفق بود".into());
            return Err(BrokerError::Protocol(msg));
        }
        Ok(parse_active_orders_value(&val, account))
    }

    async fn place_order(
        &self,
        session: &SessionState,
        account: &Account,
        order: &OrderRequest,
    ) -> Result<OrderResult, BrokerError> {
        let cfg = self.config();
        let is_dry = cfg.dry_run || session.dry_run;
        let validation_err = if order.symbol_isin.trim().is_empty() {
            Some("کد نماد (ISIN) نمی‌تواند خالی باشد")
        } else if order.price <= 0 {
            Some("قیمت سفارش باید بزرگتر از صفر باشد")
        } else if order.quantity <= 0 {
            Some("حجم سفارش باید بزرگتر از صفر باشد")
        } else {
            None
        };
        if let Some(msg) = validation_err {
            return Ok(OrderResult {
                id: Uuid::new_v4().to_string(),
                account_id: account.id.clone(),
                account_title: account.title.clone(),
                broker: self.kind,
                symbol_isin: order.symbol_isin.clone(),
                side: order.side,
                price: order.price,
                quantity: order.quantity,
                success: false,
                broker_order_id: None,
                message: msg.to_string(),
                latency_ms: 0,
                dry_run: is_dry,
                timestamp: Utc::now(),
            });
        }

        let started = Instant::now();

        if is_dry {
            tokio::time::sleep(Duration::from_millis(3)).await;
            let latency_ms = started.elapsed().as_millis() as u64;
            return Ok(OrderResult {
                id: Uuid::new_v4().to_string(),
                account_id: account.id.clone(),
                account_title: account.title.clone(),
                broker: self.kind,
                symbol_isin: order.symbol_isin.clone(),
                side: order.side,
                price: order.price,
                quantity: order.quantity,
                success: true,
                broker_order_id: Some(format!("DRY-{}", &Uuid::new_v4().to_string()[..8])),
                message: format!(
                    "شبیه‌سازی موفق ({}) — {} عدد در قیمت {}",
                    self.kind.display_name_fa(),
                    order.quantity,
                    order.price
                ),
                latency_ms,
                dry_run: true,
                timestamp: Utc::now(),
            });
        }

        let base = Self::effective_api_base(&cfg)?;
        let url = Self::join_url(&base, &cfg.order_path);
        let payload = build_order_payload(cfg.protocol, order);
        let req = self.client.post(&url);
        let resp = self
            .apply_auth(req, &cfg, session)
            .json(&payload)
            .send()
            .await;

        let latency_ms = started.elapsed().as_millis() as u64;
        match resp {
            Ok(r) => {
                let status = r.status();
                let ok_status = status.is_success();
                let ct = r
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                let body = r.text().await.unwrap_or_default();
                let is_html = Self::is_html_response(ct.as_deref(), &body);
                let parsed = if is_html {
                    None
                } else {
                    serde_json::from_str::<Value>(&body).ok()
                };
                let explicit_ok = parsed.as_ref().and_then(Self::extract_explicit_success);
                let success = ok_status && !is_html && explicit_ok == Some(true);
                let broker_order_id = if success {
                    parsed.as_ref().and_then(Self::extract_order_id)
                } else {
                    None
                };

                let message = parsed
                    .as_ref()
                    .and_then(Self::extract_message)
                    .unwrap_or_else(|| {
                        if success {
                            "سفارش با موفقیت ثبت شد".into()
                        } else if !ok_status {
                            format!(
                                "رد شده با کد HTTP {} — {}",
                                status.as_u16(),
                                Self::clean_excerpt(&body, 140)
                            )
                        } else if is_html {
                            format!(
                                "پاسخ HTML به جای تاییدیه سفارش از {} دریافت شد",
                                url
                            )
                        } else if parsed.is_none() {
                            format!(
                                "پاسخ غیرJSON از {} دریافت شد: {}",
                                url,
                                Self::clean_excerpt(&body, 140)
                            )
                        } else {
                            "تاییدیه صریح ثبت سفارش در پاسخ سرور یافت نشد".into()
                        }
                    });

                Ok(OrderResult {
                    id: Uuid::new_v4().to_string(),
                    account_id: account.id.clone(),
                    account_title: account.title.clone(),
                    broker: self.kind,
                    symbol_isin: order.symbol_isin.clone(),
                    side: order.side,
                    price: order.price,
                    quantity: order.quantity,
                    success,
                    broker_order_id,
                    message,
                    latency_ms,
                    dry_run: false,
                    timestamp: Utc::now(),
                })
            }
            Err(err) => Ok(OrderResult {
                id: Uuid::new_v4().to_string(),
                account_id: account.id.clone(),
                account_title: account.title.clone(),
                broker: self.kind,
                symbol_isin: order.symbol_isin.clone(),
                side: order.side,
                price: order.price,
                quantity: order.quantity,
                success: false,
                broker_order_id: None,
                message: format!("خطای ارسال: {err}"),
                latency_ms,
                dry_run: false,
                timestamp: Utc::now(),
            }),
        }
    }

    async fn edit_order(
        &self,
        session: &SessionState,
        order_id: &str,
        new_price: i64,
        new_quantity: i64,
    ) -> Result<(), BrokerError> {
        if order_id.trim().is_empty() {
            return Err(BrokerError::Protocol("شناسه سفارش نمی‌تواند خالی باشد".into()));
        }
        if new_price <= 0 {
            return Err(BrokerError::Protocol("قیمت جدید باید بزرگتر از صفر باشد".into()));
        }
        if new_quantity <= 0 {
            return Err(BrokerError::Protocol("حجم جدید باید بزرگتر از صفر باشد".into()));
        }
        let cfg = self.config();
        if cfg.dry_run || session.dry_run {
            return Ok(());
        }
        let base = Self::effective_api_base(&cfg)?;
        let url = Self::join_url(&base, &cfg.edit_order_path);
        let payload = build_edit_payload(cfg.protocol, order_id, new_price, new_quantity);
        let resp = self
            .apply_auth(self.client.post(&url), &cfg, session)
            .json(&payload)
            .send()
            .await?;
        let status = resp.status();
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = resp.text().await.unwrap_or_default();

        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(BrokerError::AuthFailed(format!(
                "نشست نامعتبر در ویرایش سفارش: HTTP {}",
                status.as_u16()
            )));
        }
        if !status.is_success() {
            return Err(BrokerError::Protocol(format!(
                "ویرایش ناموفق: HTTP {}",
                status.as_u16()
            )));
        }
        if Self::is_html_response(ct.as_deref(), &body) {
            return Err(BrokerError::Protocol("پاسخ HTML در ویرایش سفارش دریافت شد".into()));
        }
        if !body.trim().is_empty() {
            let val: Value = serde_json::from_str(&body).map_err(|_| {
                BrokerError::Protocol("پاسخ غیرJSON در ویرایش سفارش دریافت شد".into())
            })?;
            if Self::extract_explicit_success(&val) == Some(false) {
                return Err(BrokerError::Protocol(
                    Self::extract_message(&val).unwrap_or_else(|| "ویرایش سفارش رد شد".into()),
                ));
            }
        }
        Ok(())
    }

    async fn cancel_order(&self, session: &SessionState, order_id: &str) -> Result<(), BrokerError> {
        if order_id.trim().is_empty() {
            return Err(BrokerError::Protocol("شناسه سفارش نمی‌تواند خالی باشد".into()));
        }
        let cfg = self.config();
        if cfg.dry_run || session.dry_run {
            return Ok(());
        }
        let base = Self::effective_api_base(&cfg)?;
        let url = Self::join_url(&base, &cfg.cancel_order_path);
        let resp = self
            .apply_auth(self.client.post(&url), &cfg, session)
            .json(&json!({ "orderId": order_id, "order_id": order_id }))
            .send()
            .await?;
        let status = resp.status();
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = resp.text().await.unwrap_or_default();

        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(BrokerError::AuthFailed(format!(
                "نشست نامعتبر در لغو سفارش: HTTP {}",
                status.as_u16()
            )));
        }
        if !status.is_success() {
            return Err(BrokerError::Protocol(format!(
                "لغو ناموفق: HTTP {}",
                status.as_u16()
            )));
        }
        if Self::is_html_response(ct.as_deref(), &body) {
            return Err(BrokerError::Protocol("پاسخ HTML در لغو سفارش دریافت شد".into()));
        }
        if !body.trim().is_empty() {
            let val: Value = serde_json::from_str(&body).map_err(|_| {
                BrokerError::Protocol("پاسخ غیرJSON در لغو سفارش دریافت شد".into())
            })?;
            if Self::extract_explicit_success(&val) == Some(false) {
                return Err(BrokerError::Protocol(
                    Self::extract_message(&val).unwrap_or_else(|| "لغو سفارش رد شد".into()),
                ));
            }
        }
        Ok(())
    }

    async fn measure_latency(&self) -> Result<LatencyResult, BrokerError> {
        let cfg = self.config();
        let target_url = if !cfg.base_url.trim().is_empty() {
            cfg.base_url.clone()
        } else if let Some(web) = cfg.web_login_url.as_deref().filter(|s| !s.trim().is_empty()) {
            web.to_string()
        } else {
            return Ok(LatencyResult {
                broker: self.kind,
                url: String::new(),
                rtt_ms: None,
                reachable: false,
                detail: self.kind.auth_notes_fa().to_string(),
            });
        };

        let started = Instant::now();
        let res = self
            .client
            .head(&target_url)
            .timeout(Duration::from_millis(3000))
            .send()
            .await;
        let rtt = started.elapsed().as_millis() as u64;
        match res {
            Ok(resp) => Ok(LatencyResult {
                broker: self.kind,
                url: target_url,
                rtt_ms: Some(rtt),
                reachable: true,
                detail: format!("HTTP {}", resp.status().as_u16()),
            }),
            Err(e) => Ok(LatencyResult {
                broker: self.kind,
                url: target_url,
                rtt_ms: None,
                reachable: false,
                detail: e.to_string(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cheetah_core::OrderValidity;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[derive(Clone)]
    struct MockHttpReq {
        method: String,
        path: String,
        headers: HashMap<String, String>,
        raw_headers: Vec<(String, String)>,
        body: String,
    }

    struct MockHttpResp {
        status: u16,
        headers: Vec<(String, String)>,
        body: String,
    }

    impl MockHttpResp {
        fn json(status: u16, body: Value) -> Self {
            Self {
                status,
                headers: vec![("Content-Type".into(), "application/json".into())],
                body: body.to_string(),
            }
        }

        fn html(status: u16, body: &str) -> Self {
            Self {
                status,
                headers: vec![("Content-Type".into(), "text/html; charset=utf-8".into())],
                body: body.to_string(),
            }
        }

        fn text(status: u16, body: &str) -> Self {
            Self {
                status,
                headers: vec![("Content-Type".into(), "text/plain".into())],
                body: body.to_string(),
            }
        }

        fn with_header(mut self, key: &str, val: &str) -> Self {
            self.headers.push((key.to_string(), val.to_string()));
            self
        }
    }

    async fn spawn_mock_server<F>(handler: F) -> (String, tokio::task::JoinHandle<()>)
    where
        F: Fn(MockHttpReq) -> MockHttpResp + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handler = Arc::new(handler);
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let handler = Arc::clone(&handler);
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let header_end;
                    loop {
                        let n = match stream.read(&mut tmp).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => n,
                        };
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = pos + 4;
                            break;
                        }
                    }
                    let header_str = String::from_utf8_lossy(&buf[..header_end]);
                    let mut lines = header_str.split("\r\n");
                    let req_line = lines.next().unwrap_or("");
                    let mut parts = req_line.split_whitespace();
                    let method = parts.next().unwrap_or("GET").to_string();
                    let path = parts.next().unwrap_or("/").to_string();
                    let mut headers = HashMap::new();
                    let mut raw_headers = Vec::new();
                    let mut content_len = 0usize;
                    for line in lines {
                        if let Some((k, v)) = line.split_once(':') {
                            let kl = k.trim().to_ascii_lowercase();
                            let vt = v.trim().to_string();
                            if kl == "content-length" {
                                content_len = vt.parse::<usize>().unwrap_or(0);
                            }
                            raw_headers.push((kl.clone(), vt.clone()));
                            headers.insert(kl, vt);
                        }
                    }
                    while buf.len() - header_end < content_len {
                        let n = match stream.read(&mut tmp).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => n,
                        };
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body = String::from_utf8_lossy(
                        &buf[header_end..buf.len().min(header_end + content_len)],
                    )
                    .to_string();

                    let resp = handler(MockHttpReq {
                        method,
                        path,
                        headers,
                        raw_headers,
                        body,
                    });
                    let reason = match resp.status {
                        200 => "OK",
                        302 => "Found",
                        401 => "Unauthorized",
                        403 => "Forbidden",
                        404 => "Not Found",
                        405 => "Method Not Allowed",
                        _ => "Status",
                    };
                    let mut raw = format!(
                        "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
                        resp.status,
                        reason,
                        resp.body.len()
                    );
                    for (k, v) in resp.headers {
                        raw.push_str(&format!("{k}: {v}\r\n"));
                    }
                    raw.push_str("\r\n");
                    raw.push_str(&resp.body);
                    let _ = stream.write_all(raw.as_bytes()).await;
                });
            }
        });
        (format!("http://{addr}"), handle)
    }

    #[test]
    fn test_protocol_payload_builders_and_buying_power_parser() {
        let order = OrderRequest {
            symbol_isin: "IRO1FOLD0001".into(),
            symbol_name: "فولاد".into(),
            side: OrderSide::Buy,
            price: 4410,
            quantity: 1000,
            validity: OrderValidity::Day,
            use_buying_power: false,
        };

        let tadbir = build_order_payload(BrokerProtocol::TadbirOnlinePlus, &order);
        assert_eq!(tadbir["orderSide"], 65);
        assert_eq!(tadbir["orderValidity"], 74);

        let exir = build_order_payload(BrokerProtocol::ExirRayan, &order);
        assert_eq!(exir["side"], "SIDE_BUY");
        assert_eq!(exir["insMaxLcode"], "IRO1FOLD0001");

        let easy = build_order_payload(BrokerProtocol::MofidEasyTrader, &order);
        assert_eq!(easy["side"], 0);
        assert_eq!(easy["symbolIsin"], "IRO1FOLD0001");

        let agah = build_order_payload(BrokerProtocol::AgahAsa, &order);
        assert_eq!(agah["side"], 1);
        assert_eq!(agah["validity"], 1);

        let rest = build_order_payload(BrokerProtocol::GenericRest, &order);
        assert_eq!(rest["side"], "BUY");

        let bp_json = json!({ "data": { "RealPower": 125_000_000 } });
        assert_eq!(parse_buying_power_value(&bp_json), Some(125_000_000));
    }

    #[tokio::test]
    async fn test_empty_password_rejected_even_in_dry_run() {
        let adapter =
            HttpBrokerAdapter::new(BrokerEndpointConfig::default_for(BrokerKind::MofidEasyTrader));
        let empty_pass = Account::new(
            "تست".into(),
            "عادی".into(),
            BrokerKind::MofidEasyTrader,
            "09120000000".into(),
            "".into(),
        );
        let res = adapter.login(&empty_pass, None).await;
        assert!(res.is_err());
    }

    #[tokio::test]
    async fn test_tadbir_happy_path_set_cookie_and_basic_authentication_header() {
        let saw_set_cookie_body = Arc::new(RwLock::new(String::new()));
        let saw_remain_auth = Arc::new(RwLock::new(Option::<String>::None));
        let saw_remain_xreq = Arc::new(RwLock::new(Option::<String>::None));
        let saw_remain_cookie = Arc::new(RwLock::new(Option::<String>::None));

        let sc_body = Arc::clone(&saw_set_cookie_body);
        let rem_auth = Arc::clone(&saw_remain_auth);
        let rem_xreq = Arc::clone(&saw_remain_xreq);
        let rem_cookie = Arc::clone(&saw_remain_cookie);

        let (base_url, handle) = spawn_mock_server(move |req| match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/Web/V2/Authenticate/GetFailedLoginIpAddress") => MockHttpResp::json(
                200,
                json!({ "Data": false, "IsSuccessfull": true, "MessageDesc": null }),
            ),
            ("POST", "/Web/V2/Authenticate/Login") => MockHttpResp::json(
                200,
                json!({
                    "Data": {
                        "UserName": "u1",
                        "Token": "tk-1",
                        "MustChangePasswordPeriodic": false,
                        "MustChangePassword": false,
                        "ActiveSms": false,
                        "ActiveOtp": false
                    },
                    "IsSuccessfull": true
                }),
            ),
            ("POST", "/Account/SetCookie") => {
                *sc_body.write().unwrap() = req.body.clone();
                MockHttpResp::html(302, "<html>Redirect</html>")
                    .with_header("Location", "/")
                    .with_header("Set-Cookie", "ASP.NET_SessionId=abc; Path=/; HttpOnly")
            }
            ("GET", "/Web/V1/Customer/GetRemain") => {
                *rem_auth.write().unwrap() = req.headers.get("authorization").cloned();
                *rem_xreq.write().unwrap() = req.headers.get("x-requested-with").cloned();
                *rem_cookie.write().unwrap() = req.headers.get("cookie").cloned();
                MockHttpResp::json(200, json!({ "Data": { "RealPower": 95000000 }, "IsSuccessfull": true }))
            }
            _ => MockHttpResp::text(404, "not found"),
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::DanayanTrader);
        cfg.dry_run = false;
        cfg.base_url = base_url;
        let adapter = HttpBrokerAdapter::new(cfg);
        let acc = Account::new(
            "دانایان".into(),
            "سهام".into(),
            BrokerKind::DanayanTrader,
            "u1".into(),
            "p1".into(),
        );

        let session = adapter.login(&acc, None).await.unwrap();
        assert_eq!(session.token, "tk-1");
        assert!(session
            .cookie_header
            .as_deref()
            .unwrap_or("")
            .contains("ASP.NET_SessionId=abc"));
        let sc_json: Value = serde_json::from_str(&saw_set_cookie_body.read().unwrap()).unwrap();
        assert_eq!(sc_json["Token"], "tk-1");
        assert_eq!(sc_json["UserName"], "u1");

        let bp = adapter.fetch_buying_power(&session).await.unwrap();
        assert_eq!(bp, 95_000_000);
        assert_eq!(
            saw_remain_auth.read().unwrap().as_deref(),
            Some("BasicAuthentication tk-1")
        );
        assert_eq!(
            saw_remain_xreq.read().unwrap().as_deref(),
            Some("XMLHttpRequest")
        );
        assert!(saw_remain_cookie
            .read()
            .unwrap()
            .as_deref()
            .unwrap_or("")
            .contains("ASP.NET_SessionId=abc"));

        handle.abort();
    }

    #[tokio::test]
    async fn test_tadbir_captcha_roundtrip_and_refresh() {
        let captcha_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let last_login_body = Arc::new(RwLock::new(String::new()));
        let cc = Arc::clone(&captcha_count);
        let llb = Arc::clone(&last_login_body);

        let (base_url, handle) = spawn_mock_server(move |req| match req.path.as_str() {
            "/Web/V2/Authenticate/GetFailedLoginIpAddress" => MockHttpResp::json(
                200,
                json!({ "Data": true, "IsSuccessfull": true }),
            ),
            "/Web/V1/Authenticate/GetCaptchaImage/Captcha" => {
                let n = cc.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                MockHttpResp::json(
                    200,
                    json!({
                        "Data": {
                            "Captcha": "data:image/png;base64,iVBORw0KGgo=",
                            "CaptchaKey": format!("ck-{n}")
                        },
                        "IsSuccessfull": true
                    }),
                )
            }
            "/Web/V2/Authenticate/Login" => {
                *llb.write().unwrap() = req.body.clone();
                let v: Value = serde_json::from_str(&req.body).unwrap();
                if v["Captcha"] == "1234" && v["CaptchaKey"] == "ck-1" {
                    MockHttpResp::json(
                        200,
                        json!({
                            "Data": { "UserName": "u1", "Token": "tk-cap" },
                            "IsSuccessfull": true
                        }),
                    )
                } else {
                    MockHttpResp::json(
                        200,
                        json!({
                            "Data": null,
                            "IsSuccessfull": false,
                            "MessageDesc": "کد امنیتی اشتباه است"
                        }),
                    )
                }
            }
            "/Account/SetCookie" => MockHttpResp::html(302, "")
                .with_header("Set-Cookie", "Auth=ok; HttpOnly"),
            _ => MockHttpResp::text(404, "not found"),
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::HafezTrader);
        cfg.dry_run = false;
        cfg.base_url = base_url;
        let adapter = HttpBrokerAdapter::new(cfg);
        let acc = Account::new(
            "حافظ".into(),
            "سهام".into(),
            BrokerKind::HafezTrader,
            "u1".into(),
            "p1".into(),
        );

        let err = adapter.login(&acc, None).await.unwrap_err();
        match err {
            BrokerError::CaptchaRequired {
                captcha_image_base64,
                ..
            } => {
                assert_eq!(captcha_image_base64.as_deref(), Some("iVBORw0KGgo="));
            }
            other => panic!("expected CaptchaRequired, got {other:?}"),
        }

        // Wrong captcha triggers refresh to ck-2
        let err2 = adapter.login(&acc, Some("9999")).await.unwrap_err();
        assert!(matches!(err2, BrokerError::CaptchaRequired { .. }));
        assert_eq!(
            captcha_count.load(std::sync::atomic::Ordering::SeqCst),
            2
        );

        // Explicit fetch_captcha gets ck-3
        let refreshed = adapter.fetch_captcha(&acc.id).await.unwrap();
        assert_eq!(refreshed.captcha_image_base64, "iVBORw0KGgo=");

        // Reset mock scenario: verify ck-1 flow succeeds when user submits matching code
        let (base_url2, handle2) = spawn_mock_server(move |req| match req.path.as_str() {
            "/Web/V2/Authenticate/GetFailedLoginIpAddress" => {
                MockHttpResp::json(200, json!({ "Data": true, "IsSuccessfull": true }))
            }
            "/Web/V1/Authenticate/GetCaptchaImage/Captcha" => MockHttpResp::json(
                200,
                json!({
                    "Data": { "Captcha": "AAAA", "CaptchaKey": "ck-42" },
                    "IsSuccessfull": true
                }),
            ),
            "/Web/V2/Authenticate/Login" => {
                let v: Value = serde_json::from_str(&req.body).unwrap();
                assert_eq!(v["Captcha"], "4242");
                assert_eq!(v["CaptchaKey"], "ck-42");
                MockHttpResp::json(
                    200,
                    json!({
                        "Data": { "UserName": "u1", "Token": "tk-42" },
                        "IsSuccessfull": true
                    }),
                )
            }
            "/Account/SetCookie" => {
                MockHttpResp::json(200, json!({ "ok": true })).with_header("Set-Cookie", "S=1")
            }
            _ => MockHttpResp::text(404, "not found"),
        })
        .await;

        let mut cfg2 = BrokerEndpointConfig::default_for(BrokerKind::DanayanTrader);
        cfg2.dry_run = false;
        cfg2.base_url = base_url2;
        let adapter2 = HttpBrokerAdapter::new(cfg2);
        assert!(matches!(
            adapter2.login(&acc, None).await.unwrap_err(),
            BrokerError::CaptchaRequired { .. }
        ));
        let sess = adapter2.login(&acc, Some("4242")).await.unwrap();
        assert_eq!(sess.token, "tk-42");

        handle.abort();
        handle2.abort();
    }

    #[tokio::test]
    async fn test_tadbir_otp_activesms_and_activeotp_flows() {
        let saw_otp_payload = Arc::new(RwLock::new(String::new()));
        let sop = Arc::clone(&saw_otp_payload);

        let (base_url, handle) = spawn_mock_server(move |req| match req.path.as_str() {
            "/Web/V2/Authenticate/GetFailedLoginIpAddress" => {
                MockHttpResp::json(200, json!({ "Data": false, "IsSuccessfull": true }))
            }
            "/Web/V1/Authenticate/GetCaptchaImage/Captcha" => MockHttpResp::json(
                200,
                json!({
                    "Data": { "Captcha": "BBBB", "CaptchaKey": "ck-otp" },
                    "IsSuccessfull": true
                }),
            ),
            "/Web/V2/Authenticate/Login" => {
                let v: Value = serde_json::from_str(&req.body).unwrap();
                if v["UserName"] == "sms_user" {
                    MockHttpResp::json(
                        200,
                        json!({
                            "Data": {
                                "UserName": "sms_user",
                                "Token": "otp-guid-sms",
                                "ActiveSms": true,
                                "ActiveOtp": false,
                                "PhoneNumber": "0912***89"
                            },
                            "IsSuccessfull": true
                        }),
                    )
                } else {
                    MockHttpResp::json(
                        200,
                        json!({
                            "Data": {
                                "UserName": "otp_user",
                                "Token": "otp-guid-app",
                                "ActiveSms": false,
                                "ActiveOtp": true
                            },
                            "IsSuccessfull": true
                        }),
                    )
                }
            }
            "/Web/V2/Authenticate/CheckOTP" => {
                *sop.write().unwrap() = req.body.clone();
                let v: Value = serde_json::from_str(&req.body).unwrap();
                let tk = if v["ContactPoint"] == "activeotp" {
                    "final-tk-app"
                } else {
                    "final-tk-sms"
                };
                MockHttpResp::json(
                    200,
                    json!({
                        "Data": { "UserName": v["UserName"], "Token": tk },
                        "IsSuccessfull": true
                    }),
                )
            }
            "/Account/SetCookie" => {
                MockHttpResp::html(302, "").with_header("Set-Cookie", "TadbirAuth=ok; HttpOnly")
            }
            _ => MockHttpResp::text(404, "not found"),
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::SkyTrader);
        cfg.dry_run = false;
        cfg.base_url = base_url;
        let adapter = HttpBrokerAdapter::new(cfg);

        let sms_acc = Account::new(
            "اسکای SMS".into(),
            "سهام".into(),
            BrokerKind::SkyTrader,
            "sms_user".into(),
            "p1".into(),
        );
        match adapter.login(&sms_acc, None).await.unwrap_err() {
            BrokerError::OtpRequired {
                contact_point,
                destination,
                ..
            } => {
                assert_eq!(contact_point, "activesms");
                assert_eq!(destination.as_deref(), Some("0912***89"));
            }
            other => panic!("expected OtpRequired, got {other:?}"),
        }
        let sess_sms = adapter.submit_otp(&sms_acc, "5566").await.unwrap();
        assert_eq!(sess_sms.token, "final-tk-sms");
        let sms_json: Value = serde_json::from_str(&saw_otp_payload.read().unwrap()).unwrap();
        assert_eq!(sms_json["OtpGuid"], "otp-guid-sms");
        assert_eq!(sms_json["ContactPoint"], "activesms");
        assert_eq!(sms_json["OtpValue"], "5566");

        // ActiveOtp triggers silent ensureCaptchaKey
        let otp_acc = Account::new(
            "اسکای OTP".into(),
            "سهام".into(),
            BrokerKind::SkyTrader,
            "otp_user".into(),
            "p1".into(),
        );
        match adapter.login(&otp_acc, None).await.unwrap_err() {
            BrokerError::OtpRequired { contact_point, .. } => {
                assert_eq!(contact_point, "activeotp");
            }
            other => panic!("expected OtpRequired, got {other:?}"),
        }
        let sess_otp = adapter.submit_otp(&otp_acc, "778899").await.unwrap();
        assert_eq!(sess_otp.token, "final-tk-app");
        let otp_json: Value = serde_json::from_str(&saw_otp_payload.read().unwrap()).unwrap();
        assert_eq!(otp_json["ContactPoint"], "activeotp");
        assert_eq!(otp_json["CaptchaKey"], "ck-otp");
        assert_eq!(otp_json["Captcha"], "");

        handle.abort();
    }

    #[tokio::test]
    async fn test_oidc_spa_custom_url_and_omex_persian_diagnostics() {
        let (base_url, handle) = spawn_mock_server(move |req| match req.path.as_str() {
            "/mofid/login" => MockHttpResp::html(405, "<html><title>405 Method Not Allowed</title></html>"),
            "/agah/login" => MockHttpResp::html(403, "<html><body>Forbidden</body></html>"),
            "/farabi/login" => MockHttpResp::html(200, "<!doctype html><html><title>Farabixo SPA</title></html>"),
            "/exir/login" => MockHttpResp::text(404, "Not Found"),
            _ => MockHttpResp::text(404, "not found"),
        })
        .await;

        for (kind, path, expected_status, expect_sso_hint) in [
            (BrokerKind::MofidEasyTrader, "/mofid/login", "405", true),
            (BrokerKind::AgahWeb, "/agah/login", "403", true),
            (BrokerKind::FarabiHelium, "/farabi/login", "200", true),
            (BrokerKind::ExirWeb, "/exir/login", "404", false),
        ] {
            let mut cfg = BrokerEndpointConfig::default_for(kind);
            cfg.dry_run = false;
            cfg.base_url = base_url.clone();
            cfg.login_path = path.to_string();
            let adapter = HttpBrokerAdapter::new(cfg);
            let acc = Account::new("t".into(), "c".into(), kind, "u".into(), "p".into());
            let err = adapter.login(&acc, None).await.unwrap_err().to_string();
            assert!(err.contains(expected_status), "missing status in: {err}");
            assert!(err.contains(&base_url), "missing URL in: {err}");
            assert!(!err.contains("<html>"), "raw HTML leaked in: {err}");
            assert!(
                err.contains("ورود واقعی (مرورگر)"),
                "missing browser login hint in: {err}"
            );
            if expect_sso_hint {
                assert!(err.contains("OIDC/SPA"), "missing OIDC/SPA hint in: {err}");
            } else {
                assert!(err.contains("پرتال"), "missing custom portal hint in: {err}");
            }
        }

        // Unconfigured Omex returns clear Persian error without touching omex.ir
        let mut omex_cfg = BrokerEndpointConfig::default_for(BrokerKind::Omex);
        omex_cfg.dry_run = false;
        let omex_adapter = HttpBrokerAdapter::new(omex_cfg);
        let omex_acc = Account::new(
            "امکس".into(),
            "سهام".into(),
            BrokerKind::Omex,
            "u".into(),
            "p".into(),
        );
        let omex_err = omex_adapter.login(&omex_acc, None).await.unwrap_err().to_string();
        assert!(omex_err.contains("امکس"));
        assert!(!omex_err.contains("omex.ir"));

        handle.abort();
    }

    #[tokio::test]
    async fn test_strict_buying_power_and_manual_session_validation() {
        let mode = Arc::new(RwLock::new("401".to_string()));
        let m = Arc::clone(&mode);
        let (base_url, handle) = spawn_mock_server(move |_req| {
            let cur = m.read().unwrap().clone();
            match cur.as_str() {
                "401" => MockHttpResp::text(401, "Unauthorized"),
                "403" => MockHttpResp::text(403, "Forbidden"),
                "html" => MockHttpResp::html(200, "<html><title>Login</title></html>"),
                "text" => MockHttpResp::text(200, "Up and running  + http://api.com:8044"),
                "false_env" => MockHttpResp::json(
                    200,
                    json!({ "IsSuccessfull": false, "MessageDesc": "توکن نامعتبر" }),
                ),
                _ => MockHttpResp::json(200, json!({ "Data": { "RealPower": 90_000_000 } })),
            }
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::DanayanTrader);
        cfg.dry_run = false;
        cfg.base_url = base_url;
        cfg.cookie_header = Some("ASP.NET_SessionId=stale".into());
        let adapter = HttpBrokerAdapter::new(cfg);
        let acc = Account::new(
            "t".into(),
            "c".into(),
            BrokerKind::DanayanTrader,
            "u".into(),
            "p".into(),
        );
        let sess = SessionState {
            account_id: acc.id.clone(),
            broker: BrokerKind::DanayanTrader,
            token: "tok".into(),
            cookie_header: Some("ASP.NET_SessionId=stale".into()),
            buying_power: 12345,
            bourse_code: None,
            logged_in_at: Utc::now(),
            dry_run: false,
        };

        for bad in ["401", "403", "html", "text", "false_env"] {
            *mode.write().unwrap() = bad.to_string();
            assert!(
                adapter.fetch_buying_power(&sess).await.is_err(),
                "expected Err for mode {bad}"
            );
            assert!(
                adapter.login(&acc, None).await.is_err(),
                "expected manual login Err for mode {bad}"
            );
        }

        *mode.write().unwrap() = "ok".to_string();
        let bp = adapter.fetch_buying_power(&sess).await.unwrap();
        assert_eq!(bp, 90_000_000);
        let manual_sess = adapter.login(&acc, None).await.unwrap();
        assert_eq!(manual_sess.buying_power, 90_000_000);

        handle.abort();
    }

    #[tokio::test]
    async fn test_safe_place_order_rejects_unconfirmed_and_html_responses() {
        let mode = Arc::new(RwLock::new("html".to_string()));
        let m = Arc::clone(&mode);
        let (base_url, handle) = spawn_mock_server(move |_req| {
            let cur = m.read().unwrap().clone();
            match cur.as_str() {
                "html" => MockHttpResp::html(200, "<html><title>Login</title></html>"),
                "text" => MockHttpResp::text(200, "Up and running"),
                "empty_json" => MockHttpResp::json(200, json!({})),
                "rejected" => MockHttpResp::json(
                    200,
                    json!({ "IsSuccessfull": false, "MessageDesc": "رد شد" }),
                ),
                "401" => MockHttpResp::text(401, "Unauthorized"),
                _ => MockHttpResp::json(
                    200,
                    json!({ "IsSuccessfull": true, "Data": { "OrderId": "T-99" } }),
                ),
            }
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::DanayanTrader);
        cfg.dry_run = false;
        cfg.base_url = base_url;
        let adapter = HttpBrokerAdapter::new(cfg);
        let acc = Account::new(
            "t".into(),
            "c".into(),
            BrokerKind::DanayanTrader,
            "u".into(),
            "p".into(),
        );
        let sess = SessionState {
            account_id: acc.id.clone(),
            broker: BrokerKind::DanayanTrader,
            token: "tok".into(),
            cookie_header: None,
            buying_power: 0,
            bourse_code: None,
            logged_in_at: Utc::now(),
            dry_run: false,
        };
        let req = OrderRequest {
            symbol_isin: "IRO1FOLD0001".into(),
            symbol_name: "فولاد".into(),
            side: OrderSide::Buy,
            price: 4500,
            quantity: 100,
            validity: OrderValidity::Day,
            use_buying_power: false,
        };

        for bad in ["html", "text", "empty_json", "rejected", "401"] {
            *mode.write().unwrap() = bad.to_string();
            let res = adapter.place_order(&sess, &acc, &req).await.unwrap();
            assert!(!res.success, "mode {bad} should not succeed");
        }
        *mode.write().unwrap() = "rejected".to_string();
        assert_eq!(
            adapter
                .place_order(&sess, &acc, &req)
                .await
                .unwrap()
                .message,
            "رد شد"
        );

        *mode.write().unwrap() = "ok".to_string();
        let ok_res = adapter.place_order(&sess, &acc, &req).await.unwrap();
        assert!(ok_res.success);
        assert_eq!(ok_res.broker_order_id.as_deref(), Some("T-99"));

        handle.abort();
    }

    #[tokio::test]
    async fn test_tadbir_non_captcha_failure_returns_auth_failed_with_url() {
        let (base_url, handle) = spawn_mock_server(move |req| match req.path.as_str() {
            "/Web/V2/Authenticate/GetFailedLoginIpAddress" => {
                MockHttpResp::json(200, json!({ "Data": false, "IsSuccessfull": true }))
            }
            "/Web/V1/Authenticate/GetCaptchaImage/Captcha" => MockHttpResp::json(
                200,
                json!({
                    "Data": { "Captcha": "AAAA", "CaptchaKey": "ck-1" },
                    "IsSuccessfull": true
                }),
            ),
            "/Web/V2/Authenticate/Login" => MockHttpResp::json(
                200,
                json!({
                    "Data": null,
                    "IsSuccessfull": false,
                    "MessageDesc": "نام کاربری یا کلمه عبور اشتباه است"
                }),
            ),
            _ => MockHttpResp::text(404, "not found"),
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::DanayanTrader);
        cfg.dry_run = false;
        cfg.base_url = base_url.clone();
        let adapter = HttpBrokerAdapter::new(cfg);
        let acc = Account::new(
            "دانایان".into(),
            "سهام".into(),
            BrokerKind::DanayanTrader,
            "u1".into(),
            "wrong_pass".into(),
        );

        let err = adapter.login(&acc, None).await.unwrap_err();
        match err {
            BrokerError::AuthFailed(msg) => {
                assert!(msg.contains("نام کاربری یا کلمه عبور اشتباه است"), "msg: {msg}");
                assert!(msg.contains(&base_url), "missing URL in: {msg}");
                assert!(
                    msg.contains("/Web/V2/Authenticate/Login"),
                    "missing login path in: {msg}"
                );
            }
            other => panic!("expected AuthFailed, got {other:?}"),
        }

        handle.abort();
    }

    #[tokio::test]
    async fn test_buying_power_rejects_empty_json_and_unconfirmed_order_has_no_id() {
        let (base_url, handle) = spawn_mock_server(move |req| match req.path.as_str() {
            "/Web/V1/Customer/GetRemain" => MockHttpResp::json(200, json!({})),
            "/Web/V1/Order/Post" => MockHttpResp::json(
                200,
                json!({
                    "IsSuccessfull": false,
                    "Data": { "OrderId": "UNCONFIRMED-123" },
                    "MessageDesc": "اعتبار کافی نیست"
                }),
            ),
            _ => MockHttpResp::text(404, "not found"),
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::DanayanTrader);
        cfg.dry_run = false;
        cfg.base_url = base_url;
        let adapter = HttpBrokerAdapter::new(cfg);
        let acc = Account::new(
            "t".into(),
            "c".into(),
            BrokerKind::DanayanTrader,
            "u".into(),
            "p".into(),
        );
        let sess = SessionState {
            account_id: acc.id.clone(),
            broker: BrokerKind::DanayanTrader,
            token: "tok".into(),
            cookie_header: None,
            buying_power: 50_000,
            bourse_code: None,
            logged_in_at: Utc::now(),
            dry_run: false,
        };

        let bp_err = adapter.fetch_buying_power(&sess).await.unwrap_err();
        assert!(
            matches!(bp_err, BrokerError::Protocol(_)),
            "expected Protocol error for empty {{}}, got {bp_err:?}"
        );

        let req = OrderRequest {
            symbol_isin: "IRO1FOLD0001".into(),
            symbol_name: "فولاد".into(),
            side: OrderSide::Buy,
            price: 4500,
            quantity: 100,
            validity: OrderValidity::Day,
            use_buying_power: false,
        };
        let ord_res = adapter.place_order(&sess, &acc, &req).await.unwrap();
        assert!(!ord_res.success);
        assert_eq!(ord_res.broker_order_id, None);
        assert_eq!(ord_res.message, "اعتبار کافی نیست");

        handle.abort();
    }

    #[tokio::test]
    async fn test_opaque_colon_tokens_and_single_merged_cookie_header() {
        let recorded = Arc::new(RwLock::new(Vec::<MockHttpReq>::new()));
        let rec = Arc::clone(&recorded);
        let (base_url, handle) = spawn_mock_server(move |req| {
            rec.write().unwrap().push(req.clone());
            match req.path.as_str() {
                "/Web/V2/Authenticate/GetFailedLoginIpAddress" => {
                    MockHttpResp::json(200, json!({ "Data": false, "IsSuccessfull": true }))
                }
                "/Web/V2/Authenticate/Login" => MockHttpResp::json(
                    200,
                    json!({
                        "Data": { "UserName": "u1", "Token": "uid42:hmac_secret_xyz" },
                        "IsSuccessfull": true
                    }),
                ),
                "/Account/SetCookie" => {
                    MockHttpResp::html(302, "").with_header("Set-Cookie", "ASP.NET_SessionId=s1; HttpOnly")
                }
                "/Web/V1/Customer/GetRemain" | "/api/v1/oms/remain" => {
                    MockHttpResp::json(200, json!({ "Data": { "RealPower": 77_000_000 }, "IsSuccessfull": true }))
                }
                "/Web/V1/Order/Post" => {
                    MockHttpResp::json(200, json!({ "IsSuccessfull": true, "Data": { "OrderId": "OK-1" } }))
                }
                _ => MockHttpResp::text(404, "not found"),
            }
        })
        .await;

        // 1) Tadbir token containing ':' must remain Authorization: BasicAuthentication uid42:hmac_secret_xyz
        let mut tadbir_cfg = BrokerEndpointConfig::default_for(BrokerKind::DanayanTrader);
        tadbir_cfg.dry_run = false;
        tadbir_cfg.base_url = base_url.clone();
        let tadbir_adapter = HttpBrokerAdapter::new(tadbir_cfg);
        let acc = Account::new("t".into(), "c".into(), BrokerKind::DanayanTrader, "u1".into(), "p1".into());
        let sess = tadbir_adapter.login(&acc, None).await.unwrap();
        assert_eq!(sess.token, "uid42:hmac_secret_xyz");
        assert_eq!(tadbir_adapter.fetch_buying_power(&sess).await.unwrap(), 77_000_000);

        let valid_req = OrderRequest {
            symbol_isin: "IRO1FOLD0001".into(),
            symbol_name: "فولاد".into(),
            side: OrderSide::Buy,
            price: 4500,
            quantity: 100,
            validity: OrderValidity::Day,
            use_buying_power: false,
        };
        let ord = tadbir_adapter.place_order(&sess, &acc, &valid_req).await.unwrap();
        assert!(ord.success);

        {
            let reqs = recorded.read().unwrap();
            let remain_req = reqs.iter().find(|r| r.path == "/Web/V1/Customer/GetRemain").unwrap();
            assert_eq!(
                remain_req.headers.get("authorization").map(String::as_str),
                Some("BasicAuthentication uid42:hmac_secret_xyz")
            );
            assert!(!remain_req.headers.contains_key("uid42"));
            let order_req = reqs.iter().find(|r| r.path == "/Web/V1/Order/Post").unwrap();
            assert_eq!(
                order_req.headers.get("authorization").map(String::as_str),
                Some("BasicAuthentication uid42:hmac_secret_xyz")
            );
            assert!(!order_req.headers.contains_key("uid42"));
        }

        // 2) Mofid/GenericRest opaque token containing ':' must remain Authorization: Bearer urn:oauth2:tok
        recorded.write().unwrap().clear();
        let mut mofid_cfg = BrokerEndpointConfig::default_for(BrokerKind::MofidEasyTrader);
        mofid_cfg.dry_run = false;
        mofid_cfg.base_url = base_url.clone();
        mofid_cfg.api_base_url = Some(base_url.clone());
        let mofid_adapter = HttpBrokerAdapter::new(mofid_cfg);
        let mofid_sess = SessionState {
            account_id: "m1".into(),
            broker: BrokerKind::MofidEasyTrader,
            token: "urn:oauth2:opaque_token_abc".into(),
            cookie_header: None,
            buying_power: 0,
            bourse_code: None,
            logged_in_at: Utc::now(),
            dry_run: false,
        };
        assert_eq!(mofid_adapter.fetch_buying_power(&mofid_sess).await.unwrap(), 77_000_000);
        {
            let reqs = recorded.read().unwrap();
            let remain_req = reqs.last().unwrap();
            assert_eq!(
                remain_req.headers.get("authorization").map(String::as_str),
                Some("Bearer urn:oauth2:opaque_token_abc")
            );
            assert!(!remain_req.headers.contains_key("urn"));
        }

        // 3) custom_auth_header = "Cookie: b=2" + cookie_header = "a=1" emits ONE merged Cookie header
        recorded.write().unwrap().clear();
        let mut cookie_cfg = BrokerEndpointConfig::default_for(BrokerKind::DanayanTrader);
        cookie_cfg.dry_run = false;
        cookie_cfg.base_url = base_url;
        cookie_cfg.cookie_header = Some("a=1; shared=old".into());
        cookie_cfg.custom_auth_header = Some("Cookie: shared=new; b=2".into());
        let cookie_adapter = HttpBrokerAdapter::new(cookie_cfg);
        let manual_sess = cookie_adapter.login(&acc, None).await.unwrap();
        assert_eq!(manual_sess.buying_power, 77_000_000);
        {
            let reqs = recorded.read().unwrap();
            let remain_req = reqs.last().unwrap();
            let cookie_headers: Vec<&str> = remain_req
                .raw_headers
                .iter()
                .filter(|(k, _)| k == "cookie")
                .map(|(_, v)| v.as_str())
                .collect();
            assert_eq!(cookie_headers.len(), 1, "expected single merged Cookie header, got {cookie_headers:?}");
            let merged = cookie_headers[0];
            assert!(merged.contains("a=1"), "missing a=1 in {merged}");
            assert!(merged.contains("b=2"), "missing b=2 in {merged}");
            assert!(merged.contains("shared=new"), "missing shared=new in {merged}");
            assert!(!merged.contains("shared=old"), "stale shared=old in {merged}");
        }

        handle.abort();
    }

    #[tokio::test]
    async fn test_place_and_edit_order_reject_invalid_inputs_without_http() {
        let hit_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hc = Arc::clone(&hit_count);
        let (base_url, handle) = spawn_mock_server(move |_req| {
            hc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            MockHttpResp::json(200, json!({ "IsSuccessfull": true, "Data": { "OrderId": "SHOULD-NOT-FIRE" } }))
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::DanayanTrader);
        cfg.dry_run = false;
        cfg.base_url = base_url;
        let adapter = HttpBrokerAdapter::new(cfg);
        let acc = Account::new("t".into(), "c".into(), BrokerKind::DanayanTrader, "u".into(), "p".into());
        let sess = SessionState {
            account_id: acc.id.clone(),
            broker: BrokerKind::DanayanTrader,
            token: "tok".into(),
            cookie_header: None,
            buying_power: 0,
            bourse_code: None,
            logged_in_at: Utc::now(),
            dry_run: false,
        };

        for bad_order in [
            OrderRequest {
                symbol_isin: "   ".into(),
                symbol_name: "فولاد".into(),
                side: OrderSide::Buy,
                price: 4500,
                quantity: 100,
                validity: OrderValidity::Day,
                use_buying_power: false,
            },
            OrderRequest {
                symbol_isin: "IRO1FOLD0001".into(),
                symbol_name: "فولاد".into(),
                side: OrderSide::Buy,
                price: 0,
                quantity: 100,
                validity: OrderValidity::Day,
                use_buying_power: false,
            },
            OrderRequest {
                symbol_isin: "IRO1FOLD0001".into(),
                symbol_name: "فولاد".into(),
                side: OrderSide::Buy,
                price: 4500,
                quantity: 0,
                validity: OrderValidity::Day,
                use_buying_power: false,
            },
            OrderRequest {
                symbol_isin: "IRO1FOLD0001".into(),
                symbol_name: "فولاد".into(),
                side: OrderSide::Sell,
                price: -10,
                quantity: -5,
                validity: OrderValidity::Day,
                use_buying_power: false,
            },
        ] {
            let res = adapter.place_order(&sess, &acc, &bad_order).await.unwrap();
            assert!(!res.success, "expected rejection for {bad_order:?}");
            assert_eq!(res.broker_order_id, None);
        }

        assert!(adapter.edit_order(&sess, "", 4500, 100).await.is_err());
        assert!(adapter.edit_order(&sess, "ORD-1", 0, 100).await.is_err());
        assert!(adapter.edit_order(&sess, "ORD-1", 4500, 0).await.is_err());
        assert_eq!(hit_count.load(std::sync::atomic::Ordering::SeqCst), 0);

        handle.abort();
    }

    #[tokio::test]
    async fn test_cancel_order_rejects_empty_order_id_without_http() {
        let hit_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hc = Arc::clone(&hit_count);
        let (base_url, handle) = spawn_mock_server(move |_req| {
            hc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            MockHttpResp::json(200, json!({ "IsSuccessfull": true }))
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::DanayanTrader);
        cfg.dry_run = false;
        cfg.base_url = base_url;
        let adapter = HttpBrokerAdapter::new(cfg);
        let sess = SessionState {
            account_id: "acc-1".into(),
            broker: BrokerKind::DanayanTrader,
            token: "tok".into(),
            cookie_header: None,
            buying_power: 0,
            bourse_code: None,
            logged_in_at: Utc::now(),
            dry_run: false,
        };

        for bad_id in ["", "   ", "\t\n"] {
            let err = adapter.cancel_order(&sess, bad_id).await.unwrap_err();
            assert!(
                matches!(err, BrokerError::Protocol(_)),
                "expected BrokerError::Protocol for {bad_id:?}, got {err:?}"
            );
        }
        assert_eq!(hit_count.load(std::sync::atomic::Ordering::SeqCst), 0);

        handle.abort();
    }
}
