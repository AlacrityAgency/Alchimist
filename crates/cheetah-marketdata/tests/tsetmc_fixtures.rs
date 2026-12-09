use cheetah_core::{SymbolInfo, SymbolState};
use cheetah_marketdata::{
    market_label, normalize_persian, parse_symbol_state, search_key, TsetmcClient,
};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

const CDN_SAMPLE15: &str = include_str!("fixtures/cdn_market_watch_sample15.json");
const MW_BESTLIMITS_SAMPLE15: &str = include_str!("fixtures/marketwatch_bestlimits_sample15.json");
const MW_INIT_SAMPLE: &str = include_str!("fixtures/market_watch_init_sample.txt");
const CLOSING_FOOLAD: &str = include_str!("fixtures/closing_foolad.json");
const CLOSING_AHRAM: &str = include_str!("fixtures/closing_ahram.json");
const CLOSING_TASHILAT: &str = include_str!("fixtures/closing_tashilat.json");
const INSTRUMENT_FOOLAD: &str = include_str!("fixtures/instrument_foolad.json");
const INSTRUMENT_AHRAM: &str = include_str!("fixtures/instrument_ahram.json");
const BESTLIMITS_FOOLAD: &str = include_str!("fixtures/bestlimits_foolad.json");
const SEARCH_FOOLAD: &str = include_str!("fixtures/search_foolad.json");

#[derive(Debug, Clone)]
struct RecordedRequest {
    path_only: String,
    headers: HashMap<String, String>,
}

async fn spawn_recording_mock_server(
    routes: HashMap<String, (u16, String, String)>,
) -> (String, Arc<Mutex<Vec<RecordedRequest>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let routes = Arc::new(routes);
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let recorded_clone = Arc::clone(&recorded);

    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let routes = Arc::clone(&routes);
            let recorded = Arc::clone(&recorded_clone);
            tokio::spawn(async move {
                let mut raw = Vec::with_capacity(2048);
                let mut chunk = [0u8; 2048];
                loop {
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&chunk[..n]);
                    if raw.windows(4).any(|w| w == b"\r\n\r\n") || raw.len() >= 16384 {
                        break;
                    }
                }
                if raw.is_empty() {
                    return;
                }
                let req = String::from_utf8_lossy(&raw);
                let mut lines = req.split("\r\n");
                let first_line = lines.next().unwrap_or("");
                let target = first_line.split_whitespace().nth(1).unwrap_or("/");
                let path_only = target.split('?').next().unwrap_or(target).to_string();

                let mut headers = HashMap::new();
                for line in lines {
                    if line.is_empty() {
                        break;
                    }
                    if let Some((name, val)) = line.split_once(':') {
                        headers.insert(name.trim().to_ascii_lowercase(), val.trim().to_string());
                    }
                }

                recorded.lock().await.push(RecordedRequest {
                    path_only: path_only.clone(),
                    headers,
                });

                let (status, content_type, body) = routes
                    .get(target)
                    .or_else(|| routes.get(&path_only))
                    .cloned()
                    .unwrap_or_else(|| {
                        (
                            404,
                            "text/plain; charset=utf-8".to_string(),
                            format!("Not found: {}", target),
                        )
                    });

                let reason = match status {
                    200 => "OK",
                    404 => "Not Found",
                    500 => "Internal Server Error",
                    _ => "Status",
                };
                let body_bytes = body.as_bytes();
                let header = format!(
                    "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    status,
                    reason,
                    content_type,
                    body_bytes.len()
                );
                let _ = socket.write_all(header.as_bytes()).await;
                let _ = socket.write_all(body_bytes).await;
                let _ = socket.shutdown().await;
            });
        }
    });

    (format!("http://{}", addr), recorded)
}

async fn spawn_mock_server(routes: HashMap<String, (u16, String, String)>) -> String {
    let (base_url, _) = spawn_recording_mock_server(routes).await;
    base_url
}

