use cheetah_core::{MarketDataStatus, OrderBookRow, SymbolInfo, SymbolState};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use reqwest::Client;
use serde_json::Value;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

const DEFAULT_CDN_BASE_URL: &str = "https://cdn.tsetmc.com";
const DEFAULT_LEGACY_BASE_URL: &str = "https://old.tsetmc.com";
const SEARCH_RESULT_LIMIT: usize = 120;

const FLAGSHIP_SYMBOLS: &[&str] = &[
    "فولاد",
    "فملی",
    "خودرو",
    "وبملت",
    "شبندر",
    "شستا",
    "اهرم",
    "خساپا",
    "وتجارت",
    "وبصادر",
    "کگل",
    "کچاد",
    "شپنا",
    "فارس",
    "وملت",
    "تاصیکو",
    "پترول",
];

/// Normalizes Persian/Arabic characters, digits, ZWNJ/whitespace, and strips diacritics/tatweel.
pub fn normalize_persian(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut pending_space = false;

    for ch in input.chars() {
        let mapped = match ch {
            // Arabic / Urdu Yeh variants -> Persian Yeh
            '\u{064A}' | '\u{0649}' | '\u{06CC}' | '\u{06D2}' => Some('\u{06CC}'),
            // Arabic / Swash Kaf variants -> Persian Kaf
            '\u{0643}' | '\u{06AA}' | '\u{06A9}' => Some('\u{06A9}'),
            // Persian digits -> ASCII digits
            '\u{06F0}'..='\u{06F9}' => Some(char::from(b'0' + (ch as u32 - 0x06F0) as u8)),
            // Arabic-Indic digits -> ASCII digits
            '\u{0660}'..='\u{0669}' => Some(char::from(b'0' + (ch as u32 - 0x0660) as u8)),
            // Alef variants -> plain Alef (keep Alef Madda 'آ' for display)
            '\u{0623}' | '\u{0625}' | '\u{0671}' => Some('\u{0627}'),
            // Hamza forms
            '\u{0624}' => Some('\u{0648}'), // Waw with Hamza -> Waw
            '\u{0626}' => Some('\u{06CC}'), // Yeh with Hamza -> Persian Yeh
            '\u{0621}' => None,              // Standalone Hamza -> strip
            // Teh Marbuta / Heh variants -> Heh
            '\u{0629}' | '\u{06C0}' | '\u{06C2}' => Some('\u{0647}'),
            // Diacritics, tatweel, and directional/BOM marks -> strip
            '\u{064B}'..='\u{065F}'
            | '\u{0670}'
            | '\u{06D6}'..='\u{06ED}'
            | '\u{0640}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{FEFF}' => None,
            // ZWNJ, ZWJ, NBSP, and whitespace -> collapsed ASCII space
            '\u{200C}' | '\u{200D}' | '\u{00A0}' => Some(' '),
            c if c.is_whitespace() => Some(' '),
            c => Some(c.to_ascii_lowercase()),
        };

        if let Some(c) = mapped {
            if c == ' ' {
                if !out.is_empty() {
                    pending_space = true;
                }
            } else {
                if pending_space {
                    out.push(' ');
                    pending_space = false;
                }
                out.push(c);
            }
        }
    }

    out
}

/// Produces a space- and separator-collapsed Persian search key (also folding 'آ' -> 'ا').
pub fn search_key(input: &str) -> String {
    let norm = normalize_persian(input);
    let mut out = String::with_capacity(norm.len());
    for ch in norm.chars() {
        match ch {
            '\u{0622}' => out.push('\u{0627}'),
            ' ' | '-' | '_' | '.' | '/' | '(' | ')' => {}
            c => out.push(c),
        }
    }
    out
}

/// Maps TSETMC `(flow, yVal)` codes to an accurate Persian market label.
pub fn market_label(flow: Option<i64>, y_val: Option<i64>) -> &'static str {
    match y_val {
        Some(307) => return "تسهیلات مسکن",
        Some(400 | 403 | 404) => return "حق تقدم",
        Some(311 | 312 | 320 | 321) => return "اختیار معامله",
        Some(304) => return "آتی",
        Some(305 | 315 | 380) => return "صندوق/ETF",
        Some(206 | 208 | 301 | 306 | 706) => return "اوراق بدهی",
        _ => {}
    }

    match flow {
        Some(1) => "بورس",
        Some(2) => "فرابورس",
        Some(3) => "اختیار معامله",
        Some(4) => "بازار پایه",
        Some(6) => "انرژی",
        Some(7) => "کالا",
        _ => "سایر",
    }
}

/// Parses TSETMC `instrumentState.cEtaval` and optional `cEtavalTitle` into `SymbolState`.
pub fn parse_symbol_state(code: Option<&str>, title: Option<&str>) -> SymbolState {
    if let Some(raw_code) = code.map(str::trim).filter(|s| !s.is_empty()) {
        return match raw_code.to_ascii_uppercase().as_str() {
            "A" => SymbolState::Allowed,
            "AR" => SymbolState::AllowedReserved,
            "AS" | "AG" => SymbolState::AllowedStopped,
            "I" | "IG" | "IS" | "IR" => SymbolState::Forbidden,
            _ => SymbolState::Unknown,
        };
    }

    if let Some(raw_title) = title {
        let t = normalize_persian(raw_title);
        if t.contains("ممنوع") {
            return SymbolState::Forbidden;
        }
        if t.contains("محفوظ") {
            return SymbolState::AllowedReserved;
        }
        if t.contains("متوقف") || t.contains("مسدود") {
            return SymbolState::AllowedStopped;
        }
        if t.contains("مجاز") {
            return SymbolState::Allowed;
        }
    }

    SymbolState::Unknown
}

/// RFC 3986 UTF-8 percent-encoding for URI path segments.
pub fn percent_encode_uri_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 3);
    for &b in input.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                let _ = write!(out, "%{:02X}", b);
            }
        }
    }
    out
}

fn json_to_i64(v: &Value) -> Option<i64> {
    if let Some(i) = v.as_i64() {
        return Some(i);
    }
    if let Some(u) = v.as_u64() {
        return i64::try_from(u).ok();
    }
    if let Some(f) = v.as_f64() {
        if f.is_finite() {
            return Some(f.round() as i64);
        }
    }
    if let Some(s) = v.as_str() {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            if let Ok(i) = trimmed.parse::<i64>() {
                return Some(i);
            }
            if let Ok(f) = trimmed.parse::<f64>() {
                if f.is_finite() {
                    return Some(f.round() as i64);
                }
            }
        }
    }
    None
}

fn json_any_i64(obj: &Value, keys: &[&str]) -> i64 {
    for k in keys {
        if let Some(v) = obj.get(*k) {
            if let Some(n) = json_to_i64(v) {
                return n;
            }
        }
    }
    0
}

fn json_pos_i64(obj: &Value, keys: &[&str]) -> i64 {
    for k in keys {
        if let Some(v) = obj.get(*k) {
            if let Some(n) = json_to_i64(v) {
                if n > 0 {
                    return n;
                }
            }
        }
    }
    0
}

