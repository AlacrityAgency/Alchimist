use crate::traits::{BrokerAdapter, BrokerError, SessionState};
use async_trait::async_trait;
use cheetah_core::{
    Account, ActiveOrder, ActiveOrderStatus, BrokerEndpointConfig, BrokerKind, BrokerProtocol,
    LatencyResult, OrderRequest, OrderResult, OrderSide, OrderValidity,
};
use chrono::Utc;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::RwLock;
use std::time::{Duration, Instant};
use uuid::Uuid;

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
struct GenericOrderResponse {
    order_id: Option<String>,
    #[serde(rename = "orderId")]
    order_id_camel: Option<String>,
    id: Option<String>,
    success: Option<bool>,
    #[serde(rename = "IsSuccessfull")]
    is_successful_tadbir: Option<bool>,
    message: Option<String>,
    #[serde(rename = "MessageDesc")]
    message_desc: Option<String>,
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
}

impl HttpBrokerAdapter {
    pub fn new(config: BrokerEndpointConfig) -> Self {
        let client = Client::builder()
            .cookie_store(true)
            .tcp_nodelay(true)
            .pool_max_idle_per_host(32)
            .timeout(Duration::from_millis(config.timeout_ms.max(1000)))
            .user_agent("Alchimist/0.3 (Clean-Room Desktop Client)")
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            kind: config.broker,
            config: RwLock::new(config),
            client,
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

    fn apply_auth(
        &self,
        mut req: reqwest::RequestBuilder,
        cfg: &BrokerEndpointConfig,
        session: &SessionState,
    ) -> reqwest::RequestBuilder {
        let base = cfg.base_url.trim_end_matches('/');
        req = req.header("Origin", base).header("Referer", format!("{base}/"));

        let cookie = session
            .cookie_header
            .as_deref()
            .or(cfg.cookie_header.as_deref());
        if let Some(c) = cookie {
            let trimmed = c.trim();
            if !trimmed.is_empty() {
                req = req.header("Cookie", trimmed);
            }
        }

        if let Some(custom) = cfg.custom_auth_header.as_deref() {
            let trimmed = custom.trim();
            if !trimmed.is_empty() {
                if let Some((k, v)) = trimmed.split_once(':') {
                    return req.header(k.trim(), v.trim());
                }
                return req.header("Authorization", trimmed);
            }
        }

        if !session.token.trim().is_empty() && !session.token.starts_with("dry-token-") {
            req = req.bearer_auth(session.token.trim());
        }
        req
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
            && (cfg.custom_auth_header.as_deref().is_some_and(|s| !s.trim().is_empty())
                || cfg.cookie_header.as_deref().is_some_and(|s| !s.trim().is_empty()));

        if !has_manual_session && (account.username.trim().is_empty() || account.password.trim().is_empty()) {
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

        if cfg.custom_auth_header.as_deref().is_some_and(|s| !s.trim().is_empty())
            || cfg.cookie_header.as_deref().is_some_and(|s| !s.trim().is_empty())
        {
            let sess = SessionState {
                account_id: account.id.clone(),
                broker: self.kind,
                token: cfg.custom_auth_header.clone().unwrap_or_default(),
                cookie_header: cfg.cookie_header.clone(),
                buying_power: account.buying_power,
                bourse_code: account.bourse_code.clone(),
                logged_in_at: Utc::now(),
                dry_run: false,
            };
            let bp = self.fetch_buying_power(&sess).await.unwrap_or(account.buying_power);
            return Ok(SessionState {
                buying_power: bp,
                ..sess
            });
        }

        let url = Self::join_url(&cfg.base_url, &cfg.login_path);
        let resp = self
            .client
            .post(&url)
            .json(&GenericLoginPayload {
                username: &account.username,
                password: &account.password,
                captcha: manual_captcha,
            })
            .send()
            .await?;

        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(BrokerError::AuthFailed(format!(
                "HTTP {}: {}",
                status.as_u16(),
                text.chars().take(180).collect::<String>()
            )));
        }

        let parsed: GenericLoginResponse = serde_json::from_str(&text)
            .map_err(|e| BrokerError::Protocol(format!("JSON login parse: {e}")))?;

        if parsed.requires_captcha.unwrap_or(false) && manual_captcha.is_none() {
            return Err(BrokerError::CaptchaRequired {
                captcha_image_base64: parsed.captcha_image,
                detail: parsed
                    .message
                    .unwrap_or_else(|| "ورود به این کارگزاری نیازمند کد امنیتی است".into()),
            });
        }

        let token = parsed
            .token
            .or(parsed.access_token)
            .ok_or_else(|| BrokerError::AuthFailed("توکن نشست در پاسخ یافت نشد".into()))?;

        Ok(SessionState {
            account_id: account.id.clone(),
            broker: self.kind,
            token,
            cookie_header: None,
            buying_power: parsed.buying_power.unwrap_or(account.buying_power),
            bourse_code: parsed.bourse_code.or_else(|| account.bourse_code.clone()),
            logged_in_at: Utc::now(),
            dry_run: false,
        })
    }

    async fn fetch_buying_power(&self, session: &SessionState) -> Result<i64, BrokerError> {
        let cfg = self.config();
        if cfg.dry_run || session.dry_run {
            return Ok(session.buying_power);
        }
        let url = Self::join_url(&cfg.base_url, &cfg.remain_path);
        let resp = self
            .apply_auth(self.client.get(&url), &cfg, session)
            .send()
            .await?;
        if !resp.status().is_success() {
            return Ok(session.buying_power);
        }
        let val: Value = resp.json().await.unwrap_or(Value::Null);
        Ok(parse_buying_power_value(&val).unwrap_or(session.buying_power))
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
        let url = Self::join_url(&cfg.base_url, &cfg.orders_path);
        let resp = self
            .apply_auth(self.client.get(&url), &cfg, session)
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(BrokerError::Protocol(format!(
                "دریافت سفارش‌ها ناموفق: HTTP {}",
                resp.status().as_u16()
            )));
        }
        let val: Value = resp.json().await.unwrap_or(Value::Null);
        Ok(parse_active_orders_value(&val, account))
    }