#[test]
fn test_parse_real_cdn_sample15_prices_bounds_and_markets() {
    let syms = TsetmcClient::parse_cdn_market_watch_json(CDN_SAMPLE15);
    assert_eq!(syms.len(), 15);

    let find = |ticker: &str| -> &SymbolInfo {
        syms.iter()
            .find(|s| s.symbol == ticker)
            .unwrap_or_else(|| panic!("missing symbol {}", ticker))
    };

    let foolad = find("فولاد");
    assert_eq!(foolad.isin, "IRO1FOLD0001");
    assert_eq!(foolad.ins_code.as_deref(), Some("46348559193224090"));
    assert_eq!(foolad.last_price, 5990);
    assert_eq!(foolad.close_price, 5960);
    assert_eq!(foolad.yesterday_price, 5820);
    assert_eq!(foolad.first_price, 5820);
    assert_eq!(foolad.intraday_min, 5810);
    assert_eq!(foolad.intraday_max, 5990);
    assert_eq!(foolad.min_allowed_price, 5650);
    assert_eq!(foolad.max_allowed_price, 5990);
    assert_eq!(foolad.volume, 1_844_796_617);
    assert_eq!(foolad.trade_count, 24_944);
    assert_eq!(foolad.trade_value, 11_004_209_622_220);
    assert_eq!(foolad.flow, Some(1));
    assert_eq!(foolad.y_val, Some(300));
    assert_eq!(foolad.market, "بورس");
    assert!(foolad.order_book.is_empty());

    let khodro = find("خودرو");
    assert_eq!(khodro.company_name, "ایران خودرو");
    assert_eq!(khodro.last_price, 937);
    assert_eq!(khodro.close_price, 936);
    assert_eq!(khodro.yesterday_price, 918);
    assert_eq!(khodro.min_allowed_price, 891);
    assert_eq!(khodro.max_allowed_price, 945);

    let shasta = find("شستا");
    assert_eq!(shasta.last_price, 4420);
    assert_eq!(shasta.close_price, 4410);
    assert_eq!(shasta.min_allowed_price, 4190);
    assert_eq!(shasta.max_allowed_price, 4430);

    let ahram = find("اهرم");
    assert_eq!(ahram.last_price, 116_399);
    assert_eq!(ahram.close_price, 115_676);
    assert_eq!(ahram.min_allowed_price, 106_834);
    assert_eq!(ahram.max_allowed_price, 120_472);
    assert_eq!(ahram.y_val, Some(305));
    assert_eq!(ahram.market, "صندوق/ETF");

    let tashilat = find("تسه1403");
    assert_eq!(tashilat.last_price, 1_466_000);
    assert_eq!(tashilat.close_price, 1_472_068);
    assert_eq!(tashilat.min_allowed_price, 1_395_884);
    assert_eq!(tashilat.max_allowed_price, 1_482_226);
    assert_eq!(tashilat.y_val, Some(307));
    assert_eq!(tashilat.market, "تسهیلات مسکن");

    let opt = find("ضهرم9025");
    assert_eq!(opt.min_allowed_price, 1);
    assert_eq!(opt.max_allowed_price, 500_000);
    assert_eq!(opt.market, "اختیار معامله");

    assert_eq!(find("وملل").market, "بازار پایه");
    assert_eq!(find("تپسیح").market, "حق تقدم");
    assert_eq!(find("خنور").market, "فرابورس");
    assert_eq!(find("سبرق061").market, "انرژی");
    assert_eq!(find("عموتور").market, "کالا");
}

#[test]
fn test_parse_real_marketwatch_bestlimits_sample15() {
    let syms = TsetmcClient::parse_cdn_market_watch_json(MW_BESTLIMITS_SAMPLE15);
    assert_eq!(syms.len(), 15);
    let foolad = syms.iter().find(|s| s.symbol == "فولاد").unwrap();
    assert_eq!(foolad.order_book.len(), 5);
    for (idx, row) in foolad.order_book.iter().enumerate() {
        assert_eq!(row.number, (idx + 1) as u32);
    }
    assert_eq!(foolad.order_book[0].bid_price, 5990);
    assert_eq!(foolad.order_book[0].bid_count, 7);
    assert_eq!(foolad.order_book[0].bid_volume, 185_358);
    assert_eq!(foolad.order_book[0].ask_price, 6000);
    assert_eq!(foolad.order_book[0].ask_count, 1);
    assert_eq!(foolad.order_book[0].ask_volume, 10_000);
}

