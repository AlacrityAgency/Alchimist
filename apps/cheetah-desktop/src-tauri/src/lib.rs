use cheetah_brokers::{active_order_from_result, BrokerError, BrokerRegistry, SessionState};
use cheetah_core::{
    Account, ActiveOrder, ActiveOrderStatus, BrokerEndpointConfig, BrokerKind, BrokerMetadata,
    CommissionBreakdown, CommissionEngine, LatencyResult, MarketDataStatus, OrderRequest,
    OrderResult, OrderSide, ProfileConfig, ScheduleConfig, StaggerScope, SymbolInfo,
};
use cheetah_marketdata::TsetmcClient;
use cheetah_scheduler::{NtpClient, NtpSyncResult, ScheduleEvent, SchedulerEngine};
use cheetah_storage::Storage;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use tauri::{Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder};
use tokio::sync::{mpsc, oneshot, watch, Mutex, Semaphore};
use tokio::task::JoinSet;

const DEFAULT_NTP_SERVER: &str = "pool.ntp.org";

pub struct AppState {
    pub storage: Storage,
    pub registry: BrokerRegistry,
    pub commissions: CommissionEngine,
    pub marketdata: TsetmcClient,
    pub scheduler: SchedulerEngine,
    pub sessions: Arc<Mutex<HashMap<String, SessionState>>>,
    pub ntp_offset_ms: Arc<AtomicI64>,
    pub cancel_tx: Arc<Mutex<Option<watch::Sender<bool>>>>,
}

#[derive(Debug, Serialize)]
pub struct LoginAttemptResult {
    pub account_id: String,
    pub account_title: String,
    pub success: bool,
    pub requires_captcha: bool,
    pub captcha_image_base64: Option<String>,
    pub buying_power: i64,
    pub message: String,
}

#[derive(Debug, Deserialize)]
pub struct UpsertAccountInput {
    pub id: Option<String>,
    pub title: String,
    pub category: String,
    pub broker: BrokerKind,
    pub username: String,
    pub password: String,
    pub bourse_code: Option<String>,
    pub buying_power: Option<i64>,
    pub enabled: Option<bool>,
}

#[tauri::command]
fn list_brokers() -> Vec<BrokerMetadata> {
    BrokerKind::ALL.iter().map(|k| k.metadata()).collect()
}

#[tauri::command]
fn list_accounts(state: State<'_, AppState>) -> Result<Vec<Account>, String> {
    state.storage.list_accounts().map_err(|e| e.to_string())
}

#[tauri::command]
fn upsert_account(state: State<'_, AppState>, input: UpsertAccountInput) -> Result<Account, String> {
    let mut acc = Account::new(
        input.title,
        if input.category.trim().is_empty() {
            "پیش‌فرض".into()
        } else {
            input.category
        },
        input.broker,
        input.username,
        input.password,
    );
    if let Some(id) = input.id {
        if !id.trim().is_empty() {
            acc.id = id;
        }
    }
    acc.bourse_code = input.bourse_code;
    acc.buying_power = input.buying_power.unwrap_or(0);
    acc.enabled = input.enabled.unwrap_or(true);
    state.storage.upsert_account(&acc).map_err(|e| e.to_string())?;
    Ok(acc)
}

