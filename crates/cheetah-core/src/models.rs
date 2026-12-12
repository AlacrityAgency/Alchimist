use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// All 22 supported Iranian stock broker platforms across the 20 broker families.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrokerKind {
    #[serde(alias = "mofid_easytrader")]
    MofidEasyTrader,
    MofidTitan,
    AgahWeb,
    AgahOld,
    ExirWeb,
    ExirOld,
    FarabiHelium,
    #[serde(alias = "nahayat_neotrader")]
    NahayatNeoTrader,
    #[serde(alias = "nahayat_naharokh")]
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
    pub default_web_login_url: &'static str,
    pub requires_custom_portal_url: bool,
    pub auth_notes_fa: &'static str,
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
            | Self::SkyTrader
            | Self::DanayanTrader => BrokerProtocol::TadbirOnlinePlus,
            Self::ExirWeb
            | Self::ExirOld
            | Self::BidarTrader
            | Self::Chogan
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
            Self::MofidTitan => "https://d.easytrader.ir",
            Self::AgahWeb => "https://online.agah.com",
            Self::AgahOld => "https://online.agah.com",
            Self::ExirWeb => "https://exir.tadbirrlc.com",
            Self::ExirOld => "https://exir.tadbirrlc.com",
            Self::FarabiHelium => "https://farabixo.irfarabi.com",
            Self::NahayatNeoTrader => "https://neotrader.nahayatnegar.com",
            Self::NahayatNahaRokh => "https://mobotrader.nahayatnegar.com",
            Self::OnlinePlus => "https://onlineplus.tadbirrlc.com",
            Self::BidarTrader => "https://bidartrader.ir",
            Self::Chogan => "https://bsbourse.ir",
            Self::DanayanTrader => "https://api.danayan.broker",
            Self::Datx => "https://datx.ir",
            Self::HafezTrader => "https://api.hafezbroker.ir",
            Self::KianTrader => "https://kiantrader.ir",
            Self::Lomino => "https://lomino.ir",
            Self::Omex => "",
            Self::Prana => "https://pranatrader.ir",
            Self::RobotTrader => "https://robottrader.ir",
            Self::SkyTrader => "https://api.samanbourse.ir",
            Self::Smart => "https://mobinsb.ir",
        }
    }

    pub fn default_web_login_url(&self) -> &'static str {
        match self {
            Self::DanayanTrader => "https://online.danayan.broker",
            Self::HafezTrader => "https://online.hafezbroker.ir",
            Self::SkyTrader => "https://online.samanbourse.ir",
            Self::MofidEasyTrader | Self::MofidTitan => "https://d.easytrader.ir",
            Self::NahayatNeoTrader => "https://neotrader.nahayatnegar.com",
            Self::NahayatNahaRokh => "https://mobotrader.nahayatnegar.com",
            Self::Smart => "https://online.mobinsb.ir",
            _ => self.default_base_url(),
        }
    }

    pub fn default_api_base_url(&self) -> &'static str {
        match self {
            Self::MofidEasyTrader | Self::MofidTitan => "https://api-mts.orbis.easytrader.ir",
            Self::AgahWeb | Self::AgahOld => "https://tseonlineapi.agah.com",
            Self::FarabiHelium => "https://gateway.farabixo.com/api/v2",
            Self::NahayatNeoTrader | Self::NahayatNahaRokh => "https://www.nahayatnegar.com",
            _ => self.default_base_url(),
        }
    }

    pub fn session_cookie_domains(&self) -> &'static [&'static str] {
        match self {
            Self::DanayanTrader => &["danayan.broker"],
            Self::HafezTrader => &["hafezbroker.ir"],
            Self::SkyTrader => &["samanbourse.ir"],
            Self::MofidEasyTrader | Self::MofidTitan => &["easytrader.ir", "emofid.com"],
            Self::AgahWeb | Self::AgahOld => &["agah.com"],
            Self::FarabiHelium => &["irfarabi.com", "farabixo.com"],
            Self::NahayatNeoTrader | Self::NahayatNahaRokh => &["nahayatnegar.com"],
            Self::BidarTrader => &["bidartrader.ir", "ebidar.com"],
            Self::ExirWeb | Self::ExirOld => &["tadbirrlc.com", "exirbroker.com"],
            Self::OnlinePlus => &["tadbirrlc.com"],
            Self::Chogan => &["bsbourse.ir"],
            Self::Smart => &["mobinsb.ir"],
            Self::Lomino => &["lomino.ir", "sdbroker.ir"],
            Self::Datx => &["datx.ir", "datxsoft.com"],
            Self::KianTrader => &["kiantrader.ir", "kian.trade"],
            Self::Prana => &["pranatrader.ir", "tadbirbroker.ir"],
            Self::RobotTrader => &["robottrader.ir"],
            Self::Omex => &[],
        }
    }

    pub fn matches_cookie_domain(&self, domain: &str) -> bool {
        let Some(normalized) = normalize_dns_domain(domain) else {
            return false;
        };
        self.session_cookie_domains().iter().any(|allowed| {
            let Some(allowed_norm) = normalize_dns_domain(allowed) else {
                return false;
            };
            normalized == allowed_norm || normalized.ends_with(&format!(".{allowed_norm}"))
        })
    }

    pub fn requires_custom_portal_url(&self) -> bool {
        matches!(
            self,
            Self::ExirWeb
                | Self::ExirOld
                | Self::OnlinePlus
                | Self::Chogan
                | Self::Smart
                | Self::Datx
                | Self::Lomino
                | Self::Omex
                | Self::RobotTrader
        )
    }

    pub fn auth_notes_fa(&self) -> &'static str {
        match self {
            Self::Omex => {
                "پلتفرم امکس دامنه عمومی ثابتی ندارد؛ لطفا آدرس دقیق پرتال کارگزاری خود را در تنظیمات وارد کنید و از ورود واقعی (مرورگر) استفاده نمایید."
            }
            Self::OnlinePlus | Self::Datx | Self::RobotTrader => {
                "دامنه پیش‌فرض این کارگزاری پاسخ نمی‌دهد یا در دسترس نیست (خطای DNS/Timeout)؛ لطفا آدرس دقیق پرتال کارگزاری خود را در تنظیمات وارد کرده و از ورود واقعی (مرورگر) استفاده کنید."
            }
            Self::Smart => {
                "پرتال ورود وب اسمارت (مبین‌سرمایه) روی online.mobinsb.ir تنظیم شده است (api.mobinsb.ir پاسخ نمی‌داد)؛ در صورت خطای ورود مستقیم، آدرس API یا پرتال اختصاصی را تنظیم کرده و از ورود واقعی (مرورگر) استفاده کنید."
            }
            Self::ExirWeb | Self::ExirOld | Self::Chogan | Self::Lomino => {
                "این پلتفرم در کارگزاری‌های مختلف با زیردامنه اختصاصی ارائه می‌شود؛ در صورت نیاز آدرس دقیق پرتال کارگزاری را در تنظیمات ثبت کرده و از ورود واقعی (مرورگر) استفاده کنید."
            }
            Self::MofidEasyTrader | Self::MofidTitan => {
                "ورود مستقیم از طریق OIDC مفید (login.emofid.com به d.easytrader.ir) با نام کاربری و کلمه عبور (و در صورت نیاز کپچا/کد تایید داخل برنامه) انجام می‌شود. ورود مرورگری در تنظیمات کارگزاری به‌عنوان پشتیبان موجود است."
            }
            Self::AgahWeb | Self::AgahOld => {
                "ورود مستقیم از طریق OIDC آگاه (auth.agah.com / my.agah.com) با نام کاربری، کلمه عبور و کپچای تصویری داخل برنامه انجام می‌شود. ورود مرورگری در تنظیمات کارگزاری به‌عنوان پشتیبان موجود است."
            }
            Self::FarabiHelium => {
                "ورود مستقیم از طریق OIDC فارابی (account.irfarabi.com) با نام کاربری، کلمه عبور و کپچای تصویری/کد تایید داخل برنامه انجام می‌شود."
            }
            Self::NahayatNeoTrader | Self::NahayatNahaRokh => {
                "ورود مستقیم از طریق API احراز هویت نهایت‌نگر (www.nahayatnegar.com/online/v2/api/auth) انجام می‌شود؛ ارسال سفارش لحظه‌ای از طریق کانال پوش/سوکت (msg.nahayatnegar.com) هنوز تایید زنده نشده است."
            }
            Self::BidarTrader => {
                "این کارگزاری دارای ورود تحت وب (SPA/SSO) است؛ برای دریافت نشست معتبر می‌توانید از ورود پشتیبان (مرورگر در تنظیمات) یا هدر/کوکی نشست استفاده کنید."
            }
            Self::DanayanTrader | Self::HafezTrader | Self::SkyTrader | Self::Prana => {
                "از پروتکل تدبیر آنلاین‌پلاس با کپچا/کد تایید کاربر یا «ورود واقعی (مرورگر)» پشتیبانی می‌کند."
            }
            Self::KianTrader => {
                "در صورت خطای ورود مستقیم، آدرس پرتال کارگزاری را در تنظیمات بررسی کرده یا از «ورود واقعی (مرورگر)» استفاده کنید."
            }
        }
    }

    pub fn metadata(&self) -> BrokerMetadata {
        BrokerMetadata {
            kind: *self,
            id: self.id(),
            display_name_fa: self.display_name_fa(),
            platform_group: self.platform_group(),
            default_base_url: self.default_base_url(),
            default_web_login_url: self.default_web_login_url(),
            requires_custom_portal_url: self.requires_custom_portal_url(),
            auth_notes_fa: self.auth_notes_fa(),
        }
    }
}