#[test]
fn test_parse_real_market_watch_init_sample_and_orderbook_columns() {
    let syms = TsetmcClient::parse_market_watch_text(MW_INIT_SAMPLE);
    assert_eq!(syms.len(), 24);

    let foolad = syms.iter().find(|s| s.symbol == "فولاد").unwrap();
    assert_eq!(foolad.ins_code.as_deref(), Some("46348559193224090"));
    assert_eq!(foolad.isin, "IRO1FOLD0001");
    assert_eq!(foolad.first_price, 5820);
    assert_eq!(foolad.close_price, 5960);
    assert_eq!(foolad.last_price, 5990);
    assert_eq!(foolad.yesterday_price, 5820);
    assert_eq!(foolad.intraday_min, 5810);
    assert_eq!(foolad.intraday_max, 5990);
    assert_eq!(foolad.min_allowed_price, 5650);
    assert_eq!(foolad.max_allowed_price, 5990);
    assert_eq!(foolad.trade_count, 24_944);
    assert_eq!(foolad.volume, 1_844_796_617);
    assert_eq!(foolad.trade_value, 11_004_209_622_220);
    assert_eq!(foolad.flow, Some(1));
    assert_eq!(foolad.y_val, Some(300));
    assert_eq!(foolad.market, "بورس");

    // Verify section 3 unsorted orderbook rows were sorted ascending by `number`
    // and `cols[2]=ask_count` / `cols[3]=bid_count` were NOT swapped.
    assert_eq!(foolad.order_book.len(), 5);
    assert_eq!(foolad.order_book[0].number, 1);
    assert_eq!(foolad.order_book[0].bid_count, 7);
    assert_eq!(foolad.order_book[0].ask_count, 1);
    assert_eq!(foolad.order_book[0].bid_price, 5990);
    assert_eq!(foolad.order_book[0].ask_price, 6000);
    assert_eq!(foolad.order_book[0].bid_volume, 185_358);
    assert_eq!(foolad.order_book[0].ask_volume, 10_000);
    assert_eq!(foolad.order_book[4].number, 5);

    let ahram = syms.iter().find(|s| s.symbol == "اهرم").unwrap();
    assert_eq!(ahram.min_allowed_price, 106_834);
    assert_eq!(ahram.max_allowed_price, 120_472);
    assert_eq!(ahram.market, "صندوق/ETF");

    let famorad3 = syms.iter().find(|s| s.symbol == "فمراد3").unwrap();
    assert_eq!(famorad3.min_allowed_price, famorad3.max_allowed_price);
    assert_eq!(famorad3.min_allowed_price, 5840);
}

#[test]
fn test_normalization_and_search_key_variants() {
    assert_eq!(normalize_persian("ايران\u{200C} خودرو"), "ایران خودرو");
    assert_eq!(search_key("ايران\u{200C} خودرو"), "ایرانخودرو");
    assert_eq!(search_key("ایران خودرو"), "ایرانخودرو");
    assert_eq!(search_key("ایرانخودرو"), "ایرانخودرو");
    assert_eq!(search_key("تسه۱۴۰۳"), "تسه1403");
    assert_eq!(search_key("تسه١٤٠٣"), "تسه1403");
    assert_eq!(search_key("آبادان"), search_key("ابادان"));
    assert_eq!(market_label(Some(2), Some(307)), "تسهیلات مسکن");
}