fn json_opt_str(obj: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(v) = obj.get(*k) {
            if let Some(s) = v.as_str() {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            } else if let Some(n) = v.as_i64() {
                return Some(n.to_string());
            } else if let Some(u) = v.as_u64() {
                return Some(u.to_string());
            }
        }
    }
    None
}

fn json_valid_ins_code(obj: &Value) -> Option<String> {
    json_opt_str(obj, &["insCode"]).filter(|s| s != "0")
}

fn parse_f64_rounded(raw: &str) -> i64 {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return 0;
    }
    if let Ok(i) = trimmed.parse::<i64>() {
        return i;
    }
    trimmed
        .parse::<f64>()
        .ok()
        .filter(|f| f.is_finite())
        .map(|f| f.round() as i64)
        .unwrap_or(0)
}

fn fallback_bounds(base: i64) -> (i64, i64) {
    if base <= 0 {
        return (0, 0);
    }
    let min_p = (base as f64 * 0.95).round() as i64;
    let max_p = (base as f64 * 1.05).round() as i64;
    if min_p <= max_p {
        (min_p, max_p)
    } else {
        (max_p, min_p)
    }
}

fn parse_bl_ds_orderbook(arr: &[Value]) -> Vec<OrderBookRow> {
    let mut rows: Vec<OrderBookRow> = arr
        .iter()
        .filter_map(|b| {
            let number = b.get("n").and_then(json_to_i64).unwrap_or(0);
            if number <= 0 {
                return None;
            }
            Some(OrderBookRow {
                number: number as u32,
                bid_count: json_any_i64(b, &["zmd"]),
                bid_volume: json_any_i64(b, &["qmd"]),
                bid_price: json_any_i64(b, &["pmd"]),
                ask_price: json_any_i64(b, &["pmo"]),
                ask_volume: json_any_i64(b, &["qmo"]),
                ask_count: json_any_i64(b, &["zmo"]),
            })
        })
        .collect();
    rows.sort_by_key(|r| r.number);
    rows
}

fn parse_best_limits_array(arr: &[Value]) -> Vec<OrderBookRow> {
    let mut rows: Vec<OrderBookRow> = arr
        .iter()
        .filter_map(|b| {
            let number = b.get("number").and_then(json_to_i64).unwrap_or(0);
            if number <= 0 {
                return None;
            }
            Some(OrderBookRow {
                number: number as u32,
                bid_count: json_any_i64(b, &["zOrdMeDem"]),
                bid_volume: json_any_i64(b, &["qTitMeDem"]),
                bid_price: json_any_i64(b, &["pMeDem"]),
                ask_price: json_any_i64(b, &["pMeOf"]),
                ask_volume: json_any_i64(b, &["qTitMeOf"]),
                ask_count: json_any_i64(b, &["zOrdMeOf"]),
            })
        })
        .collect();
    rows.sort_by_key(|r| r.number);
    rows
}

fn empty_query_bucket(s: &SymbolInfo) -> u8 {
    let sym = normalize_persian(&s.symbol);
    if FLAGSHIP_SYMBOLS.iter().any(|&f| f == sym) {
        return 0;
    }
    match (s.flow, s.y_val) {
        (_, Some(307 | 400 | 403 | 404)) => 2,
        (_, Some(311 | 312 | 320 | 321 | 304)) | (Some(3), _) => 5,
        (_, Some(206 | 208 | 301 | 306 | 706)) => 4,
        (Some(1 | 2 | 4), Some(300 | 303 | 305 | 309 | 313)) | (Some(1 | 2 | 4), None) => 1,
        (Some(6 | 7), _) | (_, Some(315 | 380)) => 3,
        _ => 4,
    }
}

fn search_asset_bucket(s: &SymbolInfo) -> u8 {
    match (s.flow, s.y_val) {
        (_, Some(307 | 400 | 403 | 404)) => 1,
        (_, Some(311 | 312 | 320 | 321 | 304)) | (Some(3), _) => 4,
        (_, Some(206 | 208 | 301 | 306 | 706)) => 3,
        (Some(1 | 2 | 4), Some(300 | 303 | 305 | 309 | 313)) | (Some(1 | 2 | 4), None) => 0,
        (Some(6 | 7), _) | (_, Some(315 | 380)) => 2,
        _ => 3,
    }
}

fn rank_search_results(list: Vec<SymbolInfo>, query: &str) -> Vec<SymbolInfo> {
    let q = normalize_persian(query);
    let qk = search_key(query);

    if q.is_empty() && qk.is_empty() {
        let mut sorted = list;
        sorted.sort_by(|a, b| {
            empty_query_bucket(a)
                .cmp(&empty_query_bucket(b))
                .then_with(|| Reverse(a.trade_value).cmp(&Reverse(b.trade_value)))
                .then_with(|| Reverse(a.volume).cmp(&Reverse(b.volume)))
                .then_with(|| a.symbol.chars().count().cmp(&b.symbol.chars().count()))
                .then_with(|| a.symbol.cmp(&b.symbol))
        });
        sorted.truncate(SEARCH_RESULT_LIMIT);
        return sorted;
    }

    let q_ascii = q.to_ascii_lowercase();
    let qk_ascii = qk.to_ascii_lowercase();

    let mut matched: Vec<(u8, SymbolInfo)> = list
        .into_iter()
        .filter_map(|s| {
            let sym_norm = normalize_persian(&s.symbol);
            let sym_key = search_key(&s.symbol);
            let name_norm = normalize_persian(&s.company_name);
            let name_key = search_key(&s.company_name);
            let isin_lc = s.isin.trim().to_ascii_lowercase();
            let ins_code = s.ins_code.as_deref().unwrap_or("");

            let tier = if sym_norm == q || (!qk.is_empty() && sym_key == qk) {
                0
            } else if sym_norm.starts_with(&q) || (!qk.is_empty() && sym_key.starts_with(&qk)) {
                1
            } else if sym_norm.contains(&q) || (!qk.is_empty() && sym_key.contains(&qk)) {
                2
            } else if name_norm.starts_with(&q)
                || (!qk.is_empty() && name_key.starts_with(&qk))
                || name_norm.split_whitespace().any(|w| {
                    w.starts_with(&q) || (!qk.is_empty() && search_key(w).starts_with(&qk))
                })
            {
                3
            } else if name_norm.contains(&q)
                || (!qk.is_empty() && name_key.contains(&qk))
                || (!q_ascii.is_empty() && isin_lc.contains(&q_ascii))
                || (!qk_ascii.is_empty() && ins_code.contains(&qk_ascii))
            {
                4
            } else {
                return None;
            };

            Some((tier, s))
        })
        .collect();

    matched.sort_by(|(tier_a, a), (tier_b, b)| {
        tier_a
            .cmp(tier_b)
            .then_with(|| search_asset_bucket(a).cmp(&search_asset_bucket(b)))
            .then_with(|| Reverse(a.trade_value).cmp(&Reverse(b.trade_value)))
            .then_with(|| Reverse(a.volume).cmp(&Reverse(b.volume)))
            .then_with(|| a.symbol.chars().count().cmp(&b.symbol.chars().count()))
            .then_with(|| a.symbol.cmp(&b.symbol))
    });

    matched
        .into_iter()
        .take(SEARCH_RESULT_LIMIT)
        .map(|(_, s)| s)
        .collect()
}

