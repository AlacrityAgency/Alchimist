use cheetah_brokers::{
    active_order_from_result, BrokerAdapter, BrokerError, BrokerRegistry, HttpBrokerAdapter,
    SessionState,
};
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
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use tauri::webview::{NewWindowResponse, PageLoadEvent};
use tauri::{Emitter, Manager, State, Url, WebviewUrl, WebviewWindowBuilder, WindowEvent};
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
    pub broker: BrokerKind,
    pub success: bool,
    pub requires_captcha: bool,
    pub captcha_image_base64: Option<String>,
    pub requires_otp: bool,
    pub otp_destination: Option<String>,
    pub otp_contact_point: Option<String>,
    pub buying_power: i64,
    pub message: String,
}

#[derive(Debug, Serialize)]
pub struct CaptchaChallengePayload {
    pub account_id: Option<String>,
    pub broker: BrokerKind,
    pub captcha_image_base64: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AccountSessionStatus {
    pub account_id: String,
    pub has_session: bool,
    pub is_live: bool,
    pub session_url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BrokerWebviewEvent {
    pub account_id: Option<String>,
    pub broker: BrokerKind,
    pub event: String,
    pub url: String,
    pub loading: bool,
    pub on_target_domain: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedCookie {
    pub name: String,
    pub value: String,
    pub domain: Option<String>,
    pub http_only: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StorageEntry {
    pub store: String,
    pub key: String,
    pub value: String,
}

#[derive(Debug, Deserialize)]
struct StorageEvalPayload {
    #[serde(default)]
    entries: Vec<StorageEntry>,
    #[serde(default)]
    error: Option<String>,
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

fn parse_broker_kind(raw: &str) -> Result<BrokerKind, String> {
    let trimmed = raw.trim();
    if let Ok(kind) = serde_json::from_value::<BrokerKind>(Value::String(trimmed.to_string())) {
        return Ok(kind);
    }
    BrokerKind::ALL
        .iter()
        .copied()
        .find(|k| k.id().eq_ignore_ascii_case(trimmed))
        .ok_or_else(|| format!("کارگزاری نامعتبر است: {trimmed}"))
}

pub fn resolve_effective_web_login_url(cfg: &BrokerEndpointConfig) -> Result<String, String> {
    let base_trimmed = cfg.base_url.trim().trim_end_matches('/');
    let default_base = cfg.broker.default_base_url().trim_end_matches('/');
    let default_web = cfg.broker.default_web_login_url().trim_end_matches('/');
    let cfg_web = cfg
        .web_login_url
        .as_deref()
        .map(|s| s.trim().trim_end_matches('/'))
        .filter(|s| !s.is_empty());

    let chosen = if let Some(web) = cfg_web {
        if web != default_web {
            web
        } else if !base_trimmed.is_empty() && base_trimmed != default_base {
            base_trimmed
        } else {
            web
        }
    } else if !base_trimmed.is_empty() && base_trimmed != default_base {
        base_trimmed
    } else if !default_web.is_empty() {
        default_web
    } else {
        base_trimmed
    };

    if chosen.is_empty() {
        return Err(format!(
            "آدرس ورود تحت وب کارگزاری {} تنظیم نشده است. {}",
            cfg.broker.display_name_fa(),
            cfg.broker.auth_notes_fa()
        ));
    }
    Ok(chosen.to_string())
}

pub fn sanitize_webview_profile_key(account_id: Option<&str>, broker: BrokerKind) -> String {
    if let Some(raw) = account_id.map(str::trim).filter(|s| !s.is_empty()) {
        let cleaned: String = raw
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .take(48)
            .collect();
        if !cleaned.is_empty() {
            return cleaned;
        }
    }
    format!("broker_{}", broker.id())
}

fn normalize_host(raw: &str) -> String {
    cheetah_core::normalize_dns_domain(raw).unwrap_or_default()
}

fn extract_host_from_url(raw: &str) -> Option<String> {
    Url::parse(raw.trim())
        .ok()
        .and_then(|u| u.host_str().and_then(cheetah_core::normalize_dns_domain))
}

fn collect_extra_cookie_hosts(cfg: &BrokerEndpointConfig, current_url: &str) -> Vec<String> {
    let mut hosts = Vec::new();
    let mut push_url = |u: &str| {
        if let Some(h) = extract_host_from_url(u) {
            if !hosts.contains(&h) {
                hosts.push(h);
            }
        }
    };
    if let Some(w) = cfg.web_login_url.as_deref() {
        push_url(w);
    }
    if let Some(a) = cfg.api_base_url.as_deref() {
        push_url(a);
    }
    push_url(&cfg.base_url);
    push_url(current_url);
    hosts
}

fn host_matches_allowed(domain: &str, allowed_host: &str) -> bool {
    let Some(d) = cheetah_core::normalize_dns_domain(domain) else {
        return false;
    };
    let Some(h) = cheetah_core::normalize_dns_domain(allowed_host) else {
        return false;
    };
    d == h || d.ends_with(&format!(".{h}"))
}

fn is_valid_cookie_name(raw_name: &str) -> bool {
    let name = raw_name.trim();
    !raw_name.bytes().any(|b| b.is_ascii_control())
        && !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_graphic() && b != b';' && b != b'=')
}

fn is_valid_cookie_value(raw_value: &str) -> bool {
    raw_value
        .bytes()
        .all(|b| b == b'\t' || (0x20..=0x7E).contains(&b))
}

pub fn filter_cookies_for_broker(
    cookies: &[CapturedCookie],
    broker: BrokerKind,
    extra_hosts: &[String],
) -> (Option<String>, Vec<String>, usize) {
    let mut deduped: Vec<(String, String)> = Vec::new();
    let mut matched_domains: Vec<String> = Vec::new();
    let mut http_only_count = 0usize;

    for cookie in cookies {
        if !is_valid_cookie_name(&cookie.name) || !is_valid_cookie_value(&cookie.value) {
            continue;
        }
        let name = cookie.name.trim();

        let (allowed, matched_domain) = match cookie.domain.as_deref() {
            Some(raw_domain) if !raw_domain.is_empty() => {
                if let Some(d) = cheetah_core::normalize_dns_domain(raw_domain) {
                    let ok = broker.matches_cookie_domain(&d)
                        || extra_hosts.iter().any(|h| host_matches_allowed(&d, h));
                    (ok, ok.then_some(d))
                } else {
                    (false, None)
                }
            }
            _ => (true, None),
        };
        if !allowed {
            continue;
        }

        if cookie.http_only {
            http_only_count += 1;
        }
        if let Some(d) = matched_domain {
            if !matched_domains.contains(&d) {
                matched_domains.push(d);
            }
        }
        if let Some(existing) = deduped.iter_mut().find(|(k, _)| k == name) {
            existing.1 = cookie.value.clone();
        } else {
            deduped.push((name.to_string(), cookie.value.clone()));
        }
    }

    let header = if deduped.is_empty() {
        None
    } else {
        Some(
            deduped
                .into_iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("; "),
        )
    };
    (header, matched_domains, http_only_count)
}

fn clean_token_candidate(raw: &str) -> Option<String> {
    let mut s = raw.trim();
    loop {
        let lower = s.to_ascii_lowercase();
        if lower.starts_with("bearer ") {
            s = s[7..].trim();
        } else if lower.starts_with("basicauthentication ") {
            s = s[20..].trim();
        } else {
            break;
        }
    }
    let s = s.trim_matches('"').trim();
    if s.len() < 12 || s.chars().any(char::is_whitespace) {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    if matches!(lower.as_str(), "null" | "undefined" | "true" | "false" | "{}" | "[]") {
        return None;
    }
    Some(s.to_string())
}

fn score_key_priority(key: &str, is_jwt: bool, base_boost: u8) -> u8 {
    let k = key.trim().to_ascii_lowercase();
    let score: u8 = if k == "access_token" || k == "accesstoken" {
        100
    } else if k == "token" || k == "jwt" {
        80
    } else if k == "auth_token" || k == "authtoken" || k == "authorization" {
        70
    } else if k == "id_token" || k == "idtoken" {
        50
    } else if k.starts_with("oidc.user") {
        if is_jwt { 90 } else { 40 }
    } else if k.contains("token") || k.contains("jwt") || k.contains("auth") {
        if is_jwt { 65 } else { 35 }
    } else if is_jwt {
        45
    } else {
        0
    };
    if score == 0 {
        0
    } else {
        score.saturating_add(base_boost)
    }
}

fn walk_json_for_tokens(
    val: &Value,
    key_hint: &str,
    base_boost: u8,
    depth: u8,
    best: &mut Option<(u8, String)>,
) {
    if depth > 6 {
        return;
    }
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                walk_json_for_tokens(v, k, base_boost, depth + 1, best);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                walk_json_for_tokens(item, key_hint, base_boost, depth + 1, best);
            }
        }
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.starts_with('{') || trimmed.starts_with('[') || trimmed.starts_with('"') {
                if let Ok(nested) = serde_json::from_str::<Value>(trimmed) {
                    walk_json_for_tokens(&nested, key_hint, base_boost, depth + 1, best);
                    return;
                }
            }
            if let Some(tok) = clean_token_candidate(trimmed) {
                let is_jwt = tok.starts_with("eyJ") && tok.contains('.');
                let score = score_key_priority(key_hint, is_jwt, base_boost);
                if score > 0 {
                    let replace = best.as_ref().is_none_or(|(b, _)| score > *b);
                    if replace {
                        *best = Some((score, tok));
                    }
                }
            }
        }
        _ => {}
    }
}

pub fn extract_token_from_storage_entries(entries: &[StorageEntry]) -> Option<String> {
    let mut best: Option<(u8, String)> = None;
    for entry in entries {
        let key_lower = entry.key.trim().to_ascii_lowercase();
        let boost = if key_lower.starts_with("oidc.user") {
            15
        } else if entry.store == "sessionStorage" {
            2
        } else {
            0
        };
        let raw = entry.value.trim();
        if raw.is_empty() {
            continue;
        }
        if raw.starts_with('{') || raw.starts_with('[') || raw.starts_with('"') {
            if let Ok(parsed) = serde_json::from_str::<Value>(raw) {
                walk_json_for_tokens(&parsed, &entry.key, boost, 0, &mut best);
                continue;
            }
        }
        if let Some(tok) = clean_token_candidate(raw) {
            let is_jwt = tok.starts_with("eyJ") && tok.contains('.');
            let score = score_key_priority(&entry.key, is_jwt, boost);
            if score > 0 {
                let replace = best.as_ref().is_none_or(|(b, _)| score > *b);
                if replace {
                    best = Some((score, tok));
                }
            }
        }
    }
    best.map(|(_, tok)| tok)
}

fn is_sso_only_host(host: &str) -> bool {
    let h = normalize_host(host);
    matches!(
        h.as_str(),
        "account.emofid.com"
            | "login.emofid.com"
            | "auth.agah.com"
            | "my.agah.com"
            | "sso.agah.com"
    )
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
    let existing = input.id.as_deref().and_then(|id| {
        let clean = id.trim();
        if clean.is_empty() {
            None
        } else {
            state
                .storage
                .list_accounts()
                .ok()
                .and_then(|all| all.into_iter().find(|a| a.id == clean))
        }
    });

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
    if let Some(prev) = existing {
        acc.created_at = prev.created_at;
        if prev.broker == acc.broker && prev.username == acc.username {
            acc.is_logged_in = prev.is_logged_in;
        }
    }
    acc.bourse_code = input.bourse_code;
    acc.buying_power = input.buying_power.unwrap_or(0);
    acc.enabled = input.enabled.unwrap_or(true);
    state.storage.upsert_account(&acc).map_err(|e| e.to_string())?;
    Ok(acc)
}

#[tauri::command]
async fn delete_account(state: State<'_, AppState>, account_id: String) -> Result<(), String> {
    state.sessions.lock().await.remove(&account_id);
    state
        .storage
        .delete_account(&account_id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn logout_account(state: State<'_, AppState>, account_id: String) -> Result<(), String> {
    state.sessions.lock().await.remove(&account_id);
    let _ = state.storage.clear_account_session(&account_id);
    if let Ok(all) = state.storage.list_accounts() {
        if let Some(mut acc) = all.into_iter().find(|a| a.id == account_id) {
            acc.is_logged_in = false;
            let _ = state.storage.upsert_account(&acc);
        }
    }
    Ok(())
}

#[tauri::command]
async fn get_session_statuses(
    state: State<'_, AppState>,
) -> Result<HashMap<String, AccountSessionStatus>, String> {
    let all = state.storage.list_accounts().map_err(|e| e.to_string())?;
    let sessions = state.sessions.lock().await.clone();
    let mut map = HashMap::with_capacity(all.len());
    for acc in all {
        let mem = sessions.get(&acc.id);
        let persisted = state
            .storage
            .load_account_session(&acc.id)
            .ok()
            .flatten()
            .filter(|(tok, cookie, _)| {
                !tok.trim().is_empty()
                    || cookie.as_deref().is_some_and(|c| !c.trim().is_empty())
            });
        let has_session = mem.is_some() || persisted.is_some();
        let is_live = mem.is_some_and(|s| !s.dry_run) || persisted.is_some();
        let session_url = persisted.and_then(|(_, _, url)| url);
        map.insert(
            acc.id.clone(),
            AccountSessionStatus {
                account_id: acc.id,
                has_session,
                is_live,
                session_url,
            },
        );
    }
    Ok(map)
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
        let cfg = state
            .registry
            .get(acc.broker)
            .map(|a| a.config())
            .unwrap_or_else(|| BrokerEndpointConfig::default_for(acc.broker));
        let sem_c = Arc::clone(&sem);
        let captchas_c = Arc::clone(&captchas);
        let storage = state.storage.clone();
        let sessions = Arc::clone(&state.sessions);

        set.spawn(async move {
            let _permit = sem_c.acquire().await;
            let captcha = captchas_c.get(&acc.id).map(|s| s.as_str());

            // Try persisted live browser/API session first when reconnecting without password
            if !cfg.dry_run && captcha.is_none() && acc.password.trim().is_empty() {
                if let Ok(Some((tok, cookie_opt, _))) = storage.load_account_session(&acc.id) {
                    if !tok.trim().is_empty()
                        || cookie_opt.as_deref().is_some_and(|c| !c.trim().is_empty())
                    {
                        let mut saved_sess = SessionState {
                            account_id: acc.id.clone(),
                            broker: acc.broker,
                            token: tok,
                            cookie_header: cookie_opt,
                            buying_power: acc.buying_power,
                            bourse_code: acc.bourse_code.clone(),
                            logged_in_at: Utc::now(),
                            dry_run: false,
                        };
                        if let Ok(bp) = adapter.fetch_buying_power(&saved_sess).await {
                            saved_sess.buying_power = bp;
                            acc.is_logged_in = true;
                            acc.buying_power = bp;
                            let acc_clone = acc.clone();
                            let st_c = storage.clone();
                            let _ = tokio::task::spawn_blocking(move || {
                                st_c.upsert_account(&acc_clone)
                            })
                            .await;
                            sessions.lock().await.insert(acc.id.clone(), saved_sess);
                            return LoginAttemptResult {
                                account_id: acc.id,
                                account_title: acc.title,
                                broker: acc.broker,
                                success: true,
                                requires_captcha: false,
                                captcha_image_base64: None,
                                requires_otp: false,
                                otp_destination: None,
                                otp_contact_point: None,
                                buying_power: bp,
                                message: "نشست ذخیره‌شده با موفقیت بازیابی و تایید شد".into(),
                            };
                        } else {
                            let _ = storage.clear_account_session(&acc.id);
                        }
                    }
                }
            }

            match adapter.login(&acc, captcha).await {
                Ok(mut session) => {
                    if !session.dry_run {
                        match adapter.fetch_buying_power(&session).await {
                            Ok(bp) => session.buying_power = bp,
                            Err(err) => eprintln!(
                                "WARN buying_power non-fatal for {}: {err}",
                                acc.id
                            ),
                        }
                    }
                    acc.is_logged_in = true;
                    acc.buying_power = session.buying_power;
                    acc.bourse_code = session.bourse_code.clone();
                    let acc_clone = acc.clone();
                    let sess_clone = session.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        if !sess_clone.dry_run {
                            let _ = storage.save_account_session(
                                &acc_clone.id,
                                &sess_clone.token,
                                sess_clone.cookie_header.as_deref(),
                                None,
                            );
                        }
                        let _ = storage.upsert_account(&acc_clone);
                    })
                    .await;
                    sessions.lock().await.insert(acc.id.clone(), session.clone());
                    LoginAttemptResult {
                        account_id: acc.id,
                        account_title: acc.title,
                        broker: acc.broker,
                        success: true,
                        requires_captcha: false,
                        captcha_image_base64: None,
                        requires_otp: false,
                        otp_destination: None,
                        otp_contact_point: None,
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
                    broker: acc.broker,
                    success: false,
                    requires_captcha: true,
                    captcha_image_base64,
                    requires_otp: false,
                    otp_destination: None,
                    otp_contact_point: None,
                    buying_power: acc.buying_power,
                    message: detail,
                },
                Err(BrokerError::OtpRequired {
                    contact_point,
                    destination,
                    detail,
                }) => LoginAttemptResult {
                    account_id: acc.id,
                    account_title: acc.title,
                    broker: acc.broker,
                    success: false,
                    requires_captcha: false,
                    captcha_image_base64: None,
                    requires_otp: true,
                    otp_destination: destination,
                    otp_contact_point: Some(contact_point),
                    buying_power: acc.buying_power,
                    message: detail,
                },
                Err(err) => LoginAttemptResult {
                    account_id: acc.id,
                    account_title: acc.title,
                    broker: acc.broker,
                    success: false,
                    requires_captcha: false,
                    captcha_image_base64: None,
                    requires_otp: false,
                    otp_destination: None,
                    otp_contact_point: None,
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
async fn fetch_broker_captcha(
    state: State<'_, AppState>,
    account_id: Option<String>,
    broker_id: String,
) -> Result<CaptchaChallengePayload, String> {
    let mut target_broker = parse_broker_kind(&broker_id)?;
    if let Some(ref aid) = account_id {
        if let Ok(all) = state.storage.list_accounts() {
            if let Some(acc) = all.into_iter().find(|a| &a.id == aid) {
                target_broker = acc.broker;
            }
        }
    }
    let adapter = state
        .registry
        .as_trait(target_broker)
        .ok_or_else(|| "کارگزاری نامعتبر است".to_string())?;
    let key = account_id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("preview_{}", target_broker.id()));
    let challenge = adapter.fetch_captcha(&key).await.map_err(|err| match err {
        BrokerError::UnsupportedBroker => format!(
            "کارگزاری {} از دریافت کپچای مستقیم API پشتیبانی نمی‌کند؛ در صورت نیاز از «ورود جایگزین (مرورگر)» در تنظیمات کارگزاری استفاده کنید.",
            target_broker.display_name_fa()
        ),
        other => other.to_string(),
    })?;
    Ok(CaptchaChallengePayload {
        account_id,
        broker: target_broker,
        captcha_image_base64: challenge.captcha_image_base64,
        detail: challenge.detail,
    })
}

#[tauri::command]
async fn submit_broker_otp(
    state: State<'_, AppState>,
    account_id: String,
    otp_code: String,
) -> Result<LoginAttemptResult, String> {
    let all = state.storage.list_accounts().map_err(|e| e.to_string())?;
    let mut acc = all
        .into_iter()
        .find(|a| a.id == account_id)
        .ok_or_else(|| "حساب مورد نظر یافت نشد".to_string())?;
    let adapter = state
        .registry
        .as_trait(acc.broker)
        .ok_or_else(|| "کارگزاری نامعتبر است".to_string())?;

    match adapter.submit_otp(&acc, &otp_code).await {
        Ok(mut session) => {
            if let Ok(bp) = adapter.fetch_buying_power(&session).await {
                session.buying_power = bp;
            }
            acc.is_logged_in = true;
            acc.buying_power = session.buying_power;
            acc.bourse_code = session.bourse_code.clone();

            if !session.dry_run {
                let _ = state.storage.save_account_session(
                    &acc.id,
                    &session.token,
                    session.cookie_header.as_deref(),
                    None,
                );
            }
            let _ = state.storage.upsert_account(&acc);
            state
                .sessions
                .lock()
                .await
                .insert(acc.id.clone(), session.clone());

            Ok(LoginAttemptResult {
                account_id: acc.id,
                account_title: acc.title,
                broker: acc.broker,
                success: true,
                requires_captcha: false,
                captcha_image_base64: None,
                requires_otp: false,
                otp_destination: None,
                otp_contact_point: None,
                buying_power: session.buying_power,
                message: "تایید کد دوعاملی و ورود با موفقیت انجام شد".into(),
            })
        }
        Err(BrokerError::CaptchaRequired {
            captcha_image_base64,
            detail,
        }) => Ok(LoginAttemptResult {
            account_id: acc.id,
            account_title: acc.title,
            broker: acc.broker,
            success: false,
            requires_captcha: true,
            captcha_image_base64,
            requires_otp: false,
            otp_destination: None,
            otp_contact_point: None,
            buying_power: acc.buying_power,
            message: detail,
        }),
        Err(BrokerError::OtpRequired {
            contact_point,
            destination,
            detail,
        }) => Ok(LoginAttemptResult {
            account_id: acc.id,
            account_title: acc.title,
            broker: acc.broker,
            success: false,
            requires_captcha: false,
            captcha_image_base64: None,
            requires_otp: true,
            otp_destination: destination,
            otp_contact_point: Some(contact_point),
            buying_power: acc.buying_power,
            message: detail,
        }),
        Err(err) => Err(err.to_string()),
    }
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
async fn get_symbol_quote(
    state: State<'_, AppState>,
    ins_code: Option<String>,
    isin: String,
) -> Result<SymbolInfo, String> {
    let ins_clean = ins_code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "0")
        .map(str::to_string);
    let isin_clean = isin.trim().to_string();

    let mut last_err: Option<String> = None;
    if let Some(ref code) = ins_clean {
        match state.marketdata.fetch_symbol_detail(code).await {
            Ok(sym) => return Ok(sym),
            Err(e) => last_err = Some(e),
        }
    }
    if !isin_clean.is_empty() && ins_clean.as_deref() != Some(isin_clean.as_str()) {
        match state.marketdata.fetch_symbol_detail(&isin_clean).await {
            Ok(sym) => return Ok(sym),
            Err(e) => last_err = Some(e),
        }
    }

    let cached = state.marketdata.get_symbols(false).await;
    if let Some(found) = cached.into_iter().find(|s| {
        (!isin_clean.is_empty() && s.isin.eq_ignore_ascii_case(&isin_clean))
            || (ins_clean.is_some() && s.ins_code == ins_clean)
    }) {
        return Ok(found);
    }

    Err(last_err.unwrap_or_else(|| "اطلاعات نماد مورد نظر یافت نشد".to_string()))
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

fn validate_order_request(order: &OrderRequest) -> Result<(), String> {
    if order.symbol_isin.trim().is_empty() {
        return Err("کد نماد (ISIN) نمی‌تواند خالی باشد".into());
    }
    if order.price <= 0 {
        return Err("قیمت سفارش باید بزرگتر از صفر باشد".into());
    }
    if order.quantity <= 0 {
        return Err("تعداد (حجم) سفارش باید بزرگتر از صفر باشد".into());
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
    validate_order_request(&order)?;
    let per_account = account_orders.unwrap_or_default();
    let all = state.storage.list_accounts().map_err(|e| e.to_string())?;
    let selected: Vec<Account> = all
        .into_iter()
        .filter(|a| account_ids.contains(&a.id))
        .collect();
    if selected.is_empty() {
        return Err("هیچ حسابی تنظیم یا انتخاب نشده است".into());
    }
    for acc in &selected {
        if let Some(override_ord) = per_account.get(&acc.id) {
            validate_order_request(override_ord)?;
        }
    }
    let sessions = state.sessions.lock().await.clone();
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
    validate_order_request(&order)?;
    let per_account = account_orders.unwrap_or_default();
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
    for acc in &selected {
        if let Some(override_ord) = per_account.get(&acc.id) {
            validate_order_request(override_ord)?;
        }
    }

    let sessions = state.sessions.lock().await.clone();
    let (cancel_tx, cancel_rx) = watch::channel(false);
    {
        let mut guard = state.cancel_tx.lock().await;
        if let Some(prev) = guard.take() {
            let _ = prev.send(true);
        }
        *guard = Some(cancel_tx);
    }

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let scheduler = state.scheduler.clone();
    let storage = state.storage.clone();
    let offset = state.ntp_offset_ms.load(Ordering::Relaxed);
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

fn is_url_on_target_domain(url: &Url, broker: BrokerKind, target_hosts: &[String]) -> bool {
    let Some(h) = url.host_str() else {
        return false;
    };
    broker.matches_cookie_domain(h) || target_hosts.iter().any(|th| host_matches_allowed(h, th))
}

fn emit_broker_webview_event(
    app: &tauri::AppHandle,
    account_id: Option<&str>,
    broker: BrokerKind,
    event: &str,
    url: &str,
    loading: bool,
    on_target_domain: bool,
) {
    let payload = BrokerWebviewEvent {
        account_id: account_id.map(str::to_string),
        broker,
        event: event.to_string(),
        url: url.to_string(),
        loading,
        on_target_domain,
    };
    let _ = app.emit_to("main", "broker-webview-event", payload);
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
    let cfg = state
        .registry
        .get(target_broker)
        .map(|a| a.config())
        .unwrap_or_else(|| BrokerEndpointConfig::default_for(target_broker));
    let login_url = resolve_effective_web_login_url(&cfg)?;
    let parsed_url: tauri::Url = login_url
        .parse()
        .map_err(|e| format!("آدرس ورود کارگزاری نامعتبر است: {e}"))?;

    let profile_key = sanitize_webview_profile_key(account_id.as_deref(), target_broker);
    let label = format!("broker_login_{profile_key}");
    if let Some(existing) = app.get_webview_window(&label) {
        let _ = existing.show();
        let _ = existing.set_focus();
        let cur = existing
            .url()
            .map(|u| u.to_string())
            .unwrap_or_else(|_| login_url.clone());
        emit_broker_webview_event(
            &app,
            account_id.as_deref(),
            target_broker,
            "focused",
            &cur,
            false,
            true,
        );
        return Ok(());
    }

    let base_local_dir = app
        .path()
        .local_data_dir()
        .ok()
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from))
        .unwrap_or_else(std::env::temp_dir);
    let profile_dir = base_local_dir
        .join("CheetahRust")
        .join("webview_profiles")
        .join(&profile_key);
    std::fs::create_dir_all(&profile_dir)
        .map_err(|e| format!("خطا در ایجاد پوشه پروفایل مرورگر: {e}"))?;

    let target_hosts = Arc::new(collect_extra_cookie_hosts(&cfg, &login_url));
    let app_nav = app.clone();
    let aid_nav = account_id.clone();
    let hosts_nav = Arc::clone(&target_hosts);

    let app_load = app.clone();
    let aid_load = account_id.clone();
    let hosts_load = Arc::clone(&target_hosts);

    let app_popup = app.clone();
    let aid_popup = account_id.clone();
    let hosts_popup = Arc::clone(&target_hosts);

    let title = format!("ورود به کارگزاری — {}", target_broker.display_name_fa());
    let win = WebviewWindowBuilder::new(&app, &label, WebviewUrl::External(parsed_url))
        .title(title)
        .inner_size(1080.0, 740.0)
        .center()
        .data_directory(profile_dir)
        .on_navigation(move |url| {
            let scheme = url.scheme().to_ascii_lowercase();
            let allowed = matches!(scheme.as_str(), "http" | "https" | "about" | "blob" | "data");
            if allowed {
                let on_target = is_url_on_target_domain(url, target_broker, &hosts_nav);
                emit_broker_webview_event(
                    &app_nav,
                    aid_nav.as_deref(),
                    target_broker,
                    "navigating",
                    url.as_str(),
                    true,
                    on_target,
                );
            }
            allowed
        })
        .on_page_load(move |_win, payload| {
            let url = payload.url();
            let on_target = is_url_on_target_domain(url, target_broker, &hosts_load);
            let (ev_name, loading) = match payload.event() {
                PageLoadEvent::Started => ("started", true),
                PageLoadEvent::Finished => ("finished", false),
            };
            emit_broker_webview_event(
                &app_load,
                aid_load.as_deref(),
                target_broker,
                ev_name,
                url.as_str(),
                loading,
                on_target,
            );
        })
        .on_new_window(move |url, _features| {
            let scheme = url.scheme().to_ascii_lowercase();
            if scheme == "http" || scheme == "https" {
                let on_target = is_url_on_target_domain(&url, target_broker, &hosts_popup);
                emit_broker_webview_event(
                    &app_popup,
                    aid_popup.as_deref(),
                    target_broker,
                    "popup",
                    url.as_str(),
                    true,
                    on_target,
                );
                NewWindowResponse::Allow
            } else {
                NewWindowResponse::Deny
            }
        })
        .build()
        .map_err(|e| format!("خطا در باز کردن مرورگر داخلی: {e}"))?;

    let app_close = app.clone();
    let aid_close = account_id.clone();
    win.on_window_event(move |event| {
        if matches!(event, WindowEvent::Destroyed) {
            emit_broker_webview_event(
                &app_close,
                aid_close.as_deref(),
                target_broker,
                "closed",
                "",
                false,
                false,
            );
        }
    });

    emit_broker_webview_event(
        &app,
        account_id.as_deref(),
        target_broker,
        "started",
        &login_url,
        true,
        true,
    );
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
    let uname_clean = username
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let existing_acc = if let Some(ref aid) = account_id {
        all.into_iter().find(|a| &a.id == aid)
    } else if let Some(ref uname) = uname_clean {
        all.into_iter()
            .find(|a| a.broker == broker && a.username == *uname)
    } else {
        all.into_iter().find(|a| a.broker == broker)
    };

    let mut acc = existing_acc.unwrap_or_else(|| {
        let uname = uname_clean
            .clone()
            .unwrap_or_else(|| "کاربر مرورگر".into());
        Account::new(
            format!("{} - {}", broker.platform_group(), uname),
            "پیش‌فرض".into(),
            broker,
            uname,
            String::new(),
        )
    });

    let primary_label = format!(
        "broker_login_{}",
        sanitize_webview_profile_key(account_id.as_deref(), acc.broker)
    );
    let account_label = format!(
        "broker_login_{}",
        sanitize_webview_profile_key(Some(&acc.id), acc.broker)
    );
    let fallback_label = format!("broker_login_broker_{}", acc.broker.id());
    let win = app
        .get_webview_window(&primary_label)
        .or_else(|| app.get_webview_window(&account_label))
        .or_else(|| app.get_webview_window(&fallback_label))
        .ok_or_else(|| {
            "پنجره ورود کارگزاری باز نیست؛ ابتدا روی «ورود واقعی (مرورگر)» کلیک کنید".to_string()
        })?;

    let current_url = win.url().map_err(|e| e.to_string())?;
    let cfg = state
        .registry
        .get(acc.broker)
        .map(|a| a.config())
        .unwrap_or_else(|| BrokerEndpointConfig::default_for(acc.broker));
    let extra_hosts = collect_extra_cookie_hosts(&cfg, current_url.as_str());

    // Read ALL profile cookies directly via win.cookies() on a blocking thread so cross-subdomain
    // SSO & API cookies (e.g. .emofid.com, auth.agah.com, api-mts.orbis.easytrader.ir) are captured.
    let win_for_cookies = win.clone();
    let target_broker = acc.broker;
    let hosts_clone = extra_hosts.clone();
    let (cookie_opt, matched_domains, _http_only_count) =
        tokio::task::spawn_blocking(move || {
            let raw_cookies = win_for_cookies.cookies().unwrap_or_default();
            let mapped: Vec<CapturedCookie> = raw_cookies
                .into_iter()
                .map(|c| CapturedCookie {
                    name: c.name().to_string(),
                    value: c.value().to_string(),
                    domain: c.domain().map(str::to_string),
                    http_only: c.http_only().unwrap_or(false),
                })
                .collect();
            filter_cookies_for_broker(&mapped, target_broker, &hosts_clone)
        })
        .await
        .map_err(|e| format!("خطا در خواندن کوکی‌های مرورگر: {e}"))?;

    // Collect localStorage + sessionStorage entries in JS and extract JWT/Bearer token in Rust
    let (eval_tx, eval_rx) = oneshot::channel::<Result<StorageEvalPayload, String>>();
    let eval_tx_arc = Arc::new(std::sync::Mutex::new(Some(eval_tx)));
    let js = r#"
        (function() {
            try {
                const entries = [];
                const collect = function(storeName, store) {
                    if (!store) return;
                    for (let i = 0; i < store.length; i++) {
                        const key = store.key(i);
                        if (key !== null && key !== undefined) {
                            const val = store.getItem(key);
                            if (val !== null && val !== undefined) {
                                entries.push({ store: storeName, key: String(key), value: String(val) });
                            }
                        }
                    }
                };
                collect('localStorage', window.localStorage);
                collect('sessionStorage', window.sessionStorage);
                return JSON.stringify({ entries: entries, error: null });
            } catch (err) {
                return JSON.stringify({ entries: [], error: String(err) });
            }
        })();
    "#;
    let eval_call_res = win.eval_with_callback(js, move |res| {
        if let Ok(mut guard) = eval_tx_arc.lock() {
            if let Some(tx) = guard.take() {
                let unwrapped = serde_json::from_str::<String>(&res).unwrap_or(res);
                let parsed = serde_json::from_str::<StorageEvalPayload>(&unwrapped).map_err(|e| {
                    format!("خطا در پردازش خروجی حافظه مرورگر: {e}")
                });
                let _ = tx.send(parsed);
            }
        }
    });

    let mut storage_eval_err: Option<String> = eval_call_res.err().map(|e| e.to_string());
    let mut token = String::new();
    if storage_eval_err.is_none() {
        match tokio::time::timeout(std::time::Duration::from_secs(3), eval_rx).await {
            Ok(Ok(Ok(payload))) => {
                if let Some(err) = payload.error {
                    storage_eval_err = Some(err);
                }
                if let Some(found) = extract_token_from_storage_entries(&payload.entries) {
                    token = found;
                }
            }
            Ok(Ok(Err(e))) => {
                storage_eval_err = Some(e);
            }
            Ok(Err(_)) => {
                storage_eval_err = Some("کانال دریافت توکن مرورگر بسته شد".into());
            }
            Err(_) => {
                storage_eval_err = Some("پاسخ اسکریپت مرورگر بیش از حد طول کشید".into());
            }
        }
    }

    if cookie_opt.is_none() && token.trim().is_empty() {
        let extra_err = storage_eval_err
            .map(|e| format!(" (جزئیات اسکن حافظه: {e})"))
            .unwrap_or_default();
        return Err(format!(
            "هنوز کوکی یا توکن معتبری برای {} ثبت نشده است؛ لطفا ورود را در پنجره مرورگر تا ورود به داشبورد کارگزاری کامل کنید.{extra_err}",
            acc.broker.display_name_fa()
        ));
    }

    let mut session = SessionState {
        account_id: acc.id.clone(),
        broker: acc.broker,
        token: token.trim().to_string(),
        cookie_header: cookie_opt.clone(),
        buying_power: acc.buying_power,
        bourse_code: acc.bourse_code.clone(),
        logged_in_at: Utc::now(),
        dry_run: false,
    };

    // Validate honestly against the broker endpoint with dry_run=false on a temporary adapter
    // so global dry_run never short-circuits validation and shared broker_configs stay untouched.
    let mut validation_cfg = cfg;
    validation_cfg.dry_run = false;
    let validation_adapter = HttpBrokerAdapter::new(validation_cfg);
    match validation_adapter.fetch_buying_power(&session).await {
        Ok(bp) => {
            session.buying_power = bp;
        }
        Err(err) => {
            let sso_only = session.token.is_empty()
                && !matched_domains.is_empty()
                && matched_domains.iter().all(|d| is_sso_only_host(d));
            if sso_only {
                return Err(format!(
                    "فقط کوکی صفحه ورود SSO ({}) دریافت شد و نشست معاملاتی/توکن OMS هنوز صادر نشده است. لطفا تا ریدایرکت کامل به پرتال معاملاتی صبر کرده و دوباره تلاش کنید — {}",
                    matched_domains.join("، "),
                    err
                ));
            }
            return Err(format!(
                "کوکی/توکن دریافت‌شده توسط کارگزاری تایید نشد (پنجره مرورگر باز ماند تا ورود را تکمیل کنید): {err}"
            ));
        }
    }

    state
        .storage
        .save_account_session(
            &acc.id,
            &session.token,
            session.cookie_header.as_deref(),
            Some(current_url.as_str()),
        )
        .map_err(|e| format!("خطا در ذخیره نشست حساب: {e}"))?;

    acc.is_logged_in = true;
    acc.buying_power = session.buying_power;
    state
        .storage
        .upsert_account(&acc)
        .map_err(|e| format!("خطا در ذخیره اطلاعات حساب: {e}"))?;
    state
        .sessions
        .lock()
        .await
        .insert(acc.id.clone(), session.clone());

    let _ = win.close();

    Ok(LoginAttemptResult {
        account_id: acc.id,
        account_title: acc.title,
        broker: acc.broker,
        success: true,
        requires_captcha: false,
        captcha_image_base64: None,
        requires_otp: false,
        otp_destination: None,
        otp_contact_point: None,
        buying_power: session.buying_power,
        message: "نشست واقعی از مرورگر کارگزاری دریافت و تایید شد".into(),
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

async fn resolve_order_action_session(
    state: &AppState,
    target: &ActiveOrder,
) -> Result<SessionState, String> {
    if let Some(sess) = state.sessions.lock().await.get(&target.account_id).cloned() {
        if !target.dry_run
            && sess.token.trim().is_empty()
            && sess
                .cookie_header
                .as_deref()
                .is_none_or(|c| c.trim().is_empty())
        {
            return Err("ابتدا وارد حساب کارگزاری شوید".into());
        }
        return Ok(sess);
    }

    if !target.dry_run {
        if let Ok(Some((tok, cookie_opt, _))) =
            state.storage.load_account_session(&target.account_id)
        {
            let has_token = !tok.trim().is_empty();
            let has_cookie = cookie_opt.as_deref().is_some_and(|c| !c.trim().is_empty());
            if has_token || has_cookie {
                let restored = SessionState {
                    account_id: target.account_id.clone(),
                    broker: target.broker,
                    token: tok,
                    cookie_header: cookie_opt,
                    buying_power: 0,
                    bourse_code: None,
                    logged_in_at: Utc::now(),
                    dry_run: false,
                };
                state
                    .sessions
                    .lock()
                    .await
                    .insert(target.account_id.clone(), restored.clone());
                return Ok(restored);
            }
        }
        return Err("ابتدا وارد حساب کارگزاری شوید".into());
    }

    Ok(SessionState {
        account_id: target.account_id.clone(),
        broker: target.broker,
        token: String::new(),
        cookie_header: None,
        buying_power: 0,
        bourse_code: None,
        logged_in_at: Utc::now(),
        dry_run: true,
    })
}

#[tauri::command]
async fn edit_active_order(
    state: State<'_, AppState>,
    order_id: String,
    new_price: i64,
    new_quantity: i64,
) -> Result<ActiveOrder, String> {
    if new_price <= 0 {
        return Err("قیمت جدید باید بزرگتر از صفر باشد".into());
    }
    if new_quantity <= 0 {
        return Err("حجم جدید باید بزرگتر از صفر باشد".into());
    }
    let all = state
        .storage
        .list_active_orders(None)
        .map_err(|e| e.to_string())?;
    let mut target = all
        .into_iter()
        .find(|o| o.order_id == order_id)
        .ok_or_else(|| "سفارش مورد نظر یافت نشد".to_string())?;

    let session = resolve_order_action_session(&state, &target).await?;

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

    let session = resolve_order_action_session(&state, &target).await?;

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

    let mut initial_sessions = HashMap::new();
    if let Ok(accounts) = storage.list_accounts() {
        for mut acc in accounts {
            let persisted = storage
                .load_account_session(&acc.id)
                .ok()
                .flatten()
                .filter(|(tok, cookie, _)| {
                    !tok.trim().is_empty()
                        || cookie.as_deref().is_some_and(|c| !c.trim().is_empty())
                });
            if let Some((token, cookie_header, _)) = persisted {
                initial_sessions.insert(
                    acc.id.clone(),
                    SessionState {
                        account_id: acc.id.clone(),
                        broker: acc.broker,
                        token,
                        cookie_header,
                        buying_power: acc.buying_power,
                        bourse_code: acc.bourse_code.clone(),
                        logged_in_at: Utc::now(),
                        dry_run: false,
                    },
                );
                if !acc.is_logged_in {
                    acc.is_logged_in = true;
                    let _ = storage.upsert_account(&acc);
                }
            } else if acc.is_logged_in {
                acc.is_logged_in = false;
                let _ = storage.upsert_account(&acc);
            }
        }
    }

    let app_state = AppState {
        storage,
        registry,
        commissions,
        marketdata,
        scheduler,
        sessions: Arc::new(Mutex::new(initial_sessions)),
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
            get_session_statuses,
            batch_login,
            fetch_broker_captcha,
            submit_broker_otp,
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
            get_symbol_quote,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resolve_effective_web_login_url_uses_portal_and_custom_urls() {
        // DanayanTrader defaults base_url to api.danayan.broker, web_login_url to online.danayan.broker
        let danayan = BrokerEndpointConfig::default_for(BrokerKind::DanayanTrader);
        assert_eq!(
            resolve_effective_web_login_url(&danayan).unwrap(),
            "https://online.danayan.broker"
        );

        // User-customized base_url on ExirWeb overrides default web_login_url
        let mut custom_exir = BrokerEndpointConfig::default_for(BrokerKind::ExirWeb);
        custom_exir.base_url = "https://custom.parsian-exir.ir/".into();
        assert_eq!(
            resolve_effective_web_login_url(&custom_exir).unwrap(),
            "https://custom.parsian-exir.ir"
        );

        // Unconfigured Omex returns clear Persian error
        let omex = BrokerEndpointConfig::default_for(BrokerKind::Omex);
        let err = resolve_effective_web_login_url(&omex).unwrap_err();
        assert!(err.contains("امکس"));
    }

    #[test]
    fn test_filter_cookies_for_broker_captures_cross_subdomain_sso_and_blocks_third_party() {
        let cookies = vec![
            CapturedCookie {
                name: ".AspNetCore.Cookies".into(),
                value: "sso-secret".into(),
                domain: Some(".emofid.com".into()),
                http_only: true,
            },
            CapturedCookie {
                name: "EasySession".into(),
                value: "oms-val".into(),
                domain: Some("d.easytrader.ir".into()),
                http_only: true,
            },
            CapturedCookie {
                name: "ApiToken".into(),
                value: "api-val".into(),
                domain: Some("api-mts.orbis.easytrader.ir".into()),
                http_only: false,
            },
            CapturedCookie {
                name: "_ga".into(),
                value: "GA1.2.123".into(),
                domain: Some(".google-analytics.com".into()),
                http_only: false,
            },
            CapturedCookie {
                name: "PhishCookie".into(),
                value: "bad".into(),
                domain: Some("fakeemofid.com".into()),
                http_only: false,
            },
        ];

        let cfg = BrokerEndpointConfig::default_for(BrokerKind::MofidEasyTrader);
        let extra = collect_extra_cookie_hosts(&cfg, "https://d.easytrader.ir/dashboard");
        let (header, domains, http_only_count) =
            filter_cookies_for_broker(&cookies, BrokerKind::MofidEasyTrader, &extra);

        let hdr = header.unwrap();
        assert!(hdr.contains(".AspNetCore.Cookies=sso-secret"));
        assert!(hdr.contains("EasySession=oms-val"));
        assert!(hdr.contains("ApiToken=api-val"));
        assert!(!hdr.contains("_ga="));
        assert!(!hdr.contains("PhishCookie="));
        assert_eq!(http_only_count, 2);
        assert!(domains.contains(&"emofid.com".to_string()));
        assert!(domains.contains(&"d.easytrader.ir".to_string()));

        // Custom portal Exir domain
        let mut custom_exir = BrokerEndpointConfig::default_for(BrokerKind::ExirWeb);
        custom_exir.base_url = "https://online.parsian-exir.ir".into();
        custom_exir.web_login_url = Some("https://online.parsian-exir.ir".into());
        let exir_extra =
            collect_extra_cookie_hosts(&custom_exir, "https://online.parsian-exir.ir/home");
        let exir_cookies = vec![
            CapturedCookie {
                name: "EXIR_AUTH".into(),
                value: "ok123".into(),
                domain: Some(".online.parsian-exir.ir".into()),
                http_only: true,
            },
            CapturedCookie {
                name: "EXIR_API".into(),
                value: "sub1".into(),
                domain: Some("api.online.parsian-exir.ir".into()),
                http_only: false,
            },
            CapturedCookie {
                name: "PARENT_LEAK".into(),
                value: "nope".into(),
                domain: Some("parsian-exir.ir".into()),
                http_only: false,
            },
            CapturedCookie {
                name: "TLD_IR".into(),
                value: "nope".into(),
                domain: Some("ir".into()),
                http_only: false,
            },
            CapturedCookie {
                name: "TLD_COM".into(),
                value: "nope".into(),
                domain: Some(".com".into()),
                http_only: false,
            },
            CapturedCookie {
                name: "SCHEME_URL".into(),
                value: "nope".into(),
                domain: Some("https://evil.online.parsian-exir.ir".into()),
                http_only: false,
            },
            CapturedCookie {
                name: "CRLF_VAL".into(),
                value: "ok\r\nX-Injected: 1".into(),
                domain: Some("online.parsian-exir.ir".into()),
                http_only: false,
            },
            CapturedCookie {
                name: "BAD;NAME".into(),
                value: "1".into(),
                domain: Some("online.parsian-exir.ir".into()),
                http_only: false,
            },
            CapturedCookie {
                name: "tracker".into(),
                value: "nope".into(),
                domain: Some("ads.example.com".into()),
                http_only: false,
            },
        ];
        let (exir_hdr, exir_doms, _) =
            filter_cookies_for_broker(&exir_cookies, BrokerKind::ExirWeb, &exir_extra);
        let exir_hdr = exir_hdr.unwrap();
        assert!(exir_hdr.contains("EXIR_AUTH=ok123"));
        assert!(exir_hdr.contains("EXIR_API=sub1"));
        assert!(!exir_hdr.contains("PARENT_LEAK="));
        assert!(!exir_hdr.contains("TLD_IR="));
        assert!(!exir_hdr.contains("TLD_COM="));
        assert!(!exir_hdr.contains("SCHEME_URL="));
        assert!(!exir_hdr.contains("CRLF_VAL="));
        assert!(!exir_hdr.contains("BAD;NAME="));
        assert!(!exir_hdr.contains("tracker="));
        assert!(!exir_doms.contains(&"ir".to_string()));
        assert!(!exir_doms.contains(&"com".to_string()));
        assert!(!exir_doms.contains(&"parsian-exir.ir".to_string()));
    }

    #[test]
    fn test_filter_cookies_rejects_non_ascii_and_emits_valid_http_header_value() {
        let cfg = BrokerEndpointConfig::default_for(BrokerKind::MofidEasyTrader);
        let extra = collect_extra_cookie_hosts(&cfg, "https://d.easytrader.ir/dashboard");
        let cookies = vec![
            CapturedCookie {
                name: "EasySession".into(),
                value: "valid_ascii_token-123".into(),
                domain: Some("d.easytrader.ir".into()),
                http_only: true,
            },
            CapturedCookie {
                name: "UTF8_VAL".into(),
                value: "تست".into(),
                domain: Some("d.easytrader.ir".into()),
                http_only: false,
            },
            CapturedCookie {
                name: "نام".into(),
                value: "val".into(),
                domain: Some("d.easytrader.ir".into()),
                http_only: false,
            },
            CapturedCookie {
                name: "CTRL_VAL".into(),
                value: "abc\x7fdef".into(),
                domain: Some("d.easytrader.ir".into()),
                http_only: false,
            },
        ];

        let (header, _, http_only_count) =
            filter_cookies_for_broker(&cookies, BrokerKind::MofidEasyTrader, &extra);
        let hdr = header.expect("valid ASCII cookie should be retained");
        assert_eq!(hdr, "EasySession=valid_ascii_token-123");
        assert_eq!(http_only_count, 1);
        assert!(
            tauri::http::HeaderValue::from_str(&hdr).is_ok(),
            "cookie header must parse cleanly as HeaderValue: {hdr}"
        );
    }

    #[test]
    fn test_extract_token_from_storage_entries_handles_oidc_and_double_serialized_json() {
        let oidc_entries = vec![
            StorageEntry {
                store: "localStorage".into(),
                key: "theme".into(),
                value: "dark".into(),
            },
            StorageEntry {
                store: "sessionStorage".into(),
                key: "oidc.user:https://account.emofid.com:easytrader".into(),
                value: r#"{"id_token":"eyJhbGciOiJSUzI1NiJ9.id.sig","access_token":"eyJhbGciOiJSUzI1NiJ9.access.payload","token_type":"Bearer"}"#.into(),
            },
        ];
        assert_eq!(
            extract_token_from_storage_entries(&oidc_entries).as_deref(),
            Some("eyJhbGciOiJSUzI1NiJ9.access.payload")
        );

        // Double-serialized Redux/Zustand store payload
        let nested_inner = serde_json::json!({
            "session": {
                "accessToken": "Bearer eyJhbGciOiJIUzI1NiJ9.nested.token_value"
            }
        })
        .to_string();
        let redux_outer = serde_json::json!({
            "auth": nested_inner
        })
        .to_string();
        let nested_entries = vec![StorageEntry {
            store: "localStorage".into(),
            key: "persist:root".into(),
            value: redux_outer,
        }];
        assert_eq!(
            extract_token_from_storage_entries(&nested_entries).as_deref(),
            Some("eyJhbGciOiJIUzI1NiJ9.nested.token_value")
        );
    }

    #[test]
    fn test_sanitize_webview_profile_key_isolates_accounts() {
        assert_eq!(
            sanitize_webview_profile_key(Some("acc-123/abc"), BrokerKind::MofidEasyTrader),
            "acc-123_abc"
        );
        assert_eq!(
            sanitize_webview_profile_key(None, BrokerKind::MofidEasyTrader),
            "broker_mofid_easytrader"
        );
    }

    #[test]
    fn test_validate_order_request_rejects_invalid_inputs() {
        let valid = OrderRequest {
            symbol_isin: "IRO1FOLD0001".into(),
            symbol_name: "فولاد".into(),
            side: OrderSide::Buy,
            price: 4500,
            quantity: 100,
            validity: cheetah_core::OrderValidity::Day,
            use_buying_power: false,
        };
        assert!(validate_order_request(&valid).is_ok());

        let mut blank_isin = valid.clone();
        blank_isin.symbol_isin = "  ".into();
        assert!(validate_order_request(&blank_isin).is_err());

        let mut zero_price = valid.clone();
        zero_price.price = 0;
        assert!(validate_order_request(&zero_price).is_err());

        let mut zero_qty = valid;
        zero_qty.quantity = 0;
        assert!(validate_order_request(&zero_qty).is_err());
    }
}