#[tokio::test]
async fn test_search_ranking_normalization_and_limit_120() {
    // Build a 150-symbol CDN payload where options appear first in raw order,
    // plus 140 matching equities to test >40 and up to 120 results.
    let mut base_val: serde_json::Value = serde_json::from_str(CDN_SAMPLE15).unwrap();
    let arr = base_val.get_mut("marketwatch").unwrap().as_array_mut().unwrap();

    // Move option "ضهرم9025" to index 0 so raw order starts with an option.
    if let Some(opt_idx) = arr.iter().position(|x| x["lva"] == "ضهرم9025") {
        let opt = arr.remove(opt_idx);
        arr.insert(0, opt);
    }

    // Add 135 synthetic equities matching prefix "تست"
    for i in 0..135 {
        arr.push(serde_json::json!({
            "lva": format!("تست{}", i),
            "lvc": format!("شرکت آزمایشی {}", i),
            "insID": format!("IRO1TEST{:04}", i),
            "insCode": format!("9900000000{:04}", i),
            "pdv": 1000.0,
            "pcl": 1000.0,
            "py": 1000.0,
            "pMin": 950,
            "pMax": 1050,
            "qtc": (i as f64) * 1_000_000.0,
            "flow": 1,
            "yVal": 300
        }));
    }

    let mut routes = HashMap::new();
    routes.insert(
        "/api/ClosingPrice/GetMarketWatch".to_string(),
        (
            200,
            "application/json; charset=utf-8".to_string(),
            serde_json::to_string(&base_val).unwrap(),
        ),
    );
    routes.insert(
        "/api/Instrument/GetInstrumentSearch/%D9%81%D9%88%D9%84%D8%A7%D8%AF".to_string(),
        (
            200,
            "application/json; charset=utf-8".to_string(),
            SEARCH_FOOLAD.to_string(),
        ),
    );

    let base_url = spawn_mock_server(routes).await;
    let client = TsetmcClient::with_base_urls(&base_url, &base_url);

    // Empty query should prioritize liquid flagship equities/ETFs over options
    let empty_res = client.search("").await;
    assert_eq!(empty_res.len(), 120);
    assert_ne!(empty_res[0].symbol, "ضهرم9025");
    assert!(
        empty_res.iter().take(10).any(|s| s.symbol == "فولاد"),
        "expected فولاد near top of empty-query results"
    );

    // Search with ZWNJ/space variations on company_name
    for q in ["ايران\u{200C} خودرو", "ایران خودرو", "ایرانخودرو"] {
        let res = client.search(q).await;
        assert!(
            res.iter().any(|s| s.symbol == "خودرو"),
            "expected خودرو for query '{}'",
            q
        );
    }

    // Search with Persian & Arabic digits
    for q in ["تسه۱۴۰۳", "تسه١٤٠٣", "تسه1403"] {
        let res = client.search(q).await;
        assert_eq!(res.first().map(|s| s.symbol.as_str()), Some("تسه1403"));
    }

    // Search limit > 40 and capped at 120
    let many = client.search("تست").await;
    assert_eq!(many.len(), 120);
    // Exact/higher trade_value items sorted first
    assert_eq!(many[0].symbol, "تست134");
}

#[tokio::test]
async fn test_remote_instrument_search_fallback_with_null_isins() {
    // Only provide GetInstrumentSearch for "فولاد" and make MarketWatch return minimal 1-item unrelated payload
    let mut routes = HashMap::new();
    routes.insert(
        "/api/ClosingPrice/GetMarketWatch".to_string(),
        (
            200,
            "application/json".to_string(),
            r#"{"marketwatch":[{"lva":"شپنا","lvc":"پالايش نفت اصفهان","insID":"IRO1PNES0001","insCode":"7745894403636165","pdv":5000.0,"pcl":5000.0,"py":5000.0,"pMin":4750,"pMax":5250,"flow":1,"yVal":300}]}"#.to_string(),
        ),
    );
    routes.insert(
        "/api/Instrument/GetInstrumentSearch/%D9%81%D9%88%D9%84%D8%A7%D8%AF".to_string(),
        (
            200,
            "application/json; charset=utf-8".to_string(),
            SEARCH_FOOLAD.to_string(),
        ),
    );

    let base_url = spawn_mock_server(routes).await;
    let client = TsetmcClient::with_base_urls(&base_url, &base_url);

    let res = client.search("فولاد").await;
    assert!(!res.is_empty());
    assert_eq!(res[0].symbol, "فولاد");
    assert_eq!(res[0].ins_code.as_deref(), Some("46348559193224090"));
    // instrumentID and cIsin are null in search_foolad.json, so insCode is used as fallback isin
    assert_eq!(res[0].isin, "46348559193224090");
    // Exact symbol فولاد beats فولادح (prefix) and شرکت‌ها (company name matches)
    assert!(res.iter().any(|s| s.symbol == "فولادح"));
}