type SymbolCache = Arc<RwLock<Option<(DateTime<Utc>, Vec<SymbolInfo>)>>>;

#[derive(Clone)]
pub struct TsetmcClient {
    client: Client,
    cache: SymbolCache,
    status: Arc<RwLock<MarketDataStatus>>,
    cdn_base_url: String,
    legacy_base_url: String,
}

impl Default for TsetmcClient {
    fn default() -> Self {
        Self::new()
    }
}

impl TsetmcClient {
    pub fn new() -> Self {
        Self::with_base_urls(DEFAULT_CDN_BASE_URL, DEFAULT_LEGACY_BASE_URL)
    }

    pub fn with_base_urls(
        cdn_base_url: impl Into<String>,
        legacy_base_url: impl Into<String>,
    ) -> Self {
        let client = Client::builder()
            .timeout(Duration::from_secs(15))
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
            .build()
            .unwrap_or_else(|_| Client::new());
        let init_status = MarketDataStatus {
            source: "در انتظار دریافت...".into(),
            total_symbols: 0,
            is_live: false,
            updated_at: Utc::now(),
            error: None,
        };
        Self {
            client,
            cache: Arc::new(RwLock::new(None)),
            status: Arc::new(RwLock::new(init_status)),
            cdn_base_url: cdn_base_url.into().trim_end_matches('/').to_string(),
            legacy_base_url: legacy_base_url.into().trim_end_matches('/').to_string(),
        }
    }

    pub async fn status(&self) -> MarketDataStatus {
        self.status.read().await.clone()
    }

    fn cdn_get(&self, url: &str) -> reqwest::RequestBuilder {
        self.client
            .get(url)
            .header("Accept", "application/json, text/plain, */*")
            .header("Referer", "https://cdn.tsetmc.com/")
            .header("Origin", "https://cdn.tsetmc.com")
    }

    /// Parses modern `cdn.tsetmc.com/api/ClosingPrice/GetMarketWatch` JSON response
    /// (supports both compact `GetMarketWatch` keys and verbose `GetInstrumentInfo`/`GetClosingPriceInfo` keys).
    pub fn parse_cdn_market_watch_json(raw: &str) -> Vec<SymbolInfo> {
        let Ok(val) = serde_json::from_str::<Value>(raw) else {
            return Vec::new();
        };
        let Some(arr) = val
            .get("marketwatch")
            .and_then(|v| v.as_array())
            .or_else(|| val.as_array())
        else {
            return Vec::new();
        };

        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let Some(symbol_raw) = json_opt_str(item, &["lva", "lVal18AFC"]) else {
                continue;
            };
            let symbol = normalize_persian(&symbol_raw);
            if symbol.is_empty() {
                continue;
            }

            let ins_code = json_valid_ins_code(item);
            let isin = json_opt_str(item, &["insID", "instrumentID", "cIsin"])
                .or_else(|| ins_code.clone())
                .unwrap_or_default();
            if isin.is_empty() {
                continue;
            }

            let company_name = json_opt_str(item, &["lvc", "lVal30"])
                .map(|s| normalize_persian(&s))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| symbol.clone());

            let yesterday_price = json_any_i64(item, &["py", "priceYesterday"]);
            let close_price = {
                let c = json_pos_i64(item, &["pcl", "pClosing"]);
                if c > 0 {
                    c
                } else if yesterday_price > 0 {
                    yesterday_price
                } else {
                    json_pos_i64(item, &["pdv", "pDrCotVal", "pl"])
                }
            };
            let last_price = {
                let p = json_pos_i64(item, &["pdv", "pDrCotVal", "pl"]);
                if p > 0 {
                    p
                } else if close_price > 0 {
                    close_price
                } else {
                    yesterday_price
                }
            };

            let first_price = json_any_i64(item, &["pf", "priceFirst"]);
            let intraday_min = json_any_i64(item, &["pmn", "priceMin"]);
            let intraday_max = json_any_i64(item, &["pmx", "priceMax"]);

            let static_obj = item.get("staticThreshold");
            let static_min = json_pos_i64(item, &["pMin", "psGelStaMin"]).max(
                static_obj
                    .map(|st| json_pos_i64(st, &["psGelStaMin"]))
                    .unwrap_or(0),
            );
            let static_max = json_pos_i64(item, &["pMax", "psGelStaMax"]).max(
                static_obj
                    .map(|st| json_pos_i64(st, &["psGelStaMax"]))
                    .unwrap_or(0),
            );

            let base = if yesterday_price > 0 {
                yesterday_price
            } else {
                close_price
            };
            let (fb_min, fb_max) = fallback_bounds(base);
            let min_raw = if static_min > 0 { static_min } else { fb_min };
            let max_raw = if static_max > 0 { static_max } else { fb_max };
            let (min_allowed_price, max_allowed_price) = if min_raw <= max_raw {
                (min_raw, max_raw)
            } else {
                (max_raw, min_raw)
            };

            let volume = json_any_i64(item, &["qtj", "qTotTran5J"]);
            let trade_count = json_any_i64(item, &["ztt", "zTotTran"]);
            let trade_value = json_any_i64(item, &["qtc", "qTotCap"]);
            let flow = item.get("flow").and_then(json_to_i64);
            let y_val = item.get("yVal").and_then(json_to_i64);
            let market = market_label(flow, y_val).to_string();

            let state = if let Some(inst_state) =
                item.get("instrumentState").filter(|v| v.is_object())
            {
                let code = json_opt_str(inst_state, &["cEtaval"]);
                let title = json_opt_str(inst_state, &["cEtavalTitle"]);
                if code.is_some() || title.is_some() {
                    parse_symbol_state(code.as_deref(), title.as_deref())
                } else {
                    SymbolState::Allowed
                }
            } else {
                SymbolState::Allowed
            };

            let order_book = item
                .get("blDs")
                .and_then(|v| v.as_array())
                .map(|arr| parse_bl_ds_orderbook(arr))
                .unwrap_or_default();

