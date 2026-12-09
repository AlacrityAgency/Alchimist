use async_trait::async_trait;
use cheetah_core::{Account, ActiveOrder, BrokerKind, LatencyResult, OrderRequest, OrderResult};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum BrokerError {
    #[error("کارگزاری نیاز به وارد کردن دستی کپچا دارد")]
    CaptchaRequired {
        /// Base64 PNG/JPEG image or challenge prompt for manual user entry
        captcha_image_base64: Option<String>,
        detail: String,
    },
    #[error("احراز هویت دو مرحله‌ای (کد تایید) مورد نیاز است: {detail}")]
    OtpRequired {
        contact_point: String,
        destination: Option<String>,
        detail: String,
    },
    #[error("احراز هویت ناموفق بود: {0}")]
    AuthFailed(String),
    #[error("خطای شبکه در ارتباط با کارگزاری: {0}")]
    Network(#[from] reqwest::Error),
    #[error("پاسخ نامعتبر از سرور کارگزاری: {0}")]
    Protocol(String),
    #[error("آداپتور کارگزاری یافت نشد")]
    UnsupportedBroker,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptchaChallenge {
    pub captcha_image_base64: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionState {
    pub account_id: String,
    pub broker: BrokerKind,
    pub token: String,
    #[serde(default)]
    pub cookie_header: Option<String>,
    pub buying_power: i64,
    pub bourse_code: Option<String>,
    pub logged_in_at: DateTime<Utc>,
    pub dry_run: bool,
}

#[async_trait]
pub trait BrokerAdapter: Send + Sync {
    fn kind(&self) -> BrokerKind;

    async fn login(
        &self,
        account: &Account,
        manual_captcha: Option<&str>,
    ) -> Result<SessionState, BrokerError>;

    async fn fetch_captcha(&self, _account_id: &str) -> Result<CaptchaChallenge, BrokerError> {
        Err(BrokerError::UnsupportedBroker)
    }

    async fn submit_otp(
        &self,
        _account: &Account,
        _otp_code: &str,
    ) -> Result<SessionState, BrokerError> {
        Err(BrokerError::UnsupportedBroker)
    }

    async fn fetch_buying_power(&self, session: &SessionState) -> Result<i64, BrokerError>;

    async fn fetch_active_orders(
        &self,
        session: &SessionState,
        account: &Account,
    ) -> Result<Vec<ActiveOrder>, BrokerError>;

    async fn place_order(
        &self,
        session: &SessionState,
        account: &Account,
        order: &OrderRequest,
    ) -> Result<OrderResult, BrokerError>;

    async fn edit_order(
        &self,
        session: &SessionState,
        order_id: &str,
        new_price: i64,
        new_quantity: i64,
    ) -> Result<(), BrokerError>;

    async fn cancel_order(&self, session: &SessionState, order_id: &str) -> Result<(), BrokerError>;

    async fn measure_latency(&self) -> Result<LatencyResult, BrokerError>;
}