#[tokio::test]
async fn test_get_symbols_fallback_to_legacy_market_watch_init() {
    let mut routes = HashMap::new();
    routes.insert(
        "/api/ClosingPrice/GetMarketWatch".to_string(),
        (500, "text/plain".to_string(), "CDN down".to_string()),
    );
    routes.insert(
        "/tsev2/data/MarketWatchInit.aspx".to_string(),
        (
            200,
            "text/plain; charset=utf-8".to_string(),
            MW_INIT_SAMPLE.to_string(),
        ),
    );

    let base_url = spawn_mock_server(routes).await;
    let client = TsetmcClient::with_base_urls(&base_url, &base_url);
    let syms = client.get_symbols(true).await;
    assert_eq!(syms.len(), 24);
    let st = client.status().await;
    assert!(st.is_live);
    assert!(st.source.contains("old.tsetmc.com"));
}

#[tokio::test]
async fn test_fetch_symbol_detail_mock_server_and_partial_failure_merge() {
    let mut routes = HashMap::new();
    routes.insert(
        "/api/ClosingPrice/GetMarketWatch".to_string(),
        (
            200,
            "application/json; charset=utf-8".to_string(),
            CDN_SAMPLE15.to_string(),
        ),
    );
    // Foolad (all 3 succeed)
    routes.insert(
        "/api/ClosingPrice/GetClosingPriceInfo/46348559193224090".to_string(),
        (200, "application/json".to_string(), CLOSING_FOOLAD.to_string()),
    );
    routes.insert(
        "/api/Instrument/GetInstrumentInfo/46348559193224090".to_string(),
        (200, "application/json".to_string(), INSTRUMENT_FOOLAD.to_string()),
    );
    routes.insert(
        "/api/BestLimits/46348559193224090".to_string(),
        (200, "application/json".to_string(), BESTLIMITS_FOOLAD.to_string()),
    );
    // Ahram (closing + instrument succeed, bestlimits 500 -> graceful merge)
    routes.insert(
        "/api/ClosingPrice/GetClosingPriceInfo/17914401175772326".to_string(),
        (200, "application/json".to_string(), CLOSING_AHRAM.to_string()),
    );
    routes.insert(
        "/api/Instrument/GetInstrumentInfo/17914401175772326".to_string(),
        (200, "application/json".to_string(), INSTRUMENT_AHRAM.to_string()),
    );
    routes.insert(
        "/api/BestLimits/17914401175772326".to_string(),
        (500, "text/plain".to_string(), "BestLimits error".to_string()),
    );
    // Tashilat (only closing succeeds; instrument 500 -> keeps cached static bounds 1395884/1482226!)
    routes.insert(
        "/api/ClosingPrice/GetClosingPriceInfo/67245068099249026".to_string(),
        (200, "application/json".to_string(), CLOSING_TASHILAT.to_string()),
    );
    routes.insert(
        "/api/Instrument/GetInstrumentInfo/67245068099249026".to_string(),
        (500, "text/plain".to_string(), "Instrument error".to_string()),
    );
    routes.insert(
        "/api/BestLimits/67245068099249026".to_string(),
        (500, "text/plain".to_string(), "BestLimits error".to_string()),
    );

    let base_url = spawn_mock_server(routes).await;
    let client = TsetmcClient::with_base_urls(&base_url, &base_url);

    // Warm cache from MarketWatch
    let list = client.get_symbols(true).await;
    assert_eq!(list.len(), 15);

    // 1. Foolad by insCode or ISIN
    let foolad = client.fetch_symbol_detail("IRO1FOLD0001").await.unwrap();
    assert_eq!(foolad.ins_code.as_deref(), Some("46348559193224090"));
    assert_eq!(foolad.isin, "IRO1FOLD0001"); // instrumentID preferred over cIsin ("IRO1FOLD0009")
    assert_eq!(foolad.last_price, 5990);
    assert_eq!(foolad.close_price, 5960);
    assert_eq!(foolad.yesterday_price, 5820);
    assert_eq!(foolad.first_price, 5820);
    assert_eq!(foolad.intraday_min, 5810);
    assert_eq!(foolad.intraday_max, 5990);
    assert_eq!(foolad.min_allowed_price, 5650);
    assert_eq!(foolad.max_allowed_price, 5990);
    assert_eq!(foolad.state, SymbolState::Allowed);
    assert_eq!(foolad.order_book.len(), 5);
    assert_eq!(foolad.order_book[0].bid_price, 5990);
    assert_eq!(foolad.order_book[0].bid_count, 7);
    assert_eq!(foolad.order_book[0].bid_volume, 185_358);
    assert_eq!(foolad.order_book[0].ask_price, 6000);
    assert_eq!(foolad.order_book[0].ask_count, 1);
    assert_eq!(foolad.order_book[0].ask_volume, 10_000);

    // 2. Ahram (yVal string "305", partial bestlimits failure)
    let ahram = client.fetch_symbol_detail("17914401175772326").await.unwrap();
    assert_eq!(ahram.ins_code.as_deref(), Some("17914401175772326"));
    assert_eq!(ahram.y_val, Some(305));
    assert_eq!(ahram.market, "صندوق/ETF");
    assert_eq!(ahram.min_allowed_price, 106_834);
    assert_eq!(ahram.max_allowed_price, 120_472);
    assert_eq!(ahram.intraday_min, 111_800);
    assert_eq!(ahram.intraday_max, 117_350);
    assert_eq!(ahram.state, SymbolState::Allowed);

    // 3. Tashilat (instrumentInfo 500 -> preserves cached static bounds from MarketWatch!)
    let tashilat = client.fetch_symbol_detail("IRO6MSKZ4031").await.unwrap();
    assert_eq!(tashilat.last_price, 1_466_000);
    assert_eq!(tashilat.close_price, 1_472_068);
    assert_eq!(tashilat.min_allowed_price, 1_395_884);
    assert_eq!(tashilat.max_allowed_price, 1_482_226);

    // 4. All 3 endpoints fail -> Err
    let err = client.fetch_symbol_detail("999999999999").await;
    assert!(err.is_err());

    // 5. Verify cEtaval states via merge_symbol_detail_responses
    let reserved_json = serde_json::json!({
        "closingPriceInfo": {
            "insCode": "0",
            "pDrCotVal": 5990.0,
            "pClosing": 5960.0,
            "priceYesterday": 5820.0,
            "instrumentState": { "cEtaval": "AR", "cEtavalTitle": "مجاز-محفوظ" }
        }
    });
    let merged_ar = TsetmcClient::merge_symbol_detail_responses(
        Some(foolad.clone()),
        "46348559193224090",
        Some(&reserved_json),
        None,
        None,
    )
    .unwrap();
    assert_eq!(merged_ar.state, SymbolState::AllowedReserved);
    assert_eq!(merged_ar.ins_code.as_deref(), Some("46348559193224090"));
    assert_eq!(
        parse_symbol_state(Some("I "), Some("ممنوع")),
        SymbolState::Forbidden
    );

    // Unknown explicit cEtaval ("XX") must overwrite cached Allowed state with SymbolState::Unknown
    let unknown_json = serde_json::json!({
        "closingPriceInfo": {
            "insCode": "46348559193224090",
            "pDrCotVal": 5990.0,
            "pClosing": 5960.0,
            "priceYesterday": 5820.0,
            "instrumentState": { "cEtaval": "XX", "cEtavalTitle": "مجاز" }
        }
    });
    let merged_xx = TsetmcClient::merge_symbol_detail_responses(
        Some(foolad.clone()),
        "46348559193224090",
        Some(&unknown_json),
        None,
        None,
    )
    .unwrap();
    assert_eq!(merged_xx.state, SymbolState::Unknown);

    // Null or absent instrumentState preserves cached Allowed state
    let null_state_json = serde_json::json!({
        "closingPriceInfo": {
            "insCode": "46348559193224090",
            "pDrCotVal": 5990.0,
            "pClosing": 5960.0,
            "priceYesterday": 5820.0,
            "instrumentState": null
        }
    });
    let merged_null = TsetmcClient::merge_symbol_detail_responses(
        Some(foolad.clone()),
        "46348559193224090",
        Some(&null_state_json),
        None,
        None,
    )
    .unwrap();
    assert_eq!(merged_null.state, SymbolState::Allowed);

    // Empty cEtaval falls back to cEtavalTitle
    let empty_code_json = serde_json::json!({
        "closingPriceInfo": {
            "insCode": "46348559193224090",
            "pDrCotVal": 5990.0,
            "pClosing": 5960.0,
            "priceYesterday": 5820.0,
            "instrumentState": { "cEtaval": "", "cEtavalTitle": "ممنوع" }
        }
    });
    let merged_empty_code = TsetmcClient::merge_symbol_detail_responses(
        Some(foolad.clone()),
        "46348559193224090",
        Some(&empty_code_json),
        None,
        None,
    )
    .unwrap();
    assert_eq!(merged_empty_code.state, SymbolState::Forbidden);
}

