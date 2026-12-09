use cheetah_core::{MarketDataStatus, SymbolInfo, SymbolState};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use reqwest::Client;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

pub fn normalize_persian(input: &str) -> String {
    input
        .trim()
        .replace('\u{064A}', "\u{06CC}") // Arabic Yeh -> Persian Yeh
        .replace('\u{0643}', "\u{06A9}") // Arabic Kaf -> Persian Kaf
}

#[derive(Clone)]
pub struct TsetmcClient {
    client: Client,
    cache: Arc<RwLock<Option<(DateTime<Utc>, Vec<SymbolInfo>)>>>,
    status: Arc<RwLock<MarketDataStatus>>,
}

impl Default for TsetmcClient {
    fn default() -> Self {
        Self::new()
    }
}

impl TsetmcClient {
    pub fn new() -> Self {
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
        }
    }

    pub async fn status(&self) -> MarketDataStatus {
        self.status.read().await.clone()
    }

    /// Parses modern `cdn.tsetmc.com/api/ClosingPrice/GetMarketWatch` JSON response.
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
            let symbol_raw = item
                .get("lVal18AFC")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let symbol = normalize_persian(symbol_raw);
            if symbol.is_empty() {
                continue;
            }
            let isin = item
                .get("insID")
                .or_else(|| item.get("insCode"))
                .and_then(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .or_else(|| v.as_i64().map(|n| n.to_string()))
                })
                .unwrap_or_default();
            if isin.is_empty() {
                continue;
            }
            let company_name = normalize_persian(
                item.get("lVal30").and_then(|v| v.as_str()).unwrap_or(&symbol),
            );
            let num = |keys: &[&str]| -> i64 {
                for k in keys {
                    if let Some(v) = item.get(*k) {
                        if let Some(i) = v.as_i64() {
                            return i;
                        }
                        if let Some(f) = v.as_f64() {
                            return f.round() as i64;
                        }
                    }
                }
                0
            };
            let close_price = num(&["pc", "pClosing", "py", "priceYesterday"]);
            let last_price = {
                let p = num(&["pl", "pDrCotVal"]);
                if p > 0 { p } else { close_price }
            };
            let ref_base = num(&["py", "priceYesterday"]);
            let base = if ref_base > 0 { ref_base } else { close_price };
            let min_p = num(&["priceMin"]);
            let max_p = num(&["priceMax"]);
            let min_allowed_price = if min_p > 0 {
                min_p
            } else {
                (base as f64 * 0.95).round() as i64
            };
            let max_allowed_price = if max_p > 0 {
                max_p
            } else {
                (base as f64 * 1.05).round() as i64
            };

            out.push(SymbolInfo {
                isin,
                symbol,
                company_name,
                last_price,
                close_price,
                min_allowed_price,
                max_allowed_price,
                state: SymbolState::Allowed,
            });
        }
        out
    }

    /// Parses TSETMC legacy MarketWatchInit compact `;` + `,` format into SymbolInfo rows.
    pub fn parse_market_watch_text(raw: &str) -> Vec<SymbolInfo> {
        let mut out = Vec::new();
        let section = raw.split('@').nth(2).unwrap_or(raw);
        for row in section.split(';') {
            let cols: Vec<&str> = row.split(',').collect();
            if cols.len() < 14 {
                continue;
            }
            let isin = cols[1].trim();
            let symbol = normalize_persian(cols[2]);
            let company_name = normalize_persian(cols[3]);
            if isin.is_empty() || symbol.is_empty() {
                continue;
            }
            let close_price = cols[6].trim().parse::<i64>().unwrap_or(0);
            let last_price = cols[7].trim().parse::<i64>().unwrap_or(close_price);
            let max_allowed_price = (close_price as f64 * 1.05).round() as i64;
            let min_allowed_price = (close_price as f64 * 0.95).round() as i64;
            out.push(SymbolInfo {
                isin: isin.to_string(),
                symbol,
                company_name,
                last_price,
                close_price,
                min_allowed_price,
                max_allowed_price,
                state: SymbolState::Allowed,
            });
        }
        out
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
        let cdn_url = "https://cdn.tsetmc.com/api/ClosingPrice/GetMarketWatch?market=0&industrialGroup=&paperTypes%5B0%5D=1&paperTypes%5B1%5D=2&paperTypes%5B2%5D=3&paperTypes%5B3%5D=4&paperTypes%5B4%5D=5&paperTypes%5B5%5D=6&paperTypes%5B6%5D=7&paperTypes%5B7%5D=8&paperTypes%5B8%5D=9&showTraded=false&withBestLimits=false&hEven=0&RefID=0";
        if let Ok(resp) = self
            .client
            .get(cdn_url)
            .header("Accept", "application/json, text/plain, */*")
            .send()
            .await
        {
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
            last_err = Some("عدم دسترسی به cdn.tsetmc.com (در صورت روشن بودن VPN آن را خاموش کنید)".into());
        }

        let legacy_url = "https://old.tsetmc.com/tsev2/data/MarketWatchInit.aspx?h=0&r=0";
        if let Ok(resp) = self.client.get(legacy_url).send().await {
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

    pub async fn search(&self, query: &str) -> Vec<SymbolInfo> {
        let all = self.get_symbols(false).await;
        let q = normalize_persian(query);
        if q.is_empty() {
            return all.into_iter().take(40).collect();
        }
        let local: Vec<SymbolInfo> = all
            .into_iter()
            .filter(|s| s.symbol.contains(&q) || s.company_name.contains(&q) || s.isin.contains(&q))
            .take(40)
            .collect();
        if !local.is_empty() {
            return local;
        }

        // Live instrument search endpoint fallback if query wasn't in local cache
        if q.chars().count() >= 2 {
            let search_url = format!(
                "https://cdn.tsetmc.com/api/Instrument/GetInstrumentSearch/{}",
                q
            );
            if let Ok(resp) = self.client.get(&search_url).send().await {
                if resp.status().is_success() {
                    if let Ok(val) = resp.json::<Value>().await {
                        if let Some(arr) = val.get("instrumentSearch").and_then(|x| x.as_array()) {
                            return arr
                                .iter()
                                .take(25)
                                .filter_map(|item| {
                                    let sym = normalize_persian(
                                        item.get("lVal18AFC").and_then(|v| v.as_str())?,
                                    );
                                    let isin = item
                                        .get("insID")
                                        .or_else(|| item.get("insCode"))
                                        .and_then(|v| {
                                            v.as_str()
                                                .map(str::to_string)
                                                .or_else(|| v.as_i64().map(|n| n.to_string()))
                                        })?;
                                    let company = normalize_persian(
                                        item.get("lVal30").and_then(|v| v.as_str()).unwrap_or(&sym),
                                    );
                                    Some(SymbolInfo {
                                        isin,
                                        symbol: sym,
                                        company_name: company,
                                        last_price: 0,
                                        close_price: 0,
                                        min_allowed_price: 0,
                                        max_allowed_price: 0,
                                        state: SymbolState::Allowed,
                                    })
                                })
                                .collect();
                        }
                    }
                }
            }
        }
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_cdn_json_and_persian_normalization() {
        let json = r#"{
          "marketwatch": [
            {
              "insID": "IRO1FOLD0001",
              "lVal18AFC": "فولاد",
              "lVal30": "فولاد مبارکه اصفهان",
              "pc": 4200,
              "pl": 4310,
              "py": 4200,
              "priceMin": 3990,
              "priceMax": 4410
            },
            {
              "insID": "IRO1MSMI0001",
              "lVal18AFC": "فملي",
              "lVal30": "ملي صنايع مس ايران",
              "pc": 5800,
              "pl": 5890,
              "py": 5800,
              "priceMin": 0,
              "priceMax": 0
            }
          ]
        }"#;
        let parsed = TsetmcClient::parse_cdn_market_watch_json(json);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].last_price, 4310);
        assert_eq!(parsed[1].symbol, "فملی"); // Arabic Yeh normalized to Persian Yeh
        assert_eq!(parsed[1].max_allowed_price, 6090);
        assert_eq!(normalize_persian("كفرا"), "کفرا");
    }

    #[test]
    fn test_parse_market_watch_text_and_fallback() {
        let sample = "hdr1@hdr2@12345,IRO1FOLD0001,فولاد,فولاد مبارکه,1,0,4200,4250,1,2,3,4,5,6";
        let parsed = TsetmcClient::parse_market_watch_text(sample);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].isin, "IRO1FOLD0001");
        assert_eq!(parsed[0].symbol, "فولاد");
        assert_eq!(parsed[0].max_allowed_price, 4410);
        assert!(!TsetmcClient::fallback_symbols().is_empty());
    }
}