    async fn place_order(
        &self,
        session: &SessionState,
        account: &Account,
        order: &OrderRequest,
    ) -> Result<OrderResult, BrokerError> {
        let cfg = self.config();
        let started = Instant::now();

        if cfg.dry_run || session.dry_run {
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

        let url = Self::join_url(&cfg.base_url, &cfg.order_path);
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
                let ok_status = r.status().is_success();
                let body = r.text().await.unwrap_or_default();
                let parsed = serde_json::from_str::<GenericOrderResponse>(&body).ok();
                let broker_order_id = parsed.as_ref().and_then(|p| {
                    p.order_id
                        .clone()
                        .or_else(|| p.order_id_camel.clone())
                        .or_else(|| p.id.clone())
                });
                let success = ok_status
                    && parsed
                        .as_ref()
                        .and_then(|p| p.success.or(p.is_successful_tadbir))
                        .unwrap_or(true);
                let message = parsed
                    .and_then(|p| p.message.or(p.message_desc))
                    .unwrap_or_else(|| {
                        format!(
                            "HTTP پاسخ: {}",
                            if ok_status { "موفق" } else { "ناموفق" }
                        )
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
        let cfg = self.config();
        if cfg.dry_run || session.dry_run {
            return Ok(());
        }
        let url = Self::join_url(&cfg.base_url, &cfg.edit_order_path);
        let payload = build_edit_payload(cfg.protocol, order_id, new_price, new_quantity);
        let resp = self
            .apply_auth(self.client.post(&url), &cfg, session)
            .json(&payload)
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(BrokerError::Protocol(format!(
                "ویرایش ناموفق: HTTP {}",
                resp.status().as_u16()
            )));
        }
        Ok(())
    }

    async fn cancel_order(&self, session: &SessionState, order_id: &str) -> Result<(), BrokerError> {
        let cfg = self.config();
        if cfg.dry_run || session.dry_run {
            return Ok(());
        }
        let url = Self::join_url(&cfg.base_url, &cfg.cancel_order_path);
        let resp = self
            .apply_auth(self.client.post(&url), &cfg, session)
            .json(&json!({ "orderId": order_id, "order_id": order_id }))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(BrokerError::Protocol(format!(
                "لغو ناموفق: HTTP {}",
                resp.status().as_u16()
            )));
        }
        Ok(())
    }

    async fn measure_latency(&self) -> Result<LatencyResult, BrokerError> {
        let cfg = self.config();
        let started = Instant::now();
        let res = self
            .client
            .head(&cfg.base_url)
            .timeout(Duration::from_millis(3000))
            .send()
            .await;
        let rtt = started.elapsed().as_millis() as u64;
        match res {
            Ok(resp) => Ok(LatencyResult {
                broker: self.kind,
                url: cfg.base_url,
                rtt_ms: Some(rtt),
                reachable: true,
                detail: format!("HTTP {}", resp.status().as_u16()),
            }),
            Err(e) => Ok(LatencyResult {
                broker: self.kind,
                url: cfg.base_url,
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
        let adapter = HttpBrokerAdapter::new(BrokerEndpointConfig::default_for(BrokerKind::MofidEasyTrader));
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
}