#[tokio::test]
async fn test_cdn_requests_send_referer_and_origin_headers_on_wire() {
    let mut routes = HashMap::new();
    routes.insert(
        "/api/ClosingPrice/GetMarketWatch".to_string(),
        (
            200,
            "application/json; charset=utf-8".to_string(),
            r#"{"marketwatch":[{"lva":"شپنا","lvc":"پالایش نفت اصفهان","insID":"IRO1PNES0001","insCode":"7745894403636165","pdv":5000.0,"pcl":5000.0,"py":5000.0,"pMin":4750,"pMax":5250,"flow":1,"yVal":300}]}"#.to_string(),
        ),
    );
    routes.insert(
        "/api/Instrument/GetInstrumentSearch/%D9%81%D9%88%D9%84%D8%A7%D8%AF".to_string(),
        (
            200,
            "application/json; charset=utf-8".to_string(),
            SEARCH_FOOLAD.to_string(),
        ),
    );
    routes.insert(
        "/api/ClosingPrice/GetClosingPriceInfo/46348559193224090".to_string(),
        (200, "application/json".to_string(), CLOSING_FOOLAD.to_string()),
    );
    routes.insert(
        "/api/Instrument/GetInstrumentInfo/46348559193224090".to_string(),
        (200, "application/json".to_string(), INSTRUMENT_FOOLAD.to_string()),
    );
    routes.insert(
        "/api/BestLimits/46348559193224090".to_string(),
        (200, "application/json".to_string(), BESTLIMITS_FOOLAD.to_string()),
    );

    let (base_url, recorded) = spawn_recording_mock_server(routes).await;
    let client = TsetmcClient::with_base_urls(&base_url, &base_url);

    let syms = client.get_symbols(true).await;
    assert_eq!(syms.len(), 1);

    let remote_res = client.search("فولاد").await;
    assert!(!remote_res.is_empty());

    let detail = client
        .fetch_symbol_detail("46348559193224090")
        .await
        .unwrap();
    assert_eq!(detail.symbol, "فولاد");
    assert_eq!(detail.order_book.len(), 5);

    let reqs = recorded.lock().await;
    let expected_paths = [
        "/api/ClosingPrice/GetMarketWatch",
        "/api/Instrument/GetInstrumentSearch/%D9%81%D9%88%D9%84%D8%A7%D8%AF",
        "/api/ClosingPrice/GetClosingPriceInfo/46348559193224090",
        "/api/Instrument/GetInstrumentInfo/46348559193224090",
        "/api/BestLimits/46348559193224090",
    ];
    assert_eq!(reqs.len(), expected_paths.len());
    for path in expected_paths {
        assert!(
            reqs.iter().any(|r| r.path_only == path),
            "expected request for path {}",
            path
        );
    }
    for req in reqs.iter() {
        assert_eq!(
            req.headers.get("referer").map(String::as_str),
            Some("https://cdn.tsetmc.com/"),
            "missing/wrong referer header on {}",
            req.path_only
        );
        assert_eq!(
            req.headers.get("origin").map(String::as_str),
            Some("https://cdn.tsetmc.com"),
            "missing/wrong origin header on {}",
            req.path_only
        );
    }
}

