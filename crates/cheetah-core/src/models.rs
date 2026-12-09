use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// All 22 supported Iranian stock broker platforms across the 20 broker families.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrokerKind {
    MofidEasyTrader,
    MofidTitan,
    AgahWeb,
    AgahOld,
    ExirWeb,
    ExirOld,
    FarabiHelium,
    NahayatNeoTrader,
    NahayatNahaRokh,
    OnlinePlus,
    BidarTrader,
    Chogan,
    DanayanTrader,
    Datx,
    HafezTrader,
    KianTrader,
    Lomino,
    Omex,
    Prana,
    RobotTrader,
    SkyTrader,
    Smart,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerMetadata {
    pub kind: BrokerKind,
    pub id: &'static str,
    pub display_name_fa: &'static str,
    pub platform_group: &'static str,
    pub default_base_url: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BrokerProtocol {
    TadbirOnlinePlus,
    ExirRayan,
    MofidEasyTrader,
    AgahAsa,
    #[default]
    GenericRest,
}

impl BrokerKind {
    pub const ALL: [BrokerKind; 22] = [
        BrokerKind::MofidEasyTrader,
        BrokerKind::MofidTitan,
        BrokerKind::AgahWeb,
        BrokerKind::AgahOld,
        BrokerKind::ExirWeb,
        BrokerKind::ExirOld,
        BrokerKind::FarabiHelium,
        BrokerKind::NahayatNeoTrader,
        BrokerKind::NahayatNahaRokh,
        BrokerKind::OnlinePlus,
        BrokerKind::BidarTrader,
        BrokerKind::Chogan,
        BrokerKind::DanayanTrader,
        BrokerKind::Datx,
        BrokerKind::HafezTrader,
        BrokerKind::KianTrader,
        BrokerKind::Lomino,
        BrokerKind::Omex,
        BrokerKind::Prana,
        BrokerKind::RobotTrader,
        BrokerKind::SkyTrader,
        BrokerKind::Smart,
    ];

    pub fn all() -> &'static [BrokerKind] {
        &Self::ALL
    }

    pub fn id(&self) -> &'static str {
        match self {
            Self::MofidEasyTrader => "mofid_easytrader",
            Self::MofidTitan => "mofid_titan",
            Self::AgahWeb => "agah_web",
            Self::AgahOld => "agah_old",
            Self::ExirWeb => "exir_web",
            Self::ExirOld => "exir_old",
            Self::FarabiHelium => "farabi_helium",
            Self::NahayatNeoTrader => "nahayat_neotrader",
            Self::NahayatNahaRokh => "nahayat_naharokh",
            Self::OnlinePlus => "online_plus",
            Self::BidarTrader => "bidar_trader",
            Self::Chogan => "chogan",
            Self::DanayanTrader => "danayan_trader",
            Self::Datx => "datx",
            Self::HafezTrader => "hafez_trader",
            Self::KianTrader => "kian_trader",
            Self::Lomino => "lomino",
            Self::Omex => "omex",
            Self::Prana => "prana",
            Self::RobotTrader => "robot_trader",
            Self::SkyTrader => "sky_trader",
            Self::Smart => "smart",
        }
    }

    pub fn display_name_fa(&self) -> &'static str {
        match self {
            Self::MofidEasyTrader => "مفید (ایزی‌تریدر)",
            Self::MofidTitan => "مفید (تایتان / همراه پلاس)",
            Self::AgahWeb => "آگاه (آسا وب جدید)",
            Self::AgahOld => "آگاه (نسخه قدیم)",
            Self::ExirWeb => "اکسیر (وب جدید)",
            Self::ExirOld => "اکسیر (وب قدیم)",
            Self::FarabiHelium => "فارابی (هلیوم)",
            Self::NahayatNeoTrader => "نهایت‌نگر (نئوتریدر)",
            Self::NahayatNahaRokh => "نهایت‌نگر (نهارخ موبایل)",
            Self::OnlinePlus => "آنلاین‌پلاس (تدبیر)",
            Self::BidarTrader => "بیدار تریدر",
            Self::Chogan => "چوگان",
            Self::DanayanTrader => "دانایان تریدر",
            Self::Datx => "داتکس",
            Self::HafezTrader => "حافظ تریدر",
            Self::KianTrader => "کیان تریدر",
            Self::Lomino => "لومینو",
            Self::Omex => "امکس",
            Self::Prana => "پرانا",
            Self::RobotTrader => "ربات‌تریدر",
            Self::SkyTrader => "اسکای‌تریدر",
            Self::Smart => "اسمارت",
        }
    }

    pub fn platform_group(&self) -> &'static str {
        match self {
            Self::MofidEasyTrader | Self::MofidTitan => "مفید",
            Self::AgahWeb | Self::AgahOld => "آگاه",
            Self::ExirWeb | Self::ExirOld => "اکسیر",
            Self::FarabiHelium => "فارابی",
            Self::NahayatNeoTrader | Self::NahayatNahaRokh => "نهایت‌نگر",
            Self::OnlinePlus => "تدبیر / آنلاین‌پلاس",
            _ => "سایر کارگزاری‌ها",
        }
    }

    pub fn default_protocol(&self) -> BrokerProtocol {
        match self {
            Self::OnlinePlus
            | Self::HafezTrader
            | Self::Prana
            | Self::Smart
            | Self::SkyTrader => BrokerProtocol::TadbirOnlinePlus,
            Self::ExirWeb
            | Self::ExirOld
            | Self::BidarTrader
            | Self::Chogan
            | Self::DanayanTrader
            | Self::KianTrader
            | Self::Omex
            | Self::Datx => BrokerProtocol::ExirRayan,
            Self::MofidEasyTrader | Self::MofidTitan => BrokerProtocol::MofidEasyTrader,
            Self::AgahWeb | Self::AgahOld => BrokerProtocol::AgahAsa,
            Self::FarabiHelium
            | Self::NahayatNeoTrader
            | Self::NahayatNahaRokh
            | Self::Lomino
            | Self::RobotTrader => BrokerProtocol::GenericRest,
        }
    }

    pub fn default_base_url(&self) -> &'static str {
        match self {
            Self::MofidEasyTrader => "https://d.easytrader.ir",
            Self::MofidTitan => "https://login.emofid.com",
            Self::AgahWeb => "https://online.agah.com",
            Self::AgahOld => "https://online.agah.com",
            Self::ExirWeb => "https://exir.ir",
            Self::ExirOld => "https://old.exir.ir",
            Self::FarabiHelium => "https://farabixo.irfarabi.com",
            Self::NahayatNeoTrader => "https://neotrader.nahayatnegar.com",
            Self::NahayatNahaRokh => "https://neotrader.nahayatnegar.com",
            Self::OnlinePlus => "https://onlineplus.ir",
            Self::BidarTrader => "https://bidartrader.ir",
            Self::Chogan => "https://chogantrader.ir",
            Self::DanayanTrader => "https://danayantrader.ir",
            Self::Datx => "https://datx.ir",
            Self::HafezTrader => "https://trader.hafezbroker.ir",
            Self::KianTrader => "https://kiantrader.ir",
            Self::Lomino => "https://mdpusher.lomino.ir",
            Self::Omex => "https://omex.ir",
            Self::Prana => "https://pranatrader.ir",
            Self::RobotTrader => "https://robottrader.ir",
            Self::SkyTrader => "https://skytrader.ir",
            Self::Smart => "https://smarttrader.ir",
        }
    }

    pub fn metadata(&self) -> BrokerMetadata {
        BrokerMetadata {
            kind: *self,
            id: self.id(),
            display_name_fa: self.display_name_fa(),
            platform_group: self.platform_group(),
            default_base_url: self.default_base_url(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub title: String,
    pub category: String,
    pub broker: BrokerKind,
    pub username: String,
    /// Stored encrypted at rest; plaintext only in memory when submitting/editing.
    pub password: String,
    pub bourse_code: Option<String>,
    pub buying_power: i64,
    pub is_logged_in: bool,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
}

impl Account {
    pub fn new(
        title: String,
        category: String,
        broker: BrokerKind,
        username: String,
        password: String,
    ) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            title,
            category,
            broker,
            username,
            password,
            bourse_code: None,
            buying_power: 0,
            is_logged_in: false,
            enabled: true,
            created_at: Utc::now(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderSide {
    Buy,
    Sell,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderValidity {
    Day,
    GoodTillCancel,
    FillAndKill,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderRequest {
    pub symbol_isin: String,
    pub symbol_name: String,
    pub side: OrderSide,
    pub price: i64,
    pub quantity: i64,
    pub validity: OrderValidity,
    pub use_buying_power: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderResult {
    pub id: String,
    pub account_id: String,
    pub account_title: String,
    pub broker: BrokerKind,
    pub symbol_isin: String,
    pub side: OrderSide,
    pub price: i64,
    pub quantity: i64,
    pub success: bool,
    pub broker_order_id: Option<String>,
    pub message: String,
    pub latency_ms: u64,
    pub dry_run: bool,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolState {
    Allowed,
    AllowedReserved,
    AllowedStopped,
    Forbidden,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SymbolInfo {
    pub isin: String,
    pub symbol: String,
    pub company_name: String,
    pub last_price: i64,
    pub close_price: i64,
    pub min_allowed_price: i64,
    pub max_allowed_price: i64,
    pub state: SymbolState,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarketDataStatus {
    pub source: String,
    pub total_symbols: usize,
    pub is_live: bool,
    pub updated_at: DateTime<Utc>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StaggerScope {
    #[default]
    Platforms,
    Accounts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VolumeStepMode {
    #[default]
    Disabled,
    Increment,
    Decrement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StopAfterUnit {
    #[default]
    Orders,
    Seconds,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StopOnAcceptMode {
    #[default]
    None,
    PerAccount,
    AllAccounts,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduleConfig {
    pub start_time: String, // "HH:MM:SS.mmm" local time
    pub end_time: String,   // "HH:MM:SS.mmm" local time
    #[serde(default)]
    pub smart_start_on_state: bool,
    #[serde(default = "default_true")]
    pub burst_enabled: bool,
    #[serde(default = "default_interval_ms")]
    pub interval_ms: u64,
    #[serde(default)]
    pub stagger_scope: StaggerScope,
    #[serde(default)]
    pub stagger_between_accounts_ms: u64,
    #[serde(default)]
    pub volume_step_mode: VolumeStepMode,
    #[serde(default = "default_volume_reset")]
    pub volume_reset_after: u32,
    #[serde(default = "default_stop_after")]
    pub stop_after_count: u32,
    #[serde(default)]
    pub stop_after_unit: StopAfterUnit,
    #[serde(default)]
    pub stop_on_broker_accept: StopOnAcceptMode,
    #[serde(default)]
    pub warmup_enabled: bool,
    #[serde(default = "default_warmup_ms")]
    pub warmup_before_ms: u64,
    #[serde(default = "default_burst_count")]
    pub burst_count: u32,
    #[serde(default)]
    pub auto_start_on_allowed: bool,
    #[serde(default = "default_true")]
    pub dry_run: bool,
}

fn default_true() -> bool {
    true
}
fn default_interval_ms() -> u64 {
    100
}
fn default_volume_reset() -> u32 {
    50
}
fn default_stop_after() -> u32 {
    2000
}
fn default_warmup_ms() -> u64 {
    3500
}
fn default_burst_count() -> u32 {
    1
}

impl Default for ScheduleConfig {
    fn default() -> Self {
        Self {
            start_time: "08:44:58.000".into(),
            end_time: "08:45:10.000".into(),
            smart_start_on_state: false,
            burst_enabled: true,
            interval_ms: 100,
            stagger_scope: StaggerScope::Platforms,
            stagger_between_accounts_ms: 0,
            volume_step_mode: VolumeStepMode::Disabled,
            volume_reset_after: 50,
            stop_after_count: 2000,
            stop_after_unit: StopAfterUnit::Orders,
            stop_on_broker_accept: StopOnAcceptMode::None,
            warmup_enabled: false,
            warmup_before_ms: 3500,
            burst_count: 1,
            auto_start_on_allowed: false,
            dry_run: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileConfig {
    pub id: String,
    pub name: String,
    pub schedule: ScheduleConfig,
    pub default_order: Option<OrderRequest>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ActiveOrderStatus {
    #[default]
    Open,
    PartiallyFilled,
    Filled,
    Cancelled,
    Rejected,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveOrder {
    pub order_id: String,
    pub account_id: String,
    pub account_title: String,
    pub broker: BrokerKind,
    pub symbol_isin: String,
    pub symbol_name: String,
    pub side: OrderSide,
    pub price: i64,
    pub quantity: i64,
    pub filled_quantity: i64,
    pub order_book_row: Option<u8>,
    pub queue_position: Option<u32>,
    pub queue_total: Option<u32>,
    pub status: ActiveOrderStatus,
    pub dry_run: bool,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerEndpointConfig {
    pub broker: BrokerKind,
    #[serde(default)]
    pub protocol: BrokerProtocol,
    pub base_url: String,
    pub order_path: String,
    pub login_path: String,
    #[serde(default = "default_orders_path")]
    pub orders_path: String,
    #[serde(default = "default_edit_order_path")]
    pub edit_order_path: String,
    #[serde(default = "default_cancel_order_path")]
    pub cancel_order_path: String,
    #[serde(default = "default_remain_path")]
    pub remain_path: String,
    #[serde(default)]
    pub custom_auth_header: Option<String>,
    #[serde(default)]
    pub cookie_header: Option<String>,
    pub dry_run: bool,
    pub timeout_ms: u64,
}

fn default_orders_path() -> String {
    "/api/v1/orders".to_string()
}
fn default_edit_order_path() -> String {
    "/api/v1/order/edit".to_string()
}
fn default_cancel_order_path() -> String {
    "/api/v1/order/cancel".to_string()
}
fn default_remain_path() -> String {
    "/api/v1/remain".to_string()
}

impl BrokerEndpointConfig {
    pub fn default_for(kind: BrokerKind) -> Self {
        let protocol = kind.default_protocol();
        let (order_path, orders_path, edit_order_path, cancel_order_path, remain_path) =
            match protocol {
                BrokerProtocol::TadbirOnlinePlus => (
                    "/Web/V1/Order/Post",
                    "/Web/V1/Order/GetOpenOrders",
                    "/Web/V1/Order/Edit",
                    "/Web/V1/Order/Cancel",
                    "/Web/V1/Customer/GetRemain",
                ),
                BrokerProtocol::ExirRayan => (
                    "/api/v1/order",
                    "/api/v1/order/open",
                    "/api/v1/order/edit",
                    "/api/v1/order/cancel",
                    "/api/v1/accounting/remain",
                ),
                BrokerProtocol::MofidEasyTrader => (
                    "/api/v1/oms/order",
                    "/api/v1/oms/orders/open",
                    "/api/v1/oms/order/edit",
                    "/api/v1/oms/order/cancel",
                    "/api/v1/oms/remain",
                ),
                BrokerProtocol::AgahAsa => (
                    "/api/v1/Order/Send",
                    "/api/v1/Order/OpenOrders",
                    "/api/v1/Order/Edit",
                    "/api/v1/Order/Cancel",
                    "/api/v1/Account/Remain",
                ),
                BrokerProtocol::GenericRest => (
                    "/api/v1/order",
                    "/api/v1/orders",
                    "/api/v1/order/edit",
                    "/api/v1/order/cancel",
                    "/api/v1/remain",
                ),
            };
        Self {
            broker: kind,
            protocol,
            base_url: kind.default_base_url().to_string(),
            order_path: order_path.to_string(),
            login_path: "/api/v1/auth/login".to_string(),
            orders_path: orders_path.to_string(),
            edit_order_path: edit_order_path.to_string(),
            cancel_order_path: cancel_order_path.to_string(),
            remain_path: remain_path.to_string(),
            custom_auth_header: None,
            cookie_header: None,
            dry_run: true,
            timeout_ms: 5000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LatencyResult {
    pub broker: BrokerKind,
    pub url: String,
    pub rtt_ms: Option<u64>,
    pub reachable: bool,
    pub detail: String,
}