            out.push(SymbolInfo {
                isin,
                symbol,
                company_name,
                last_price,
                close_price,
                min_allowed_price,
                max_allowed_price,
                state,
                market,
                ins_code,
                yesterday_price,
                first_price,
                intraday_min,
                intraday_max,
                volume,
                trade_count,
                trade_value,
                flow,
                y_val,
                order_book,
            });
        }
        out
    }

    /// Parses TSETMC legacy `MarketWatchInit.aspx` `@`-delimited sections (section 2 instruments + section 3 order book).
    pub fn parse_market_watch_text(raw: &str) -> Vec<SymbolInfo> {
        let secs: Vec<&str> = raw.split('@').collect();
        let sec2 = if secs.len() >= 3 { secs[2] } else { raw };

        let mut orderbook_map: HashMap<String, Vec<OrderBookRow>> = HashMap::new();
        if let Some(sec3) = secs.get(3) {
            for row in sec3.split(';') {
                let cols: Vec<&str> = row.split(',').collect();
                if cols.len() < 8 {
                    continue;
                }
                let ins_code = cols[0].trim();
                if ins_code.is_empty() || ins_code == "0" {
                    continue;
                }
                let number = parse_f64_rounded(cols[1]);
                if number <= 0 {
                    continue;
                }
                let ob_row = OrderBookRow {
                    number: number as u32,
                    ask_count: parse_f64_rounded(cols[2]),
                    bid_count: parse_f64_rounded(cols[3]),
                    bid_price: parse_f64_rounded(cols[4]),
                    ask_price: parse_f64_rounded(cols[5]),
                    bid_volume: parse_f64_rounded(cols[6]),
                    ask_volume: parse_f64_rounded(cols[7]),
                };
                orderbook_map
                    .entry(ins_code.to_string())
                    .or_default()
                    .push(ob_row);
            }
            for rows in orderbook_map.values_mut() {
                rows.sort_by_key(|r| r.number);
            }
        }

        let mut out = Vec::new();
        for row in sec2.split(';') {
            let cols: Vec<&str> = row.split(',').collect();
            if cols.len() < 14 {
                continue;
            }
            let ins_code_raw = cols[0].trim();
            let ins_code = (!ins_code_raw.is_empty() && ins_code_raw != "0")
                .then(|| ins_code_raw.to_string());
            let isin = cols[1].trim();
            let symbol = normalize_persian(cols[2]);
            let company_name = normalize_persian(cols[3]);
            if isin.is_empty() || symbol.is_empty() {
                continue;
            }

            let first_price = parse_f64_rounded(cols[5]);
            let close_price = parse_f64_rounded(cols[6]);
            let yesterday_price = parse_f64_rounded(cols[13]);
            let last_price = {
                let p = parse_f64_rounded(cols[7]);
                if p > 0 {
                    p
                } else if close_price > 0 {
                    close_price
                } else {
                    yesterday_price
                }
            };
            let trade_count = parse_f64_rounded(cols[8]);
            let volume = parse_f64_rounded(cols[9]);
            let trade_value = parse_f64_rounded(cols[10]);
            let intraday_min = parse_f64_rounded(cols[11]);
            let intraday_max = parse_f64_rounded(cols[12]);

            let flow = cols
                .get(17)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .and_then(|s| s.parse::<f64>().ok().map(|f| f.round() as i64));
            let y_val = cols
                .get(22)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .and_then(|s| s.parse::<f64>().ok().map(|f| f.round() as i64));
            let market = market_label(flow, y_val).to_string();

            let max_raw = cols.get(19).map(|s| parse_f64_rounded(s)).unwrap_or(0);
            let min_raw = cols.get(20).map(|s| parse_f64_rounded(s)).unwrap_or(0);
            let base = if yesterday_price > 0 {
                yesterday_price
            } else {
                close_price
            };
            let (fb_min, fb_max) = fallback_bounds(base);
            let min_f = if min_raw > 0 { min_raw } else { fb_min };
            let max_f = if max_raw > 0 { max_raw } else { fb_max };
            let (min_allowed_price, max_allowed_price) = if min_f <= max_f {
                (min_f, max_f)
            } else {
                (max_f, min_f)
            };

            let order_book = ins_code
                .as_ref()
                .and_then(|c| orderbook_map.remove(c))
                .unwrap_or_default();

            out.push(SymbolInfo {
                isin: isin.to_string(),
                symbol,
                company_name,
                last_price,
                close_price,
                min_allowed_price,
                max_allowed_price,
                state: SymbolState::Allowed,
                market,
                ins_code,
                yesterday_price,
                first_price,
                intraday_min,
                intraday_max,
                volume,
                trade_count,
                trade_value,
                flow,
                y_val,
                order_book,
            });
        }
        out
    }

    /// Parses `cdn.tsetmc.com/api/Instrument/GetInstrumentSearch/{query}` JSON payload.
    pub fn parse_instrument_search_json(raw: &str) -> Vec<SymbolInfo> {
        let Ok(val) = serde_json::from_str::<Value>(raw) else {
            return Vec::new();
        };
        let Some(arr) = val.get("instrumentSearch").and_then(|x| x.as_array()) else {
            return Vec::new();
        };

        arr.iter()
            .filter_map(|item| {
                let sym_raw = json_opt_str(item, &["lva", "lVal18AFC"])?;
                let symbol = normalize_persian(&sym_raw);
                if symbol.is_empty() {
                    return None;
                }
                let ins_code = json_valid_ins_code(item);
                let isin = json_opt_str(item, &["insID", "instrumentID", "cIsin"])
                    .or_else(|| ins_code.clone())?;
                let company_name = json_opt_str(item, &["lvc", "lVal30"])
                    .map(|s| normalize_persian(&s))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| symbol.clone());
                let flow = item.get("flow").and_then(json_to_i64);
                let y_val = item.get("yVal").and_then(json_to_i64);
                let market = market_label(flow, y_val).to_string();

                Some(SymbolInfo {
                    isin,
                    symbol,
                    company_name,
                    state: SymbolState::Allowed,
                    market,
                    ins_code,
                    flow,
                    y_val,
                    ..Default::default()
                })
            })
            .collect()
    }

    /// Merges concurrent `GetClosingPriceInfo`, `GetInstrumentInfo`, and `GetBestLimits` JSON responses
    /// onto an optional cached `SymbolInfo` base.
    pub fn merge_symbol_detail_responses(
        base: Option<SymbolInfo>,
        ins_code: &str,
        closing: Option<&Value>,
        instrument: Option<&Value>,
        best_limits: Option<&Value>,
    ) -> Result<SymbolInfo, String> {
        let closing_info = closing.and_then(|v| v.get("closingPriceInfo")).filter(|v| v.is_object());
        let instrument_info = instrument.and_then(|v| v.get("instrumentInfo")).filter(|v| v.is_object());
        let best_limits_arr = best_limits
            .and_then(|v| v.get("bestLimits"))
            .and_then(|v| v.as_array());

        if closing_info.is_none() && instrument_info.is_none() && best_limits_arr.is_none() {
            return Err(format!(
                "هیچ‌یک از سرویس‌های جزئیات نماد برای {} پاسخ معتبر ندادند",
                ins_code
            ));
        }

        let mut info = base.unwrap_or_else(|| SymbolInfo {
            isin: ins_code.to_string(),
            ins_code: Some(ins_code.to_string()),
            state: SymbolState::Unknown,
            ..Default::default()
        });
        if info.ins_code.as_deref().is_none_or(|s| s.is_empty() || s == "0") {
            info.ins_code = Some(ins_code.to_string());
        }

        if let Some(inst) = instrument_info {
            if let Some(code) = json_valid_ins_code(inst) {
                info.ins_code = Some(code);
            }
            if let Some(isin) = json_opt_str(inst, &["instrumentID", "cIsin", "insID"]) {
                info.isin = isin;
            }
            if let Some(sym) = json_opt_str(inst, &["lVal18AFC", "lva"]) {
                let norm = normalize_persian(&sym);
                if !norm.is_empty() {
                    info.symbol = norm;
                }
            }
            if let Some(name) = json_opt_str(inst, &["lVal30", "lvc"]) {
                let norm = normalize_persian(&name);
                if !norm.is_empty() {
                    info.company_name = norm;
                }
            }
            if let Some(flow) = inst.get("flow").and_then(json_to_i64) {
                info.flow = Some(flow);
            }
            if let Some(y_val) = inst.get("yVal").and_then(json_to_i64) {
                info.y_val = Some(y_val);
            }
            if info.flow.is_some() || info.y_val.is_some() {
                info.market = market_label(info.flow, info.y_val).to_string();
            }
            if let Some(st) = inst.get("staticThreshold") {
                let ps_min = json_pos_i64(st, &["psGelStaMin"]);
                let ps_max = json_pos_i64(st, &["psGelStaMax"]);
                if ps_min > 0 {
                    info.min_allowed_price = ps_min;
                }
                if ps_max > 0 {
                    info.max_allowed_price = ps_max;
                }
                if info.min_allowed_price > 0
                    && info.max_allowed_price > 0
                    && info.min_allowed_price > info.max_allowed_price
                {
                    std::mem::swap(&mut info.min_allowed_price, &mut info.max_allowed_price);
                }
            }
        }

        if let Some(cp) = closing_info {
            // NOTE: closingPriceInfo.insCode is frequently "0" on live TSETMC — never overwrite valid ins_code with "0".
            if let Some(code) = json_valid_ins_code(cp) {
                info.ins_code = Some(code);
            }
            let py = json_pos_i64(cp, &["priceYesterday", "py"]);
            if py > 0 {
                info.yesterday_price = py;
            }
            let pcl = json_pos_i64(cp, &["pClosing", "pcl"]);
            if pcl > 0 {
                info.close_price = pcl;
            } else if info.close_price <= 0 && info.yesterday_price > 0 {
                info.close_price = info.yesterday_price;
            }
            let pdv = json_pos_i64(cp, &["pDrCotVal", "pdv"]);
            if pdv > 0 {
                info.last_price = pdv;
            } else if info.last_price <= 0 {
                info.last_price = if info.close_price > 0 {
                    info.close_price
                } else {
                    info.yesterday_price
                };
            }
            let pf = json_pos_i64(cp, &["priceFirst", "pf"]);
            if pf > 0 {
                info.first_price = pf;
            }
            // IMPORTANT: priceMin / priceMax in GetClosingPriceInfo are intraday min/max, NOT static bounds!
            let pmn = json_pos_i64(cp, &["priceMin", "pmn"]);
            if pmn > 0 {
                info.intraday_min = pmn;
            }
            let pmx = json_pos_i64(cp, &["priceMax", "pmx"]);
            if pmx > 0 {
                info.intraday_max = pmx;
            }
            if cp.get("zTotTran").is_some() {
                info.trade_count = json_any_i64(cp, &["zTotTran"]);
            }
            if cp.get("qTotTran5J").is_some() {
                info.volume = json_any_i64(cp, &["qTotTran5J"]);
            }
            if cp.get("qTotCap").is_some() {
                info.trade_value = json_any_i64(cp, &["qTotCap"]);
            }
            if let Some(inst_state) = cp.get("instrumentState").filter(|v| v.is_object()) {
                let code = json_opt_str(inst_state, &["cEtaval"]);
                let title = json_opt_str(inst_state, &["cEtavalTitle"]);
                let parsed_state = parse_symbol_state(code.as_deref(), title.as_deref());
                if parsed_state != SymbolState::Unknown || code.is_some() {
                    info.state = parsed_state;
                }
            }
        }

        if info.min_allowed_price <= 0 || info.max_allowed_price <= 0 {
            let ref_base = if info.yesterday_price > 0 {
                info.yesterday_price
            } else {
                info.close_price
            };
            let (fb_min, fb_max) = fallback_bounds(ref_base);
            if info.min_allowed_price <= 0 {
                info.min_allowed_price = fb_min;
            }
            if info.max_allowed_price <= 0 {
                info.max_allowed_price = fb_max;
            }
        }

        if let Some(arr) = best_limits_arr {
            info.order_book = parse_best_limits_array(arr);
        }

        Ok(info)
    }

    pub fn fallback_symbols() -> Vec<SymbolInfo> {
        vec![
            SymbolInfo {
                isin: "IRO1FOLD0001".into(),
                symbol: "فولاد".into(),
                company_name: "فولاد مبارکه اصفهان".into(),
                last_price: 4250,
                close_price: 4200,
                min_allowed_price: 3990,
                max_allowed_price: 4410,
                state: SymbolState::Allowed,
                market: "بورس".into(),
                ins_code: Some("46348559193224090".into()),
                yesterday_price: 4200,
                flow: Some(1),
                y_val: Some(300),
                ..Default::default()
            },
            SymbolInfo {
                isin: "IRO1MSMI0001".into(),
                symbol: "فملی".into(),
                company_name: "ملی صنایع مس ایران".into(),
                last_price: 5890,
                close_price: 5800,
                min_allowed_price: 5510,
                max_allowed_price: 6090,
                state: SymbolState::Allowed,
                market: "بورس".into(),
                ins_code: Some("35425587644337450".into()),
                yesterday_price: 5800,
                flow: Some(1),
                y_val: Some(300),
                ..Default::default()
            },
            SymbolInfo {
                isin: "IRO1IKCO0001".into(),
                symbol: "خودرو".into(),
                company_name: "ایران خودرو".into(),
                last_price: 3120,
                close_price: 3100,
                min_allowed_price: 2945,
                max_allowed_price: 3255,
                state: SymbolState::Allowed,
                market: "بورس".into(),
                ins_code: Some("65883838195688438".into()),
                yesterday_price: 3100,
                flow: Some(1),
                y_val: Some(300),
                ..Default::default()
            },
            SymbolInfo {
                isin: "IRO1BMLT0001".into(),
                symbol: "وبملت".into(),
                company_name: "بانک ملت".into(),
                last_price: 2980,
                close_price: 2950,
                min_allowed_price: 2805,
                max_allowed_price: 3095,
                state: SymbolState::Allowed,
                market: "بورس".into(),
                ins_code: Some("778253364357513".into()),
                yesterday_price: 2950,
                flow: Some(1),
                y_val: Some(300),
                ..Default::default()
            },
            SymbolInfo {
                isin: "IRO1PNBA0001".into(),
                symbol: "شبندر".into(),
                company_name: "پالایش نفت بندرعباس".into(),
                last_price: 8450,
                close_price: 8400,
                min_allowed_price: 7980,
                max_allowed_price: 8820,
                state: SymbolState::Allowed,
                market: "بورس".into(),
                ins_code: Some("35366681030756042".into()),
                yesterday_price: 8400,
                flow: Some(1),
                y_val: Some(300),
                ..Default::default()
            },
            SymbolInfo {
                isin: "IRO1SSTA0001".into(),
                symbol: "شستا".into(),
                company_name: "سرمایه‌گذاری تامین اجتماعی".into(),
                last_price: 1640,
                close_price: 1620,
                min_allowed_price: 1540,
                max_allowed_price: 1700,
                state: SymbolState::Allowed,
                market: "بورس".into(),
                ins_code: Some("2400322364771558".into()),
                yesterday_price: 1620,
                flow: Some(1),
                y_val: Some(300),
                ..Default::default()
            },
            SymbolInfo {
                isin: "IRT1AHRM0001".into(),
                symbol: "اهرم".into(),
                company_name: "صندوق اهرمی کاریزما".into(),
                last_price: 24500,
                close_price: 24100,
                min_allowed_price: 21690,
                max_allowed_price: 26510,
                state: SymbolState::Allowed,
                market: "صندوق/ETF".into(),
                ins_code: Some("17914401175772326".into()),
                yesterday_price: 24100,
                flow: Some(1),
                y_val: Some(305),
                ..Default::default()
            },
        ]
    }

    pub async fn get_symbols(&self, force_refresh: bool) -> Vec<SymbolInfo> {
        if !force_refresh {
            if let Some((fetched_at, list)) = self.cache.read().await.as_ref() {
                let live_ok = self.status.read().await.is_live;
                let ttl = if live_ok {
                    ChronoDuration::minutes(5)
                } else {
                    ChronoDuration::seconds(20)
                };
                if Utc::now() - *fetched_at < ttl && !list.is_empty() {
                    return list.clone();
                }
            }
        }

        let mut last_err = None;
        let cdn_url = format!(
            "{}/api/ClosingPrice/GetMarketWatch?market=0&industrialGroup=&paperTypes%5B0%5D=1&paperTypes%5B1%5D=2&paperTypes%5B2%5D=3&paperTypes%5B3%5D=4&paperTypes%5B4%5D=5&paperTypes%5B5%5D=6&paperTypes%5B6%5D=7&paperTypes%5B7%5D=8&paperTypes%5B8%5D=9&showTraded=false&withBestLimits=false&hEven=0&RefID=0",
            self.cdn_base_url
        );
        if let Ok(resp) = self.cdn_get(&cdn_url).send().await {
            if resp.status().is_success() {
                if let Ok(text) = resp.text().await {
                    let parsed = Self::parse_cdn_market_watch_json(&text);
                    if !parsed.is_empty() {
                        let st = MarketDataStatus {
                            source: "cdn.tsetmc.com (آنلاین)".into(),
                            total_symbols: parsed.len(),
                            is_live: true,
                            updated_at: Utc::now(),
                            error: None,
                        };
                        *self.status.write().await = st;
                        *self.cache.write().await = Some((Utc::now(), parsed.clone()));
                        return parsed;
                    }
                }
            } else {
                last_err = Some(format!("CDN HTTP {}", resp.status().as_u16()));
            }
        } else {
            last_err = Some(
                "عدم دسترسی به cdn.tsetmc.com (در صورت روشن بودن VPN آن را خاموش کنید)".into(),
            );
        }

        let legacy_url = format!(
            "{}/tsev2/data/MarketWatchInit.aspx?h=0&r=0",
            self.legacy_base_url
        );
        if let Ok(resp) = self.client.get(&legacy_url).send().await {
            if resp.status().is_success() {
                if let Ok(text) = resp.text().await {
                    let parsed = Self::parse_market_watch_text(&text);
                    if !parsed.is_empty() {
                        let st = MarketDataStatus {
                            source: "old.tsetmc.com (آنلاین)".into(),
                            total_symbols: parsed.len(),
                            is_live: true,
                            updated_at: Utc::now(),
                            error: None,
                        };
                        *self.status.write().await = st;
                        *self.cache.write().await = Some((Utc::now(), parsed.clone()));
                        return parsed;
                    }
                }
            }
        }

        let fallback = Self::fallback_symbols();
        let st = MarketDataStatus {
            source: "حالت آفلاین (نمادهای پیش‌فرض)".into(),
            total_symbols: fallback.len(),
            is_live: false,
            updated_at: Utc::now(),
            error: last_err.or_else(|| Some("اتصال به سرور TSETMC برقرار نشد".into())),
        };
        *self.status.write().await = st;
        *self.cache.write().await = Some((Utc::now(), fallback.clone()));
        fallback
    }

    async fn remote_instrument_search(&self, query: &str) -> Vec<SymbolInfo> {
        if search_key(query).chars().count() < 2 {
            return Vec::new();
        }
        let q = normalize_persian(query);
        if q.chars().count() < 2 {
            return Vec::new();
        }
        let encoded = percent_encode_uri_component(&q);
        let search_url = format!(
            "{}/api/Instrument/GetInstrumentSearch/{}",
            self.cdn_base_url, encoded
        );
        if let Ok(resp) = self.cdn_get(&search_url).send().await {
            if resp.status().is_success() {
                if let Ok(text) = resp.text().await {
                    let parsed = Self::parse_instrument_search_json(&text);
                    return rank_search_results(parsed, &q);
                }
            }
        }
        Vec::new()
    }

    pub async fn search(&self, query: &str) -> Vec<SymbolInfo> {
        let all = self.get_symbols(false).await;
        let ranked = rank_search_results(all, query);
        if !ranked.is_empty() || search_key(query).chars().count() < 2 {
            return ranked;
        }
        self.remote_instrument_search(query).await
    }

    async fn fetch_json_endpoint(&self, url: &str) -> Result<Value, String> {
        let resp = self
            .cdn_get(url)
            .send()
            .await
            .map_err(|e| format!("خطا در اتصال به {}: {}", url, e))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(format!("پاسخ ناموفق HTTP {} از {}", status.as_u16(), url));
        }
        let text = resp
            .text()
            .await
            .map_err(|e| format!("خطا در خواندن پاسخ {}: {}", url, e))?;
        serde_json::from_str::<Value>(&text)
            .map_err(|e| format!("پاسخ JSON نامعتبر از {}: {}", url, e))
    }

    /// Concurrently fetches `GetClosingPriceInfo`, `GetInstrumentInfo`, and `GetBestLimits` for a symbol
    /// and merges them gracefully with any cached `SymbolInfo`.
    pub async fn fetch_symbol_detail(&self, ins_code_or_isin: &str) -> Result<SymbolInfo, String> {
        let needle = ins_code_or_isin.trim();
        if needle.is_empty() {
            return Err("شناسه نماد برای دریافت قیمت لحظه‌ای خالی است".into());
        }

        let symbols = self.get_symbols(false).await;
        let needle_norm = normalize_persian(needle);
        let base = symbols.into_iter().find(|s| {
            s.ins_code.as_deref() == Some(needle)
                || (!needle_norm.is_empty() && s.ins_code.as_deref() == Some(needle_norm.as_str()))
                || s.isin.eq_ignore_ascii_case(needle)
                || (!needle_norm.is_empty() && normalize_persian(&s.symbol) == needle_norm)
        });

        let mut resolved_ins_code = base
            .as_ref()
            .and_then(|b| b.ins_code.clone())
            .filter(|c| !c.is_empty() && c != "0");

        if resolved_ins_code.is_none()
            && !needle_norm.is_empty()
            && needle_norm.bytes().all(|b| b.is_ascii_digit())
            && needle_norm != "0"
        {
            resolved_ins_code = Some(needle_norm);
        }

        if resolved_ins_code.is_none() {
            let search_matches = self.remote_instrument_search(needle).await;
            resolved_ins_code = search_matches
                .into_iter()
                .find_map(|s| s.ins_code.filter(|c| !c.is_empty() && c != "0"));
        }

        let ins_code = resolved_ins_code.ok_or_else(|| {
            format!("کد نماد TSETMC (insCode) برای '{}' یافت نشد", needle)
        })?;

        let closing_url = format!(
            "{}/api/ClosingPrice/GetClosingPriceInfo/{}",
            self.cdn_base_url, ins_code
        );
        let instrument_url = format!(
            "{}/api/Instrument/GetInstrumentInfo/{}",
            self.cdn_base_url, ins_code
        );
        let bestlimits_url = format!(
            "{}/api/BestLimits/{}",
            self.cdn_base_url, ins_code
        );

        let (closing_res, instrument_res, bestlimits_res) = tokio::join!(
            self.fetch_json_endpoint(&closing_url),
            self.fetch_json_endpoint(&instrument_url),
            self.fetch_json_endpoint(&bestlimits_url),
        );

        let mut errors = Vec::new();
        let closing_val = match closing_res {
            Ok(v) => Some(v),
            Err(e) => {
                errors.push(e);
                None
            }
        };
        let instrument_val = match instrument_res {
            Ok(v) => Some(v),
            Err(e) => {
                errors.push(e);
                None
            }
        };
        let bestlimits_val = match bestlimits_res {
            Ok(v) => Some(v),
            Err(e) => {
                errors.push(e);
                None
            }
        };

        let merged = Self::merge_symbol_detail_responses(
            base,
            &ins_code,
            closing_val.as_ref(),
            instrument_val.as_ref(),
            bestlimits_val.as_ref(),
        )
        .map_err(|msg| {
            if errors.is_empty() {
                msg
            } else {
                format!("{}: {}", msg, errors.join(" | "))
            }
        })?;

        {
            let mut guard = self.cache.write().await;
            if let Some((_, list)) = guard.as_mut() {
                if let Some(existing) = list.iter_mut().find(|s| {
                    s.ins_code.as_deref() == Some(&ins_code)
                        || s.isin.eq_ignore_ascii_case(&merged.isin)
                }) {
                    *existing = merged.clone();
                } else {
                    list.push(merged.clone());
                }
            }
        }

        Ok(merged)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalize_persian_and_search_key() {
        assert_eq!(normalize_persian("كفرا"), "کفرا");
        assert_eq!(normalize_persian("فملي"), "فملی");
        assert_eq!(normalize_persian("ايران\u{200C} خودرو"), "ایران خودرو");
        assert_eq!(normalize_persian("تسه۱۴۰۳"), "تسه1403");
        assert_eq!(normalize_persian("تسه١٤٠٣"), "تسه1403");
        assert_eq!(normalize_persian("  مِلّيِ\u{0640}   مس  "), "ملی مس");
        assert_eq!(normalize_persian("شركة"), "شرکه");
        assert_eq!(normalize_persian("أحمد إسلام ؤ ئ ة"), "احمد اسلام و ی ه");

        assert_eq!(search_key("ايران\u{200C} خودرو"), "ایرانخودرو");
        assert_eq!(search_key("ایران خودرو"), "ایرانخودرو");
        assert_eq!(search_key("ایرانخودرو"), "ایرانخودرو");
        assert_eq!(search_key("آبادان"), "ابادان");
        assert_eq!(search_key("ابادان"), "ابادان");
        assert_eq!(search_key("تسه ۱۴۰۳"), "تسه1403");
    }

    #[test]
    fn test_market_label_covers_all_flow_and_yval_pairs() {
        let cases: &[(Option<i64>, Option<i64>, &str)] = &[
            (Some(1), Some(300), "بورس"),
            (Some(1), Some(305), "صندوق/ETF"),
            (Some(1), Some(400), "حق تقدم"),
            (Some(2), Some(303), "فرابورس"),
            (Some(2), Some(305), "صندوق/ETF"),
            (Some(2), Some(306), "اوراق بدهی"),
            (Some(2), Some(307), "تسهیلات مسکن"),
            (Some(2), Some(313), "فرابورس"),
            (Some(2), Some(403), "حق تقدم"),
            (Some(2), Some(706), "اوراق بدهی"),
            (Some(3), Some(206), "اوراق بدهی"),
            (Some(3), Some(208), "اوراق بدهی"),
            (Some(3), Some(301), "اوراق بدهی"),
            (Some(3), Some(304), "آتی"),
            (Some(3), Some(311), "اختیار معامله"),
            (Some(3), Some(312), "اختیار معامله"),
            (Some(3), Some(320), "اختیار معامله"),
            (Some(3), Some(321), "اختیار معامله"),
            (Some(4), Some(309), "بازار پایه"),
            (Some(4), Some(404), "حق تقدم"),
            (Some(6), Some(200), "انرژی"),
            (Some(6), Some(201), "انرژی"),
            (Some(6), Some(210), "انرژی"),
            (Some(6), Some(315), "صندوق/ETF"),
            (Some(6), Some(801), "انرژی"),
            (Some(6), Some(802), "انرژی"),
            (Some(6), Some(803), "انرژی"),
            (Some(6), Some(804), "انرژی"),
            (Some(7), Some(308), "کالا"),
            (Some(7), Some(380), "صندوق/ETF"),
            (Some(7), Some(701), "کالا"),
            (Some(99), Some(999), "سایر"),
            (None, None, "سایر"),
        ];
        for (flow, y_val, expected) in cases {
            assert_eq!(
                market_label(*flow, *y_val),
                *expected,
                "mismatch for flow={:?}, y_val={:?}",
                flow,
                y_val
            );
        }
    }

    #[test]
    fn test_parse_symbol_state_codes_and_titles() {
        assert_eq!(parse_symbol_state(Some("A "), Some("مجاز")), SymbolState::Allowed);
        assert_eq!(
            parse_symbol_state(Some("AR"), None),
            SymbolState::AllowedReserved
        );
        assert_eq!(
            parse_symbol_state(Some("AS "), None),
            SymbolState::AllowedStopped
        );
        assert_eq!(
            parse_symbol_state(Some("AG"), None),
            SymbolState::AllowedStopped
        );
        assert_eq!(parse_symbol_state(Some("I "), None), SymbolState::Forbidden);
        assert_eq!(parse_symbol_state(Some("IG"), None), SymbolState::Forbidden);
        assert_eq!(parse_symbol_state(Some("IS"), None), SymbolState::Forbidden);
        assert_eq!(parse_symbol_state(Some("IR"), None), SymbolState::Forbidden);
        assert_eq!(
            parse_symbol_state(None, Some("ممنوع-متوقف")),
            SymbolState::Forbidden
        );
        assert_eq!(
            parse_symbol_state(Some(""), Some("مجاز-محفوظ")),
            SymbolState::AllowedReserved
        );
        assert_eq!(
            parse_symbol_state(None, Some("مجاز-متوقف")),
            SymbolState::AllowedStopped
        );
        assert_eq!(
            parse_symbol_state(None, Some("مجاز")),
            SymbolState::Allowed
        );
        assert_eq!(
            parse_symbol_state(Some("  "), Some("مجاز")),
            SymbolState::Allowed
        );
        assert_eq!(
            parse_symbol_state(Some("XX"), Some("مجاز")),
            SymbolState::Unknown
        );
        assert_eq!(parse_symbol_state(Some("XX"), None), SymbolState::Unknown);
        assert_eq!(parse_symbol_state(None, None), SymbolState::Unknown);
    }

    #[test]
    fn test_parse_cdn_json_compact_and_zero_shadow_guard() {
        let json = r#"{
          "marketwatch": [
            {
              "insID": "IRO1FOLD0001",
              "insCode": "46348559193224090",
              "lva": "فولاد",
              "lvc": "فولاد مباركه اصفهان",
              "pc": 170.0,
              "pcl": 5960.0,
              "pdv": 5990.0,
              "py": 5820.0,
              "pf": 5820.0,
              "pmn": 5810.0,
              "pmx": 5990.0,
              "pMin": 5650,
              "pMax": 5990.0,
              "pClosing": 0.0,
              "pDrCotVal": 0.0,
              "qtj": 1844796617.0,
              "ztt": 24944.0,
              "qtc": 11004209622220.0,
              "flow": 1,
              "yVal": 300
            },
            {
              "insID": "IRO1MSMI0001",
              "insCode": "35425587644337450",
              "lVal18AFC": "فملي",
              "lVal30": "ملي صنايع مس ايران",
              "pClosing": 5800.0,
              "pDrCotVal": 5890.0,
              "priceYesterday": 5800.0,
              "flow": 1,
              "yVal": "300"
            }
          ]
        }"#;
        let parsed = TsetmcClient::parse_cdn_market_watch_json(json);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].close_price, 5960);
        assert_eq!(parsed[0].last_price, 5990);
        assert_eq!(parsed[0].min_allowed_price, 5650);
        assert_eq!(parsed[0].max_allowed_price, 5990);
        assert_eq!(parsed[0].intraday_min, 5810);
        assert_eq!(parsed[0].intraday_max, 5990);
        assert_eq!(parsed[0].market, "بورس");
        assert_eq!(parsed[0].ins_code.as_deref(), Some("46348559193224090"));

        assert_eq!(parsed[1].symbol, "فملی");
        assert_eq!(parsed[1].last_price, 5890);
        assert_eq!(parsed[1].close_price, 5800);
        assert_eq!(parsed[1].min_allowed_price, 5510);
        assert_eq!(parsed[1].max_allowed_price, 6090);
        assert_eq!(parsed[1].y_val, Some(300));
    }

    #[test]
    fn test_parse_cdn_market_watch_json_instrument_state_variants() {
        let json = r#"{
          "marketwatch": [
            {
              "insID": "IRO1TEST0001",
              "insCode": "1001",
              "lva": "تست۱",
              "lvc": "شرکت تست یک",
              "pdv": 1000.0,
              "pcl": 1000.0,
              "py": 1000.0,
              "instrumentState": null
            },
            {
              "insID": "IRO1TEST0002",
              "insCode": "1002",
              "lva": "تست۲",
              "lvc": "شرکت تست دو",
              "pdv": 1000.0,
              "pcl": 1000.0,
              "py": 1000.0,
              "instrumentState": {}
            },
            {
              "insID": "IRO1TEST0003",
              "insCode": "1003",
              "lva": "تست۳",
              "lvc": "شرکت تست سه",
              "pdv": 1000.0,
              "pcl": 1000.0,
              "py": 1000.0,
              "instrumentState": { "cEtaval": "XX", "cEtavalTitle": "مجاز" }
            }
          ]
        }"#;
        let parsed = TsetmcClient::parse_cdn_market_watch_json(json);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].state, SymbolState::Allowed);
        assert_eq!(parsed[1].state, SymbolState::Allowed);
        assert_eq!(parsed[2].state, SymbolState::Unknown);
    }

    #[test]
    fn test_parse_market_watch_text_and_fallback() {
        let sample = "hdr1@hdr2@46348559193224090,IRO1FOLD0001,فولاد,فولاد مباركه اصفهان,150333,5820,5960,5990,24944,1844796617,11004209622220,5810,5990,5820,693,1,62456,1,27,5990.00,5650.00,1935000000000,300,,,N1@46348559193224090,2,2,13,5980,6040,1251027,75000;46348559193224090,1,1,7,5990,6000,185358,10000@16694636411";
        let parsed = TsetmcClient::parse_market_watch_text(sample);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].isin, "IRO1FOLD0001");
        assert_eq!(parsed[0].ins_code.as_deref(), Some("46348559193224090"));
        assert_eq!(parsed[0].symbol, "فولاد");
        assert_eq!(parsed[0].close_price, 5960);
        assert_eq!(parsed[0].last_price, 5990);
        assert_eq!(parsed[0].min_allowed_price, 5650);
        assert_eq!(parsed[0].max_allowed_price, 5990);
        assert_eq!(parsed[0].market, "بورس");
        assert_eq!(parsed[0].order_book.len(), 2);
        assert_eq!(parsed[0].order_book[0].number, 1);
        assert_eq!(parsed[0].order_book[0].bid_count, 7);
        assert_eq!(parsed[0].order_book[0].ask_count, 1);

        let fb = TsetmcClient::fallback_symbols();
        assert_eq!(fb.len(), 7);
        assert!(fb.iter().all(|s| s.ins_code.is_some() && !s.market.is_empty()));
    }

    #[test]
    fn test_percent_encode_uri_component() {
        assert_eq!(
            percent_encode_uri_component("فولاد"),
            "%D9%81%D9%88%D9%84%D8%A7%D8%AF"
        );
        assert_eq!(percent_encode_uri_component("abc-123_."), "abc-123_.");
    }
}