#[tokio::test]
async fn test_persian_digit_inscode_and_punctuation_search_short_circuit() {
    let mut routes = HashMap::new();
    // MarketWatch intentionally omits فولاد so Persian-digit insCode must resolve directly without GetInstrumentSearch.
    routes.insert(
        "/api/ClosingPrice/GetMarketWatch".to_string(),
        (
            200,
            "application/json; charset=utf-8".to_string(),
            r#"{"marketwatch":[{"lva":"شپنا","lvc":"پالایش نفت اصفهان","insID":"IRO1PNES0001","insCode":"7745894403636165","pdv":5000.0,"pcl":5000.0,"py":5000.0,"pMin":4750,"pMax":5250,"flow":1,"yVal":300}]}"#.to_string(),
        ),
    );
    routes.insert(
        "/api/ClosingPrice/GetClosingPriceInfo/46348559193224090".to_string(),
        (200, "application/json".to_string(), CLOSING_FOOLAD.to_string()),
    );
    routes.insert(
        "/api/Instrument/GetInstrumentInfo/46348559193224090".to_string(),
        (200, "application/json".to_string(), INSTRUMENT_FOOLAD.to_string()),
    );
    routes.insert(
        "/api/BestLimits/46348559193224090".to_string(),
        (200, "application/json".to_string(), BESTLIMITS_FOOLAD.to_string()),
    );

    let (base_url, recorded) = spawn_recording_mock_server(routes).await;
    let client = TsetmcClient::with_base_urls(&base_url, &base_url);

    // Warm cache
    assert_eq!(client.get_symbols(true).await.len(), 1);

    // Punctuation-only queries must NOT invoke GetInstrumentSearch
    assert!(client.search("---").await.is_empty());
    assert!(client.search("...").await.is_empty());
    assert!(client.search(".-_/()").await.is_empty());

    // Persian-digit insCode resolves directly (uncached first, then cached)
    let foolad = client
        .fetch_symbol_detail("۴۶۳۴۸۵۵۹۱۹۳۲۲۴۰۹۰")
        .await
        .unwrap();
    assert_eq!(foolad.ins_code.as_deref(), Some("46348559193224090"));
    assert_eq!(foolad.symbol, "فولاد");
    assert_eq!(foolad.last_price, 5990);
    assert_eq!(foolad.close_price, 5960);
    assert_eq!(foolad.min_allowed_price, 5650);
    assert_eq!(foolad.max_allowed_price, 5990);
    assert_eq!(foolad.order_book.len(), 5);

    // Second call exercises the cached Persian-digit match path as well
    let foolad_cached = client
        .fetch_symbol_detail("۴۶۳۴۸۵۵۹۱۹۳۲۲۴۰۹۰")
        .await
        .unwrap();
    assert_eq!(foolad_cached.ins_code.as_deref(), Some("46348559193224090"));

    let reqs = recorded.lock().await;
    assert!(
        !reqs
            .iter()
            .any(|r| r.path_only.starts_with("/api/Instrument/GetInstrumentSearch")),
        "unexpected GetInstrumentSearch request recorded: {:?}",
        *reqs
    );
}