#[tauri::command]
fn delete_account(state: State<'_, AppState>, account_id: String) -> Result<(), String> {
    state
        .storage
        .delete_account(&account_id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn logout_account(state: State<'_, AppState>, account_id: String) -> Result<(), String> {
    state.sessions.lock().await.remove(&account_id);
    if let Ok(all) = state.storage.list_accounts() {
        if let Some(mut acc) = all.into_iter().find(|a| a.id == account_id) {
            acc.is_logged_in = false;
            let _ = state.storage.upsert_account(&acc);
        }
    }
    Ok(())
}

#[tauri::command]
async fn batch_login(
    state: State<'_, AppState>,
    account_ids: Vec<String>,
    manual_captchas: Option<HashMap<String, String>>,
) -> Result<Vec<LoginAttemptResult>, String> {
    let all = state.storage.list_accounts().map_err(|e| e.to_string())?;
    let captchas = Arc::new(manual_captchas.unwrap_or_default());
    let sem = Arc::new(Semaphore::new(16));
    let mut set = JoinSet::new();

    for mut acc in all {
        if !account_ids.is_empty() && !account_ids.contains(&acc.id) {
            continue;
        }
        let Some(adapter) = state.registry.as_trait(acc.broker) else {
            continue;
        };
        let sem_c = Arc::clone(&sem);
        let captchas_c = Arc::clone(&captchas);
        let storage = state.storage.clone();
        let sessions = Arc::clone(&state.sessions);

        set.spawn(async move {
            let _permit = sem_c.acquire().await;
            let captcha = captchas_c.get(&acc.id).map(|s| s.as_str());
            match adapter.login(&acc, captcha).await {
                Ok(session) => {
                    acc.is_logged_in = true;
                    acc.buying_power = session.buying_power;
                    acc.bourse_code = session.bourse_code.clone();
                    let acc_clone = acc.clone();
                    let _ = tokio::task::spawn_blocking(move || storage.upsert_account(&acc_clone))
                        .await;
                    sessions.lock().await.insert(acc.id.clone(), session.clone());
                    LoginAttemptResult {
                        account_id: acc.id,
                        account_title: acc.title,
                        success: true,
                        requires_captcha: false,
                        captcha_image_base64: None,
                        buying_power: session.buying_power,
                        message: if session.dry_run {
                            "ورود موفق (حالت شبیه‌ساز)".into()
                        } else {
                            "ورود موفق".into()
                        },
                    }
                }
                Err(BrokerError::CaptchaRequired {
                    captcha_image_base64,
                    detail,
                }) => LoginAttemptResult {
                    account_id: acc.id,
                    account_title: acc.title,
                    success: false,
                    requires_captcha: true,
                    captcha_image_base64,
                    buying_power: acc.buying_power,
                    message: detail,
                },
                Err(err) => LoginAttemptResult {
                    account_id: acc.id,
                    account_title: acc.title,
                    success: false,
                    requires_captcha: false,
                    captcha_image_base64: None,
                    buying_power: acc.buying_power,
                    message: err.to_string(),
                },
            }
        });
    }

    let mut results = Vec::new();
    while let Some(joined) = set.join_next().await {
        if let Ok(item) = joined {
            results.push(item);
        }
    }
    Ok(results)
}

#[tauri::command]
async fn measure_broker_latency(
    state: State<'_, AppState>,
    broker: BrokerKind,
) -> Result<LatencyResult, String> {
    let adapter = state
        .registry
        .as_trait(broker)
        .ok_or_else(|| "کارگزاری نامعتبر است".to_string())?;
    adapter.measure_latency().await.map_err(|e| e.to_string())
}

#[tauri::command]
fn calculate_commission(
    state: State<'_, AppState>,
    isin: String,
    side: OrderSide,
    price: i64,
    quantity: i64,
) -> CommissionBreakdown {
    state.commissions.calculate(&isin, side, price, quantity)
}

#[tauri::command]
fn max_affordable_quantity(
    state: State<'_, AppState>,
    isin: String,
    buying_power: i64,
    price: i64,
) -> i64 {
    state
        .commissions
        .max_affordable_quantity(&isin, buying_power, price)
}

#[tauri::command]
fn get_ntp_server(state: State<'_, AppState>) -> Result<String, String> {
    let saved = state
        .storage
        .get_setting("ntp_server")
        .map_err(|e| e.to_string())?;
    Ok(saved.unwrap_or_else(|| DEFAULT_NTP_SERVER.to_string()))
}

#[tauri::command]
async fn set_ntp_server(
    state: State<'_, AppState>,
    server: String,
) -> Result<NtpSyncResult, String> {
    let clean = server.trim().to_string();
    if clean.is_empty() {
        return Err("آدرس سرور NTP نمی‌تواند خالی باشد".into());
    }
    state
        .storage
        .set_setting("ntp_server", &clean)
        .map_err(|e| e.to_string())?;
    let res = NtpClient::sync(&clean).await;
    state
        .ntp_offset_ms
        .store(res.offset_ms, Ordering::Relaxed);
    Ok(res)
}

#[tauri::command]
async fn sync_ntp(state: State<'_, AppState>, server: Option<String>) -> Result<NtpSyncResult, String> {
    let srv = match server {
        Some(s) if !s.trim().is_empty() => s.trim().to_string(),
        _ => state
            .storage
            .get_setting("ntp_server")
            .ok()
            .flatten()
            .unwrap_or_else(|| DEFAULT_NTP_SERVER.to_string()),
    };
    let res = NtpClient::sync(&srv).await;
    state
        .ntp_offset_ms
        .store(res.offset_ms, Ordering::Relaxed);
    Ok(res)
}

#[tauri::command]
async fn search_symbols(
    state: State<'_, AppState>,
    query: String,
) -> Result<Vec<SymbolInfo>, String> {
    Ok(state.marketdata.search(&query).await)
}

#[tauri::command]
async fn get_market_status(state: State<'_, AppState>) -> Result<MarketDataStatus, String> {
    Ok(state.marketdata.status().await)
}

#[tauri::command]
async fn refresh_market_data(
    state: State<'_, AppState>,
) -> Result<(Vec<SymbolInfo>, MarketDataStatus), String> {
    let syms = state.marketdata.get_symbols(true).await;
    let status = state.marketdata.status().await;
    Ok((syms, status))
}

#[tauri::command]
fn set_global_dry_run(state: State<'_, AppState>, dry_run: bool) -> Result<(), String> {
    let mut configs = state
        .storage
        .get_broker_configs()
        .map_err(|e| e.to_string())?;
    for cfg in &mut configs {
        cfg.dry_run = dry_run;
        state
            .storage
            .save_broker_config(cfg)
            .map_err(|e| e.to_string())?;
        state.registry.update_config(cfg.clone());
    }
    Ok(())
}

#[tauri::command]
async fn fire_orders_once(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    account_ids: Vec<String>,
    order: OrderRequest,
    account_orders: Option<HashMap<String, OrderRequest>>,
    dry_run: bool,
    stagger_scope: Option<StaggerScope>,
    stagger_ms: Option<u64>,
) -> Result<Vec<OrderResult>, String> {
    let all = state.storage.list_accounts().map_err(|e| e.to_string())?;
    let selected: Vec<Account> = all
        .into_iter()
        .filter(|a| account_ids.contains(&a.id))
        .collect();
    if selected.is_empty() {
        return Err("هیچ حسابی تنظیم یا انتخاب نشده است".into());
    }
    let sessions = state.sessions.lock().await.clone();
    let per_account = account_orders.unwrap_or_default();
    let results = state
        .scheduler
        .fire_once(
            selected,
            sessions,
            order.clone(),
            per_account.clone(),
            dry_run,
            stagger_scope.unwrap_or_default(),
            stagger_ms.unwrap_or(0),
        )
        .await;

    let storage = state.storage.clone();
    let results_c = results.clone();
    let default_symbol = order.symbol_name.clone();
    let _ = tokio::task::spawn_blocking(move || {
        for r in &results_c {
            let _ = storage.append_order_log(r);
            if r.success {
                let sym_name = per_account
                    .get(&r.account_id)
                    .map(|o| o.symbol_name.as_str())
                    .unwrap_or(&default_symbol);
                let ao = active_order_from_result(r, sym_name);
                let _ = storage.upsert_active_order(&ao);
            }
        }
    })
    .await;

    for r in &results {
        let _ = app.emit(
            "schedule-event",
            &ScheduleEvent::OrderCompleted { result: r.clone() },
        );
    }
    Ok(results)
}

#[tauri::command]
async fn start_schedule(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    account_ids: Vec<String>,
    order: OrderRequest,
    account_orders: Option<HashMap<String, OrderRequest>>,
    config: ScheduleConfig,
) -> Result<(), String> {
    let all = state.storage.list_accounts().map_err(|e| e.to_string())?;
    let selected: Vec<Account> = if account_ids.is_empty() {
        all.into_iter().filter(|a| a.enabled).collect()
    } else {
        all.into_iter()
            .filter(|a| account_ids.contains(&a.id))
            .collect()
    };

    if selected.is_empty() {
        return Err("هیچ حسابی برای ارسال سفارش انتخاب نشده است".into());
    }

    let sessions = state.sessions.lock().await.clone();
    let (cancel_tx, cancel_rx) = watch::channel(false);
    *state.cancel_tx.lock().await = Some(cancel_tx);

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let scheduler = state.scheduler.clone();
    let storage = state.storage.clone();
    let offset = state.ntp_offset_ms.load(Ordering::Relaxed);
    let per_account = account_orders.unwrap_or_default();
    let per_account_ev = per_account.clone();
    let default_symbol = order.symbol_name.clone();

    tokio::spawn(async move {
        while let Some(ev) = ev_rx.recv().await {
            if let ScheduleEvent::OrderCompleted { ref result } = ev {
                let st = storage.clone();
                let res_c = result.clone();
                let sym_name = per_account_ev
                    .get(&result.account_id)
                    .map(|o| o.symbol_name.clone())
                    .unwrap_or_else(|| default_symbol.clone());
                tokio::task::spawn_blocking(move || {
                    let _ = st.append_order_log(&res_c);
                    if res_c.success {
                        let ao = active_order_from_result(&res_c, &sym_name);
                        let _ = st.upsert_active_order(&ao);
                    }
                });
            }
            let _ = app.emit("schedule-event", &ev);
        }
    });

    tokio::spawn(async move {
        scheduler
            .run_schedule(
                selected,
                sessions,
                order,
                per_account,
                config,
                offset,
                cancel_rx,
                ev_tx,
            )
            .await;
    });

    Ok(())
}

#[tauri::command]
async fn stop_schedule(state: State<'_, AppState>) -> Result<(), String> {
    if let Some(tx) = state.cancel_tx.lock().await.as_ref() {
        let _ = tx.send(true);
    }
    Ok(())
}

#[tauri::command]
fn list_active_orders(
    state: State<'_, AppState>,
    account_id: Option<String>,
) -> Result<Vec<ActiveOrder>, String> {
    state
        .storage
        .list_active_orders(account_id.as_deref())
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn open_broker_login_window(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    broker: BrokerKind,
    account_id: Option<String>,
) -> Result<(), String> {
    let mut target_broker = broker;
    if let Some(ref aid) = account_id {
        if let Ok(all) = state.storage.list_accounts() {
            if let Some(acc) = all.into_iter().find(|a| &a.id == aid) {
                target_broker = acc.broker;
            }
        }
    }
    let base_url = state
        .registry
        .get(target_broker)
        .map(|a| a.config().base_url)
        .unwrap_or_else(|| target_broker.default_base_url().to_string());
    let parsed_url: tauri::Url = base_url
        .parse()
        .map_err(|e| format!("آدرس کارگزاری نامعتبر است: {e}"))?;
    let label = format!("broker_login_{}", target_broker.id());
    if let Some(existing) = app.get_webview_window(&label) {
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(());
    }
    let title = format!("ورود به کارگزاری — {}", target_broker.display_name_fa());
    WebviewWindowBuilder::new(&app, &label, WebviewUrl::External(parsed_url))
        .title(title)
        .inner_size(1080.0, 740.0)
        .center()
        .build()
        .map_err(|e| format!("خطا در باز کردن مرورگر داخلی: {e}"))?;
    Ok(())
}

#[tauri::command]
async fn capture_broker_session(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    broker: BrokerKind,
    account_id: Option<String>,
    username: Option<String>,
) -> Result<LoginAttemptResult, String> {
    let all = state.storage.list_accounts().map_err(|e| e.to_string())?;
    let mut acc = if let Some(ref aid) = account_id {
        all.into_iter().find(|a| &a.id == aid)
    } else {
        all.into_iter().find(|a| a.broker == broker)
    }
    .unwrap_or_else(|| {
        let uname = username
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "کاربر مرورگر".into());
        Account::new(
            format!("{} - {}", broker.platform_group(), uname),
            "پیش‌فرض".into(),
            broker,
            uname,
            String::new(),
        )
    });

    let label = format!("broker_login_{}", acc.broker.id());
    let win = app
        .get_webview_window(&label)
        .ok_or_else(|| "پنجره ورود کارگزاری باز نیست؛ ابتدا روی «ورود واقعی (مرورگر)» کلیک کنید".to_string())?;

    let current_url = win.url().map_err(|e| e.to_string())?;
    let host_filter = current_url.host_str().unwrap_or("").to_string();

    // Read cookies on a blocking thread to avoid WebView2 sync deadlock on Windows
    let win_for_cookies = win.clone();
    let url_for_cookies = current_url.clone();
    let cookie_header = tokio::task::spawn_blocking(move || {
        let list = win_for_cookies
            .cookies_for_url(url_for_cookies)
            .or_else(|_| win_for_cookies.cookies())
            .unwrap_or_default();
        list.into_iter()
            .filter(|c| host_filter.is_empty() || c.domain().map(|d| host_filter.contains(d.trim_start_matches('.'))).unwrap_or(true))
            .map(|c| format!("{}={}", c.name(), c.value()))
            .collect::<Vec<_>>()
            .join("; ")
    })
    .await
    .unwrap_or_default();

    // Extract JWT / Bearer token from localStorage or sessionStorage if available
    let (tok_tx, tok_rx) = oneshot::channel::<String>();
    let tok_tx_arc = Arc::new(std::sync::Mutex::new(Some(tok_tx)));
    let js = r#"
        (function() {
            try {
                const keys = ['token','access_token','jwt','auth_token','id_token','Authorization'];
                for (const store of [window.localStorage, window.sessionStorage]) {
                    if (!store) continue;
                    for (const k of keys) {
                        const v = store.getItem(k);
                        if (v && v.length > 10) return v.replace(/^Bearer\s+/i, '');
                    }
                    for (let i = 0; i < store.length; i++) {
                        const key = store.key(i) || '';
                        if (key.includes('oidc.user') || key.toLowerCase().includes('token')) {
                            const raw = store.getItem(key) || '';
                            try {
                                const obj = JSON.parse(raw);
                                if (obj && obj.access_token) return obj.access_token;
                            } catch (_) {
                                if (raw.startsWith('eyJ')) return raw;
                            }
                        }
                    }
                }
            } catch (_) {}
            return '';
        })();
    "#;
    let _ = win.eval_with_callback(js, move |res| {
        if let Ok(mut guard) = tok_tx_arc.lock() {
            if let Some(tx) = guard.take() {
                let cleaned = serde_json::from_str::<String>(&res).unwrap_or(res);
                let _ = tx.send(cleaned);
            }
        }
    });

    let token = tokio::time::timeout(std::time::Duration::from_secs(2), tok_rx)
        .await
        .ok()
        .and_then(|r| r.ok())
        .unwrap_or_default();

    if cookie_header.trim().is_empty() && token.trim().is_empty() {
        return Err("هنوز کوکی یا توکنی ثبت نشده است؛ لطفاً ابتدا لاگین را در پنجره مرورگر کامل کنید".into());
    }

    let cookie_opt = if cookie_header.trim().is_empty() {
        None
    } else {
        Some(cookie_header.clone())
    };

    // Persist captured live auth onto the broker config and switch it to Live mode
    if let Some(adapter) = state.registry.get(acc.broker) {
        let mut cfg = adapter.config();
        if let Some(ref c) = cookie_opt {
            cfg.cookie_header = Some(c.clone());
        }
        if !token.trim().is_empty() {
            cfg.custom_auth_header = Some(format!("Bearer {}", token.trim()));
        }
        cfg.dry_run = false;
        let _ = state.storage.save_broker_config(&cfg);
        state.registry.update_config(cfg);
    }

    let mut session = SessionState {
        account_id: acc.id.clone(),
        broker: acc.broker,
        token: token.trim().to_string(),
        cookie_header: cookie_opt,
        buying_power: acc.buying_power,
        bourse_code: acc.bourse_code.clone(),
        logged_in_at: Utc::now(),
        dry_run: false,
    };

    if let Some(adapter) = state.registry.as_trait(acc.broker) {
        if let Ok(bp) = adapter.fetch_buying_power(&session).await {
            session.buying_power = bp;
        }
    }

    acc.is_logged_in = true;
    acc.buying_power = session.buying_power;
    let _ = state.storage.upsert_account(&acc);
    state
        .sessions
        .lock()
        .await
        .insert(acc.id.clone(), session.clone());

    let _ = win.close();

    Ok(LoginAttemptResult {
        account_id: acc.id,
        account_title: acc.title,
        success: true,
        requires_captcha: false,
        captcha_image_base64: None,
        buying_power: session.buying_power,
        message: "نشست واقعی از مرورگر کارگزاری دریافت شد".into(),
    })
}

#[tauri::command]
async fn refresh_order_queues(
    state: State<'_, AppState>,
    account_id: Option<String>,
) -> Result<Vec<ActiveOrder>, String> {
    // Also poll live active orders for any connected live sessions
    let sessions = state.sessions.lock().await.clone();
    if let Ok(all_accounts) = state.storage.list_accounts() {
        for acc in all_accounts {
            if let Some(ref filter_id) = account_id {
                if &acc.id != filter_id {
                    continue;
                }
            }
            if let Some(sess) = sessions.get(&acc.id) {
                if !sess.dry_run {
                    if let Some(adapter) = state.registry.as_trait(acc.broker) {
                        if let Ok(live_orders) = adapter.fetch_active_orders(sess, &acc).await {
                            for lo in live_orders {
                                let _ = state.storage.upsert_active_order(&lo);
                            }
                        }
                    }
                }
            }
        }
    }

    let mut orders = state
        .storage
        .list_active_orders(account_id.as_deref())
        .map_err(|e| e.to_string())?;
    for o in &mut orders {
        if o.status == ActiveOrderStatus::Open && o.dry_run {
            if let Some(pos) = o.queue_position {
                o.queue_position = Some(pos.saturating_sub(1).max(1));
            }
            o.updated_at = Utc::now();
            let _ = state.storage.upsert_active_order(o);
        }
    }
    Ok(orders)
}

#[tauri::command]
async fn edit_active_order(
    state: State<'_, AppState>,
    order_id: String,
    new_price: i64,
    new_quantity: i64,
) -> Result<ActiveOrder, String> {
    let all = state
        .storage
        .list_active_orders(None)
        .map_err(|e| e.to_string())?;
    let mut target = all
        .into_iter()
        .find(|o| o.order_id == order_id)
        .ok_or_else(|| "سفارش مورد نظر یافت نشد".to_string())?;

    let sessions = state.sessions.lock().await.clone();
    let session = sessions.get(&target.account_id).cloned().unwrap_or(SessionState {
        account_id: target.account_id.clone(),
        broker: target.broker,
        token: String::new(),
        cookie_header: None,
        buying_power: 0,
        bourse_code: None,
        logged_in_at: Utc::now(),
        dry_run: target.dry_run,
    });

    if let Some(adapter) = state.registry.as_trait(target.broker) {
        adapter
            .edit_order(&session, &order_id, new_price, new_quantity)
            .await
            .map_err(|e| e.to_string())?;
    }

    target.price = new_price;
    target.quantity = new_quantity;
    target.updated_at = Utc::now();
    let (row, pos, total) = cheetah_brokers::compute_simulated_queue(&target.order_id, new_price);
    if target.dry_run {
        target.order_book_row = Some(row);
        target.queue_position = Some(pos);
        target.queue_total = Some(total);
    }
    state
        .storage
        .upsert_active_order(&target)
        .map_err(|e| e.to_string())?;
    Ok(target)
}

#[tauri::command]
async fn cancel_active_order(
    state: State<'_, AppState>,
    order_id: String,
) -> Result<ActiveOrder, String> {
    let all = state
        .storage
        .list_active_orders(None)
        .map_err(|e| e.to_string())?;
    let mut target = all
        .into_iter()
        .find(|o| o.order_id == order_id)
        .ok_or_else(|| "سفارش مورد نظر یافت نشد".to_string())?;

    let sessions = state.sessions.lock().await.clone();
    let session = sessions.get(&target.account_id).cloned().unwrap_or(SessionState {
        account_id: target.account_id.clone(),
        broker: target.broker,
        token: String::new(),
        cookie_header: None,
        buying_power: 0,
        bourse_code: None,
        logged_in_at: Utc::now(),
        dry_run: target.dry_run,
    });

    if let Some(adapter) = state.registry.as_trait(target.broker) {
        adapter
            .cancel_order(&session, &order_id)
            .await
            .map_err(|e| e.to_string())?;
    }

    target.status = ActiveOrderStatus::Cancelled;
    target.queue_position = None;
    target.updated_at = Utc::now();
    state
        .storage
        .upsert_active_order(&target)
        .map_err(|e| e.to_string())?;
    Ok(target)
}

#[tauri::command]
fn list_order_logs(state: State<'_, AppState>, limit: Option<usize>) -> Result<Vec<OrderResult>, String> {
    state
        .storage
        .list_order_logs(limit.unwrap_or(150))
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn clear_order_logs(state: State<'_, AppState>) -> Result<(), String> {
    state.storage.clear_order_logs().map_err(|e| e.to_string())
}

#[tauri::command]
fn list_profiles(state: State<'_, AppState>) -> Result<Vec<ProfileConfig>, String> {
    state.storage.list_profiles().map_err(|e| e.to_string())
}

#[tauri::command]
fn upsert_profile(state: State<'_, AppState>, profile: ProfileConfig) -> Result<(), String> {
    state
        .storage
        .upsert_profile(&profile)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn delete_profile(state: State<'_, AppState>, profile_id: String) -> Result<(), String> {
    state
        .storage
        .delete_profile(&profile_id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn export_backup(state: State<'_, AppState>) -> Result<String, String> {
    state
        .storage
        .export_backup_json()
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn import_backup(state: State<'_, AppState>, json: String) -> Result<usize, String> {
    let count = state
        .storage
        .import_backup_json(&json)
        .map_err(|e| e.to_string())?;
    if let Ok(cfgs) = state.storage.get_broker_configs() {
        for c in cfgs {
            state.registry.update_config(c);
        }
    }
    Ok(count)
}

#[tauri::command]
fn get_broker_configs(state: State<'_, AppState>) -> Result<Vec<BrokerEndpointConfig>, String> {
    state
        .storage
        .get_broker_configs()
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn save_broker_config(
    state: State<'_, AppState>,
    config: BrokerEndpointConfig,
) -> Result<(), String> {
    state
        .storage
        .save_broker_config(&config)
        .map_err(|e| e.to_string())?;
    state.registry.update_config(config);
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let storage = Storage::open_default().expect("failed to open local storage");
    let broker_configs = storage.get_broker_configs().unwrap_or_default();
    let registry = BrokerRegistry::new(broker_configs);
    let commissions = CommissionEngine::default_iranian_market();
    let marketdata = TsetmcClient::new();
    let scheduler = SchedulerEngine::new(registry.clone(), commissions.clone());

    let app_state = AppState {
        storage,
        registry,
        commissions,
        marketdata,
        scheduler,
        sessions: Arc::new(Mutex::new(HashMap::new())),
        ntp_offset_ms: Arc::new(AtomicI64::new(0)),
        cancel_tx: Arc::new(Mutex::new(None)),
    };

    tauri::Builder::default()
        .manage(app_state)
        .invoke_handler(tauri::generate_handler![
            list_brokers,
            list_accounts,
            upsert_account,
            delete_account,
            logout_account,
            batch_login,
            open_broker_login_window,
            capture_broker_session,
            measure_broker_latency,
            calculate_commission,
            max_affordable_quantity,
            get_ntp_server,
            set_ntp_server,
            sync_ntp,
            search_symbols,
            get_market_status,
            refresh_market_data,
            set_global_dry_run,
            fire_orders_once,
            start_schedule,
            stop_schedule,
            list_active_orders,
            refresh_order_queues,
            edit_active_order,
            cancel_active_order,
            list_order_logs,
            clear_order_logs,
            list_profiles,
            upsert_profile,
            delete_profile,
            export_backup,
            import_backup,
            get_broker_configs,
            save_broker_config,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Alchimist application");
}
