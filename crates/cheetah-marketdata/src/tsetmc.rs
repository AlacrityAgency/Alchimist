use cheetah_core::{SymbolInfo, SymbolState};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use reqwest::Client;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

#[derive(Clone)]
pub struct TsetmcClient {
    client: Client,
    cache: Arc<RwLock<Option<(DateTime<Utc>, Vec<SymbolInfo>)>>>,
}

impl Default for TsetmcClient {
    fn default() -> Self {
        Self::new()
    }
}

impl TsetmcClient {
    pub fn new() -> Self {
        let client = Client::builder()
            .timeout(Duration::from_secs(6))
            .user_agent("CheetahRust/0.1")
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            client,
            cache: Arc::new(RwLock::new(None)),
        }
    }

    /// Parses TSETMC MarketWatchInit compact `;` + `,` format into SymbolInfo rows.
    pub fn parse_market_watch_text(raw: &str) -> Vec<SymbolInfo> {
        let mut out = Vec::new();
        let section = raw.split('@').nth(2).unwrap_or(raw);
        for row in section.split(';') {
            let cols: Vec<&str> = row.split(',').collect();
            if cols.len() < 14 {
                continue;
            }
            let isin = cols[1].trim();
            let symbol = cols[2].trim();
            let company_name = cols[3].trim();
            if isin.is_empty() || symbol.is_empty() {
                continue;
            }
            let close_price = cols[6].trim().parse::<i64>().unwrap_or(0);
            let last_price = cols[7].trim().parse::<i64>().unwrap_or(close_price);
            let max_allowed_price = (close_price as f64 * 1.05).round() as i64;
            let min_allowed_price = (close_price as f64 * 0.95).round() as i64;
            out.push(SymbolInfo {
                isin: isin.to_string(),
                symbol: symbol.to_string(),
                company_name: company_name.to_string(),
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
                if Utc::now() - *fetched_at < ChronoDuration::minutes(30) && !list.is_empty() {
                    return list.clone();
                }
            }
        }

        let url = "https://old.tsetmc.com/tsev2/data/MarketWatchInit.aspx?h=0&r=0";
        let fetched = match self.client.get(url).send().await {
            Ok(resp) if resp.status().is_success() => {
                let text = resp.text().await.unwrap_or_default();
                let parsed = Self::parse_market_watch_text(&text);
                if parsed.is_empty() {
                    Self::fallback_symbols()
                } else {
                    parsed
                }
            }
            _ => Self::fallback_symbols(),
        };

        let mut guard = self.cache.write().await;
        *guard = Some((Utc::now(), fetched.clone()));
        fetched
    }

    pub async fn search(&self, query: &str) -> Vec<SymbolInfo> {
        let all = self.get_symbols(false).await;
        let q = query.trim();
        if q.is_empty() {
            return all.into_iter().take(25).collect();
        }
        all.into_iter()
            .filter(|s| s.symbol.contains(q) || s.company_name.contains(q) || s.isin.contains(q))
            .take(25)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