/// Validates a DNS hostname: 1..=253 ASCII bytes, >= 2 dot-separated labels,
/// each label 1..=63 chars of `[A-Za-z0-9-]`, not starting or ending with `-`.
pub fn is_valid_dns_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || !host.is_ascii() {
        return false;
    }
    let mut label_count = 0usize;
    for label in host.split('.') {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        if label.starts_with('-') || label.ends_with('-') {
            return false;
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return false;
        }
        label_count += 1;
    }
    label_count >= 2
}

/// Normalizes a cookie domain or URL hostname: rejects control characters,
/// strips at most one leading `.` (RFC 6265) and one optional trailing `.` (DNS root),
/// lowercases, and validates with `is_valid_dns_hostname`.
pub fn normalize_dns_domain(raw: &str) -> Option<String> {
    if raw.bytes().any(|b| b.is_ascii_control()) {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_leading = trimmed.strip_prefix('.').unwrap_or(trimmed);
    let without_trailing = without_leading.strip_suffix('.').unwrap_or(without_leading);
    let lower = without_trailing.to_ascii_lowercase();
    if is_valid_dns_hostname(&lower) {
        Some(lower)
    } else {
        None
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
    /// Persian symbol name (e.g. «فولاد») for log display; empty for legacy rows.
    #[serde(default)]
    pub symbol_name: String,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SymbolState {
    Allowed,
    AllowedReserved,
    AllowedStopped,
    Forbidden,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct OrderBookRow {
    pub number: u32,
    pub bid_count: i64,
    pub bid_volume: i64,
    pub bid_price: i64,
    pub ask_price: i64,
    pub ask_volume: i64,
    pub ask_count: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SymbolInfo {
    pub isin: String,
    pub symbol: String,
    pub company_name: String,
    pub last_price: i64,
    pub close_price: i64,
    pub min_allowed_price: i64,
    pub max_allowed_price: i64,
    pub state: SymbolState,
    #[serde(default)]
    pub market: String,
    #[serde(default)]
    pub ins_code: Option<String>,
    #[serde(default)]
    pub yesterday_price: i64,
    #[serde(default)]
    pub first_price: i64,
    #[serde(default)]
    pub intraday_min: i64,
    #[serde(default)]
    pub intraday_max: i64,
    #[serde(default)]
    pub volume: i64,
    #[serde(default)]
    pub trade_count: i64,
    #[serde(default)]
    pub trade_value: i64,
    #[serde(default)]
    pub flow: Option<i64>,
    #[serde(default)]
    pub y_val: Option<i64>,
    #[serde(default)]
    pub order_book: Vec<OrderBookRow>,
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
    #[serde(default)]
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
            dry_run: false,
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
    #[serde(default)]
    pub web_login_url: Option<String>,
    #[serde(default)]
    pub api_base_url: Option<String>,
    #[serde(default = "default_captcha_path")]
    pub captcha_path: String,
    #[serde(default = "default_otp_path")]
    pub otp_path: String,
    #[serde(default = "default_set_cookie_path")]
    pub set_cookie_path: String,
    #[serde(default)]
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
fn default_captcha_path() -> String {
    "/Web/V1/Authenticate/GetCaptchaImage/Captcha".to_string()
}
fn default_otp_path() -> String {
    "/Web/V2/Authenticate/CheckOTP".to_string()
}
fn default_set_cookie_path() -> String {
    "/Account/SetCookie".to_string()
}

impl BrokerEndpointConfig {
    pub fn default_for(kind: BrokerKind) -> Self {
        let protocol = kind.default_protocol();
        let (order_path, login_path, orders_path, edit_order_path, cancel_order_path, remain_path) =
            match protocol {
                BrokerProtocol::TadbirOnlinePlus => (
                    "/Web/V1/Order/Post",
                    "/Web/V2/Authenticate/Login",
                    "/Web/V1/Order/GetOpenOrders",
                    "/Web/V1/Order/Edit",
                    "/Web/V1/Order/Cancel",
                    "/Web/V1/Customer/GetRemain",
                ),
                BrokerProtocol::ExirRayan => (
                    "/api/v1/order",
                    "/api/v1/auth/login",
                    "/api/v1/order/open",
                    "/api/v1/order/edit",
                    "/api/v1/order/cancel",
                    "/api/v1/accounting/remain",
                ),
                BrokerProtocol::MofidEasyTrader => (
                    "/core/api/v2/order",
                    "/api/v1/auth/login",
                    "/core/api/order",
                    "/core/api/v2/order",
                    "/core/api/v2/delete-order",
                    "/easy/api/money",
                ),
                BrokerProtocol::AgahAsa => (
                    "/api/v1/order",
                    "/api/v1/auth/login",
                    "/api/v1/order/liveDecisions",
                    "/api/v1/order",
                    "/api/v1/order/{id}/cancel",
                    "/api/v1/financialaccounts/balances",
                ),
                BrokerProtocol::GenericRest => (
                    "/api/v1/order",
                    "/api/v1/auth/login",
                    "/api/v1/orders",
                    "/api/v1/order/edit",
                    "/api/v1/order/cancel",
                    "/api/v1/remain",
                ),
            };
        let (order_path, orders_path, edit_order_path, cancel_order_path) = match kind {
            BrokerKind::FarabiHelium => (
                "/orders",
                "/oms-orders",
                "/orders",
                "/orders/cancel",
            ),
            _ => (order_path, orders_path, edit_order_path, cancel_order_path),
        };
        let web_login = kind.default_web_login_url();
        let api_base = kind.default_api_base_url();
        Self {
            broker: kind,
            protocol,
            base_url: kind.default_base_url().to_string(),
            order_path: order_path.to_string(),
            login_path: login_path.to_string(),
            orders_path: orders_path.to_string(),
            edit_order_path: edit_order_path.to_string(),
            cancel_order_path: cancel_order_path.to_string(),
            remain_path: remain_path.to_string(),
            custom_auth_header: None,
            cookie_header: None,
            web_login_url: (!web_login.is_empty()).then(|| web_login.to_string()),
            api_base_url: (!api_base.is_empty()).then(|| api_base.to_string()),
            captcha_path: default_captcha_path(),
            otp_path: default_otp_path(),
            set_cookie_path: default_set_cookie_path(),
            dry_run: false,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_all_22_brokers_metadata_defaults_and_cookie_domains() {
        assert_eq!(BrokerKind::ALL.len(), 22);
        for &kind in BrokerKind::all() {
            let meta = kind.metadata();
            assert_eq!(meta.kind, kind);
            assert!(!meta.id.is_empty());
            assert!(!meta.display_name_fa.is_empty());
            assert_eq!(meta.default_web_login_url, kind.default_web_login_url());
            assert_eq!(meta.requires_custom_portal_url, kind.requires_custom_portal_url());
            assert_eq!(meta.auth_notes_fa, kind.auth_notes_fa());
            assert!(!kind.auth_notes_fa().is_empty());

            let cfg = BrokerEndpointConfig::default_for(kind);
            assert_eq!(cfg.broker, kind);
            assert_eq!(cfg.protocol, kind.default_protocol());
            assert_eq!(cfg.base_url, kind.default_base_url());
            assert!(!cfg.captcha_path.is_empty());
            assert!(!cfg.otp_path.is_empty());
            assert!(!cfg.set_cookie_path.is_empty());

            if kind == BrokerKind::Omex {
                assert_eq!(kind.default_base_url(), "");
                assert!(!kind.default_base_url().contains("omex.ir"));
                assert_eq!(kind.default_web_login_url(), "");
                assert_eq!(kind.default_api_base_url(), "");
                assert!(kind.requires_custom_portal_url());
                assert!(kind.session_cookie_domains().is_empty());
                assert!(cfg.web_login_url.is_none());
                assert!(cfg.api_base_url.is_none());
            } else {
                assert!(kind.default_base_url().starts_with("https://"));
                assert!(kind.default_web_login_url().starts_with("https://"));
                assert!(kind.default_api_base_url().starts_with("https://"));
                assert!(!kind.session_cookie_domains().is_empty());
                assert!(cfg.web_login_url.is_some());
                assert!(cfg.api_base_url.is_some());
            }
        }

        // Verify DanayanTrader uses TadbirOnlinePlus and separate web/api URLs
        assert_eq!(
            BrokerKind::DanayanTrader.default_protocol(),
            BrokerProtocol::TadbirOnlinePlus
        );
        assert_eq!(
            BrokerKind::DanayanTrader.default_base_url(),
            "https://api.danayan.broker"
        );
        assert_eq!(
            BrokerKind::DanayanTrader.default_web_login_url(),
            "https://online.danayan.broker"
        );
        assert_eq!(
            BrokerKind::DanayanTrader.default_api_base_url(),
            "https://api.danayan.broker"
        );
        let danayan_cfg = BrokerEndpointConfig::default_for(BrokerKind::DanayanTrader);
        assert_eq!(danayan_cfg.login_path, "/Web/V2/Authenticate/Login");
        assert_eq!(
            danayan_cfg.captcha_path,
            "/Web/V1/Authenticate/GetCaptchaImage/Captcha"
        );
        assert_eq!(danayan_cfg.otp_path, "/Web/V2/Authenticate/CheckOTP");
        assert_eq!(danayan_cfg.set_cookie_path, "/Account/SetCookie");

        // Verify Mofid, Nahayat, Hafez, Sky, Exir, Chogan, Smart, Lomino
        assert_eq!(
            BrokerKind::MofidTitan.default_base_url(),
            "https://d.easytrader.ir"
        );
        assert_eq!(
            BrokerKind::MofidEasyTrader.default_api_base_url(),
            "https://api-mts.orbis.easytrader.ir"
        );
        assert_eq!(
            BrokerKind::HafezTrader.default_base_url(),
            "https://api.hafezbroker.ir"
        );
        assert_eq!(
            BrokerKind::HafezTrader.default_web_login_url(),
            "https://online.hafezbroker.ir"
        );
        assert_eq!(
            BrokerKind::SkyTrader.default_base_url(),
            "https://api.samanbourse.ir"
        );
        assert_eq!(
            BrokerKind::SkyTrader.default_web_login_url(),
            "https://online.samanbourse.ir"
        );
        assert_eq!(
            BrokerKind::NahayatNahaRokh.default_base_url(),
            "https://mobotrader.nahayatnegar.com"
        );
        assert_eq!(
            BrokerKind::NahayatNeoTrader.default_api_base_url(),
            "https://www.nahayatnegar.com"
        );
        assert!(BrokerKind::ExirWeb.requires_custom_portal_url());
        assert!(BrokerKind::OnlinePlus.requires_custom_portal_url());
        assert!(BrokerKind::Chogan.requires_custom_portal_url());
        assert!(BrokerKind::Smart.requires_custom_portal_url());
        assert!(BrokerKind::Datx.requires_custom_portal_url());
        assert!(BrokerKind::RobotTrader.requires_custom_portal_url());
        assert!(!BrokerKind::DanayanTrader.requires_custom_portal_url());

        // Verify v0.6.2 verified broker endpoints
        assert_eq!(
            BrokerKind::AgahWeb.default_api_base_url(),
            "https://tseonlineapi.agah.com"
        );
        let agah_cfg = BrokerEndpointConfig::default_for(BrokerKind::AgahWeb);
        assert_eq!(agah_cfg.order_path, "/api/v1/order");
        assert_eq!(agah_cfg.orders_path, "/api/v1/order/liveDecisions");
        assert_eq!(agah_cfg.edit_order_path, "/api/v1/order");
        assert_eq!(agah_cfg.cancel_order_path, "/api/v1/order/{id}/cancel");
        assert_eq!(agah_cfg.remain_path, "/api/v1/financialaccounts/balances");

        let mofid_cfg = BrokerEndpointConfig::default_for(BrokerKind::MofidEasyTrader);
        assert_eq!(mofid_cfg.order_path, "/core/api/v2/order");
        assert_eq!(mofid_cfg.orders_path, "/core/api/order");
        assert_eq!(mofid_cfg.edit_order_path, "/core/api/v2/order");
        assert_eq!(mofid_cfg.cancel_order_path, "/core/api/v2/delete-order");
        assert_eq!(mofid_cfg.remain_path, "/easy/api/money");

        let farabi_cfg = BrokerEndpointConfig::default_for(BrokerKind::FarabiHelium);
        assert_eq!(
            farabi_cfg.api_base_url.as_deref(),
            Some("https://gateway.farabixo.com/api/v2")
        );
        assert_eq!(farabi_cfg.order_path, "/orders");
        assert_eq!(farabi_cfg.orders_path, "/oms-orders");
        assert_eq!(farabi_cfg.edit_order_path, "/orders");
        assert_eq!(farabi_cfg.cancel_order_path, "/orders/cancel");

        assert_eq!(
            BrokerKind::Smart.default_web_login_url(),
            "https://online.mobinsb.ir"
        );
    }

    #[test]
    fn test_order_book_row_and_symbol_defaults() {
        let row = OrderBookRow::default();
        assert_eq!(row.number, 0);
        assert_eq!(row.bid_price, 0);
        let json = serde_json::to_string(&OrderBookRow {
            number: 1,
            bid_count: 5,
            bid_volume: 1000,
            bid_price: 4500,
            ask_price: 4510,
            ask_volume: 800,
            ask_count: 3,
        })
        .unwrap();
        let back: OrderBookRow = serde_json::from_str(&json).unwrap();
        assert_eq!(back.number, 1);
        assert_eq!(back.bid_price, 4500);
        assert_eq!(back.ask_price, 4510);

        let sym = SymbolInfo::default();
        assert_eq!(sym.state, SymbolState::Unknown);
    }

    #[test]
    fn test_legacy_broker_endpoint_config_json_backwards_compat() {
        let old_json = r#"{
            "broker": "danayan_trader",
            "protocol": "exir_rayan",
            "base_url": "https://danayantrader.ir",
            "order_path": "/api/v1/order",
            "login_path": "/api/v1/auth/login",
            "dry_run": true,
            "timeout_ms": 5000
        }"#;
        let cfg: BrokerEndpointConfig = serde_json::from_str(old_json).unwrap();
        assert_eq!(cfg.broker, BrokerKind::DanayanTrader);
        assert_eq!(cfg.protocol, BrokerProtocol::ExirRayan);
        assert_eq!(cfg.web_login_url, None);
        assert_eq!(cfg.api_base_url, None);
        assert_eq!(
            cfg.captcha_path,
            "/Web/V1/Authenticate/GetCaptchaImage/Captcha"
        );
        assert_eq!(cfg.otp_path, "/Web/V2/Authenticate/CheckOTP");
        assert_eq!(cfg.set_cookie_path, "/Account/SetCookie");
    }

    #[test]
    fn test_legacy_symbol_info_json_backwards_compat() {
        let old_json = r#"{
            "isin": "IRO1FOLD0001",
            "symbol": "فولاد",
            "company_name": "فولاد مبارکه اصفهان",
            "last_price": 5990,
            "close_price": 5960,
            "min_allowed_price": 5650,
            "max_allowed_price": 5990,
            "state": "allowed"
        }"#;
        let sym: SymbolInfo = serde_json::from_str(old_json).unwrap();
        assert_eq!(sym.isin, "IRO1FOLD0001");
        assert_eq!(sym.symbol, "فولاد");
        assert_eq!(sym.company_name, "فولاد مبارکه اصفهان");
        assert_eq!(sym.last_price, 5990);
        assert_eq!(sym.close_price, 5960);
        assert_eq!(sym.min_allowed_price, 5650);
        assert_eq!(sym.max_allowed_price, 5990);
        assert_eq!(sym.state, SymbolState::Allowed);
        assert_eq!(sym.market, "");
        assert_eq!(sym.ins_code, None);
        assert_eq!(sym.yesterday_price, 0);
        assert_eq!(sym.first_price, 0);
        assert_eq!(sym.intraday_min, 0);
        assert_eq!(sym.intraday_max, 0);
        assert_eq!(sym.volume, 0);
        assert_eq!(sym.trade_count, 0);
        assert_eq!(sym.trade_value, 0);
        assert_eq!(sym.flow, None);
        assert_eq!(sym.y_val, None);
        assert!(sym.order_book.is_empty());
    }

    #[test]
    fn test_matches_cookie_domain_lomino_and_agah_auth_notes() {
        assert!(BrokerKind::MofidEasyTrader.matches_cookie_domain("emofid.com"));
        assert!(BrokerKind::MofidEasyTrader.matches_cookie_domain(".emofid.com"));
        assert!(BrokerKind::MofidEasyTrader.matches_cookie_domain("ACCOUNT.EMOFID.COM"));
        assert!(BrokerKind::MofidEasyTrader.matches_cookie_domain("api-mts.orbis.easytrader.ir"));
        assert!(!BrokerKind::MofidEasyTrader.matches_cookie_domain("fakeemofid.com"));
        assert!(!BrokerKind::MofidEasyTrader.matches_cookie_domain("evil-easytrader.ir"));
        assert!(!BrokerKind::MofidEasyTrader.matches_cookie_domain(""));
        assert!(!BrokerKind::Omex.matches_cookie_domain("omex.ir"));

        assert!(BrokerKind::Lomino.requires_custom_portal_url());

        for agah in [BrokerKind::AgahWeb, BrokerKind::AgahOld] {
            let note = agah.auth_notes_fa();
            assert!(note.contains("auth.agah.com"), "missing auth.agah.com: {note}");
            assert!(note.contains("my.agah.com"), "missing my.agah.com: {note}");
            assert!(!note.contains("sso.agah.com"), "stale sso.agah.com in: {note}");
        }
    }

    #[test]
    fn test_matches_cookie_domain_rejects_malformed_and_injected_hosts() {
        for bad in [
            "https://evil.emofid.com",
            "user@evil.emofid.com",
            "evil.com/.emofid.com",
            "bad\r\n.emofid.com",
            "emofid.com\n",
            "..emofid.com",
            "emofid.com..",
            "-bad.emofid.com",
            "bad-.emofid.com",
            "foo..emofid.com",
            "emofid.com:8443",
            "bad .emofid.com",
            "com",
            "ir",
        ] {
            assert!(
                !BrokerKind::MofidEasyTrader.matches_cookie_domain(bad),
                "expected rejection for malformed cookie domain: {bad:?}"
            );
        }

        // Single trailing DNS root dot and single leading RFC 6265 dot remain valid
        assert!(BrokerKind::MofidEasyTrader.matches_cookie_domain("emofid.com."));
        assert!(BrokerKind::MofidEasyTrader.matches_cookie_domain(".emofid.com."));
        assert!(!is_valid_dns_hostname(&format!("{}.com", "a".repeat(64))));
        assert!(!is_valid_dns_hostname("localhost"));
    }

    #[test]
    fn test_broker_kind_id_and_snake_case_serde_roundtrip() {
        for &kind in BrokerKind::ALL.iter() {
            let from_id: BrokerKind =
                serde_json::from_str(&format!("\"{}\"", kind.id())).unwrap_or_else(|e| {
                    panic!("failed to deserialize id {:?} for {kind:?}: {e}", kind.id())
                });
            assert_eq!(from_id, kind);

            let encoded = serde_json::to_string(&kind).unwrap();
            let round_trip: BrokerKind = serde_json::from_str(&encoded).unwrap();
            assert_eq!(round_trip, kind);
        }
    }
}
