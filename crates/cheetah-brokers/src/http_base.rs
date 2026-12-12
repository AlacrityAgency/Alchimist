use crate::traits::{BrokerAdapter, BrokerError, CaptchaChallenge, SessionState};
use async_trait::async_trait;
use base64::{
    engine::general_purpose::{STANDARD as B64_STD, URL_SAFE_NO_PAD as B64_URL},
    Engine as _,
};
use cheetah_core::{
    Account, ActiveOrder, ActiveOrderStatus, BrokerEndpointConfig, BrokerKind, BrokerProtocol,
    LatencyResult, OrderRequest, OrderResult, OrderSide, OrderValidity,
};
use chrono::Utc;
use rand::RngCore;
use regex::Regex;
use reqwest::{header, redirect, Client, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant};
use uuid::Uuid;

const CHALLENGE_TTL: Duration = Duration::from_secs(300);
const AGAH_CLIENT_KEY: &str = "634e0572-a4a3-4fd6-b033-82211dba74f1";
const BROWSER_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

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
struct TadbirEnvelope<T> {
    #[serde(rename = "Data")]
    data: Option<T>,
    #[serde(rename = "IsSuccessfull")]
    is_successful: Option<bool>,
    #[serde(rename = "MessageDesc")]
    message_desc: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TadbirCaptchaData {
    #[serde(rename = "Captcha")]
    captcha: Option<String>,
    #[serde(rename = "CaptchaKey")]
    captcha_key: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TadbirLoginData {
    #[serde(rename = "UserName")]
    user_name: Option<String>,
    #[serde(rename = "Token")]
    token: Option<String>,
    #[serde(rename = "MustChangePasswordPeriodic")]
    must_change_password_periodic: Option<bool>,
    #[serde(rename = "MustChangePassword")]
    must_change_password: Option<bool>,
    #[serde(rename = "ActiveSms")]
    active_sms: Option<bool>,
    #[serde(rename = "ActiveOtp")]
    active_otp: Option<bool>,
    #[serde(rename = "PhoneNumber")]
    phone_number: Option<String>,
}

#[derive(Debug, Clone)]
enum PendingLoginChallenge {
    Tadbir {
        captcha_key: Option<String>,
        otp_guid: Option<String>,
        contact_point: Option<String>,
        cookies: Vec<(String, String)>,
        created_at: Instant,
    },
    MofidOidc {
        authority: String,
        redirect_uri: String,
        code_verifier: String,
        form_action: String,
        verification_token: String,
        return_url: String,
        captcha_image_url: Option<String>,
        captcha_field: Option<String>,
        otp_action: Option<String>,
        otp_field: Option<String>,
        cookies: Vec<(String, String)>,
        created_at: Instant,
    },
    AgahOidc {
        authority: String,
        redirect_uri: String,
        code_verifier: String,
        form_action: String,
        verification_token: String,
        return_url: String,
        request_type_id: String,
        invoker_system_key: String,
        cap_id: String,
        otp_action: Option<String>,
        otp_field: Option<String>,
        cookies: Vec<(String, String)>,
        created_at: Instant,
    },
    /// Agah TSE-online two-factor step (`errorCode: 3007 TwoFactorLogin` from `oidc-authenticate`):
    /// SMS is requested via `POST /api/v1/users/sendLoginOtp {Identifier}` and confirmed via
    /// `POST /api/v1/users/verifyTfaOtp {otp, Identifier}`.
    AgahTfa {
        oidc_token: String,
        tfa_token: String,
        cookie_header: Option<String>,
        cookies: Vec<(String, String)>,
        created_at: Instant,
    },
    FarabiOidc {
        authority: String,
        code_verifier: String,
        return_url: String,
        captcha_id: String,
        mfa_challenge: Option<String>,
        cookies: Vec<(String, String)>,
        created_at: Instant,
    },
    Nahayat {
        auth_url: String,
        cookies: Vec<(String, String)>,
        created_at: Instant,
    },
}

impl PendingLoginChallenge {
    fn created_at(&self) -> Instant {
        match self {
            Self::Tadbir { created_at, .. }
            | Self::MofidOidc { created_at, .. }
            | Self::AgahOidc { created_at, .. }
            | Self::AgahTfa { created_at, .. }
            | Self::FarabiOidc { created_at, .. }
            | Self::Nahayat { created_at, .. } => *created_at,
        }
    }

    fn cookies_cloned(&self) -> Vec<(String, String)> {
        match self {
            Self::Tadbir { cookies, .. }
            | Self::MofidOidc { cookies, .. }
            | Self::AgahOidc { cookies, .. }
            | Self::AgahTfa { cookies, .. }
            | Self::FarabiOidc { cookies, .. }
            | Self::Nahayat { cookies, .. } => cookies.clone(),
        }
    }
}

fn generate_pkce_pair() -> (String, String, String) {
    let mut verifier_bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut verifier_bytes);
    let code_verifier = B64_URL.encode(verifier_bytes);

    let mut hasher = Sha256::new();
    hasher.update(code_verifier.as_bytes());
    let challenge_digest = hasher.finalize();
    let code_challenge = B64_URL.encode(challenge_digest);

    let mut state_bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut state_bytes);
    let state = B64_URL.encode(state_bytes);

    (code_verifier, code_challenge, state)
}

fn html_unescape(raw: &str) -> String {
    raw.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&#x2F;", "/")
        .replace("&#x2B;", "+")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

fn extract_html_input_value(html: &str, input_name: &str) -> Option<String> {
    static INPUT_TAG_RE: OnceLock<Regex> = OnceLock::new();
    static NAME_DQ_RE: OnceLock<Regex> = OnceLock::new();
    static NAME_SQ_RE: OnceLock<Regex> = OnceLock::new();
    static VAL_DQ_RE: OnceLock<Regex> = OnceLock::new();
    static VAL_SQ_RE: OnceLock<Regex> = OnceLock::new();

    let tag_re = INPUT_TAG_RE.get_or_init(|| Regex::new(r"(?is)<input\b[^>]*>").unwrap());
    let name_dq = NAME_DQ_RE.get_or_init(|| Regex::new(r#"(?is)\bname\s*=\s*"([^"]*)""#).unwrap());
    let name_sq = NAME_SQ_RE.get_or_init(|| Regex::new(r"(?is)\bname\s*=\s*'([^']*)'").unwrap());
    let val_dq = VAL_DQ_RE.get_or_init(|| Regex::new(r#"(?is)\bvalue\s*=\s*"([^"]*)""#).unwrap());
    let val_sq = VAL_SQ_RE.get_or_init(|| Regex::new(r"(?is)\bvalue\s*=\s*'([^']*)'").unwrap());

    for m in tag_re.find_iter(html) {
        let tag = m.as_str();
        let name_val = name_dq
            .captures(tag)
            .or_else(|| name_sq.captures(tag))
            .and_then(|c| c.get(1).map(|g| g.as_str()));
        if name_val.is_some_and(|n| n.eq_ignore_ascii_case(input_name)) {
            if let Some(v) = val_dq
                .captures(tag)
                .or_else(|| val_sq.captures(tag))
                .and_then(|c| c.get(1).map(|g| g.as_str()))
            {
                return Some(html_unescape(v));
            }
            return Some(String::new());
        }
    }
    None
}

fn extract_html_form_action(html: &str) -> Option<String> {
    static FORM_RE: OnceLock<Regex> = OnceLock::new();
    static ACT_DQ_RE: OnceLock<Regex> = OnceLock::new();
    static ACT_SQ_RE: OnceLock<Regex> = OnceLock::new();
    let form_re = FORM_RE.get_or_init(|| Regex::new(r"(?is)<form\b[^>]*>").unwrap());
    let act_dq = ACT_DQ_RE.get_or_init(|| Regex::new(r#"(?is)\baction\s*=\s*"([^"]*)""#).unwrap());
    let act_sq = ACT_SQ_RE.get_or_init(|| Regex::new(r"(?is)\baction\s*=\s*'([^']*)'").unwrap());

    for m in form_re.find_iter(html) {
        let tag = m.as_str();
        if let Some(act) = act_dq
            .captures(tag)
            .or_else(|| act_sq.captures(tag))
            .and_then(|c| c.get(1).map(|g| g.as_str().trim()))
        {
            if !act.is_empty() {
                return Some(html_unescape(act));
            }
        }
    }
    None
}

fn resolve_relative_url(base_url: &str, location: &str) -> String {
    let trimmed = location.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return trimmed.to_string();
    }
    if let Ok(base) = Url::parse(base_url) {
        if let Ok(joined) = base.join(trimmed) {
            return joined.to_string();
        }
    }
    if trimmed.starts_with('/') {
        format!("{}{trimmed}", base_url.trim_end_matches('/'))
    } else {
        format!("{}/{trimmed}", base_url.trim_end_matches('/'))
    }
}

fn extract_query_param(raw_url: &str, param_name: &str) -> Option<String> {
    let parsed = if raw_url.starts_with("http://") || raw_url.starts_with("https://") {
        Url::parse(raw_url).ok()
    } else {
        Url::parse(&format!(
            "https://placeholder.local/{}",
            raw_url.trim_start_matches('/')
        ))
        .ok()
    }?;
    parsed
        .query_pairs()
        .find(|(k, _)| k.eq_ignore_ascii_case(param_name))
        .map(|(_, v)| v.into_owned())
}

fn detect_captcha_img_in_html(html: &str) -> Option<(String, Option<String>)> {
    static IMG_RE: OnceLock<Regex> = OnceLock::new();
    static SRC_DQ_RE: OnceLock<Regex> = OnceLock::new();
    static SRC_SQ_RE: OnceLock<Regex> = OnceLock::new();
    static INPUT_TAG_RE: OnceLock<Regex> = OnceLock::new();
    static NAME_DQ_RE: OnceLock<Regex> = OnceLock::new();
    let img_re = IMG_RE.get_or_init(|| Regex::new(r"(?is)<img\b[^>]*>").unwrap());
    let src_dq = SRC_DQ_RE.get_or_init(|| Regex::new(r#"(?is)\bsrc\s*=\s*"([^"]*)""#).unwrap());
    let src_sq = SRC_SQ_RE.get_or_init(|| Regex::new(r"(?is)\bsrc\s*=\s*'([^']*)'").unwrap());
    let input_re = INPUT_TAG_RE.get_or_init(|| Regex::new(r"(?is)<input\b[^>]*>").unwrap());
    let name_dq = NAME_DQ_RE.get_or_init(|| Regex::new(r#"(?is)\bname\s*=\s*"([^"]*)""#).unwrap());

    let img_src = img_re.find_iter(html).find_map(|m| {
        let tag = m.as_str();
        let lower = tag.to_ascii_lowercase();
        if lower.contains("captcha") {
            src_dq
                .captures(tag)
                .or_else(|| src_sq.captures(tag))
                .and_then(|c| c.get(1).map(|g| html_unescape(g.as_str())))
                .filter(|s| !s.trim().is_empty())
        } else {
            None
        }
    })?;

    let captcha_field = input_re.find_iter(html).find_map(|m| {
        let tag = m.as_str();
        let lower = tag.to_ascii_lowercase();
        if lower.contains("captcha") && !lower.contains("type=\"hidden\"") {
            name_dq
                .captures(tag)
                .and_then(|c| c.get(1).map(|g| g.as_str().to_string()))
        } else {
            None
        }
    });

    Some((img_src, captcha_field))
}

fn detect_otp_input_name(html: &str) -> Option<String> {
    static INPUT_TAG_RE: OnceLock<Regex> = OnceLock::new();
    static NAME_DQ_RE: OnceLock<Regex> = OnceLock::new();
    let input_re = INPUT_TAG_RE.get_or_init(|| Regex::new(r"(?is)<input\b[^>]*>").unwrap());
    let name_dq = NAME_DQ_RE.get_or_init(|| Regex::new(r#"(?is)\bname\s*=\s*"([^"]*)""#).unwrap());

    let has_password = input_re
        .find_iter(html)
        .any(|m| m.as_str().to_ascii_lowercase().contains("type=\"password\""));
    if has_password {
        return None;
    }
    input_re.find_iter(html).find_map(|m| {
        let tag = m.as_str();
        let lower = tag.to_ascii_lowercase();
        if lower.contains("type=\"hidden\"") {
            return None;
        }
        let name = name_dq
            .captures(tag)
            .and_then(|c| c.get(1).map(|g| g.as_str()))?;
        let nl = name.to_ascii_lowercase();
        if nl.contains("otp")
            || nl.contains("code")
            || nl.contains("pin")
            || nl.contains("token")
            || nl.contains("twofactor")
        {
            Some(name.to_string())
        } else {
            None
        }
    })
}

const OTP_FULL_SLOT: &str = "\u{0}OTP";
const OTP_DIGIT_SLOT_PREFIX: &str = "\u{0}OTPD";

fn html_attr(tag: &str, attr: &str) -> Option<String> {
    let re = Regex::new(&format!(r#"(?is)[\s<]{attr}\s*=\s*(?:"([^"]*)"|'([^']*)')"#)).ok()?;
    let caps = re.captures(tag)?;
    caps.get(1)
        .or_else(|| caps.get(2))
        .map(|m| html_unescape(m.as_str()))
}

/// True for SMS/OTP verification pages (ASP.NET Identity 2FA, Agah `otp.js` pin pages, WebOTP inputs).
fn is_otp_page(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    if lower.contains("type=\"password\"") {
        return false;
    }
    lower.contains("otp-input")
        || lower.contains("id=\"otpvalue\"")
        || lower.contains("one-time-code")
        || lower.contains("verify-otp-btn")
        || detect_otp_input_name(html).is_some()
}

/// Returns the `<form>` block that contains the OTP inputs (falls back to the first form).
fn extract_otp_form_block(html: &str) -> Option<&str> {
    static FORM_BLOCK_RE: OnceLock<Regex> = OnceLock::new();
    let re = FORM_BLOCK_RE.get_or_init(|| Regex::new(r"(?is)<form\b.*?</form>").unwrap());
    let blocks: Vec<&str> = re.find_iter(html).map(|m| m.as_str()).collect();
    blocks
        .iter()
        .find(|b| {
            let l = b.to_ascii_lowercase();
            l.contains("otp") || l.contains("one-time-code") || l.contains("twofactor") || l.contains("verif")
        })
        .or_else(|| blocks.first())
        .copied()
}

/// Builds a replayable template of every field the browser would submit for the OTP form.
/// Full-code fields hold `OTP_FULL_SLOT`; single-digit pin boxes hold `OTP_DIGIT_SLOT_PREFIX{i}`.
/// Hidden context fields (anti-forgery token, `OtpLogin`, `ReturnUrl`, ...) keep their server values.
fn build_otp_form_template(html: &str) -> Vec<(String, String)> {
    static INPUT_RE: OnceLock<Regex> = OnceLock::new();
    let input_re = INPUT_RE.get_or_init(|| Regex::new(r"(?is)<input\b[^>]*>").unwrap());
    let Some(block) = extract_otp_form_block(html) else {
        return Vec::new();
    };

    let mut fields: Vec<(String, String)> = Vec::new();
    let mut digit_idx = 0usize;
    let mut has_full_slot = false;
    for m in input_re.find_iter(block) {
        let tag = m.as_str();
        let ty = html_attr(tag, "type").unwrap_or_else(|| "text".into()).to_ascii_lowercase();
        if matches!(ty.as_str(), "submit" | "button" | "image" | "reset" | "file") {
            continue;
        }
        if matches!(ty.as_str(), "checkbox" | "radio") && !tag.to_ascii_lowercase().contains("checked") {
            continue;
        }
        let Some(name) = html_attr(tag, "name").filter(|n| !n.trim().is_empty()) else {
            continue; // nameless pin boxes are not submitted by the browser
        };
        let id_l = html_attr(tag, "id").unwrap_or_default().to_ascii_lowercase();
        let class_l = html_attr(tag, "class").unwrap_or_default().to_ascii_lowercase();
        let name_l = name.to_ascii_lowercase();
        let value = html_attr(tag, "value").unwrap_or_default();
        let is_hidden = ty == "hidden";
        let is_digit_box = class_l.contains("otp-input")
            || (!is_hidden && html_attr(tag, "maxlength").as_deref() == Some("1"));
        let looks_like_code = name_l.contains("otp")
            || name_l.contains("code")
            || name_l.contains("pin")
            || name_l.contains("twofactor")
            || name_l.contains("verification");
        let is_context_token = name_l.starts_with("__") || name_l == "otplogin" || id_l == "otplogin";
        let is_full_slot = id_l == "otpvalue"
            || html_attr(tag, "autocomplete").is_some_and(|a| a.eq_ignore_ascii_case("one-time-code"))
            || (!is_hidden && !is_digit_box && looks_like_code)
            || (is_hidden
                && !is_context_token
                && value.trim().is_empty()
                && matches!(
                    name_l.as_str(),
                    "otp" | "otpvalue" | "otpcode" | "code" | "twofactorcode" | "verificationcode" | "pin"
                ));

        if is_digit_box {
            fields.push((name, format!("{OTP_DIGIT_SLOT_PREFIX}{digit_idx}")));
            digit_idx += 1;
        } else if is_full_slot {
            has_full_slot = true;
            fields.push((name, OTP_FULL_SLOT.to_string()));
        } else {
            fields.push((name, value));
        }
    }
    if !has_full_slot && digit_idx == 0 {
        if let Some(name) = detect_otp_input_name(block) {
            fields.retain(|(n, _)| n != &name);
            fields.push((name, OTP_FULL_SLOT.to_string()));
        } else {
            return Vec::new();
        }
    }
    fields
}

fn fill_otp_form_template(template: &[(String, String)], otp: &str) -> Vec<(String, String)> {
    let digits: Vec<char> = otp.chars().collect();
    template
        .iter()
        .map(|(name, value)| {
            if value == OTP_FULL_SLOT {
                (name.clone(), otp.to_string())
            } else if let Some(idx) = value.strip_prefix(OTP_DIGIT_SLOT_PREFIX) {
                let ch = idx
                    .parse::<usize>()
                    .ok()
                    .and_then(|i| digits.get(i))
                    .map(|c| c.to_string())
                    .unwrap_or_default();
                (name.clone(), ch)
            } else {
                (name.clone(), value.clone())
            }
        })
        .collect()
}

/// Finds an OIDC continuation URL embedded in an HTML page (meta refresh, JS redirect or link)
/// — used when the identity server answers with a 200 "redirecting..." page instead of a 302.
fn extract_oidc_continuation_url(html: &str) -> Option<String> {
    static META_RE: OnceLock<Regex> = OnceLock::new();
    static CB_RE: OnceLock<Regex> = OnceLock::new();
    let meta_re = META_RE.get_or_init(|| {
        Regex::new(r#"(?is)<meta[^>]+http-equiv\s*=\s*["']?refresh["']?[^>]*content\s*=\s*["'][^"']*url\s*=\s*([^"'>]+)["']"#)
            .unwrap()
    });
    if let Some(u) = meta_re.captures(html).and_then(|c| c.get(1)) {
        return Some(html_unescape(u.as_str().trim()));
    }
    let cb_re = CB_RE.get_or_init(|| {
        Regex::new(r#"(?is)["'](\S*?(?:/connect/authorize/callback|[?&]code=)[^"'\s<>]*)["']"#).unwrap()
    });
    cb_re
        .captures(html)
        .and_then(|c| c.get(1))
        .map(|m| html_unescape(m.as_str()).replace("\\u0026", "&").replace("\\/", "/"))
}

fn extract_html_error_fa(html: &str) -> Option<String> {
    if html.contains("<title>WAF</title>") || html.contains("<title>waf</title>") {
        static WAF_TITLE_RE: OnceLock<Regex> = OnceLock::new();
        static WAF_SUP_RE: OnceLock<Regex> = OnceLock::new();
        let wt_re = WAF_TITLE_RE
            .get_or_init(|| Regex::new(r#"(?is)<h1[^>]*class\s*=\s*["'][^"']*title[^"']*["'][^>]*>(.*?)</h1>"#).unwrap());
        let ws_re = WAF_SUP_RE
            .get_or_init(|| Regex::new(r#"(?is)<div[^>]*class\s*=\s*["'][^"']*support[^"']*["'][^>]*>(.*?)</div>"#).unwrap());
        let title = wt_re
            .captures(html)
            .and_then(|c| c.get(1))
            .map(|m| html_unescape(&HttpBrokerAdapter::strip_html_tags(m.as_str())).trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "درخواست توسط فایروال (WAF) رد شد".to_string());
        let sup = ws_re
            .captures(html)
            .and_then(|c| c.get(1))
            .map(|m| html_unescape(&HttpBrokerAdapter::strip_html_tags(m.as_str())).trim().to_string())
            .filter(|s| !s.is_empty());
        return Some(match sup {
            Some(id) => format!("فایروال کارگزاری (WAF): {title} (کد پیگیری: {id})"),
            None => format!("فایروال کارگزاری (WAF): {title}"),
        });
    }

    static ALERT_ITEM_RE: OnceLock<Regex> = OnceLock::new();
    let alert_item_re = ALERT_ITEM_RE.get_or_init(|| {
        Regex::new(r#"(?is)<[^>]+id\s*=\s*["']alert-item["'][^>]*>(.*?)</"#).unwrap()
    });
    if let Some(cap) = alert_item_re.captures(html) {
        if let Some(inner) = cap.get(1) {
            let cleaned = html_unescape(&HttpBrokerAdapter::strip_html_tags(inner.as_str()));
            let trimmed = cleaned.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }

    static ALERT_SCRIPT_RE: OnceLock<Regex> = OnceLock::new();
    let alert_script_re = ALERT_SCRIPT_RE.get_or_init(|| {
        Regex::new(
            r#"(?is)alert-item['"]?\)?\s*(?:\.text|\.html|\.innerText|\.innerHTML)\s*(?:\(\s*|=\s*)["'`]([^"'`]{2,300})["'`]"#,
        )
        .unwrap()
    });
    static SHOW_ALERT_RE: OnceLock<Regex> = OnceLock::new();
    let show_alert_re = SHOW_ALERT_RE.get_or_init(|| {
        Regex::new(r#"(?is)showAlert\(\s*["'`]([^"'`]{2,300})["'`]"#).unwrap()
    });
    for re in [alert_script_re, show_alert_re] {
        if let Some(cap) = re.captures(html) {
            if let Some(msg) = cap.get(1) {
                let cleaned = html_unescape(msg.as_str());
                let trimmed = cleaned.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
    }

    static ERR_BLOCK_RE: OnceLock<Regex> = OnceLock::new();
    let err_re = ERR_BLOCK_RE.get_or_init(|| {
        Regex::new(
            r#"(?is)<(?:div|span|p|li)[^>]*class\s*=\s*["'][^"']*(?:validation-summary-errors|field-validation-error|alert-danger|text-danger|error-message|notification-error)[^"']*["'][^>]*>(.*?)</(?:div|span|p|li)>"#,
        )
        .unwrap()
    });

    let mut msgs: Vec<String> = Vec::new();
    for cap in err_re.captures_iter(html) {
        if let Some(inner) = cap.get(1) {
            let cleaned = html_unescape(&HttpBrokerAdapter::strip_html_tags(inner.as_str()));
            let trimmed = cleaned.trim();
            if !trimmed.is_empty() && !msgs.iter().any(|x| x == trimmed) {
                msgs.push(trimmed.to_string());
            }
        }
        if msgs.len() >= 3 {
            break;
        }
    }
    if !msgs.is_empty() {
        return Some(msgs.join(" — "));
    }
    None
}

fn save_login_debug_html(
    kind: BrokerKind,
    label: &str,
    url: &str,
    status: u16,
    html: &str,
) -> Option<String> {
    static RV_INPUT_RE: OnceLock<Regex> = OnceLock::new();
    static VAL_ATTR_RE: OnceLock<Regex> = OnceLock::new();
    let rv_input_re = RV_INPUT_RE.get_or_init(|| {
        Regex::new(r#"(?is)<input\b[^>]*__RequestVerificationToken[^>]*>"#).unwrap()
    });
    let val_attr_re =
        VAL_ATTR_RE.get_or_init(|| Regex::new(r#"(?is)\bvalue\s*=\s*(?:"[^"]*"|'[^']*')"#).unwrap());

    let safe_label: String = label
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .collect();
    let base_dir = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("CheetahRust")
        .join("logs");
    std::fs::create_dir_all(&base_dir).ok()?;

    let redacted = rv_input_re.replace_all(html, |caps: &regex::Captures| {
        let tag = caps.get(0).map(|m| m.as_str()).unwrap_or("");
        val_attr_re.replace(tag, r#"value="[REDACTED]""#).into_owned()
    });
    let header = format!(
        "<!-- ts={} | url={} | status={} -->\n",
        Utc::now().to_rfc3339(),
        url,
        status
    );
    let file_path = base_dir.join(format!("{}_{}.html", kind.id(), safe_label));
    std::fs::write(&file_path, format!("{header}{redacted}")).ok()?;
    Some(file_path.to_string_lossy().into_owned())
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
            // M$2 enum in d.easytrader.ir: Day=0, ValidToCancellation=2, ExecuteAndRemove=3
            let validity_code = match order.validity {
                OrderValidity::Day => 0,
                OrderValidity::GoodTillCancel => 2,
                OrderValidity::FillAndKill => 3,
            };
            json!({
                "order": {
                    "symbolIsin": order.symbol_isin,
                    "price": order.price,
                    "quantity": order.quantity,
                    "side": side_num,
                    "validityType": validity_code,
                    "validityDate": Value::Null,
                    "orderFrom": 34
                }
            })
        }
        BrokerProtocol::AgahAsa => {
            // Lt enum in online.agah.com: buy=1, sell=2
            let side_num = match order.side {
                OrderSide::Buy => 1,
                OrderSide::Sell => 2,
            };
            // oh enum in online.agah.com: Day=1, GoodTillCancelled=3, FillAndKill=4
            let validity_num = match order.validity {
                OrderValidity::Day => 1,
                OrderValidity::GoodTillCancel => 3,
                OrderValidity::FillAndKill => 4,
            };
            json!({
                "nscId": order.symbol_isin,
                "orderSide": side_num,
                "price": order.price,
                "quantity": order.quantity,
                "validityType": validity_num,
                "validityDate": Value::Null,
                "disclosedQuantity": Value::Null,
                "minimumQuantity": Value::Null,
                "creationDate": Utc::now().to_rfc3339()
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

/// Builds broker- and protocol-specific order submission JSON (e.g. Farabi /orders overrides).
pub fn build_order_payload_for(
    kind: BrokerKind,
    protocol: BrokerProtocol,
    order: &OrderRequest,
) -> Value {
    match kind {
        BrokerKind::FarabiHelium => {
            let side_num = match order.side {
                OrderSide::Buy => 1,
                OrderSide::Sell => 2,
            };
            let validity_num = match order.validity {
                OrderValidity::Day => 1,
                OrderValidity::GoodTillCancel => 3,
                OrderValidity::FillAndKill => 4,
            };
            json!({
                "instrumentIdentification": order.symbol_isin,
                "orderSide": side_num,
                "quantity": order.quantity,
                "price": order.price,
                "validityType": validity_num
            })
        }
        _ => build_order_payload(protocol, order),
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
        BrokerProtocol::MofidEasyTrader => json!({
            "modifyOrder": {
                "id": order_id,
                "orderId": order_id,
                "price": new_price,
                "quantity": new_quantity
            }
        }),
        BrokerProtocol::AgahAsa => json!({
            "decisionId": order_id,
            "orderId": order_id,
            "price": new_price,
            "quantity": new_quantity,
            "expectedRemainingQuantity": new_quantity,
            "creationDate": Utc::now().to_rfc3339()
        }),
        BrokerProtocol::GenericRest => json!({
            "orderId": order_id,
            "order_id": order_id,
            "price": new_price,
            "quantity": new_quantity
        }),
    }
}

pub fn build_edit_payload_for(
    kind: BrokerKind,
    protocol: BrokerProtocol,
    order_id: &str,
    new_price: i64,
    new_quantity: i64,
) -> Value {
    match kind {
        BrokerKind::FarabiHelium => json!({
            "orderId": order_id,
            "price": new_price,
            "quantity": new_quantity
        }),
        _ => build_edit_payload(protocol, order_id, new_price, new_quantity),
    }
}

/// Extracts buying power across Tadbir, Exir, EasyTrader, Farabi, and Agah response shapes.
pub fn parse_buying_power_value(v: &Value) -> Option<i64> {
    if let Some(bp) = v
        .get("buyingPower")
        .and_then(|x| x.as_i64().or_else(|| x.as_f64().map(|f| f as i64)))
    {
        if let Some(credits) = v.get("credits").and_then(|c| c.as_array()) {
            let credit_sum: i64 = credits
                .iter()
                .filter_map(|item| {
                    item.get("amount")
                        .and_then(|a| a.as_i64().or_else(|| a.as_f64().map(|f| f as i64)))
                })
                .sum();
            return Some(bp + credit_sum);
        }
        return Some(bp);
    }

    let keys = [
        "BuyingPower",
        "RealPower",
        "realPower",
        "purchasePower",
        "PurchasePower",
        "buyPowerT2",
        "buyPowerT1",
        "buyPowerT0",
        "tradableBalanceT1",
        "tradableBalanceT2",
        "lastBalance",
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
            .or_else(|| item.get("decisionId"))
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
            .or_else(|| item.get("nscId"))
            .or_else(|| item.get("instrumentIdentification"))
            .or_else(|| item.get("insMaxLcode"))
            .or_else(|| item.get("symbolIsin"))
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let sym = item
            .get("symbol")
            .or_else(|| item.get("symbolName"))
            .or_else(|| item.get("instrumentName"))
            .or_else(|| item.get("instrumentTitle"))
            .and_then(|x| x.as_str())
            .unwrap_or(&isin)
            .to_string();
        let price = item
            .get("price")
            .or_else(|| item.get("orderPrice"))
            .and_then(|x| x.as_i64().or_else(|| x.as_f64().map(|f| f as i64)))
            .unwrap_or(0);
        let qty = item
            .get("remainingQuantity")
            .or_else(|| item.get("quantity"))
            .or_else(|| item.get("targetQuantity"))
            .or_else(|| item.get("orderCount"))
            .and_then(|x| x.as_i64().or_else(|| x.as_f64().map(|f| f as i64)))
            .unwrap_or(0);
        let side = match item
            .get("side")
            .or_else(|| item.get("orderSide"))
            .or_else(|| item.get("orderSideId"))
        {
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
    no_redirect_client: Client,
    pending_challenges: RwLock<HashMap<String, PendingLoginChallenge>>,
    /// Replayable OTP form templates (per account) captured from SMS-verification pages.
    otp_forms: RwLock<HashMap<String, Vec<(String, String)>>>,
    agah_auth_meta: RwLock<HashMap<String, (String, Option<String>)>>,
}

impl HttpBrokerAdapter {
    pub fn new(config: BrokerEndpointConfig) -> Self {
        let timeout = Duration::from_millis(config.timeout_ms.max(1000));
        let ua = BROWSER_USER_AGENT;
        let client = Client::builder()
            .tcp_nodelay(true)
            .pool_max_idle_per_host(32)
            .timeout(timeout)
            .user_agent(ua)
            .build()
            .unwrap_or_else(|_| Client::new());
        let no_redirect_client = Client::builder()
            .redirect(redirect::Policy::none())
            .tcp_nodelay(true)
            .pool_max_idle_per_host(8)
            .timeout(timeout)
            .user_agent(ua)
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            kind: config.broker,
            config: RwLock::new(config),
            client,
            no_redirect_client,
            pending_challenges: RwLock::new(HashMap::new()),
            otp_forms: RwLock::new(HashMap::new()),
            agah_auth_meta: RwLock::new(HashMap::new()),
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

    fn effective_api_base(cfg: &BrokerEndpointConfig) -> Result<String, BrokerError> {
        let base_trimmed = cfg.base_url.trim().trim_end_matches('/');
        let default_base = cfg.broker.default_base_url().trim_end_matches('/');
        let default_api = cfg.broker.default_api_base_url().trim_end_matches('/');
        let cfg_api = cfg
            .api_base_url
            .as_deref()
            .map(|s| s.trim().trim_end_matches('/'))
            .filter(|s| !s.is_empty());

        let chosen = if base_trimmed.is_empty() {
            cfg_api.unwrap_or("")
        } else if base_trimmed == default_base {
            cfg_api.unwrap_or(base_trimmed)
        } else if let Some(api) = cfg_api {
            if api != default_api {
                api
            } else {
                base_trimmed
            }
        } else {
            base_trimmed
        };

        if chosen.is_empty() {
            return Err(BrokerError::AuthFailed(format!(
                "آدرس سرور کارگزاری {} تنظیم نشده است. {}",
                cfg.broker.display_name_fa(),
                cfg.broker.auth_notes_fa()
            )));
        }
        Ok(chosen.to_string())
    }

    fn effective_web_login_base(cfg: &BrokerEndpointConfig) -> Result<String, BrokerError> {
        let base_trimmed = cfg.base_url.trim().trim_end_matches('/');
        let default_base = cfg.broker.default_base_url().trim_end_matches('/');
        let default_web = cfg.broker.default_web_login_url().trim_end_matches('/');
        let cfg_web = cfg
            .web_login_url
            .as_deref()
            .map(|s| s.trim().trim_end_matches('/'))
            .filter(|s| !s.is_empty());

        let chosen = if base_trimmed.is_empty() {
            cfg_web.unwrap_or("")
        } else if base_trimmed == default_base {
            cfg_web.unwrap_or(base_trimmed)
        } else if let Some(web) = cfg_web {
            if web != default_web {
                web
            } else {
                base_trimmed
            }
        } else {
            base_trimmed
        };

        if chosen.is_empty() {
            return Err(BrokerError::AuthFailed(format!(
                "آدرس ورود تحت وب کارگزاری {} تنظیم نشده است. {}",
                cfg.broker.display_name_fa(),
                cfg.broker.auth_notes_fa()
            )));
        }
        Ok(chosen.to_string())
    }

    fn effective_tadbir_login_path(cfg: &BrokerEndpointConfig) -> &str {
        let p = cfg.login_path.trim();
        if p.is_empty() || p == "/api/v1/auth/login" {
            "/Web/V2/Authenticate/Login"
        } else {
            p
        }
    }

    fn effective_tadbir_captcha_path(cfg: &BrokerEndpointConfig) -> &str {
        let p = cfg.captcha_path.trim();
        if p.is_empty() {
            "/Web/V1/Authenticate/GetCaptchaImage/Captcha"
        } else {
            p
        }
    }

    fn effective_tadbir_otp_path(cfg: &BrokerEndpointConfig) -> &str {
        let p = cfg.otp_path.trim();
        if p.is_empty() {
            "/Web/V2/Authenticate/CheckOTP"
        } else {
            p
        }
    }

    fn effective_tadbir_set_cookie_path(cfg: &BrokerEndpointConfig) -> &str {
        let p = cfg.set_cookie_path.trim();
        if p.is_empty() {
            "/Account/SetCookie"
        } else {
            p
        }
    }

    fn strip_data_uri_prefix(raw: &str) -> String {
        let trimmed = raw.trim();
        if trimmed.to_ascii_lowercase().starts_with("data:") {
            if let Some((_, b64)) = trimmed.split_once(',') {
                return b64.trim().to_string();
            }
        }
        trimmed.to_string()
    }

    fn collect_set_cookies(headers: &header::HeaderMap, jar: &mut Vec<(String, String)>) {
        for val in headers.get_all(header::SET_COOKIE) {
            if let Ok(raw) = val.to_str() {
                let first_pair = raw.split(';').next().unwrap_or("").trim();
                if let Some((name, value)) = first_pair.split_once('=') {
                    let name = name.trim();
                    let value = value.trim();
                    if !name.is_empty() {
                        if let Some(existing) = jar.iter_mut().find(|(k, _)| k == name) {
                            existing.1 = value.to_string();
                        } else {
                            jar.push((name.to_string(), value.to_string()));
                        }
                    }
                }
            }
        }
    }

    fn format_cookie_header(jar: &[(String, String)]) -> Option<String> {
        if jar.is_empty() {
            None
        } else {
            let joined: Vec<String> = jar.iter().map(|(k, v)| format!("{k}={v}")).collect();
            Some(joined.join("; "))
        }
    }

    fn is_browser_only_spa(kind: BrokerKind) -> bool {
        matches!(kind, BrokerKind::BidarTrader)
    }

    fn is_html_response(content_type: Option<&str>, body: &str) -> bool {
        if let Some(ct) = content_type {
            let lower = ct.to_ascii_lowercase();
            if lower.contains("text/html") || lower.contains("application/xhtml") {
                return true;
            }
        }
        let trimmed = body.trim_start();
        let lower_prefix: String = trimmed.chars().take(32).collect::<String>().to_ascii_lowercase();
        lower_prefix.starts_with("<!doctype")
            || lower_prefix.starts_with("<html")
            || lower_prefix.starts_with("<head")
            || lower_prefix.starts_with("<body")
    }

    fn extract_html_title(body: &str) -> Option<String> {
        let lower = body.to_ascii_lowercase();
        let start_tag = lower.find("<title")?;
        let gt_offset = lower[start_tag..].find('>')?;
        let content_start = start_tag + gt_offset + 1;
        let end_rel = lower[content_start..].find("</title>")?;
        let raw_title = body.get(content_start..content_start + end_rel)?.trim();
        let collapsed: String = raw_title.split_whitespace().collect::<Vec<_>>().join(" ");
        if collapsed.is_empty() {
            None
        } else {
            Some(collapsed)
        }
    }

    fn strip_html_tags(body: &str) -> String {
        let mut out = String::with_capacity(body.len().min(512));
        let mut in_tag = false;
        for ch in body.chars() {
            match ch {
                '<' => in_tag = true,
                '>' => {
                    in_tag = false;
                    out.push(' ');
                }
                _ if !in_tag => out.push(ch),
                _ => {}
            }
            if out.chars().count() >= 512 {
                break;
            }
        }
        out.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn clean_excerpt(body: &str, max_chars: usize) -> String {
        let title = Self::extract_html_title(body);
        let plain = Self::strip_html_tags(body);
        let combined = match title {
            Some(t) if !plain.is_empty() && plain != t => format!("{t}: {plain}"),
            Some(t) => t,
            None => plain,
        };
        combined.chars().take(max_chars).collect()
    }

    fn format_http_diagnostic(
        kind: BrokerKind,
        url: &str,
        status: StatusCode,
        content_type: Option<&str>,
        body: &str,
    ) -> String {
        let ct = content_type.unwrap_or("نامشخص");
        let excerpt = Self::clean_excerpt(body, 160);
        let mut msg = format!("HTTP {} از {} (نوع پاسخ: {})", status.as_u16(), url, ct);
        if !excerpt.is_empty() {
            msg.push_str(&format!(" — {excerpt}"));
        }
        if Self::is_browser_only_spa(kind) {
            msg.push_str(
                " | راهنما: این کارگزاری دارای ورود تحت وب SPA است؛ در صورت خطا از دکمه «ورود جایگزین (مرورگر)» در تنظیمات استفاده کنید.",
            );
        } else if kind.requires_custom_portal_url() {
            msg.push_str(
                " | راهنما: لطفا آدرس دقیق پرتال کارگزاری خود را در تنظیمات کارگزاری وارد کنید.",
            );
        } else {
            msg.push_str(&format!(" | {}", kind.auth_notes_fa()));
        }
        msg
    }

    fn extract_explicit_success(v: &Value) -> Option<bool> {
        let keys = [
            "success",
            "IsSuccessfull",
            "isSuccessfull",
            "isSuccessful",
            "isSuccess",
            "succeeded",
            "ok",
        ];
        for k in keys {
            if let Some(b) = v.get(k).and_then(|x| x.as_bool()) {
                return Some(b);
            }
        }
        for wrapper in ["data", "Data", "result", "Result"] {
            if let Some(sub) = v.get(wrapper) {
                if let Some(found) = Self::extract_explicit_success(sub) {
                    return Some(found);
                }
            }
        }
        None
    }

    fn extract_order_id(v: &Value) -> Option<String> {
        let keys = ["order_id", "orderId", "OrderId", "id", "Id"];
        for k in keys {
            if let Some(val) = v.get(k) {
                if let Some(s) = val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    return Some(s.to_string());
                }
                if let Some(n) = val.as_i64() {
                    return Some(n.to_string());
                }
            }
        }
        for wrapper in ["data", "Data", "result", "Result"] {
            if let Some(sub) = v.get(wrapper) {
                if let Some(found) = Self::extract_order_id(sub) {
                    return Some(found);
                }
            }
        }
        None
    }

    fn extract_message(v: &Value) -> Option<String> {
        let keys = [
            "MessageDesc",
            "messageDesc",
            "message",
            "Message",
            "error",
            "ErrorMessage",
        ];
        for k in keys {
            if let Some(s) = v.get(k).and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                return Some(s.to_string());
            }
        }
        for wrapper in ["data", "Data", "result", "Result"] {
            if let Some(sub) = v.get(wrapper) {
                if let Some(found) = Self::extract_message(sub) {
                    return Some(found);
                }
            }
        }
        None
    }

    fn parse_custom_header(raw: &str) -> Option<(&str, &str)> {
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("bearer ")
            || lower.starts_with("basicauthentication ")
            || lower.starts_with("basic ")
        {
            return None;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim();
            if !key.is_empty()
                && !key.contains(' ')
                && !key.eq_ignore_ascii_case("http")
                && !key.eq_ignore_ascii_case("https")
            {
                return Some((key, v.trim()));
            }
        }
        None
    }

    fn merge_cookie_headers(primary: Option<&str>, secondary: Option<&str>) -> Option<String> {
        let mut pairs: Vec<(String, String)> = Vec::new();
        for raw in [primary, secondary].into_iter().flatten() {
            for part in raw.split(';') {
                let trimmed = part.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Some((k, v)) = trimmed.split_once('=') {
                    let name = k.trim();
                    if name.is_empty() {
                        continue;
                    }
                    let pair = format!("{name}={}", v.trim());
                    if let Some(existing) = pairs.iter_mut().find(|(ek, _)| ek == name) {
                        existing.1 = pair;
                    } else {
                        pairs.push((name.to_string(), pair));
                    }
                } else if !pairs.iter().any(|(_, ev)| ev == trimmed) {
                    pairs.push((String::new(), trimmed.to_string()));
                }
            }
        }
        if pairs.is_empty() {
            None
        } else {
            Some(
                pairs
                    .into_iter()
                    .map(|(_, p)| p)
                    .collect::<Vec<_>>()
                    .join("; "),
            )
        }
    }

    fn attach_token_header(
        req: reqwest::RequestBuilder,
        protocol: BrokerProtocol,
        raw: &str,
        allow_header_split: bool,
    ) -> reqwest::RequestBuilder {
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("bearer ")
            || lower.starts_with("basicauthentication ")
            || lower.starts_with("basic ")
        {
            return req.header("Authorization", trimmed);
        }
        if allow_header_split {
            if let Some((key, val)) = Self::parse_custom_header(trimmed) {
                return req.header(key, val);
            }
        }
        match protocol {
            BrokerProtocol::TadbirOnlinePlus => {
                req.header("Authorization", format!("BasicAuthentication {trimmed}"))
            }
            _ => req.bearer_auth(trimmed),
        }
    }

    fn apply_auth(
        &self,
        mut req: reqwest::RequestBuilder,
        cfg: &BrokerEndpointConfig,
        session: &SessionState,
    ) -> reqwest::RequestBuilder {
        let origin_base = Self::effective_web_login_base(cfg)
            .ok()
            .or_else(|| Self::effective_api_base(cfg).ok())
            .unwrap_or_else(|| cfg.base_url.trim_end_matches('/').to_string());
        if !origin_base.is_empty() {
            req = req
                .header("Origin", &origin_base)
                .header("Referer", format!("{origin_base}/"));
        }

        if cfg.protocol == BrokerProtocol::TadbirOnlinePlus {
            req = req.header("X-Requested-With", "XMLHttpRequest");
        } else if cfg.protocol == BrokerProtocol::MofidEasyTrader {
            req = req
                .header("Accept", "application/json, text/plain, */*")
                .header("Accept-language", "fa");
        }

        let active_token = session.token.trim();
        let has_live_bearer = !active_token.is_empty() && !active_token.starts_with("dry-token-");

        // Mofid EasyTrader's api-mts.orbis.easytrader.ir uses pure Bearer JWT without withCredentials;
        // forwarding login.emofid.com's SSO/F5 cookies across domains triggers F5 WAF 403.
        let base_cookie = if cfg.protocol == BrokerProtocol::MofidEasyTrader && has_live_bearer {
            cfg.cookie_header.as_deref().filter(|s| !s.trim().is_empty())
        } else {
            session
                .cookie_header
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| cfg.cookie_header.as_deref().filter(|s| !s.trim().is_empty()))
        };

        let custom_auth = cfg
            .custom_auth_header
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let custom_cookie = custom_auth.and_then(|raw| {
            Self::parse_custom_header(raw)
                .and_then(|(k, v)| k.eq_ignore_ascii_case("cookie").then_some(v))
        });

        if let Some(merged_cookie) = Self::merge_cookie_headers(base_cookie, custom_cookie) {
            req = req.header("Cookie", merged_cookie);
        }

        let active_token = session.token.trim();
        if !active_token.is_empty() && !active_token.starts_with("dry-token-") {
            if cfg.protocol == BrokerProtocol::AgahAsa {
                if let Some((oidc_tok, user_id)) = self
                    .agah_auth_meta
                    .read()
                    .ok()
                    .and_then(|g| g.get(active_token).cloned())
                {
                    req = req.header("Authorizationoidc", format!("Bearer {oidc_tok}"));
                    if let Some(uid) = user_id {
                        req = req.header("UserIdentifier", uid);
                    }
                }
            }
            return Self::attach_token_header(req, cfg.protocol, active_token, false);
        }

        if let Some(custom) = custom_auth {
            if custom_cookie.is_none() {
                return Self::attach_token_header(req, cfg.protocol, custom, true);
            }
        }

        req
    }

    fn get_pending_challenge(&self, account_id: &str) -> Option<PendingLoginChallenge> {
        let guard = self.pending_challenges.read().ok()?;
        let item = guard.get(account_id)?;
        if item.created_at().elapsed() <= CHALLENGE_TTL {
            Some(item.clone())
        } else {
            None
        }
    }

    fn set_pending_challenge(&self, account_id: &str, challenge: PendingLoginChallenge) {
        if let Ok(mut guard) = self.pending_challenges.write() {
            guard.insert(account_id.to_string(), challenge);
        }
    }

    fn clear_pending_challenge(&self, account_id: &str) {
        if let Ok(mut guard) = self.pending_challenges.write() {
            guard.remove(account_id);
        }
        if let Ok(mut guard) = self.otp_forms.write() {
            guard.remove(account_id);
        }
    }

    /// Captures the OTP page's full form (for faithful replay) and saves a redacted copy for diagnostics.
    fn remember_otp_form(&self, account_id: &str, page_url: &str, html: &str) {
        let template = build_otp_form_template(html);
        if let Ok(mut guard) = self.otp_forms.write() {
            if template.is_empty() {
                guard.remove(account_id);
            } else {
                guard.insert(account_id.to_string(), template);
            }
        }
        let _ = save_login_debug_html(self.kind, "otp_page", page_url, 200, html);
    }

    fn otp_form_template(&self, account_id: &str) -> Option<Vec<(String, String)>> {
        self.otp_forms
            .read()
            .ok()
            .and_then(|g| g.get(account_id).cloned())
            .filter(|t| !t.is_empty())
    }

    async fn fetch_tadbir_captcha_internal(
        &self,
        api_base: &str,
        cfg: &BrokerEndpointConfig,
        cookies: &mut Vec<(String, String)>,
    ) -> Result<(String, String), BrokerError> {
        let captcha_url = Self::join_url(api_base, Self::effective_tadbir_captcha_path(cfg));
        let mut req = self
            .client
            .get(&captcha_url)
            .header("Origin", api_base)
            .header("Referer", format!("{api_base}/"))
            .header("X-Requested-With", "XMLHttpRequest");
        if let Some(cookie_str) = Self::format_cookie_header(cookies) {
            req = req.header("Cookie", cookie_str);
        }

        let resp = req.send().await.map_err(|err| {
            BrokerError::AuthFailed(format!(
                "خطا در دریافت کپچا از {captcha_url}: {err} — {}",
                self.kind.auth_notes_fa()
            ))
        })?;
        let status = resp.status();
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        Self::collect_set_cookies(resp.headers(), cookies);
        let body = resp.text().await.unwrap_or_default();

        if !status.is_success() || Self::is_html_response(ct.as_deref(), &body) {
            return Err(BrokerError::AuthFailed(Self::format_http_diagnostic(
                self.kind,
                &captcha_url,
                status,
                ct.as_deref(),
                &body,
            )));
        }

        let env: TadbirEnvelope<TadbirCaptchaData> = serde_json::from_str(&body).map_err(|e| {
            BrokerError::Protocol(format!(
                "پاسخ غیرمنتظره دریافت کپچا از {captcha_url}: {e}"
            ))
        })?;
        if env.is_successful == Some(false) {
            return Err(BrokerError::AuthFailed(
                env.message_desc
                    .unwrap_or_else(|| "دریافت تصویر کپچا از سرور تدبیر ناموفق بود".into()),
            ));
        }
        let data = env.data.ok_or_else(|| {
            BrokerError::Protocol(format!("فیلد Data در پاسخ کپچای {captcha_url} وجود ندارد"))
        })?;
        let raw_img = data.captcha.unwrap_or_default();
        let key = data.captcha_key.unwrap_or_default();
        if raw_img.trim().is_empty() || key.trim().is_empty() {
            return Err(BrokerError::Protocol(
                "اطلاعات کپچا یا CaptchaKey از سرور تدبیر خالی است".into(),
            ));
        }
        Ok((Self::strip_data_uri_prefix(&raw_img), key))
    }

    async fn complete_tadbir_set_cookie(
        &self,
        web_base: &str,
        cfg: &BrokerEndpointConfig,
        account: &Account,
        data: &TadbirLoginData,
        token: &str,
        cookies: &mut Vec<(String, String)>,
    ) -> Result<SessionState, BrokerError> {
        let set_cookie_url = Self::join_url(web_base, Self::effective_tadbir_set_cookie_path(cfg));
        let mut req = self
            .no_redirect_client
            .post(&set_cookie_url)
            .header("Origin", web_base)
            .header("Referer", format!("{web_base}/"))
            .header("Content-Type", "application/json")
            .json(&json!({
                "UserName": data.user_name.as_deref().unwrap_or(&account.username),
                "Token": token,
                "MustChangePasswordPeriodic": data.must_change_password_periodic.unwrap_or(false),
            }));
        if let Some(cookie_str) = Self::format_cookie_header(cookies) {
            req = req.header("Cookie", cookie_str);
        }

        if let Ok(resp) = req.send().await {
            let status = resp.status();
            Self::collect_set_cookies(resp.headers(), cookies);
            if status.is_server_error() {
                let ct = resp
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                let body = resp.text().await.unwrap_or_default();
                return Err(BrokerError::Protocol(Self::format_http_diagnostic(
                    self.kind,
                    &set_cookie_url,
                    status,
                    ct.as_deref(),
                    &body,
                )));
            }
        }

        self.clear_pending_challenge(&account.id);
        Ok(SessionState {
            account_id: account.id.clone(),
            broker: self.kind,
            token: token.to_string(),
            cookie_header: Self::format_cookie_header(cookies),
            buying_power: account.buying_power,
            bourse_code: account.bourse_code.clone(),
            logged_in_at: Utc::now(),
            dry_run: false,
        })
    }

    async fn login_tadbir(
        &self,
        account: &Account,
        cfg: &BrokerEndpointConfig,
        manual_captcha: Option<&str>,
    ) -> Result<SessionState, BrokerError> {
        let api_base = Self::effective_api_base(cfg)?;
        let web_base = Self::effective_web_login_base(cfg)?;
        let manual_captcha = manual_captcha.map(str::trim).filter(|s| !s.is_empty());

        let pending = self.get_pending_challenge(&account.id);
        let (mut cookies, mut captcha_key) = match &pending {
            Some(PendingLoginChallenge::Tadbir {
                cookies,
                captcha_key,
                ..
            }) => (cookies.clone(), captcha_key.clone()),
            _ => (Vec::new(), None),
        };

        if manual_captcha.is_none() {
            let failed_ip_url =
                Self::join_url(&api_base, "/Web/V2/Authenticate/GetFailedLoginIpAddress");
            let mut req = self
                .client
                .get(&failed_ip_url)
                .header("Origin", &api_base)
                .header("Referer", format!("{api_base}/"))
                .header("X-Requested-With", "XMLHttpRequest");
            if let Some(cookie_str) = Self::format_cookie_header(&cookies) {
                req = req.header("Cookie", cookie_str);
            }
            if let Ok(resp) = req.send().await {
                let status = resp.status();
                let ct = resp
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                Self::collect_set_cookies(resp.headers(), &mut cookies);
                let body = resp.text().await.unwrap_or_default();
                if status.is_success() && !Self::is_html_response(ct.as_deref(), &body) {
                    if let Ok(env) = serde_json::from_str::<TadbirEnvelope<bool>>(&body) {
                        if env.data == Some(true) {
                            let (img, ck) = self
                                .fetch_tadbir_captcha_internal(&api_base, cfg, &mut cookies)
                                .await?;
                            self.set_pending_challenge(
                                &account.id,
                                PendingLoginChallenge::Tadbir {
                                    captcha_key: Some(ck),
                                    otp_guid: None,
                                    contact_point: None,
                                    cookies,
                                    created_at: Instant::now(),
                                },
                            );
                            return Err(BrokerError::CaptchaRequired {
                                captcha_image_base64: Some(img),
                                detail: "برای ورود به کارگزاری لطفا کد امنیتی (کپچا) را وارد کنید".into(),
                            });
                        }
                    }
                }
            }
        } else if captcha_key.is_none() {
            let (img, ck) = self
                .fetch_tadbir_captcha_internal(&api_base, cfg, &mut cookies)
                .await?;
            self.set_pending_challenge(
                &account.id,
                PendingLoginChallenge::Tadbir {
                    captcha_key: Some(ck),
                    otp_guid: None,
                    contact_point: None,
                    cookies,
                    created_at: Instant::now(),
                },
            );
            return Err(BrokerError::CaptchaRequired {
                captcha_image_base64: Some(img),
                detail: "کد امنیتی قبلی منقضی شده است؛ لطفا کد جدید را وارد کنید".into(),
            });
        }

        let login_url = Self::join_url(&api_base, Self::effective_tadbir_login_path(cfg));
        let mut payload = json!({
            "UserName": account.username,
            "Password": account.password,
        });
        if let (Some(cap), Some(ck)) = (manual_captcha, captcha_key.as_deref()) {
            payload["Captcha"] = json!(cap);
            payload["CaptchaKey"] = json!(ck);
        }

        let mut req = self
            .client
            .post(&login_url)
            .header("Origin", &api_base)
            .header("Referer", format!("{api_base}/"))
            .header("X-Requested-With", "XMLHttpRequest")
            .json(&payload);
        if let Some(cookie_str) = Self::format_cookie_header(&cookies) {
            req = req.header("Cookie", cookie_str);
        }

        let resp = req.send().await.map_err(|err| {
            BrokerError::AuthFailed(format!(
                "خطا در اتصال به {login_url}: {err} — {}",
                self.kind.auth_notes_fa()
            ))
        })?;
        let status = resp.status();
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        Self::collect_set_cookies(resp.headers(), &mut cookies);
        let body = resp.text().await.unwrap_or_default();

        if !status.is_success() || Self::is_html_response(ct.as_deref(), &body) {
            return Err(BrokerError::AuthFailed(Self::format_http_diagnostic(
                self.kind,
                &login_url,
                status,
                ct.as_deref(),
                &body,
            )));
        }

        let env: TadbirEnvelope<TadbirLoginData> = serde_json::from_str(&body).map_err(|e| {
            BrokerError::Protocol(format!(
                "پاسخ غیرJSON از {login_url}: {e} — {}",
                Self::clean_excerpt(&body, 140)
            ))
        })?;

        if env.is_successful == Some(false) || env.data.is_none() {
            let detail = env
                .message_desc
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "ورود در سرور تدبیر ناموفق بود".into());
            let lower_detail = detail.to_ascii_lowercase();
            let is_captcha_challenge = lower_detail.contains("captcha")
                || detail.contains("کپچا")
                || detail.contains("کد امنیتی")
                || detail.contains("تصویر امنیتی");
            if is_captcha_challenge {
                if let Ok((img, new_ck)) = self
                    .fetch_tadbir_captcha_internal(&api_base, cfg, &mut cookies)
                    .await
                {
                    self.set_pending_challenge(
                        &account.id,
                        PendingLoginChallenge::Tadbir {
                            captcha_key: Some(new_ck),
                            otp_guid: None,
                            contact_point: None,
                            cookies,
                            created_at: Instant::now(),
                        },
                    );
                    return Err(BrokerError::CaptchaRequired {
                        captcha_image_base64: Some(img),
                        detail,
                    });
                }
            }
            return Err(BrokerError::AuthFailed(format!(
                "{detail} (آدرس: {login_url})"
            )));
        }

        let data = env.data.expect("checked above");
        if data.must_change_password == Some(true) {
            return Err(BrokerError::AuthFailed(
                "کارگزاری تغییر کلمه عبور اجباری درخواست کرده است؛ لطفا از «ورود واقعی (مرورگر)» استفاده کنید.".into(),
            ));
        }

        let token = data
            .token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| BrokerError::AuthFailed("توکن نشست در پاسخ ورود تدبیر یافت نشد".into()))?
            .to_string();

        let active_sms = data.active_sms.unwrap_or(false);
        let active_otp = data.active_otp.unwrap_or(false);
        if active_sms || active_otp {
            let contact_point = if active_sms { "activesms" } else { "activeotp" };
            if active_otp && captcha_key.is_none() {
                if let Ok((_, silent_ck)) = self
                    .fetch_tadbir_captcha_internal(&api_base, cfg, &mut cookies)
                    .await
                {
                    captcha_key = Some(silent_ck);
                }
            }
            let dest = data.phone_number.clone();
            let detail = match dest.as_deref() {
                Some(phone) if !phone.trim().is_empty() => {
                    format!("کد تایید دو مرحله‌ای به {phone} ارسال شد")
                }
                _ => "لطفا کد تایید دو مرحله‌ای (OTP/پیامک) را وارد کنید".to_string(),
            };
            self.set_pending_challenge(
                &account.id,
                PendingLoginChallenge::Tadbir {
                    captcha_key,
                    otp_guid: Some(token),
                    contact_point: Some(contact_point.to_string()),
                    cookies,
                    created_at: Instant::now(),
                },
            );
            return Err(BrokerError::OtpRequired {
                contact_point: contact_point.to_string(),
                destination: dest,
                detail,
            });
        }

        self.complete_tadbir_set_cookie(&web_base, cfg, account, &data, &token, &mut cookies)
            .await
    }

    fn custom_non_default<'a>(candidate: Option<&'a str>, default_val: &str) -> Option<String> {
        let trimmed = candidate.map(str::trim).unwrap_or("").trim_end_matches('/');
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(default_val.trim_end_matches('/')) {
            None
        } else {
            Some(trimmed.to_string())
        }
    }

    fn oidc_authority_for(cfg: &BrokerEndpointConfig, default_authority: &str) -> String {
        Self::custom_non_default(
            cfg.web_login_url.as_deref(),
            cfg.broker.default_web_login_url(),
        )
        .or_else(|| {
            Self::custom_non_default(Some(cfg.base_url.as_str()), cfg.broker.default_base_url())
        })
        .unwrap_or_else(|| default_authority.trim_end_matches('/').to_string())
    }

    fn oidc_redirect_uri_for(
        cfg: &BrokerEndpointConfig,
        default_redirect: &str,
        callback_suffix: &str,
    ) -> String {
        if let Some(custom_base) =
            Self::custom_non_default(Some(cfg.base_url.as_str()), cfg.broker.default_base_url())
        {
            if callback_suffix.is_empty() {
                custom_base
            } else {
                format!("{custom_base}{callback_suffix}")
            }
        } else {
            default_redirect.to_string()
        }
    }

    async fn fetch_image_base64(
        &self,
        img_url: &str,
        referer: &str,
        cookies: &mut Vec<(String, String)>,
    ) -> Result<String, BrokerError> {
        let mut req = self.client.get(img_url).header("Referer", referer);
        if let Some(c) = Self::format_cookie_header(cookies) {
            req = req.header("Cookie", c);
        }
        let resp = req.send().await.map_err(|e| {
            BrokerError::AuthFailed(format!("خطا در دریافت تصویر کپچا از {img_url}: {e}"))
        })?;
        let status = resp.status();
        Self::collect_set_cookies(resp.headers(), cookies);
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let bytes = resp.bytes().await.map_err(|e| {
            BrokerError::Protocol(format!("خطا در خواندن تصویر کپچا از {img_url}: {e}"))
        })?;
        if !status.is_success() {
            return Err(BrokerError::AuthFailed(format!(
                "دریافت تصویر کپچا ناموفق بود (HTTP {} از {img_url})",
                status.as_u16()
            )));
        }
        if let Some(ct_str) = ct.as_deref() {
            if ct_str.to_ascii_lowercase().contains("application/json") {
                if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                    if let Some(b64) = v
                        .get("base64")
                        .or_else(|| v.get("image"))
                        .and_then(|x| x.as_str())
                    {
                        return Ok(Self::strip_data_uri_prefix(b64));
                    }
                }
            }
        }
        Ok(B64_STD.encode(&bytes))
    }

    async fn follow_redirects_for_html_or_code(
        &self,
        start_url: &str,
        authority: &str,
        cookies: &mut Vec<(String, String)>,
    ) -> Result<(String, Option<String>, Option<String>), BrokerError> {
        let mut current = start_url.to_string();
        for _ in 0..8 {
            let mut req = self
                .no_redirect_client
                .get(&current)
                .header(
                    "Accept",
                    "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
                )
                .header("Accept-Language", "fa-IR,fa;q=0.9,en-US;q=0.8,en;q=0.7")
                .header("Referer", format!("{authority}/"));
            if let Some(c) = Self::format_cookie_header(cookies) {
                req = req.header("Cookie", c);
            }
            let resp = req.send().await.map_err(|e| {
                BrokerError::AuthFailed(format!(
                    "خطا در اتصال به {current}: {e} — {}",
                    self.kind.auth_notes_fa()
                ))
            })?;
            let status = resp.status();
            let ct = resp
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let loc = resp
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            Self::collect_set_cookies(resp.headers(), cookies);

            if status.is_redirection() {
                if let Some(loc_raw) = loc {
                    let next_url = resolve_relative_url(&current, &loc_raw);
                    if let Some(code) = extract_query_param(&next_url, "code") {
                        return Ok((next_url, None, Some(code)));
                    }
                    current = next_url;
                    continue;
                }
            }

            let body = resp.text().await.unwrap_or_default();
            if !status.is_success() {
                return Err(BrokerError::AuthFailed(Self::format_http_diagnostic(
                    self.kind,
                    &current,
                    status,
                    ct.as_deref(),
                    &body,
                )));
            }
            return Ok((current, Some(body), None));
        }
        Err(BrokerError::Protocol(format!(
            "تعداد ریدایرکت‌های ورود از حد مجاز فراتر رفت ({current})"
        )))
    }

    async fn exchange_oidc_code(
        &self,
        authority: &str,
        client_id: &str,
        code: &str,
        redirect_uri: &str,
        code_verifier: &str,
        cookies: &[(String, String)],
    ) -> Result<String, BrokerError> {
        let token_url = Self::join_url(authority, "/connect/token");
        let form = [
            ("grant_type", "authorization_code"),
            ("client_id", client_id),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("code_verifier", code_verifier),
        ];
        let mut req = self
            .client
            .post(&token_url)
            .header("Origin", authority)
            .header("Referer", format!("{authority}/"))
            .form(&form);
        if let Some(c) = Self::format_cookie_header(cookies) {
            req = req.header("Cookie", c);
        }
        let resp = req.send().await.map_err(|e| {
            BrokerError::AuthFailed(format!("خطا در دریافت توکن OIDC از {token_url}: {e}"))
        })?;
        let status = resp.status();
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(BrokerError::AuthFailed(Self::format_http_diagnostic(
                self.kind,
                &token_url,
                status,
                ct.as_deref(),
                &body,
            )));
        }
        let val: Value = serde_json::from_str(&body).map_err(|e| {
            BrokerError::Protocol(format!(
                "پاسخ غیرJSON در دریافت توکن OIDC از {token_url}: {e} — {}",
                Self::clean_excerpt(&body, 140)
            ))
        })?;
        val.get("access_token")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .ok_or_else(|| {
                BrokerError::AuthFailed(format!(
                    "فیلد access_token در پاسخ {token_url} یافت نشد: {}",
                    Self::clean_excerpt(&body, 140)
                ))
            })
    }

    /// POSTs JSON to an Agah TSE-online API endpoint exactly like the official web client
    /// (`Authorizationoidc: Bearer <oidc_token>` added by its HTTP interceptor).
    async fn agah_api_post(
        &self,
        cfg: &BrokerEndpointConfig,
        url: &str,
        oidc_access_token: &str,
        cookie_header: Option<&str>,
        payload: &Value,
    ) -> Result<Value, BrokerError> {
        let api_base = Self::effective_api_base(cfg)?;
        let origin_base = Self::effective_web_login_base(cfg).unwrap_or_else(|_| api_base.clone());

        let mut req = self
            .client
            .post(url)
            .header("Accept", "application/json, text/plain, */*")
            .header("Accept-Language", "fa-IR,fa;q=0.9,en-US;q=0.8,en;q=0.7")
            .header("Origin", &origin_base)
            .header("Referer", format!("{origin_base}/"))
            .header("Authorizationoidc", format!("Bearer {oidc_access_token}"))
            .json(payload);
        if let Some(c) = cookie_header.map(str::trim).filter(|s| !s.is_empty()) {
            req = req.header("Cookie", c);
        }

        let resp = req.send().await.map_err(|e| {
            BrokerError::AuthFailed(format!("خطا در ارتباط با سرور آگاه ({url}): {e}"))
        })?;
        let status = resp.status();
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = resp.text().await.unwrap_or_default();

        if Self::is_html_response(ct.as_deref(), &body) {
            return Err(BrokerError::AuthFailed(if status.is_success() {
                format!("پاسخ HTML به جای JSON از {url} دریافت شد")
            } else {
                Self::format_http_diagnostic(self.kind, url, status, ct.as_deref(), &body)
            }));
        }
        match serde_json::from_str::<Value>(&body) {
            // Agah returns JSON envelopes ({errorCode, message}) even on HTTP 4xx — let caller read them.
            Ok(val) if val.get("errorCode").is_some() || status.is_success() => Ok(val),
            Ok(_) | Err(_) if !status.is_success() => Err(BrokerError::AuthFailed(
                Self::format_http_diagnostic(self.kind, url, status, ct.as_deref(), &body),
            )),
            Ok(val) => Ok(val),
            Err(e) => Err(BrokerError::Protocol(format!(
                "پاسخ غیرJSON از {url}: {e} — {}",
                Self::clean_excerpt(&body, 140)
            ))),
        }
    }

    /// Requests Agah's two-factor SMS (`POST /api/v1/users/sendLoginOtp {Identifier}`).
    async fn send_agah_tfa_otp(
        &self,
        cfg: &BrokerEndpointConfig,
        oidc_access_token: &str,
        cookie_header: Option<&str>,
        tfa_token: &str,
    ) -> Result<String, BrokerError> {
        let api_base = Self::effective_api_base(cfg)?;
        let url = Self::join_url(&api_base, "/api/v1/users/sendLoginOtp");
        let val = self
            .agah_api_post(
                cfg,
                &url,
                oidc_access_token,
                cookie_header,
                &json!({ "Identifier": tfa_token }),
            )
            .await?;
        let msg = val
            .get("message")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let ok = val.get("isSuccess").and_then(|v| v.as_bool()).unwrap_or(false)
            || matches!(val.get("errorCode").and_then(|v| v.as_i64()), Some(-1) | Some(0));
        if ok {
            Ok(msg.unwrap_or_else(|| {
                "رمز یکبار مصرف به شماره موبایل شما ارسال شد؛ کد پیامکی آگاه را وارد کنید".into()
            }))
        } else {
            Err(BrokerError::AuthFailed(msg.unwrap_or_else(|| {
                format!(
                    "ارسال پیامک تایید آگاه ناموفق بود: {}",
                    Self::clean_excerpt(&val.to_string(), 140)
                )
            })))
        }
    }

    async fn exchange_agah_oidc_session(
        &self,
        account: &Account,
        cfg: &BrokerEndpointConfig,
        oidc_access_token: &str,
        cookie_header: Option<&str>,
    ) -> Result<(String, Option<String>), BrokerError> {
        let api_base = Self::effective_api_base(cfg)?;
        let exchange_url = Self::join_url(&api_base, "/api/v1/users/oidc-authenticate");
        let val = self
            .agah_api_post(
                cfg,
                &exchange_url,
                oidc_access_token,
                cookie_header,
                &json!({ "clientKey": AGAH_CLIENT_KEY }),
            )
            .await?;
        self.handle_agah_login_response(
            account,
            cfg,
            &exchange_url,
            oidc_access_token,
            cookie_header,
            &val,
        )
        .await
    }

    /// Mirrors Agah web client's `handleLoginResponse` (used for both `oidc-authenticate`
    /// and `verifyTfaOtp`): `-1` = success, `3007` = SMS two-factor, `9003` = wrong SMS code.
    async fn handle_agah_login_response(
        &self,
        account: &Account,
        cfg: &BrokerEndpointConfig,
        exchange_url: &str,
        oidc_access_token: &str,
        cookie_header: Option<&str>,
        val: &Value,
    ) -> Result<(String, Option<String>), BrokerError> {
        let body = val.to_string();
        let msg = val
            .get("message")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if let Some(err_code) = val.get("errorCode") {
            let is_two_factor = err_code.as_i64() == Some(3007)
                || err_code
                    .as_str()
                    .map(|s| s.eq_ignore_ascii_case("TwoFactorLogin"))
                    .unwrap_or(false);
            if is_two_factor {
                let tfa_token = val
                    .get("data")
                    .and_then(|d| d.get("token").or_else(|| d.get("identifier")))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .ok_or_else(|| {
                        BrokerError::AuthFailed(
                            "آگاه ورود دو مرحله‌ای خواست اما شناسه تایید (data.token) را برنگرداند"
                                .into(),
                        )
                    })?;
                let sent = self
                    .send_agah_tfa_otp(cfg, oidc_access_token, cookie_header, &tfa_token)
                    .await;
                self.set_pending_challenge(
                    &account.id,
                    PendingLoginChallenge::AgahTfa {
                        oidc_token: oidc_access_token.to_string(),
                        tfa_token,
                        cookie_header: cookie_header.map(str::to_string),
                        cookies: Vec::new(),
                        created_at: Instant::now(),
                    },
                );
                return match sent {
                    Ok(detail) => Err(BrokerError::OtpRequired {
                        contact_point: "sms".into(),
                        destination: None,
                        detail,
                    }),
                    Err(e) => Err(BrokerError::AuthFailed(format!(
                        "ورود دو مرحله‌ای آگاه: {e}"
                    ))),
                };
            }
            let is_wrong_otp = err_code.as_i64() == Some(9003)
                || err_code
                    .as_str()
                    .map(|s| s.eq_ignore_ascii_case("WrongVerificationCode"))
                    .unwrap_or(false);
            if is_wrong_otp {
                return Err(BrokerError::AuthFailed(msg.unwrap_or_else(|| {
                    "کد پیامکی آگاه نادرست است؛ کد صحیح را دوباره وارد کنید".into()
                })));
            }
            let is_none = matches!(err_code.as_i64(), Some(-1) | Some(0))
                || err_code
                    .as_str()
                    .map(|s| s.eq_ignore_ascii_case("None") || s.is_empty())
                    .unwrap_or(false);
            if !is_none {
                return Err(BrokerError::AuthFailed(msg.unwrap_or_else(|| {
                    format!(
                        "خطای تبادل توکن آگاه ({exchange_url}): {}",
                        Self::clean_excerpt(&body, 140)
                    )
                })));
            }
        }

        let data = val.get("data").unwrap_or(val);
        let oms_token = data
            .get("accessToken")
            .or_else(|| data.get("token"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .ok_or_else(|| {
                BrokerError::AuthFailed(msg.unwrap_or_else(|| {
                    format!(
                        "فیلد data.accessToken در پاسخ {exchange_url} یافت نشد: {}",
                        Self::clean_excerpt(&body, 140)
                    )
                }))
            })?;
        let user_identifier = data
            .get("userIdentifier")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if let Ok(mut guard) = self.agah_auth_meta.write() {
            guard.insert(
                oms_token.clone(),
                (oidc_access_token.to_string(), user_identifier),
            );
        }
        let bourse_code = data
            .get("bourseCode")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        Ok((oms_token, bourse_code))
    }

    async fn fetch_agah_captcha_internal(
        &self,
        authority: &str,
        cookies: &mut Vec<(String, String)>,
    ) -> Result<(String, String), BrokerError> {
        let cap_url = Self::join_url(authority, "/Captcha/Captcha");
        let mut req = self
            .client
            .get(&cap_url)
            .header("Origin", authority)
            .header("Referer", format!("{authority}/Account/Login"));
        if let Some(c) = Self::format_cookie_header(cookies) {
            req = req.header("Cookie", c);
        }
        let resp = req.send().await.map_err(|e| {
            BrokerError::AuthFailed(format!("خطا در دریافت کپچای آگاه از {cap_url}: {e}"))
        })?;
        let status = resp.status();
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        Self::collect_set_cookies(resp.headers(), cookies);
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() || Self::is_html_response(ct.as_deref(), &body) {
            return Err(BrokerError::AuthFailed(Self::format_http_diagnostic(
                self.kind,
                &cap_url,
                status,
                ct.as_deref(),
                &body,
            )));
        }
        let val: Value = serde_json::from_str(&body).map_err(|e| {
            BrokerError::Protocol(format!("پاسخ نامعتبر کپچای آگاه از {cap_url}: {e}"))
        })?;
        let raw_img = val
            .get("base64")
            .or_else(|| val.get("image"))
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let cap_id = val
            .get("id")
            .and_then(|v| v.as_str().map(str::to_string).or_else(|| v.as_i64().map(|n| n.to_string())))
            .unwrap_or_default();
        if raw_img.trim().is_empty() {
            return Err(BrokerError::Protocol("تصویر کپچای آگاه خالی است".into()));
        }
        Ok((Self::strip_data_uri_prefix(raw_img), cap_id))
    }

    async fn fetch_farabi_captcha_internal(
        &self,
        authority: &str,
        cookies: &mut Vec<(String, String)>,
    ) -> Result<(String, String), BrokerError> {
        let cap_url = Self::join_url(authority, "/api/v1/captcha/image");
        let mut req = self
            .client
            .get(&cap_url)
            .header("Origin", authority)
            .header("Referer", format!("{authority}/Account/Login"));
        if let Some(c) = Self::format_cookie_header(cookies) {
            req = req.header("Cookie", c);
        }
        let resp = req.send().await.map_err(|e| {
            BrokerError::AuthFailed(format!("خطا در دریافت کپچای فارابی از {cap_url}: {e}"))
        })?;
        let status = resp.status();
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        Self::collect_set_cookies(resp.headers(), cookies);
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() || Self::is_html_response(ct.as_deref(), &body) {
            return Err(BrokerError::AuthFailed(Self::format_http_diagnostic(
                self.kind,
                &cap_url,
                status,
                ct.as_deref(),
                &body,
            )));
        }
        let val: Value = serde_json::from_str(&body).map_err(|e| {
            BrokerError::Protocol(format!("پاسخ نامعتبر کپچای فارابی از {cap_url}: {e}"))
        })?;
        let result = val.get("result").unwrap_or(&val);
        let img = result
            .get("image")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let cid = result
            .get("captchaId")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        if img.trim().is_empty() || cid.trim().is_empty() {
            return Err(BrokerError::Protocol(
                "تصویر یا شناسه کپچای فارابی خالی است".into(),
            ));
        }
        Ok((Self::strip_data_uri_prefix(img), cid.to_string()))
    }

    fn extract_jwt_str_claim(token: &str, claim: &str) -> Option<String> {
        let payload_b64 = token.split('.').nth(1)?;
        let bytes = B64_URL.decode(payload_b64).ok()?;
        let val: Value = serde_json::from_slice(&bytes).ok()?;
        val.get(claim)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }

    async fn activate_mofid_oidc_session(
        &self,
        account: &Account,
        cfg: &BrokerEndpointConfig,
        mut session: SessionState,
    ) -> SessionState {
        if session.bourse_code.is_none() {
            session.bourse_code = account
                .bourse_code
                .clone()
                .or_else(|| Self::extract_jwt_str_claim(&session.token, "customer_isin"));
        }
        if let Ok(api_base) = Self::effective_api_base(cfg) {
            let same_login_url = Self::join_url(&api_base, "/easy/api/account/same-login");
            let payload = json!({
                "uuid": Uuid::new_v4().to_string(),
                "appBuildNo": "63233",
                "width": 1920,
                "height": 1080,
                "devicePlatform": "Desktop",
                "platformInfo": BROWSER_USER_AGENT
            });
            let _ = self
                .apply_auth(self.client.post(&same_login_url), cfg, &session)
                .json(&payload)
                .send()
                .await;
        }
        session
    }

    async fn finalize_mofid_oidc_session(
        &self,
        account: &Account,
        cfg: &BrokerEndpointConfig,
        token: String,
        cookies: &[(String, String)],
    ) -> SessionState {
        let session = SessionState {
            account_id: account.id.clone(),
            broker: self.kind,
            token,
            cookie_header: Self::format_cookie_header(cookies),
            buying_power: account.buying_power,
            bourse_code: account.bourse_code.clone(),
            logged_in_at: Utc::now(),
            dry_run: false,
        };
        self.activate_mofid_oidc_session(account, cfg, session).await
    }

    async fn login_mofid_oidc(
        &self,
        account: &Account,
        cfg: &BrokerEndpointConfig,
        manual_captcha: Option<&str>,
    ) -> Result<SessionState, BrokerError> {
        let authority = Self::oidc_authority_for(cfg, "https://login.emofid.com");
        let redirect_uri = Self::oidc_redirect_uri_for(
            cfg,
            "https://d.easytrader.ir/auth-callback",
            "/auth-callback",
        );
        let manual_cap = manual_captcha.map(str::trim).filter(|s| !s.is_empty());

        let (
            code_verifier,
            form_action,
            verification_token,
            return_url,
            captcha_field,
            mut cookies,
        ) = if let (Some(_), Some(PendingLoginChallenge::MofidOidc {
            authority: p_auth,
            redirect_uri: _p_redir,
            code_verifier,
            form_action,
            verification_token,
            return_url,
            captcha_field,
            cookies,
            ..
        })) = (manual_cap, self.get_pending_challenge(&account.id))
        {
            if p_auth == authority {
                (
                    code_verifier,
                    form_action,
                    verification_token,
                    return_url,
                    captcha_field,
                    cookies,
                )
            } else {
                (String::new(), String::new(), String::new(), String::new(), None, Vec::new())
            }
        } else {
            (String::new(), String::new(), String::new(), String::new(), None, Vec::new())
        };

        let (code_verifier, form_action, verification_token, return_url, captcha_field, mut cookies) =
            if !code_verifier.is_empty() && !form_action.is_empty() {
                (
                    code_verifier,
                    form_action,
                    verification_token,
                    return_url,
                    captcha_field,
                    cookies,
                )
            } else {
                let (cv, cc, state) = generate_pkce_pair();
                let mut auth_url = Url::parse(&Self::join_url(&authority, "/connect/authorize"))
                    .map_err(|e| BrokerError::Protocol(format!("آدرس OIDC مفید نامعتبر: {e}")))?;
                auth_url
                    .query_pairs_mut()
                    .append_pair("client_id", "easy_pkce")
                    .append_pair("redirect_uri", &redirect_uri)
                    .append_pair("response_type", "code")
                    .append_pair("scope", "easy2_api mts_api openid profile login_delegation-api")
                    .append_pair("code_challenge", &cc)
                    .append_pair("code_challenge_method", "S256")
                    .append_pair("state", &state);

                let (login_page_url, html_opt, immediate_code) = self
                    .follow_redirects_for_html_or_code(auth_url.as_str(), &authority, &mut cookies)
                    .await?;
                if let Some(code) = immediate_code {
                    let token = self
                        .exchange_oidc_code(
                            &authority,
                            "easy_pkce",
                            &code,
                            &redirect_uri,
                            &cv,
                            &cookies,
                        )
                        .await?;
                    self.clear_pending_challenge(&account.id);
                    return Ok(self
                        .finalize_mofid_oidc_session(account, cfg, token, &cookies)
                        .await);
                }

                let html = html_opt.unwrap_or_default();
                let raw_action = extract_html_form_action(&html).unwrap_or_else(|| "/Login".into());
                let action_url = resolve_relative_url(&login_page_url, &raw_action);
                let rv_token =
                    extract_html_input_value(&html, "__RequestVerificationToken").unwrap_or_default();
                // Only send ReturnUrl in POST body if <form> actually contains an <input name="ReturnUrl">.
                // Mofid puts ReturnUrl solely in the form action query string, and F5 WAF rejects
                // an unwhitelisted duplicate ReturnUrl parameter in the form body.
                let ret_url = extract_html_input_value(&html, "ReturnUrl").unwrap_or_default();

                let mut detected_cap_field = None;
                if let Some((img_src, field_name)) = detect_captcha_img_in_html(&html) {
                    detected_cap_field = field_name.clone();
                    if manual_cap.is_none() {
                        let img_url = resolve_relative_url(&login_page_url, &img_src);
                        let img_b64 = self
                            .fetch_image_base64(&img_url, &login_page_url, &mut cookies)
                            .await?;
                        self.set_pending_challenge(
                            &account.id,
                            PendingLoginChallenge::MofidOidc {
                                authority: authority.clone(),
                                redirect_uri: redirect_uri.clone(),
                                code_verifier: cv,
                                form_action: action_url,
                                verification_token: rv_token,
                                return_url: ret_url,
                                captcha_image_url: Some(img_url),
                                captcha_field: field_name,
                                otp_action: None,
                                otp_field: None,
                                cookies,
                                created_at: Instant::now(),
                            },
                        );
                        return Err(BrokerError::CaptchaRequired {
                            captcha_image_base64: Some(img_b64),
                            detail: "لطفا کد امنیتی کارگزاری مفید را وارد کنید".into(),
                        });
                    }
                }

                (
                    cv,
                    action_url,
                    rv_token,
                    ret_url,
                    detected_cap_field,
                    cookies,
                )
            };

        let mut form: Vec<(String, String)> = vec![
            ("Username".into(), account.username.clone()),
            ("Password".into(), account.password.clone()),
            ("__RequestVerificationToken".into(), verification_token.clone()),
        ];
        if !return_url.is_empty() {
            form.push(("ReturnUrl".into(), return_url.clone()));
        }
        if let Some(cap) = manual_cap {
            let field = captcha_field.clone().unwrap_or_else(|| "Captcha".into());
            form.push((field, cap.to_string()));
        }

        let mut req = self
            .no_redirect_client
            .post(&form_action)
            .header(
                "Accept",
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            )
            .header("Accept-Language", "fa-IR,fa;q=0.9,en-US;q=0.8,en;q=0.7")
            .header("Origin", &authority)
            .header("Referer", &form_action)
            .form(&form);
        if let Some(c) = Self::format_cookie_header(&cookies) {
            req = req.header("Cookie", c);
        }

        let resp = req.send().await.map_err(|e| {
            BrokerError::AuthFailed(format!("خطا در ارسال فرم ورود مفید به {form_action}: {e}"))
        })?;
        let status = resp.status();
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let loc = resp
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        Self::collect_set_cookies(resp.headers(), &mut cookies);

        if status.is_redirection() {
            let Some(loc_raw) = loc else {
                return Err(BrokerError::Protocol("ریدایرکت بدون آدرس از صفحه ورود مفید".into()));
            };
            let next_url = resolve_relative_url(&form_action, &loc_raw);
            if let Some(code) = extract_query_param(&next_url, "code") {
                let token = self
                    .exchange_oidc_code(
                        &authority,
                        "easy_pkce",
                        &code,
                        &redirect_uri,
                        &code_verifier,
                        &cookies,
                    )
                    .await?;
                self.clear_pending_challenge(&account.id);
                return Ok(self
                    .finalize_mofid_oidc_session(account, cfg, token, &cookies)
                    .await);
            }

            let (landed_url, html_opt, code_opt) = self
                .follow_redirects_for_html_or_code(&next_url, &authority, &mut cookies)
                .await?;
            if let Some(code) = code_opt {
                let token = self
                    .exchange_oidc_code(
                        &authority,
                        "easy_pkce",
                        &code,
                        &redirect_uri,
                        &code_verifier,
                        &cookies,
                    )
                    .await?;
                self.clear_pending_challenge(&account.id);
                return Ok(self
                    .finalize_mofid_oidc_session(account, cfg, token, &cookies)
                    .await);
            }

            let html = html_opt.unwrap_or_default();
            let lower_landed = landed_url.to_ascii_lowercase();
            if let Some(otp_field) = detect_otp_input_name(&html)
                .or_else(|| is_otp_page(&html).then(|| "Code".to_string()))
                .or_else(|| {
                (lower_landed.contains("otp")
                    || lower_landed.contains("twofactor")
                    || lower_landed.contains("verify")
                    || lower_landed.contains("sms")
                    || lower_landed.contains("confirm"))
                .then(|| "Code".to_string())
            }) {
                self.remember_otp_form(&account.id, &landed_url, &html);
                let otp_action = extract_html_form_action(&html)
                    .map(|a| resolve_relative_url(&landed_url, &a))
                    .unwrap_or_else(|| landed_url.clone());
                let otp_rv = extract_html_input_value(&html, "__RequestVerificationToken")
                    .unwrap_or(verification_token);
                let otp_ret =
                    extract_html_input_value(&html, "ReturnUrl").unwrap_or(return_url);
                self.set_pending_challenge(
                    &account.id,
                    PendingLoginChallenge::MofidOidc {
                        authority,
                        redirect_uri,
                        code_verifier,
                        form_action: otp_action.clone(),
                        verification_token: otp_rv,
                        return_url: otp_ret,
                        captcha_image_url: None,
                        captcha_field: None,
                        otp_action: Some(otp_action),
                        otp_field: Some(otp_field),
                        cookies,
                        created_at: Instant::now(),
                    },
                );
                return Err(BrokerError::OtpRequired {
                    contact_point: "otp".into(),
                    destination: None,
                    detail: "کد تایید دو مرحله‌ای کارگزاری مفید را وارد کنید".into(),
                });
            }

            if let Some((img_src, field_name)) = detect_captcha_img_in_html(&html) {
                let img_url = resolve_relative_url(&landed_url, &img_src);
                let img_b64 = self
                    .fetch_image_base64(&img_url, &landed_url, &mut cookies)
                    .await?;
                let next_action = extract_html_form_action(&html)
                    .map(|a| resolve_relative_url(&landed_url, &a))
                    .unwrap_or(form_action);
                let next_rv = extract_html_input_value(&html, "__RequestVerificationToken")
                    .unwrap_or(verification_token);
                self.set_pending_challenge(
                    &account.id,
                    PendingLoginChallenge::MofidOidc {
                        authority,
                        redirect_uri,
                        code_verifier,
                        form_action: next_action,
                        verification_token: next_rv,
                        return_url,
                        captcha_image_url: Some(img_url),
                        captcha_field: field_name,
                        otp_action: None,
                        otp_field: None,
                        cookies,
                        created_at: Instant::now(),
                    },
                );
                return Err(BrokerError::CaptchaRequired {
                    captcha_image_base64: Some(img_b64),
                    detail: extract_html_error_fa(&html)
                        .unwrap_or_else(|| "لطفا کد امنیتی کارگزاری مفید را وارد کنید".into()),
                });
            }

            let err_msg = extract_html_error_fa(&html).unwrap_or_else(|| {
                let debug_path =
                    save_login_debug_html(self.kind, "login_response", &landed_url, 200, &html);
                let has_password_form = html.contains(r#"name="Password""#)
                    || html.contains(r#"name='Password'"#);
                if has_password_form {
                    match debug_path {
                        Some(path) => format!(
                            "سرور مفید دوباره صفحه ورود را برگرداند (بدون پیام خطای مشخص). لطفاً همین نام کاربری و رمز را مستقیماً در سایت d.easytrader.ir امتحان کنید؛ اگر آن‌جا هم وارد نشد رمز اشتباه است. فایل عیب‌یابی: {path}"
                        ),
                        None => "سرور مفید دوباره صفحه ورود را برگرداند (بدون پیام خطای مشخص). لطفاً همین نام کاربری و رمز را مستقیماً در سایت d.easytrader.ir امتحان کنید؛ اگر آن‌جا هم وارد نشد رمز اشتباه است.".into(),
                    }
                } else {
                    let path_note = debug_path
                        .map(|p| format!(" (فایل عیب‌یابی: {p})"))
                        .unwrap_or_default();
                    format!(
                        "ورود به مفید تکمیل نشد{path_note} — {}",
                        Self::clean_excerpt(&html, 140)
                    )
                }
            });
            return Err(BrokerError::AuthFailed(err_msg));
        }

        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(BrokerError::AuthFailed(Self::format_http_diagnostic(
                self.kind,
                &form_action,
                status,
                ct.as_deref(),
                &body,
            )));
        }

        if let Some(otp_field) = detect_otp_input_name(&body)
            .or_else(|| is_otp_page(&body).then(|| "Code".to_string()))
        {
            self.remember_otp_form(&account.id, &form_action, &body);
            let otp_action = extract_html_form_action(&body)
                .map(|a| resolve_relative_url(&form_action, &a))
                .unwrap_or(form_action.clone());
            let otp_rv = extract_html_input_value(&body, "__RequestVerificationToken")
                .unwrap_or(verification_token);
            let otp_ret = extract_html_input_value(&body, "ReturnUrl").unwrap_or(return_url);
            self.set_pending_challenge(
                &account.id,
                PendingLoginChallenge::MofidOidc {
                    authority,
                    redirect_uri,
                    code_verifier,
                    form_action: otp_action.clone(),
                    verification_token: otp_rv,
                    return_url: otp_ret,
                    captcha_image_url: None,
                    captcha_field: None,
                    otp_action: Some(otp_action),
                    otp_field: Some(otp_field),
                    cookies,
                    created_at: Instant::now(),
                },
            );
            return Err(BrokerError::OtpRequired {
                contact_point: "otp".into(),
                destination: None,
                detail: "کد تایید دو مرحله‌ای کارگزاری مفید را وارد کنید".into(),
            });
        }

        if let Some((img_src, field_name)) = detect_captcha_img_in_html(&body) {
            let img_url = resolve_relative_url(&form_action, &img_src);
            let img_b64 = self
                .fetch_image_base64(&img_url, &form_action, &mut cookies)
                .await?;
            let next_action = extract_html_form_action(&body)
                .map(|a| resolve_relative_url(&form_action, &a))
                .unwrap_or(form_action);
            let next_rv = extract_html_input_value(&body, "__RequestVerificationToken")
                .unwrap_or(verification_token);
            self.set_pending_challenge(
                &account.id,
                PendingLoginChallenge::MofidOidc {
                    authority,
                    redirect_uri,
                    code_verifier,
                    form_action: next_action,
                    verification_token: next_rv,
                    return_url,
                    captcha_image_url: Some(img_url),
                    captcha_field: field_name,
                    otp_action: None,
                    otp_field: None,
                    cookies,
                    created_at: Instant::now(),
                },
            );
            return Err(BrokerError::CaptchaRequired {
                captcha_image_base64: Some(img_b64),
                detail: extract_html_error_fa(&body)
                    .unwrap_or_else(|| "لطفا کد امنیتی کارگزاری مفید را وارد کنید".into()),
            });
        }

        let err_msg = extract_html_error_fa(&body).unwrap_or_else(|| {
            let debug_path = save_login_debug_html(
                self.kind,
                "login_response",
                &form_action,
                status.as_u16(),
                &body,
            );
            let has_password_form =
                body.contains(r#"name="Password""#) || body.contains(r#"name='Password'"#);
            if has_password_form {
                match debug_path {
                    Some(path) => format!(
                        "سرور مفید دوباره صفحه ورود را برگرداند (بدون پیام خطای مشخص). لطفاً همین نام کاربری و رمز را مستقیماً در سایت d.easytrader.ir امتحان کنید؛ اگر آن‌جا هم وارد نشد رمز اشتباه است. فایل عیب‌یابی: {path}"
                    ),
                    None => "سرور مفید دوباره صفحه ورود را برگرداند (بدون پیام خطای مشخص). لطفاً همین نام کاربری و رمز را مستقیماً در سایت d.easytrader.ir امتحان کنید؛ اگر آن‌جا هم وارد نشد رمز اشتباه است.".into(),
                }
            } else {
                let path_note = debug_path
                    .map(|p| format!(" — فایل عیب‌یابی: {p}"))
                    .unwrap_or_default();
                format!("نام کاربری یا کلمه عبور کارگزاری مفید پذیرفته نشد{path_note}")
            }
        });
        Err(BrokerError::AuthFailed(err_msg))
    }

    async fn login_agah_oidc(
        &self,
        account: &Account,
        cfg: &BrokerEndpointConfig,
        manual_captcha: Option<&str>,
    ) -> Result<SessionState, BrokerError> {
        let authority = Self::oidc_authority_for(cfg, "https://auth.agah.com");
        let redirect_uri = Self::oidc_redirect_uri_for(cfg, "https://online.agah.com", "");
        let manual_cap = manual_captcha.map(str::trim).filter(|s| !s.is_empty());

        let pending = self.get_pending_challenge(&account.id);
        let ready_state = match (&manual_cap, pending) {
            (
                Some(cap),
                Some(PendingLoginChallenge::AgahOidc {
                    authority: p_auth,
                    redirect_uri: _p_redir,
                    code_verifier,
                    form_action,
                    verification_token,
                    return_url,
                    request_type_id,
                    invoker_system_key,
                    cap_id,
                    cookies,
                    ..
                }),
            ) if p_auth == authority => Some((
                cap.to_string(),
                code_verifier,
                form_action,
                verification_token,
                return_url,
                request_type_id,
                invoker_system_key,
                cap_id,
                cookies,
            )),
            _ => None,
        };

        let Some((
            cap,
            code_verifier,
            form_action,
            verification_token,
            return_url,
            request_type_id,
            invoker_system_key,
            cap_id,
            mut cookies,
        )) = ready_state
        else {
            let (cv, cc, state) = generate_pkce_pair();
            let mut cookies = Vec::new();
            let mut auth_url = Url::parse(&Self::join_url(&authority, "/connect/authorize"))
                .map_err(|e| BrokerError::Protocol(format!("آدرس OIDC آگاه نامعتبر: {e}")))?;
            auth_url
                .query_pairs_mut()
                .append_pair("client_id", "tse_online_client_spa")
                .append_pair("redirect_uri", &redirect_uri)
                .append_pair("response_type", "code")
                .append_pair("scope", "openid profile offline_access")
                .append_pair("code_challenge", &cc)
                .append_pair("code_challenge_method", "S256")
                .append_pair("state", &state);

            let (login_page_url, html_opt, immediate_code) = self
                .follow_redirects_for_html_or_code(auth_url.as_str(), &authority, &mut cookies)
                .await?;
            if let Some(code) = immediate_code {
                let oidc_token = self
                    .exchange_oidc_code(
                        &authority,
                        "tse_online_client_spa",
                        &code,
                        &redirect_uri,
                        &cv,
                        &cookies,
                    )
                    .await?;
                let cookie_hdr = Self::format_cookie_header(&cookies);
                let (token, bourse_code) = self
                    .exchange_agah_oidc_session(account, cfg, &oidc_token, cookie_hdr.as_deref())
                    .await?;
                self.clear_pending_challenge(&account.id);
                return Ok(SessionState {
                    account_id: account.id.clone(),
                    broker: self.kind,
                    token,
                    cookie_header: cookie_hdr,
                    buying_power: account.buying_power,
                    bourse_code: bourse_code.or_else(|| account.bourse_code.clone()),
                    logged_in_at: Utc::now(),
                    dry_run: false,
                });
            }

            let html = html_opt.unwrap_or_default();
            let raw_action =
                extract_html_form_action(&html).unwrap_or_else(|| "/?handler=Login".into());
            let action_url = resolve_relative_url(&login_page_url, &raw_action);
            let rv_token =
                extract_html_input_value(&html, "__RequestVerificationToken").unwrap_or_default();
            let ret_url = extract_html_input_value(&html, "ReturnUrl")
                .or_else(|| extract_query_param(&login_page_url, "ReturnUrl"))
                .unwrap_or_default();
            let req_type = extract_html_input_value(&html, "RequestTypeId")
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "1".to_string());
            let invoker =
                extract_html_input_value(&html, "InvokerSystemKey").unwrap_or_default();

            let (img, cid) = self
                .fetch_agah_captcha_internal(&authority, &mut cookies)
                .await?;
            self.set_pending_challenge(
                &account.id,
                PendingLoginChallenge::AgahOidc {
                    authority,
                    redirect_uri,
                    code_verifier: cv,
                    form_action: action_url,
                    verification_token: rv_token,
                    return_url: ret_url,
                    request_type_id: req_type,
                    invoker_system_key: invoker,
                    cap_id: cid,
                    otp_action: None,
                    otp_field: None,
                    cookies,
                    created_at: Instant::now(),
                },
            );
            return Err(BrokerError::CaptchaRequired {
                captcha_image_base64: Some(img),
                detail: if manual_cap.is_some() {
                    "کد امنیتی قبلی منقضی شده است؛ لطفا کد جدید آگاه را وارد کنید".into()
                } else {
                    "لطفا کد امنیتی کارگزاری آگاه را وارد کنید".into()
                },
            });
        };

        let form = [
            ("Mobile", ""),
            ("Username", account.username.as_str()),
            ("Password", account.password.as_str()),
            ("Captcha", cap.as_str()),
            ("CapId", cap_id.as_str()),
            ("InvokerSystemKey", invoker_system_key.as_str()),
            ("ReturnUrl", return_url.as_str()),
            ("RequestTypeId", request_type_id.as_str()),
            ("__RequestVerificationToken", verification_token.as_str()),
        ];

        let mut req = self
            .no_redirect_client
            .post(&form_action)
            .header(
                "Accept",
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            )
            .header("Accept-Language", "fa-IR,fa;q=0.9,en-US;q=0.8,en;q=0.7")
            .header("Origin", &authority)
            .header("Referer", format!("{authority}/Account/Login"))
            .form(&form);
        if let Some(c) = Self::format_cookie_header(&cookies) {
            req = req.header("Cookie", c);
        }

        let resp = req.send().await.map_err(|e| {
            BrokerError::AuthFailed(format!("خطا در ارسال فرم ورود آگاه به {form_action}: {e}"))
        })?;
        let status = resp.status();
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let loc = resp
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        Self::collect_set_cookies(resp.headers(), &mut cookies);

        if status.is_redirection() {
            let Some(loc_raw) = loc else {
                return Err(BrokerError::Protocol("ریدایرکت بدون آدرس از صفحه ورود آگاه".into()));
            };
            let next_url = resolve_relative_url(&form_action, &loc_raw);
            if let Some(code) = extract_query_param(&next_url, "code") {
                let oidc_token = self
                    .exchange_oidc_code(
                        &authority,
                        "tse_online_client_spa",
                        &code,
                        &redirect_uri,
                        &code_verifier,
                        &cookies,
                    )
                    .await?;
                let cookie_hdr = Self::format_cookie_header(&cookies);
                let (token, bourse_code) = self
                    .exchange_agah_oidc_session(account, cfg, &oidc_token, cookie_hdr.as_deref())
                    .await?;
                self.clear_pending_challenge(&account.id);
                return Ok(SessionState {
                    account_id: account.id.clone(),
                    broker: self.kind,
                    token,
                    cookie_header: cookie_hdr,
                    buying_power: account.buying_power,
                    bourse_code: bourse_code.or_else(|| account.bourse_code.clone()),
                    logged_in_at: Utc::now(),
                    dry_run: false,
                });
            }

            let (landed_url, html_opt, code_opt) = self
                .follow_redirects_for_html_or_code(&next_url, &authority, &mut cookies)
                .await?;
            if let Some(code) = code_opt {
                let oidc_token = self
                    .exchange_oidc_code(
                        &authority,
                        "tse_online_client_spa",
                        &code,
                        &redirect_uri,
                        &code_verifier,
                        &cookies,
                    )
                    .await?;
                let cookie_hdr = Self::format_cookie_header(&cookies);
                let (token, bourse_code) = self
                    .exchange_agah_oidc_session(account, cfg, &oidc_token, cookie_hdr.as_deref())
                    .await?;
                self.clear_pending_challenge(&account.id);
                return Ok(SessionState {
                    account_id: account.id.clone(),
                    broker: self.kind,
                    token,
                    cookie_header: cookie_hdr,
                    buying_power: account.buying_power,
                    bourse_code: bourse_code.or_else(|| account.bourse_code.clone()),
                    logged_in_at: Utc::now(),
                    dry_run: false,
                });
            }

            let html = html_opt.unwrap_or_default();
            let lower_landed = landed_url.to_ascii_lowercase();
            if let Some(otp_field) = detect_otp_input_name(&html)
                .or_else(|| is_otp_page(&html).then(|| "Code".to_string()))
                .or_else(|| {
                (lower_landed.contains("otp")
                    || lower_landed.contains("twofactor")
                    || lower_landed.contains("verify")
                    || lower_landed.contains("sms"))
                .then(|| "Code".to_string())
            }) {
                self.remember_otp_form(&account.id, &landed_url, &html);
                let otp_action = extract_html_form_action(&html)
                    .map(|a| resolve_relative_url(&landed_url, &a))
                    .unwrap_or_else(|| landed_url.clone());
                let otp_rv = extract_html_input_value(&html, "__RequestVerificationToken")
                    .unwrap_or(verification_token);
                let otp_ret =
                    extract_html_input_value(&html, "ReturnUrl").unwrap_or(return_url);
                self.set_pending_challenge(
                    &account.id,
                    PendingLoginChallenge::AgahOidc {
                        authority,
                        redirect_uri,
                        code_verifier,
                        form_action: otp_action.clone(),
                        verification_token: otp_rv,
                        return_url: otp_ret,
                        request_type_id,
                        invoker_system_key,
                        cap_id,
                        otp_action: Some(otp_action),
                        otp_field: Some(otp_field),
                        cookies,
                        created_at: Instant::now(),
                    },
                );
                return Err(BrokerError::OtpRequired {
                    contact_point: "otp".into(),
                    destination: None,
                    detail: "کد تایید دو مرحله‌ای کارگزاری آگاه را وارد کنید".into(),
                });
            }

            let (new_img, new_cid) = self
                .fetch_agah_captcha_internal(&authority, &mut cookies)
                .await?;
            let next_rv = extract_html_input_value(&html, "__RequestVerificationToken")
                .unwrap_or(verification_token);
            self.set_pending_challenge(
                &account.id,
                PendingLoginChallenge::AgahOidc {
                    authority,
                    redirect_uri,
                    code_verifier,
                    form_action,
                    verification_token: next_rv,
                    return_url,
                    request_type_id,
                    invoker_system_key,
                    cap_id: new_cid,
                    otp_action: None,
                    otp_field: None,
                    cookies,
                    created_at: Instant::now(),
                },
            );
            return Err(BrokerError::CaptchaRequired {
                captcha_image_base64: Some(new_img),
                detail: extract_html_error_fa(&html).unwrap_or_else(|| {
                    "کد امنیتی یا مشخصات ورود آگاه تایید نشد؛ لطفا دوباره تلاش کنید".into()
                }),
            });
        }

        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(BrokerError::AuthFailed(Self::format_http_diagnostic(
                self.kind,
                &form_action,
                status,
                ct.as_deref(),
                &body,
            )));
        }

        if let Some(otp_field) = detect_otp_input_name(&body)
            .or_else(|| is_otp_page(&body).then(|| "Code".to_string()))
        {
            self.remember_otp_form(&account.id, &form_action, &body);
            let otp_action = extract_html_form_action(&body)
                .map(|a| resolve_relative_url(&form_action, &a))
                .unwrap_or_else(|| form_action.clone());
            let otp_rv = extract_html_input_value(&body, "__RequestVerificationToken")
                .unwrap_or(verification_token);
            let otp_ret = extract_html_input_value(&body, "ReturnUrl").unwrap_or(return_url);
            self.set_pending_challenge(
                &account.id,
                PendingLoginChallenge::AgahOidc {
                    authority,
                    redirect_uri,
                    code_verifier,
                    form_action: otp_action.clone(),
                    verification_token: otp_rv,
                    return_url: otp_ret,
                    request_type_id,
                    invoker_system_key,
                    cap_id,
                    otp_action: Some(otp_action),
                    otp_field: Some(otp_field),
                    cookies,
                    created_at: Instant::now(),
                },
            );
            return Err(BrokerError::OtpRequired {
                contact_point: "otp".into(),
                destination: None,
                detail: "کد تایید دو مرحله‌ای کارگزاری آگاه را وارد کنید".into(),
            });
        }

        let (new_img, new_cid) = self
            .fetch_agah_captcha_internal(&authority, &mut cookies)
            .await?;
        let next_rv = extract_html_input_value(&body, "__RequestVerificationToken")
            .unwrap_or(verification_token);
        self.set_pending_challenge(
            &account.id,
            PendingLoginChallenge::AgahOidc {
                authority,
                redirect_uri,
                code_verifier,
                form_action,
                verification_token: next_rv,
                return_url,
                request_type_id,
                invoker_system_key,
                cap_id: new_cid,
                otp_action: None,
                otp_field: None,
                cookies,
                created_at: Instant::now(),
            },
        );
        Err(BrokerError::CaptchaRequired {
            captcha_image_base64: Some(new_img),
            detail: extract_html_error_fa(&body).unwrap_or_else(|| {
                "کد امنیتی یا اطلاعات ورود آگاه پذیرفته نشد؛ کد جدید را وارد کنید".into()
            }),
        })
    }

    async fn login_farabi_oidc(
        &self,
        account: &Account,
        cfg: &BrokerEndpointConfig,
        manual_captcha: Option<&str>,
    ) -> Result<SessionState, BrokerError> {
        let authority = Self::oidc_authority_for(cfg, "https://account.irfarabi.com");
        let redirect_uri = Self::oidc_redirect_uri_for(
            cfg,
            "https://farabixo.irfarabi.com/auth/callback",
            "/auth/callback",
        );
        let manual_cap = manual_captcha.map(str::trim).filter(|s| !s.is_empty());

        let pending = self.get_pending_challenge(&account.id);
        let ready = match (&manual_cap, pending) {
            (
                Some(cap),
                Some(PendingLoginChallenge::FarabiOidc {
                    authority: p_auth,
                    code_verifier,
                    return_url,
                    captcha_id,
                    cookies,
                    ..
                }),
            ) if p_auth == authority => {
                Some((cap.to_string(), code_verifier, return_url, captcha_id, cookies))
            }
            _ => None,
        };

        let Some((cap, code_verifier, return_url, captcha_id, mut cookies)) = ready else {
            let (cv, cc, state) = generate_pkce_pair();
            let mut cookies = Vec::new();
            let mut auth_url = Url::parse(&Self::join_url(&authority, "/connect/authorize"))
                .map_err(|e| BrokerError::Protocol(format!("آدرس OIDC فارابی نامعتبر: {e}")))?;
            auth_url
                .query_pairs_mut()
                .append_pair("client_id", "farabixo-desktop")
                .append_pair("redirect_uri", &redirect_uri)
                .append_pair("response_type", "code")
                .append_pair(
                    "scope",
                    "ime_api proto_api agent_api sad_api market_api fund_api tse_api base_api profile srvdsk_api tse_profile openid offline_access",
                )
                .append_pair("code_challenge", &cc)
                .append_pair("code_challenge_method", "S256")
                .append_pair("state", &state)
                .append_pair("login_type", "password")
                .append_pair("idp", "farabixo");

            let resp = self
                .no_redirect_client
                .get(auth_url.as_str())
                .send()
                .await
                .map_err(|e| {
                    BrokerError::AuthFailed(format!("خطا در اتصال به فارابی ({auth_url}): {e}"))
                })?;
            let loc = resp
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            Self::collect_set_cookies(resp.headers(), &mut cookies);

            if let Some(loc_raw) = loc.as_deref() {
                let next_url = resolve_relative_url(auth_url.as_str(), loc_raw);
                if let Some(code) = extract_query_param(&next_url, "code") {
                    let token = self
                        .exchange_oidc_code(
                            &authority,
                            "farabixo-desktop",
                            &code,
                            &redirect_uri,
                            &cv,
                            &cookies,
                        )
                        .await?;
                    self.clear_pending_challenge(&account.id);
                    return Ok(self
                        .finalize_mofid_oidc_session(account, cfg, token, &cookies)
                        .await);
                }
            }

            let return_url = loc
                .as_deref()
                .and_then(|l| extract_query_param(&resolve_relative_url(&authority, l), "ReturnUrl"))
                .unwrap_or_else(|| {
                    format!(
                        "/connect/authorize/callback?client_id=farabixo-desktop&redirect_uri={}&response_type=code&code_challenge={cc}&code_challenge_method=S256&state={state}",
                        redirect_uri
                    )
                });

            let (img, cid) = self
                .fetch_farabi_captcha_internal(&authority, &mut cookies)
                .await?;
            self.set_pending_challenge(
                &account.id,
                PendingLoginChallenge::FarabiOidc {
                    authority,
                    code_verifier: cv,
                    return_url,
                    captcha_id: cid,
                    mfa_challenge: None,
                    cookies,
                    created_at: Instant::now(),
                },
            );
            return Err(BrokerError::CaptchaRequired {
                captcha_image_base64: Some(img),
                detail: if manual_cap.is_some() {
                    "کد امنیتی قبلی منقضی شده است؛ لطفا کد جدید فارابی را وارد کنید".into()
                } else {
                    "لطفا کد امنیتی کارگزاری فارابی را وارد کنید".into()
                },
            });
        };

        let login_url = Self::join_url(&authority, "/api/v1/identity/login-password");
        let payload = json!({
            "userName": account.username,
            "password": account.password,
            "captchaValue": cap,
            "captchaId": captcha_id,
            "returnUrl": return_url,
            "rememberMe": false,
        });
        let mut req = self
            .client
            .post(&login_url)
            .header("Origin", &authority)
            .header("Referer", format!("{authority}/Account/Login"))
            .json(&payload);
        if let Some(c) = Self::format_cookie_header(&cookies) {
            req = req.header("Cookie", c);
        }

        let resp = req.send().await.map_err(|e| {
            BrokerError::AuthFailed(format!("خطا در ارسال ورود فارابی به {login_url}: {e}"))
        })?;
        let status = resp.status();
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        Self::collect_set_cookies(resp.headers(), &mut cookies);
        let body = resp.text().await.unwrap_or_default();

        if !status.is_success() || Self::is_html_response(ct.as_deref(), &body) {
            let parsed_err = serde_json::from_str::<Value>(&body).ok();
            let err_msg = parsed_err
                .as_ref()
                .and_then(Self::extract_message)
                .or_else(|| {
                    parsed_err
                        .as_ref()
                        .and_then(|v| v.get("detail").and_then(|x| x.as_str()).map(str::to_string))
                });
            if let Some(msg) = err_msg {
                let lower = msg.to_ascii_lowercase();
                if lower.contains("captcha")
                    || msg.contains("کپچا")
                    || msg.contains("امنیتی")
                {
                    if let Ok((new_img, new_cid)) = self
                        .fetch_farabi_captcha_internal(&authority, &mut cookies)
                        .await
                    {
                        self.set_pending_challenge(
                            &account.id,
                            PendingLoginChallenge::FarabiOidc {
                                authority,
                                code_verifier,
                                return_url,
                                captcha_id: new_cid,
                                mfa_challenge: None,
                                cookies,
                                created_at: Instant::now(),
                            },
                        );
                        return Err(BrokerError::CaptchaRequired {
                            captcha_image_base64: Some(new_img),
                            detail: msg,
                        });
                    }
                }
                return Err(BrokerError::AuthFailed(format!(
                    "{msg} (HTTP {} از {login_url})",
                    status.as_u16()
                )));
            }
            return Err(BrokerError::AuthFailed(Self::format_http_diagnostic(
                self.kind,
                &login_url,
                status,
                ct.as_deref(),
                &body,
            )));
        }

        let val: Value = serde_json::from_str(&body).map_err(|e| {
            BrokerError::Protocol(format!(
                "پاسخ غیرJSON ورود فارابی از {login_url}: {e} — {}",
                Self::clean_excerpt(&body, 140)
            ))
        })?;
        let root = val.get("result").unwrap_or(&val);
        if root.get("blockLogin").and_then(|v| v.as_bool()) == Some(true) {
            return Err(BrokerError::AuthFailed(
                "ورود شما در سامانه فارابی مسدود یا نیازمند تکمیل سجام/احراز هویت است".into(),
            ));
        }

        let mfa_challenge = root
            .get("challenge")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let needs_mfa = root
            .get("isMfa")
            .or_else(|| root.get("needOtp"))
            .or_else(|| root.get("requiresTwoFactor"))
            .or_else(|| root.get("requireOtp"))
            .and_then(|v| v.as_bool())
            == Some(true)
            || root
                .get("nextStep")
                .and_then(|v| v.as_str())
                .is_some_and(|s| {
                    let sl = s.to_ascii_lowercase();
                    sl.contains("otp") || sl.contains("mfa") || sl.contains("two")
                });

        if needs_mfa {
            let challenge_val = mfa_challenge.unwrap_or_default();
            self.set_pending_challenge(
                &account.id,
                PendingLoginChallenge::FarabiOidc {
                    authority,
                    code_verifier,
                    return_url,
                    captcha_id,
                    mfa_challenge: Some(challenge_val),
                    cookies,
                    created_at: Instant::now(),
                },
            );
            return Err(BrokerError::OtpRequired {
                contact_point: "mfa_otp".into(),
                destination: root
                    .get("mobileNumber")
                    .or_else(|| root.get("phoneNumber"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                detail: "کد تایید دو مرحله‌ای (OTP) کارگزاری فارابی را وارد کنید".into(),
            });
        }

        let effective_ret = root
            .get("returnUrl")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&return_url);
        let callback_start = resolve_relative_url(&authority, effective_ret);
        let (_, _, code_opt) = self
            .follow_redirects_for_html_or_code(&callback_start, &authority, &mut cookies)
            .await?;
        let code = code_opt.ok_or_else(|| {
            BrokerError::AuthFailed(format!(
                "کد مجوز OIDC پس از ورود فارابی در مسیر {callback_start} دریافت نشد"
            ))
        })?;

        let token = self
            .exchange_oidc_code(
                &authority,
                "farabixo-desktop",
                &code,
                &redirect_uri,
                &code_verifier,
                &cookies,
            )
            .await?;
        self.clear_pending_challenge(&account.id);
        Ok(SessionState {
            account_id: account.id.clone(),
            broker: self.kind,
            token,
            cookie_header: Self::format_cookie_header(&cookies),
            buying_power: account.buying_power,
            bourse_code: account.bourse_code.clone(),
            logged_in_at: Utc::now(),
            dry_run: false,
        })
    }

    async fn login_nahayat(
        &self,
        account: &Account,
        cfg: &BrokerEndpointConfig,
    ) -> Result<SessionState, BrokerError> {
        let base = Self::custom_non_default(cfg.api_base_url.as_deref(), cfg.broker.default_api_base_url())
            .or_else(|| {
                Self::custom_non_default(Some(cfg.base_url.as_str()), cfg.broker.default_base_url())
            })
            .unwrap_or_else(|| "https://www.nahayatnegar.com".to_string());
        let auth_url = Self::join_url(&base, "/online/v2/api/auth");
        let mut cookies = Vec::new();
        let form = [
            ("username", account.username.as_str()),
            ("password", account.password.as_str()),
        ];

        let mut req = self
            .client
            .post(&auth_url)
            .header("Origin", "https://neotrader.nahayatnegar.com")
            .header("Referer", "https://neotrader.nahayatnegar.com/")
            .form(&form);
        if let Some(c) = Self::format_cookie_header(&cookies) {
            req = req.header("Cookie", c);
        }

        let resp = req.send().await.map_err(|e| {
            BrokerError::AuthFailed(format!("خطا در اتصال به احراز هویت نهایت‌نگر ({auth_url}): {e}"))
        })?;
        let status = resp.status();
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        Self::collect_set_cookies(resp.headers(), &mut cookies);
        let body = resp.text().await.unwrap_or_default();

        if status == StatusCode::NO_CONTENT {
            self.clear_pending_challenge(&account.id);
            return Ok(SessionState {
                account_id: account.id.clone(),
                broker: self.kind,
                token: String::new(),
                cookie_header: Self::format_cookie_header(&cookies),
                buying_power: account.buying_power,
                bourse_code: account.bourse_code.clone(),
                logged_in_at: Utc::now(),
                dry_run: false,
            });
        }

        if !status.is_success() || Self::is_html_response(ct.as_deref(), &body) {
            if let Ok(v) = serde_json::from_str::<Value>(&body) {
                if let Some(detail) = v
                    .get("detail")
                    .or_else(|| v.get("message"))
                    .or_else(|| v.get("title"))
                    .and_then(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Err(BrokerError::AuthFailed(format!(
                        "{detail} (HTTP {} از {auth_url})",
                        status.as_u16()
                    )));
                }
            }
            return Err(BrokerError::AuthFailed(Self::format_http_diagnostic(
                self.kind,
                &auth_url,
                status,
                ct.as_deref(),
                &body,
            )));
        }

        let parsed = serde_json::from_str::<Value>(&body).ok();
        let needs_otp = parsed.as_ref().is_some_and(|v| {
            v.get("needConfirm")
                .or_else(|| v.get("requireOtp"))
                .or_else(|| v.get("otpRequired"))
                .or_else(|| v.get("confirmRequired"))
                .or_else(|| v.get("twoFactor"))
                .and_then(|x| x.as_bool())
                == Some(true)
                || v.get("state")
                    .or_else(|| v.get("step"))
                    .and_then(|x| x.as_str())
                    .is_some_and(|s| {
                        let sl = s.to_ascii_lowercase();
                        sl.contains("confirm") || sl.contains("otp") || sl.contains("pin")
                    })
        });

        if needs_otp {
            self.set_pending_challenge(
                &account.id,
                PendingLoginChallenge::Nahayat {
                    auth_url,
                    cookies,
                    created_at: Instant::now(),
                },
            );
            return Err(BrokerError::OtpRequired {
                contact_point: "confirm".into(),
                destination: parsed
                    .as_ref()
                    .and_then(|v| v.get("mobile").or_else(|| v.get("phoneNumber")))
                    .and_then(|x| x.as_str())
                    .map(str::to_string),
                detail: "کد تایید پیامکی کارگزاری نهایت‌نگر را وارد کنید".into(),
            });
        }

        let token = parsed
            .as_ref()
            .and_then(|v| {
                v.get("token")
                    .or_else(|| v.get("access_token"))
                    .or_else(|| v.get("accessToken"))
                    .and_then(|x| x.as_str())
            })
            .map(str::trim)
            .unwrap_or("")
            .to_string();

        if token.is_empty() && cookies.is_empty() {
            return Err(BrokerError::AuthFailed(format!(
                "توکن یا کوکی نشست از {auth_url} دریافت نشد — {}",
                Self::clean_excerpt(&body, 140)
            )));
        }

        self.clear_pending_challenge(&account.id);
        Ok(SessionState {
            account_id: account.id.clone(),
            broker: self.kind,
            token,
            cookie_header: Self::format_cookie_header(&cookies),
            buying_power: account.buying_power,
            bourse_code: account.bourse_code.clone(),
            logged_in_at: Utc::now(),
            dry_run: false,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn submit_oidc_form_otp(
        &self,
        account: &Account,
        broker_label_fa: &str,
        client_id: &str,
        authority: String,
        redirect_uri: String,
        code_verifier: String,
        action: String,
        field: String,
        verification_token: String,
        return_url: String,
        otp_trimmed: &str,
        mut cookies: Vec<(String, String)>,
    ) -> Result<SessionState, BrokerError> {
        let form: Vec<(String, String)> = match self.otp_form_template(&account.id) {
            Some(template) => {
                let mut filled = fill_otp_form_template(&template, otp_trimmed);
                if !verification_token.is_empty()
                    && !filled.iter().any(|(n, _)| n == "__RequestVerificationToken")
                {
                    filled.push(("__RequestVerificationToken".into(), verification_token.clone()));
                }
                filled
            }
            None => {
                let mut legacy: Vec<(String, String)> = vec![
                    (field, otp_trimmed.to_string()),
                    ("__RequestVerificationToken".into(), verification_token.clone()),
                ];
                if !return_url.is_empty() {
                    legacy.push(("ReturnUrl".into(), return_url.clone()));
                }
                legacy
            }
        };
        let mut req = self
            .no_redirect_client
            .post(&action)
            .header(
                "Accept",
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            )
            .header("Accept-Language", "fa-IR,fa;q=0.9,en-US;q=0.8,en;q=0.7")
            .header("Origin", &authority)
            .header("Referer", &action)
            .form(&form);
        if let Some(c) = Self::format_cookie_header(&cookies) {
            req = req.header("Cookie", c);
        }
        let resp = req.send().await.map_err(|e| {
            BrokerError::AuthFailed(format!(
                "خطا در ارسال کد تایید {broker_label_fa} به {action}: {e}"
            ))
        })?;
        let status = resp.status();
        let loc = resp
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        Self::collect_set_cookies(resp.headers(), &mut cookies);

        // Resolve the authorization code: direct 302, redirect chain, or an HTML "redirecting" page.
        let (mut landed_url, mut landed_html, mut code) = if status.is_redirection() {
            match loc {
                Some(loc_raw) => {
                    let next = resolve_relative_url(&action, &loc_raw);
                    if let Some(c) = extract_query_param(&next, "code") {
                        (next, None, Some(c))
                    } else {
                        self.follow_redirects_for_html_or_code(&next, &authority, &mut cookies)
                            .await?
                    }
                }
                None => (action.clone(), None, None),
            }
        } else {
            (action.clone(), Some(resp.text().await.unwrap_or_default()), None)
        };
        if code.is_none() {
            if let Some(next) = landed_html
                .as_deref()
                .filter(|h| !is_otp_page(h))
                .and_then(extract_oidc_continuation_url)
            {
                let next = resolve_relative_url(&landed_url, &next);
                if let Some(c) = extract_query_param(&next, "code") {
                    code = Some(c);
                } else {
                    let (u, h, c) = self
                        .follow_redirects_for_html_or_code(&next, &authority, &mut cookies)
                        .await?;
                    landed_url = u;
                    landed_html = h;
                    code = c;
                }
            }
        }

        if let Some(code) = code {
            let token = self
                .exchange_oidc_code(
                    &authority,
                    client_id,
                    &code,
                    &redirect_uri,
                    &code_verifier,
                    &cookies,
                )
                .await?;
            self.clear_pending_challenge(&account.id);
            return Ok(SessionState {
                account_id: account.id.clone(),
                broker: self.kind,
                token,
                cookie_header: Self::format_cookie_header(&cookies),
                buying_power: account.buying_power,
                bourse_code: account.bourse_code.clone(),
                logged_in_at: Utc::now(),
                dry_run: false,
            });
        }

        let html = landed_html.unwrap_or_default();
        let page_msg = extract_html_error_fa(&html);
        if is_otp_page(&html) {
            // Wrong/expired code: the server re-rendered the SMS page. Refresh the replay template
            // (new anti-forgery / OtpLogin tokens) so the user can simply retry with the right code.
            self.remember_otp_form(&account.id, &landed_url, &html);
            if let Ok(mut guard) = self.pending_challenges.write() {
                if let Some(
                    PendingLoginChallenge::MofidOidc {
                        otp_action, verification_token: vt, cookies: ck, created_at, ..
                    }
                    | PendingLoginChallenge::AgahOidc {
                        otp_action, verification_token: vt, cookies: ck, created_at, ..
                    },
                ) = guard.get_mut(&account.id)
                {
                    if let Some(a) = extract_html_form_action(&html) {
                        *otp_action = Some(resolve_relative_url(&landed_url, &a));
                    }
                    if let Some(t) = extract_html_input_value(&html, "__RequestVerificationToken") {
                        *vt = t;
                    }
                    *ck = cookies.clone();
                    *created_at = Instant::now();
                }
            }
            return Err(BrokerError::AuthFailed(page_msg.unwrap_or_else(|| {
                format!("کد تایید {broker_label_fa} پذیرفته نشد؛ کد صحیح یا کد پیامک جدید را وارد کنید")
            })));
        }

        let debug_path = save_login_debug_html(self.kind, "otp_result", &landed_url, status.as_u16(), &html);
        Err(BrokerError::AuthFailed(format!(
            "{} (آدرس: {landed_url}){}",
            page_msg.unwrap_or_else(|| {
                format!("کد مجوز OIDC پس از تایید OTP {broker_label_fa} دریافت نشد")
            }),
            debug_path
                .map(|p| format!(" — فایل عیب‌یابی: {p}"))
                .unwrap_or_default()
        )))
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
            && (cfg
                .custom_auth_header
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
                || cfg
                    .cookie_header
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty()));

        if !has_manual_session
            && (account.username.trim().is_empty() || account.password.trim().is_empty())
        {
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

        if has_manual_session {
            let (manual_token, custom_cookie) = match cfg
                .custom_auth_header
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(raw) => match Self::parse_custom_header(raw) {
                    Some((k, v)) if k.eq_ignore_ascii_case("cookie") => {
                        (String::new(), Some(v.to_string()))
                    }
                    Some((k, v)) if k.eq_ignore_ascii_case("authorization") => {
                        (v.to_string(), None)
                    }
                    Some(_) => (String::new(), None),
                    None => (raw.to_string(), None),
                },
                None => (String::new(), None),
            };
            let merged_cookie = Self::merge_cookie_headers(
                cfg.cookie_header.as_deref(),
                custom_cookie.as_deref(),
            );
            let sess = SessionState {
                account_id: account.id.clone(),
                broker: self.kind,
                token: manual_token,
                cookie_header: merged_cookie,
                buying_power: account.buying_power,
                bourse_code: account.bourse_code.clone(),
                logged_in_at: Utc::now(),
                dry_run: false,
            };
            let bp = self.fetch_buying_power(&sess).await?;
            return Ok(SessionState {
                buying_power: bp,
                ..sess
            });
        }

        match cfg.protocol {
            BrokerProtocol::TadbirOnlinePlus => {
                return self.login_tadbir(account, &cfg, manual_captcha).await;
            }
            BrokerProtocol::MofidEasyTrader => {
                return self.login_mofid_oidc(account, &cfg, manual_captcha).await;
            }
            BrokerProtocol::AgahAsa => {
                return self.login_agah_oidc(account, &cfg, manual_captcha).await;
            }
            _ => {}
        }

        match self.kind {
            BrokerKind::FarabiHelium => {
                return self.login_farabi_oidc(account, &cfg, manual_captcha).await;
            }
            BrokerKind::NahayatNeoTrader | BrokerKind::NahayatNahaRokh => {
                return self.login_nahayat(account, &cfg).await;
            }
            _ => {}
        }

        let api_base = Self::effective_api_base(&cfg)?;
        let url = Self::join_url(&api_base, &cfg.login_path);
        let resp = self
            .client
            .post(&url)
            .header("Origin", &api_base)
            .header("Referer", format!("{api_base}/"))
            .json(&GenericLoginPayload {
                username: &account.username,
                password: &account.password,
                captcha: manual_captcha,
            })
            .send()
            .await
            .map_err(|err| {
                BrokerError::AuthFailed(format!(
                    "خطا در اتصال به {url}: {err} — {}",
                    self.kind.auth_notes_fa()
                ))
            })?;

        let status = resp.status();
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let header_token = resp
            .headers()
            .get(header::AUTHORIZATION)
            .or_else(|| resp.headers().get("x-auth-token"))
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let mut cookies = Vec::new();
        Self::collect_set_cookies(resp.headers(), &mut cookies);
        let text = resp.text().await.unwrap_or_default();

        if !status.is_success() || Self::is_html_response(ct.as_deref(), &text) {
            return Err(BrokerError::AuthFailed(Self::format_http_diagnostic(
                self.kind,
                &url,
                status,
                ct.as_deref(),
                &text,
            )));
        }

        let parsed: GenericLoginResponse = serde_json::from_str(&text).map_err(|e| {
            BrokerError::Protocol(format!(
                "پاسخ غیرJSON از {url}: {e} — {}",
                Self::clean_excerpt(&text, 140)
            ))
        })?;

        if parsed.requires_captcha.unwrap_or(false) && manual_captcha.is_none() {
            return Err(BrokerError::CaptchaRequired {
                captcha_image_base64: parsed
                    .captcha_image
                    .map(|img| Self::strip_data_uri_prefix(&img)),
                detail: parsed
                    .message
                    .unwrap_or_else(|| "ورود به این کارگزاری نیازمند کد امنیتی است".into()),
            });
        }

        let token = parsed
            .token
            .or(parsed.access_token)
            .or(header_token)
            .map(|s| s.trim().to_string())
            .unwrap_or_default();

        if token.is_empty() && cookies.is_empty() {
            return Err(BrokerError::AuthFailed(format!(
                "توکن نشست در پاسخ {url} یافت نشد — {}",
                self.kind.auth_notes_fa()
            )));
        }

        Ok(SessionState {
            account_id: account.id.clone(),
            broker: self.kind,
            token,
            cookie_header: Self::format_cookie_header(&cookies),
            buying_power: parsed.buying_power.unwrap_or(account.buying_power),
            bourse_code: parsed.bourse_code.or_else(|| account.bourse_code.clone()),
            logged_in_at: Utc::now(),
            dry_run: false,
        })
    }

    async fn fetch_captcha(&self, account_id: &str) -> Result<CaptchaChallenge, BrokerError> {
        let cfg = self.config();
        let pending = self.get_pending_challenge(account_id);

        if cfg.protocol == BrokerProtocol::TadbirOnlinePlus {
            let api_base = Self::effective_api_base(&cfg)?;
            let mut cookies = pending
                .as_ref()
                .map(PendingLoginChallenge::cookies_cloned)
                .unwrap_or_default();
            let (img, ck) = self
                .fetch_tadbir_captcha_internal(&api_base, &cfg, &mut cookies)
                .await?;
            self.set_pending_challenge(
                account_id,
                PendingLoginChallenge::Tadbir {
                    captcha_key: Some(ck),
                    otp_guid: None,
                    contact_point: None,
                    cookies,
                    created_at: Instant::now(),
                },
            );
            return Ok(CaptchaChallenge {
                captcha_image_base64: img,
                detail: "کد امنیتی جدید از کارگزاری دریافت شد".into(),
            });
        }

        if cfg.protocol == BrokerProtocol::AgahAsa {
            if let Some(PendingLoginChallenge::AgahOidc {
                authority,
                redirect_uri,
                code_verifier,
                form_action,
                verification_token,
                return_url,
                request_type_id,
                invoker_system_key,
                mut cookies,
                ..
            }) = pending
            {
                let (img, cid) = self
                    .fetch_agah_captcha_internal(&authority, &mut cookies)
                    .await?;
                self.set_pending_challenge(
                    account_id,
                    PendingLoginChallenge::AgahOidc {
                        authority,
                        redirect_uri,
                        code_verifier,
                        form_action,
                        verification_token,
                        return_url,
                        request_type_id,
                        invoker_system_key,
                        cap_id: cid,
                        otp_action: None,
                        otp_field: None,
                        cookies,
                        created_at: Instant::now(),
                    },
                );
                return Ok(CaptchaChallenge {
                    captcha_image_base64: img,
                    detail: "کد امنیتی جدید کارگزاری آگاه دریافت شد".into(),
                });
            }
            let dummy = Account::new(
                "captcha".into(),
                String::new(),
                self.kind,
                "captcha".into(),
                "captcha".into(),
            );
            let mut acc = dummy;
            acc.id = account_id.to_string();
            return match self.login_agah_oidc(&acc, &cfg, None).await {
                Err(BrokerError::CaptchaRequired {
                    captcha_image_base64: Some(img),
                    detail,
                }) => Ok(CaptchaChallenge {
                    captcha_image_base64: img,
                    detail,
                }),
                Err(e) => Err(e),
                Ok(_) => Err(BrokerError::Protocol("کپچا دریافت نشد".into())),
            };
        }

        if self.kind == BrokerKind::FarabiHelium {
            if let Some(PendingLoginChallenge::FarabiOidc {
                authority,
                code_verifier,
                return_url,
                mut cookies,
                ..
            }) = pending
            {
                let (img, cid) = self
                    .fetch_farabi_captcha_internal(&authority, &mut cookies)
                    .await?;
                self.set_pending_challenge(
                    account_id,
                    PendingLoginChallenge::FarabiOidc {
                        authority,
                        code_verifier,
                        return_url,
                        captcha_id: cid,
                        mfa_challenge: None,
                        cookies,
                        created_at: Instant::now(),
                    },
                );
                return Ok(CaptchaChallenge {
                    captcha_image_base64: img,
                    detail: "کد امنیتی جدید کارگزاری فارابی دریافت شد".into(),
                });
            }
            let mut acc = Account::new(
                "captcha".into(),
                String::new(),
                self.kind,
                "captcha".into(),
                "captcha".into(),
            );
            acc.id = account_id.to_string();
            return match self.login_farabi_oidc(&acc, &cfg, None).await {
                Err(BrokerError::CaptchaRequired {
                    captcha_image_base64: Some(img),
                    detail,
                }) => Ok(CaptchaChallenge {
                    captcha_image_base64: img,
                    detail,
                }),
                Err(e) => Err(e),
                Ok(_) => Err(BrokerError::Protocol("کپچا دریافت نشد".into())),
            };
        }

        if cfg.protocol == BrokerProtocol::MofidEasyTrader {
            if let Some(PendingLoginChallenge::MofidOidc {
                authority,
                redirect_uri,
                code_verifier,
                form_action,
                verification_token,
                return_url,
                captcha_image_url: Some(img_url),
                captcha_field,
                mut cookies,
                ..
            }) = pending
            {
                let img = self
                    .fetch_image_base64(&img_url, &form_action, &mut cookies)
                    .await?;
                self.set_pending_challenge(
                    account_id,
                    PendingLoginChallenge::MofidOidc {
                        authority,
                        redirect_uri,
                        code_verifier,
                        form_action,
                        verification_token,
                        return_url,
                        captcha_image_url: Some(img_url),
                        captcha_field,
                        otp_action: None,
                        otp_field: None,
                        cookies,
                        created_at: Instant::now(),
                    },
                );
                return Ok(CaptchaChallenge {
                    captcha_image_base64: img,
                    detail: "کد امنیتی جدید کارگزاری مفید دریافت شد".into(),
                });
            }
        }

        Err(BrokerError::UnsupportedBroker)
    }

    async fn submit_otp(
        &self,
        account: &Account,
        otp_code: &str,
    ) -> Result<SessionState, BrokerError> {
        let cfg = self.config();
        let otp_trimmed = otp_code.trim();
        if otp_trimmed.is_empty() {
            return Err(BrokerError::AuthFailed("کد تایید (OTP) خالی است".into()));
        }
        let pending = self.get_pending_challenge(&account.id).ok_or_else(|| {
            BrokerError::AuthFailed(
                "نشست کد تایید یافت نشد یا منقضی شده است؛ لطفا دوباره وارد شوید".into(),
            )
        })?;

        match pending {
            PendingLoginChallenge::Tadbir {
                captcha_key,
                otp_guid,
                contact_point,
                mut cookies,
                ..
            } => {
                let otp_guid = otp_guid.ok_or_else(|| {
                    BrokerError::AuthFailed("شناسه OtpGuid یافت نشد؛ لطفا دوباره وارد شوید".into())
                })?;
                let api_base = Self::effective_api_base(&cfg)?;
                let web_base = Self::effective_web_login_base(&cfg)?;
                let otp_url = Self::join_url(&api_base, Self::effective_tadbir_otp_path(&cfg));
                let contact_point = contact_point.unwrap_or_else(|| "activesms".to_string());

                let payload = json!({
                    "UserName": account.username,
                    "Password": account.password,
                    "OtpValue": otp_trimmed,
                    "ContactPoint": contact_point,
                    "OtpGuid": otp_guid,
                    "Captcha": "",
                    "CaptchaKey": captcha_key.unwrap_or_default(),
                });

                let mut req = self
                    .client
                    .post(&otp_url)
                    .header("Origin", &api_base)
                    .header("Referer", format!("{api_base}/"))
                    .header("X-Requested-With", "XMLHttpRequest")
                    .json(&payload);
                if let Some(cookie_str) = Self::format_cookie_header(&cookies) {
                    req = req.header("Cookie", cookie_str);
                }

                let resp = req.send().await.map_err(|err| {
                    BrokerError::AuthFailed(format!("خطا در ارسال کد تایید به {otp_url}: {err}"))
                })?;
                let status = resp.status();
                let ct = resp
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                Self::collect_set_cookies(resp.headers(), &mut cookies);
                let body = resp.text().await.unwrap_or_default();

                if !status.is_success() || Self::is_html_response(ct.as_deref(), &body) {
                    return Err(BrokerError::AuthFailed(Self::format_http_diagnostic(
                        self.kind,
                        &otp_url,
                        status,
                        ct.as_deref(),
                        &body,
                    )));
                }

                let env: TadbirEnvelope<TadbirLoginData> =
                    serde_json::from_str(&body).map_err(|e| {
                        BrokerError::Protocol(format!(
                            "پاسخ غیرJSON در تایید OTP از {otp_url}: {e} — {}",
                            Self::clean_excerpt(&body, 140)
                        ))
                    })?;

                if env.is_successful == Some(false) || env.data.is_none() {
                    return Err(BrokerError::AuthFailed(
                        env.message_desc
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| "کد تایید دو مرحله‌ای نامعتبر است".into()),
                    ));
                }

                let data = env.data.expect("checked above");
                let token = data
                    .token
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        BrokerError::AuthFailed("توکن نشست پس از تایید OTP دریافت نشد".into())
                    })?
                    .to_string();

                self.complete_tadbir_set_cookie(&web_base, &cfg, account, &data, &token, &mut cookies)
                    .await
            }
            PendingLoginChallenge::MofidOidc {
                authority,
                redirect_uri,
                code_verifier,
                form_action,
                verification_token,
                return_url,
                otp_action,
                otp_field,
                cookies,
                ..
            } => {
                let session = self
                    .submit_oidc_form_otp(
                        account,
                        "مفید",
                        "easy_pkce",
                        authority,
                        redirect_uri,
                        code_verifier,
                        otp_action.unwrap_or(form_action),
                        otp_field.unwrap_or_else(|| "Code".into()),
                        verification_token,
                        return_url,
                        otp_trimmed,
                        cookies,
                    )
                    .await?;
                Ok(self.activate_mofid_oidc_session(account, &cfg, session).await)
            }
            PendingLoginChallenge::AgahOidc {
                authority,
                redirect_uri,
                code_verifier,
                form_action,
                verification_token,
                return_url,
                otp_action,
                otp_field,
                cookies,
                ..
            } => {
                let mut session = self
                    .submit_oidc_form_otp(
                        account,
                        "آگاه",
                        "tse_online_client_spa",
                        authority,
                        redirect_uri,
                        code_verifier,
                        otp_action.unwrap_or(form_action),
                        otp_field.unwrap_or_else(|| "Code".into()),
                        verification_token,
                        return_url,
                        otp_trimmed,
                        cookies,
                    )
                    .await?;
                let (oms_token, bourse_code) = self
                    .exchange_agah_oidc_session(
                        account,
                        &cfg,
                        &session.token,
                        session.cookie_header.as_deref(),
                    )
                    .await?;
                session.token = oms_token;
                if bourse_code.is_some() {
                    session.bourse_code = bourse_code;
                }
                Ok(session)
            }
            PendingLoginChallenge::AgahTfa {
                oidc_token,
                tfa_token,
                cookie_header,
                ..
            } => {
                let api_base = Self::effective_api_base(&cfg)?;
                let verify_url = Self::join_url(&api_base, "/api/v1/users/verifyTfaOtp");
                let val = self
                    .agah_api_post(
                        &cfg,
                        &verify_url,
                        &oidc_token,
                        cookie_header.as_deref(),
                        &json!({ "otp": otp_trimmed, "Identifier": tfa_token }),
                    )
                    .await?;
                let (oms_token, bourse_code) = self
                    .handle_agah_login_response(
                        account,
                        &cfg,
                        &verify_url,
                        &oidc_token,
                        cookie_header.as_deref(),
                        &val,
                    )
                    .await?;
                self.clear_pending_challenge(&account.id);
                Ok(SessionState {
                    account_id: account.id.clone(),
                    broker: self.kind,
                    token: oms_token,
                    cookie_header,
                    buying_power: account.buying_power,
                    bourse_code: bourse_code.or_else(|| account.bourse_code.clone()),
                    logged_in_at: Utc::now(),
                    dry_run: false,
                })
            }
            PendingLoginChallenge::FarabiOidc {
                authority,
                code_verifier,
                return_url,
                mfa_challenge,
                mut cookies,
                ..
            } => {
                let otp_url = Self::join_url(&authority, "/api/v1/identity/login/mfa/otp");
                let redirect_uri = Self::oidc_redirect_uri_for(
                    &cfg,
                    "https://farabixo.irfarabi.com/auth/callback",
                    "/auth/callback",
                );
                let payload = json!({
                    "challenge": mfa_challenge.unwrap_or_default(),
                    "otp": otp_trimmed,
                    "returnUrl": return_url,
                });
                let mut req = self
                    .client
                    .post(&otp_url)
                    .header("Origin", &authority)
                    .header("Referer", format!("{authority}/Account/Login"))
                    .json(&payload);
                if let Some(c) = Self::format_cookie_header(&cookies) {
                    req = req.header("Cookie", c);
                }
                let resp = req.send().await.map_err(|e| {
                    BrokerError::AuthFailed(format!("خطا در ارسال OTP فارابی به {otp_url}: {e}"))
                })?;
                let status = resp.status();
                let ct = resp
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                Self::collect_set_cookies(resp.headers(), &mut cookies);
                let body = resp.text().await.unwrap_or_default();
                if !status.is_success() || Self::is_html_response(ct.as_deref(), &body) {
                    return Err(BrokerError::AuthFailed(Self::format_http_diagnostic(
                        self.kind,
                        &otp_url,
                        status,
                        ct.as_deref(),
                        &body,
                    )));
                }
                let val: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                let eff_ret = val
                    .get("result")
                    .unwrap_or(&val)
                    .get("returnUrl")
                    .and_then(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&return_url);
                let callback_start = resolve_relative_url(&authority, eff_ret);
                let (_, _, code_opt) = self
                    .follow_redirects_for_html_or_code(&callback_start, &authority, &mut cookies)
                    .await?;
                let code = code_opt.ok_or_else(|| {
                    BrokerError::AuthFailed("کد مجوز OIDC پس از OTP فارابی دریافت نشد".into())
                })?;
                let token = self
                    .exchange_oidc_code(
                        &authority,
                        "farabixo-desktop",
                        &code,
                        &redirect_uri,
                        &code_verifier,
                        &cookies,
                    )
                    .await?;
                self.clear_pending_challenge(&account.id);
                Ok(SessionState {
                    account_id: account.id.clone(),
                    broker: self.kind,
                    token,
                    cookie_header: Self::format_cookie_header(&cookies),
                    buying_power: account.buying_power,
                    bourse_code: account.bourse_code.clone(),
                    logged_in_at: Utc::now(),
                    dry_run: false,
                })
            }
            PendingLoginChallenge::Nahayat {
                auth_url,
                mut cookies,
                ..
            } => {
                let confirm_url = format!("{}/confirm", auth_url.trim_end_matches('/'));
                let mut req = self
                    .client
                    .post(&confirm_url)
                    .header("Origin", "https://neotrader.nahayatnegar.com")
                    .header("Referer", "https://neotrader.nahayatnegar.com/")
                    .form(&[("code", otp_trimmed)]);
                if let Some(c) = Self::format_cookie_header(&cookies) {
                    req = req.header("Cookie", c);
                }
                let resp = req.send().await.map_err(|e| {
                    BrokerError::AuthFailed(format!(
                        "خطا در ارسال کد تایید نهایت‌نگر به {confirm_url}: {e}"
                    ))
                })?;
                let status = resp.status();
                let ct = resp
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                Self::collect_set_cookies(resp.headers(), &mut cookies);
                let body = resp.text().await.unwrap_or_default();
                if status != StatusCode::NO_CONTENT
                    && (!status.is_success() || Self::is_html_response(ct.as_deref(), &body))
                {
                    return Err(BrokerError::AuthFailed(Self::format_http_diagnostic(
                        self.kind,
                        &confirm_url,
                        status,
                        ct.as_deref(),
                        &body,
                    )));
                }
                let token = serde_json::from_str::<Value>(&body)
                    .ok()
                    .and_then(|v| {
                        v.get("token")
                            .or_else(|| v.get("access_token"))
                            .and_then(|x| x.as_str())
                            .map(str::to_string)
                    })
                    .unwrap_or_default();
                self.clear_pending_challenge(&account.id);
                Ok(SessionState {
                    account_id: account.id.clone(),
                    broker: self.kind,
                    token,
                    cookie_header: Self::format_cookie_header(&cookies),
                    buying_power: account.buying_power,
                    bourse_code: account.bourse_code.clone(),
                    logged_in_at: Utc::now(),
                    dry_run: false,
                })
            }
        }
    }

    async fn fetch_buying_power(&self, session: &SessionState) -> Result<i64, BrokerError> {
        let cfg = self.config();
        if cfg.dry_run || session.dry_run {
            return Ok(session.buying_power);
        }
        let base = Self::effective_api_base(&cfg)?;
        let url = Self::join_url(&base, &cfg.remain_path);
        let resp = self
            .apply_auth(self.client.get(&url), &cfg, session)
            .send()
            .await?;
        let status = resp.status();
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = resp.text().await.unwrap_or_default();

        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(BrokerError::AuthFailed(format!(
                "نشست نامعتبر یا منقضی شده است (HTTP {} از {})",
                status.as_u16(),
                url
            )));
        }
        if !status.is_success() {
            return Err(BrokerError::Protocol(Self::format_http_diagnostic(
                self.kind,
                &url,
                status,
                ct.as_deref(),
                &body,
            )));
        }
        if Self::is_html_response(ct.as_deref(), &body) {
            return Err(BrokerError::AuthFailed(format!(
                "پاسخ HTML به جای JSON از {} دریافت شد (احتمالا ریدایرکت به صفحه ورود)",
                url
            )));
        }
        let val: Value = serde_json::from_str(&body).map_err(|_| {
            BrokerError::Protocol(format!(
                "پاسخ غیرJSON در دریافت قدرت خرید از {}: {}",
                url,
                Self::clean_excerpt(&body, 140)
            ))
        })?;
        let explicit_ok = Self::extract_explicit_success(&val);
        if explicit_ok == Some(false) {
            let msg = Self::extract_message(&val)
                .unwrap_or_else(|| "دریافت قدرت خرید توسط سرور رد شد".into());
            return Err(BrokerError::AuthFailed(msg));
        }
        match parse_buying_power_value(&val) {
            Some(bp) => Ok(bp),
            None if explicit_ok == Some(true) => Ok(session.buying_power),
            None => Err(BrokerError::Protocol(format!(
                "فیلد قدرت خرید یا تاییدیه معتبر در پاسخ {} یافت نشد: {}",
                url,
                Self::clean_excerpt(&body, 140)
            ))),
        }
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
        let base = Self::effective_api_base(&cfg)?;
        let url = Self::join_url(&base, &cfg.orders_path);
        let resp = self
            .apply_auth(self.client.get(&url), &cfg, session)
            .send()
            .await?;
        let status = resp.status();
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = resp.text().await.unwrap_or_default();

        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(BrokerError::AuthFailed(format!(
                "نشست نامعتبر در دریافت سفارش‌ها (HTTP {} از {})",
                status.as_u16(),
                url
            )));
        }
        if !status.is_success() {
            return Err(BrokerError::Protocol(Self::format_http_diagnostic(
                self.kind,
                &url,
                status,
                ct.as_deref(),
                &body,
            )));
        }
        if Self::is_html_response(ct.as_deref(), &body) {
            return Err(BrokerError::AuthFailed(format!(
                "پاسخ HTML در دریافت سفارش‌ها از {} (احتمالا نشست منقضی شده است)",
                url
            )));
        }
        let val: Value = serde_json::from_str(&body).map_err(|_| {
            BrokerError::Protocol(format!(
                "پاسخ غیرJSON در دریافت سفارش‌ها از {}: {}",
                url,
                Self::clean_excerpt(&body, 140)
            ))
        })?;
        if Self::extract_explicit_success(&val) == Some(false) {
            let msg = Self::extract_message(&val)
                .unwrap_or_else(|| "دریافت سفارش‌های باز ناموفق بود".into());
            return Err(BrokerError::Protocol(msg));
        }
        Ok(parse_active_orders_value(&val, account))
    }

    async fn place_order(
        &self,
        session: &SessionState,
        account: &Account,
        order: &OrderRequest,
    ) -> Result<OrderResult, BrokerError> {
        let cfg = self.config();
        let is_dry = cfg.dry_run || session.dry_run;
        let validation_err = if order.symbol_isin.trim().is_empty() {
            Some("کد نماد (ISIN) نمی‌تواند خالی باشد")
        } else if order.price <= 0 {
            Some("قیمت سفارش باید بزرگتر از صفر باشد")
        } else if order.quantity <= 0 {
            Some("حجم سفارش باید بزرگتر از صفر باشد")
        } else {
            None
        };
        if let Some(msg) = validation_err {
            return Ok(OrderResult {
                id: Uuid::new_v4().to_string(),
                account_id: account.id.clone(),
                account_title: account.title.clone(),
                broker: self.kind,
                symbol_isin: order.symbol_isin.clone(),
                symbol_name: order.symbol_name.clone(),
                side: order.side,
                price: order.price,
                quantity: order.quantity,
                success: false,
                broker_order_id: None,
                message: msg.to_string(),
                latency_ms: 0,
                dry_run: is_dry,
                timestamp: Utc::now(),
            });
        }

        let started = Instant::now();

        if is_dry {
            tokio::time::sleep(Duration::from_millis(3)).await;
            let latency_ms = started.elapsed().as_millis() as u64;
            return Ok(OrderResult {
                id: Uuid::new_v4().to_string(),
                account_id: account.id.clone(),
                account_title: account.title.clone(),
                broker: self.kind,
                symbol_isin: order.symbol_isin.clone(),
                symbol_name: order.symbol_name.clone(),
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

        let base = Self::effective_api_base(&cfg)?;
        let url = Self::join_url(&base, &cfg.order_path);
        let payload = build_order_payload_for(self.kind, cfg.protocol, order);
        let req = self.client.post(&url);
        let resp = self
            .apply_auth(req, &cfg, session)
            .json(&payload)
            .send()
            .await;

        let latency_ms = started.elapsed().as_millis() as u64;
        match resp {
            Ok(r) => {
                let status = r.status();
                let ok_status = status.is_success();
                let ct = r
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                let body = r.text().await.unwrap_or_default();
                let is_html = Self::is_html_response(ct.as_deref(), &body);
                let parsed = if is_html {
                    None
                } else {
                    serde_json::from_str::<Value>(&body).ok()
                };
                let explicit_ok = parsed.as_ref().and_then(Self::extract_explicit_success);
                let success = ok_status && !is_html && explicit_ok == Some(true);
                let broker_order_id = if success {
                    parsed.as_ref().and_then(Self::extract_order_id)
                } else {
                    None
                };

                let message = parsed
                    .as_ref()
                    .and_then(Self::extract_message)
                    .unwrap_or_else(|| {
                        if success {
                            "سفارش با موفقیت ثبت شد".into()
                        } else if !ok_status {
                            format!(
                                "رد شده با کد HTTP {} — {}",
                                status.as_u16(),
                                Self::clean_excerpt(&body, 140)
                            )
                        } else if is_html {
                            format!(
                                "پاسخ HTML به جای تاییدیه سفارش از {} دریافت شد",
                                url
                            )
                        } else if parsed.is_none() {
                            format!(
                                "پاسخ غیرJSON از {} دریافت شد: {}",
                                url,
                                Self::clean_excerpt(&body, 140)
                            )
                        } else {
                            "تاییدیه صریح ثبت سفارش در پاسخ سرور یافت نشد".into()
                        }
                    });

                Ok(OrderResult {
                    id: Uuid::new_v4().to_string(),
                    account_id: account.id.clone(),
                    account_title: account.title.clone(),
                    broker: self.kind,
                    symbol_isin: order.symbol_isin.clone(),
                symbol_name: order.symbol_name.clone(),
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
                symbol_name: order.symbol_name.clone(),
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
        if order_id.trim().is_empty() {
            return Err(BrokerError::Protocol("شناسه سفارش نمی‌تواند خالی باشد".into()));
        }
        if new_price <= 0 {
            return Err(BrokerError::Protocol("قیمت جدید باید بزرگتر از صفر باشد".into()));
        }
        if new_quantity <= 0 {
            return Err(BrokerError::Protocol("حجم جدید باید بزرگتر از صفر باشد".into()));
        }
        let cfg = self.config();
        if cfg.dry_run || session.dry_run {
            return Ok(());
        }
        let base = Self::effective_api_base(&cfg)?;
        let path = cfg.edit_order_path.replace("{id}", order_id);
        let url = Self::join_url(&base, &path);
        let payload = build_edit_payload_for(self.kind, cfg.protocol, order_id, new_price, new_quantity);
        let req = if matches!(
            cfg.protocol,
            BrokerProtocol::AgahAsa | BrokerProtocol::MofidEasyTrader
        ) || self.kind == BrokerKind::FarabiHelium
        {
            self.client.put(&url)
        } else {
            self.client.post(&url)
        };
        let resp = self
            .apply_auth(req, &cfg, session)
            .json(&payload)
            .send()
            .await?;
        let status = resp.status();
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = resp.text().await.unwrap_or_default();

        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(BrokerError::AuthFailed(format!(
                "نشست نامعتبر در ویرایش سفارش: HTTP {}",
                status.as_u16()
            )));
        }
        if !status.is_success() {
            return Err(BrokerError::Protocol(format!(
                "ویرایش ناموفق: HTTP {}",
                status.as_u16()
            )));
        }
        if Self::is_html_response(ct.as_deref(), &body) {
            return Err(BrokerError::Protocol("پاسخ HTML در ویرایش سفارش دریافت شد".into()));
        }
        if !body.trim().is_empty() {
            let val: Value = serde_json::from_str(&body).map_err(|_| {
                BrokerError::Protocol("پاسخ غیرJSON در ویرایش سفارش دریافت شد".into())
            })?;
            if Self::extract_explicit_success(&val) == Some(false) {
                return Err(BrokerError::Protocol(
                    Self::extract_message(&val).unwrap_or_else(|| "ویرایش سفارش رد شد".into()),
                ));
            }
        }
        Ok(())
    }

    async fn cancel_order(&self, session: &SessionState, order_id: &str) -> Result<(), BrokerError> {
        if order_id.trim().is_empty() {
            return Err(BrokerError::Protocol("شناسه سفارش نمی‌تواند خالی باشد".into()));
        }
        let cfg = self.config();
        if cfg.dry_run || session.dry_run {
            return Ok(());
        }
        let base = Self::effective_api_base(&cfg)?;
        let path = cfg.cancel_order_path.replace("{id}", order_id);
        let url = Self::join_url(&base, &path);
        let (req, cancel_payload) = if cfg.protocol == BrokerProtocol::MofidEasyTrader {
            (
                self.client.delete(&url),
                json!({ "orderId": order_id, "orderFrom": 34 }),
            )
        } else if cfg.protocol == BrokerProtocol::AgahAsa {
            (
                self.client.post(&url),
                json!({ "creationDate": Utc::now().to_rfc3339() }),
            )
        } else if self.kind == BrokerKind::FarabiHelium {
            (self.client.post(&url), json!({ "orderId": order_id }))
        } else {
            (
                self.client.post(&url),
                json!({ "orderId": order_id, "order_id": order_id }),
            )
        };
        let resp = self
            .apply_auth(req, &cfg, session)
            .json(&cancel_payload)
            .send()
            .await?;
        let status = resp.status();
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = resp.text().await.unwrap_or_default();

        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(BrokerError::AuthFailed(format!(
                "نشست نامعتبر در لغو سفارش: HTTP {}",
                status.as_u16()
            )));
        }
        if !status.is_success() {
            return Err(BrokerError::Protocol(format!(
                "لغو ناموفق: HTTP {}",
                status.as_u16()
            )));
        }
        if Self::is_html_response(ct.as_deref(), &body) {
            return Err(BrokerError::Protocol("پاسخ HTML در لغو سفارش دریافت شد".into()));
        }
        if !body.trim().is_empty() {
            let val: Value = serde_json::from_str(&body).map_err(|_| {
                BrokerError::Protocol("پاسخ غیرJSON در لغو سفارش دریافت شد".into())
            })?;
            if Self::extract_explicit_success(&val) == Some(false) {
                return Err(BrokerError::Protocol(
                    Self::extract_message(&val).unwrap_or_else(|| "لغو سفارش رد شد".into()),
                ));
            }
        }
        Ok(())
    }

    async fn measure_latency(&self) -> Result<LatencyResult, BrokerError> {
        let cfg = self.config();
        let target_url = if !cfg.base_url.trim().is_empty() {
            cfg.base_url.clone()
        } else if let Some(web) = cfg.web_login_url.as_deref().filter(|s| !s.trim().is_empty()) {
            web.to_string()
        } else {
            return Ok(LatencyResult {
                broker: self.kind,
                url: String::new(),
                rtt_ms: None,
                reachable: false,
                detail: self.kind.auth_notes_fa().to_string(),
            });
        };

        let started = Instant::now();
        let res = self
            .client
            .head(&target_url)
            .timeout(Duration::from_millis(3000))
            .send()
            .await;
        let rtt = started.elapsed().as_millis() as u64;
        match res {
            Ok(resp) => Ok(LatencyResult {
                broker: self.kind,
                url: target_url,
                rtt_ms: Some(rtt),
                reachable: true,
                detail: format!("HTTP {}", resp.status().as_u16()),
            }),
            Err(e) => Ok(LatencyResult {
                broker: self.kind,
                url: target_url,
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
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[derive(Clone)]
    struct MockHttpReq {
        method: String,
        path: String,
        headers: HashMap<String, String>,
        raw_headers: Vec<(String, String)>,
        body: String,
    }

    struct MockHttpResp {
        status: u16,
        headers: Vec<(String, String)>,
        body: String,
    }

    impl MockHttpResp {
        fn json(status: u16, body: Value) -> Self {
            Self {
                status,
                headers: vec![("Content-Type".into(), "application/json".into())],
                body: body.to_string(),
            }
        }

        fn html(status: u16, body: &str) -> Self {
            Self {
                status,
                headers: vec![("Content-Type".into(), "text/html; charset=utf-8".into())],
                body: body.to_string(),
            }
        }

        fn text(status: u16, body: &str) -> Self {
            Self {
                status,
                headers: vec![("Content-Type".into(), "text/plain".into())],
                body: body.to_string(),
            }
        }

        fn with_header(mut self, key: &str, val: &str) -> Self {
            self.headers.push((key.to_string(), val.to_string()));
            self
        }
    }

    async fn spawn_mock_server<F>(handler: F) -> (String, tokio::task::JoinHandle<()>)
    where
        F: Fn(MockHttpReq) -> MockHttpResp + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handler = Arc::new(handler);
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let handler = Arc::clone(&handler);
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let header_end;
                    loop {
                        let n = match stream.read(&mut tmp).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => n,
                        };
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = pos + 4;
                            break;
                        }
                    }
                    let header_str = String::from_utf8_lossy(&buf[..header_end]);
                    let mut lines = header_str.split("\r\n");
                    let req_line = lines.next().unwrap_or("");
                    let mut parts = req_line.split_whitespace();
                    let method = parts.next().unwrap_or("GET").to_string();
                    let path = parts.next().unwrap_or("/").to_string();
                    let mut headers = HashMap::new();
                    let mut raw_headers = Vec::new();
                    let mut content_len = 0usize;
                    for line in lines {
                        if let Some((k, v)) = line.split_once(':') {
                            let kl = k.trim().to_ascii_lowercase();
                            let vt = v.trim().to_string();
                            if kl == "content-length" {
                                content_len = vt.parse::<usize>().unwrap_or(0);
                            }
                            raw_headers.push((kl.clone(), vt.clone()));
                            headers.insert(kl, vt);
                        }
                    }
                    while buf.len() - header_end < content_len {
                        let n = match stream.read(&mut tmp).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => n,
                        };
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body = String::from_utf8_lossy(
                        &buf[header_end..buf.len().min(header_end + content_len)],
                    )
                    .to_string();

                    let resp = handler(MockHttpReq {
                        method,
                        path,
                        headers,
                        raw_headers,
                        body,
                    });
                    let reason = match resp.status {
                        200 => "OK",
                        204 => "No Content",
                        302 => "Found",
                        401 => "Unauthorized",
                        403 => "Forbidden",
                        404 => "Not Found",
                        405 => "Method Not Allowed",
                        _ => "Status",
                    };
                    let mut raw = format!(
                        "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
                        resp.status,
                        reason,
                        resp.body.len()
                    );
                    for (k, v) in resp.headers {
                        raw.push_str(&format!("{k}: {v}\r\n"));
                    }
                    raw.push_str("\r\n");
                    raw.push_str(&resp.body);
                    let _ = stream.write_all(raw.as_bytes()).await;
                });
            }
        });
        (format!("http://{addr}"), handle)
    }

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
        assert_eq!(easy["order"]["side"], 0);
        assert_eq!(easy["order"]["validityType"], 0);
        assert_eq!(easy["order"]["symbolIsin"], "IRO1FOLD0001");
        assert_eq!(easy["order"]["orderFrom"], 34);

        let agah = build_order_payload(BrokerProtocol::AgahAsa, &order);
        assert_eq!(agah["orderSide"], 1);
        assert_eq!(agah["validityType"], 1);
        assert_eq!(agah["nscId"], "IRO1FOLD0001");

        let farabi = build_order_payload_for(
            BrokerKind::FarabiHelium,
            BrokerProtocol::GenericRest,
            &order,
        );
        assert_eq!(farabi["instrumentIdentification"], "IRO1FOLD0001");
        assert_eq!(farabi["orderSide"], 1);

        let rest = build_order_payload(BrokerProtocol::GenericRest, &order);
        assert_eq!(rest["side"], "BUY");

        let bp_json = json!({ "data": { "RealPower": 125_000_000 } });
        assert_eq!(parse_buying_power_value(&bp_json), Some(125_000_000));

        let mofid_bp = json!({
            "buyingPower": 100_000_000,
            "credits": [{ "amount": 25_000_000 }, { "amount": 5_000_000 }]
        });
        assert_eq!(parse_buying_power_value(&mofid_bp), Some(130_000_000));

        let mofid_easy_money = json!({
            "t0": 3_511_380,
            "t1": 3_511_380,
            "t2": 3_511_380,
            "buyPowerT0": 3_511_380,
            "buyPowerT1": 3_511_380,
            "buyPowerT2": 3_511_380,
            "credit": 0
        });
        assert_eq!(parse_buying_power_value(&mofid_easy_money), Some(3_511_380));

        let agah_bp = json!({
            "data": {
                "tradableBalanceT1": 77_000_000,
                "tradableBalanceT2": 80_000_000,
                "lastBalance": 50_000_000
            }
        });
        assert_eq!(parse_buying_power_value(&agah_bp), Some(77_000_000));
    }

    #[tokio::test]
    async fn test_empty_password_rejected_even_in_dry_run() {
        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::MofidEasyTrader);
        cfg.dry_run = true;
        let adapter = HttpBrokerAdapter::new(cfg);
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

    #[tokio::test]
    async fn test_tadbir_happy_path_set_cookie_and_basic_authentication_header() {
        let saw_set_cookie_body = Arc::new(RwLock::new(String::new()));
        let saw_remain_auth = Arc::new(RwLock::new(Option::<String>::None));
        let saw_remain_xreq = Arc::new(RwLock::new(Option::<String>::None));
        let saw_remain_cookie = Arc::new(RwLock::new(Option::<String>::None));

        let sc_body = Arc::clone(&saw_set_cookie_body);
        let rem_auth = Arc::clone(&saw_remain_auth);
        let rem_xreq = Arc::clone(&saw_remain_xreq);
        let rem_cookie = Arc::clone(&saw_remain_cookie);

        let (base_url, handle) = spawn_mock_server(move |req| match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/Web/V2/Authenticate/GetFailedLoginIpAddress") => MockHttpResp::json(
                200,
                json!({ "Data": false, "IsSuccessfull": true, "MessageDesc": null }),
            ),
            ("POST", "/Web/V2/Authenticate/Login") => MockHttpResp::json(
                200,
                json!({
                    "Data": {
                        "UserName": "u1",
                        "Token": "tk-1",
                        "MustChangePasswordPeriodic": false,
                        "MustChangePassword": false,
                        "ActiveSms": false,
                        "ActiveOtp": false
                    },
                    "IsSuccessfull": true
                }),
            ),
            ("POST", "/Account/SetCookie") => {
                *sc_body.write().unwrap() = req.body.clone();
                MockHttpResp::html(302, "<html>Redirect</html>")
                    .with_header("Location", "/")
                    .with_header("Set-Cookie", "ASP.NET_SessionId=abc; Path=/; HttpOnly")
            }
            ("GET", "/Web/V1/Customer/GetRemain") => {
                *rem_auth.write().unwrap() = req.headers.get("authorization").cloned();
                *rem_xreq.write().unwrap() = req.headers.get("x-requested-with").cloned();
                *rem_cookie.write().unwrap() = req.headers.get("cookie").cloned();
                MockHttpResp::json(200, json!({ "Data": { "RealPower": 95000000 }, "IsSuccessfull": true }))
            }
            _ => MockHttpResp::text(404, "not found"),
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::DanayanTrader);
        cfg.dry_run = false;
        cfg.base_url = base_url;
        let adapter = HttpBrokerAdapter::new(cfg);
        let acc = Account::new(
            "دانایان".into(),
            "سهام".into(),
            BrokerKind::DanayanTrader,
            "u1".into(),
            "p1".into(),
        );

        let session = adapter.login(&acc, None).await.unwrap();
        assert_eq!(session.token, "tk-1");
        assert!(session
            .cookie_header
            .as_deref()
            .unwrap_or("")
            .contains("ASP.NET_SessionId=abc"));
        let sc_json: Value = serde_json::from_str(&saw_set_cookie_body.read().unwrap()).unwrap();
        assert_eq!(sc_json["Token"], "tk-1");
        assert_eq!(sc_json["UserName"], "u1");

        let bp = adapter.fetch_buying_power(&session).await.unwrap();
        assert_eq!(bp, 95_000_000);
        assert_eq!(
            saw_remain_auth.read().unwrap().as_deref(),
            Some("BasicAuthentication tk-1")
        );
        assert_eq!(
            saw_remain_xreq.read().unwrap().as_deref(),
            Some("XMLHttpRequest")
        );
        assert!(saw_remain_cookie
            .read()
            .unwrap()
            .as_deref()
            .unwrap_or("")
            .contains("ASP.NET_SessionId=abc"));

        handle.abort();
    }

    #[tokio::test]
    async fn test_tadbir_captcha_roundtrip_and_refresh() {
        let captcha_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let last_login_body = Arc::new(RwLock::new(String::new()));
        let cc = Arc::clone(&captcha_count);
        let llb = Arc::clone(&last_login_body);

        let (base_url, handle) = spawn_mock_server(move |req| match req.path.as_str() {
            "/Web/V2/Authenticate/GetFailedLoginIpAddress" => MockHttpResp::json(
                200,
                json!({ "Data": true, "IsSuccessfull": true }),
            ),
            "/Web/V1/Authenticate/GetCaptchaImage/Captcha" => {
                let n = cc.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                MockHttpResp::json(
                    200,
                    json!({
                        "Data": {
                            "Captcha": "data:image/png;base64,iVBORw0KGgo=",
                            "CaptchaKey": format!("ck-{n}")
                        },
                        "IsSuccessfull": true
                    }),
                )
            }
            "/Web/V2/Authenticate/Login" => {
                *llb.write().unwrap() = req.body.clone();
                let v: Value = serde_json::from_str(&req.body).unwrap();
                if v["Captcha"] == "1234" && v["CaptchaKey"] == "ck-1" {
                    MockHttpResp::json(
                        200,
                        json!({
                            "Data": { "UserName": "u1", "Token": "tk-cap" },
                            "IsSuccessfull": true
                        }),
                    )
                } else {
                    MockHttpResp::json(
                        200,
                        json!({
                            "Data": null,
                            "IsSuccessfull": false,
                            "MessageDesc": "کد امنیتی اشتباه است"
                        }),
                    )
                }
            }
            "/Account/SetCookie" => MockHttpResp::html(302, "")
                .with_header("Set-Cookie", "Auth=ok; HttpOnly"),
            _ => MockHttpResp::text(404, "not found"),
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::HafezTrader);
        cfg.dry_run = false;
        cfg.base_url = base_url;
        let adapter = HttpBrokerAdapter::new(cfg);
        let acc = Account::new(
            "حافظ".into(),
            "سهام".into(),
            BrokerKind::HafezTrader,
            "u1".into(),
            "p1".into(),
        );

        let err = adapter.login(&acc, None).await.unwrap_err();
        match err {
            BrokerError::CaptchaRequired {
                captcha_image_base64,
                ..
            } => {
                assert_eq!(captcha_image_base64.as_deref(), Some("iVBORw0KGgo="));
            }
            other => panic!("expected CaptchaRequired, got {other:?}"),
        }

        // Wrong captcha triggers refresh to ck-2
        let err2 = adapter.login(&acc, Some("9999")).await.unwrap_err();
        assert!(matches!(err2, BrokerError::CaptchaRequired { .. }));
        assert_eq!(
            captcha_count.load(std::sync::atomic::Ordering::SeqCst),
            2
        );

        // Explicit fetch_captcha gets ck-3
        let refreshed = adapter.fetch_captcha(&acc.id).await.unwrap();
        assert_eq!(refreshed.captcha_image_base64, "iVBORw0KGgo=");

        // Reset mock scenario: verify ck-1 flow succeeds when user submits matching code
        let (base_url2, handle2) = spawn_mock_server(move |req| match req.path.as_str() {
            "/Web/V2/Authenticate/GetFailedLoginIpAddress" => {
                MockHttpResp::json(200, json!({ "Data": true, "IsSuccessfull": true }))
            }
            "/Web/V1/Authenticate/GetCaptchaImage/Captcha" => MockHttpResp::json(
                200,
                json!({
                    "Data": { "Captcha": "AAAA", "CaptchaKey": "ck-42" },
                    "IsSuccessfull": true
                }),
            ),
            "/Web/V2/Authenticate/Login" => {
                let v: Value = serde_json::from_str(&req.body).unwrap();
                assert_eq!(v["Captcha"], "4242");
                assert_eq!(v["CaptchaKey"], "ck-42");
                MockHttpResp::json(
                    200,
                    json!({
                        "Data": { "UserName": "u1", "Token": "tk-42" },
                        "IsSuccessfull": true
                    }),
                )
            }
            "/Account/SetCookie" => {
                MockHttpResp::json(200, json!({ "ok": true })).with_header("Set-Cookie", "S=1")
            }
            _ => MockHttpResp::text(404, "not found"),
        })
        .await;

        let mut cfg2 = BrokerEndpointConfig::default_for(BrokerKind::DanayanTrader);
        cfg2.dry_run = false;
        cfg2.base_url = base_url2;
        let adapter2 = HttpBrokerAdapter::new(cfg2);
        assert!(matches!(
            adapter2.login(&acc, None).await.unwrap_err(),
            BrokerError::CaptchaRequired { .. }
        ));
        let sess = adapter2.login(&acc, Some("4242")).await.unwrap();
        assert_eq!(sess.token, "tk-42");

        handle.abort();
        handle2.abort();
    }

    #[tokio::test]
    async fn test_tadbir_otp_activesms_and_activeotp_flows() {
        let saw_otp_payload = Arc::new(RwLock::new(String::new()));
        let sop = Arc::clone(&saw_otp_payload);

        let (base_url, handle) = spawn_mock_server(move |req| match req.path.as_str() {
            "/Web/V2/Authenticate/GetFailedLoginIpAddress" => {
                MockHttpResp::json(200, json!({ "Data": false, "IsSuccessfull": true }))
            }
            "/Web/V1/Authenticate/GetCaptchaImage/Captcha" => MockHttpResp::json(
                200,
                json!({
                    "Data": { "Captcha": "BBBB", "CaptchaKey": "ck-otp" },
                    "IsSuccessfull": true
                }),
            ),
            "/Web/V2/Authenticate/Login" => {
                let v: Value = serde_json::from_str(&req.body).unwrap();
                if v["UserName"] == "sms_user" {
                    MockHttpResp::json(
                        200,
                        json!({
                            "Data": {
                                "UserName": "sms_user",
                                "Token": "otp-guid-sms",
                                "ActiveSms": true,
                                "ActiveOtp": false,
                                "PhoneNumber": "0912***89"
                            },
                            "IsSuccessfull": true
                        }),
                    )
                } else {
                    MockHttpResp::json(
                        200,
                        json!({
                            "Data": {
                                "UserName": "otp_user",
                                "Token": "otp-guid-app",
                                "ActiveSms": false,
                                "ActiveOtp": true
                            },
                            "IsSuccessfull": true
                        }),
                    )
                }
            }
            "/Web/V2/Authenticate/CheckOTP" => {
                *sop.write().unwrap() = req.body.clone();
                let v: Value = serde_json::from_str(&req.body).unwrap();
                let tk = if v["ContactPoint"] == "activeotp" {
                    "final-tk-app"
                } else {
                    "final-tk-sms"
                };
                MockHttpResp::json(
                    200,
                    json!({
                        "Data": { "UserName": v["UserName"], "Token": tk },
                        "IsSuccessfull": true
                    }),
                )
            }
            "/Account/SetCookie" => {
                MockHttpResp::html(302, "").with_header("Set-Cookie", "TadbirAuth=ok; HttpOnly")
            }
            _ => MockHttpResp::text(404, "not found"),
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::SkyTrader);
        cfg.dry_run = false;
        cfg.base_url = base_url;
        let adapter = HttpBrokerAdapter::new(cfg);

        let sms_acc = Account::new(
            "اسکای SMS".into(),
            "سهام".into(),
            BrokerKind::SkyTrader,
            "sms_user".into(),
            "p1".into(),
        );
        match adapter.login(&sms_acc, None).await.unwrap_err() {
            BrokerError::OtpRequired {
                contact_point,
                destination,
                ..
            } => {
                assert_eq!(contact_point, "activesms");
                assert_eq!(destination.as_deref(), Some("0912***89"));
            }
            other => panic!("expected OtpRequired, got {other:?}"),
        }
        let sess_sms = adapter.submit_otp(&sms_acc, "5566").await.unwrap();
        assert_eq!(sess_sms.token, "final-tk-sms");
        let sms_json: Value = serde_json::from_str(&saw_otp_payload.read().unwrap()).unwrap();
        assert_eq!(sms_json["OtpGuid"], "otp-guid-sms");
        assert_eq!(sms_json["ContactPoint"], "activesms");
        assert_eq!(sms_json["OtpValue"], "5566");

        // ActiveOtp triggers silent ensureCaptchaKey
        let otp_acc = Account::new(
            "اسکای OTP".into(),
            "سهام".into(),
            BrokerKind::SkyTrader,
            "otp_user".into(),
            "p1".into(),
        );
        match adapter.login(&otp_acc, None).await.unwrap_err() {
            BrokerError::OtpRequired { contact_point, .. } => {
                assert_eq!(contact_point, "activeotp");
            }
            other => panic!("expected OtpRequired, got {other:?}"),
        }
        let sess_otp = adapter.submit_otp(&otp_acc, "778899").await.unwrap();
        assert_eq!(sess_otp.token, "final-tk-app");
        let otp_json: Value = serde_json::from_str(&saw_otp_payload.read().unwrap()).unwrap();
        assert_eq!(otp_json["ContactPoint"], "activeotp");
        assert_eq!(otp_json["CaptchaKey"], "ck-otp");
        assert_eq!(otp_json["Captcha"], "");

        handle.abort();
    }

    #[tokio::test]
    async fn test_oidc_spa_custom_url_and_omex_persian_diagnostics() {
        let (base_url, handle) = spawn_mock_server(move |req| {
            let path_only = req.path.split('?').next().unwrap_or("");
            match path_only {
                "/connect/authorize" => {
                    MockHttpResp::html(503, "<html><title>503 Maintenance</title></html>")
                }
                "/bidar/login" => {
                    MockHttpResp::html(403, "<html><body>Forbidden SPA</body></html>")
                }
                "/bidar/spa" => {
                    MockHttpResp::html(200, "<!doctype html><html><title>Bidar SPA</title></html>")
                }
                "/exir/login" => MockHttpResp::text(404, "Not Found"),
                _ => MockHttpResp::text(404, "not found"),
            }
        })
        .await;

        // Direct OIDC brokers report clear Persian HTTP/URL diagnostics if /connect/authorize fails
        for kind in [
            BrokerKind::MofidEasyTrader,
            BrokerKind::AgahWeb,
            BrokerKind::FarabiHelium,
        ] {
            let mut cfg = BrokerEndpointConfig::default_for(kind);
            cfg.dry_run = false;
            cfg.web_login_url = Some(base_url.clone());
            let adapter = HttpBrokerAdapter::new(cfg);
            let acc = Account::new("t".into(), "c".into(), kind, "u".into(), "p".into());
            let err = adapter.login(&acc, None).await.unwrap_err().to_string();
            assert!(!err.contains("<html>"), "raw HTML leaked in: {err}");
            assert!(
                err.contains(&base_url),
                "missing URL in OIDC error: {err}"
            );
            assert!(
                err.contains("503") || err.contains("404"),
                "missing HTTP status in OIDC error: {err}"
            );
        }

        // SPA fallback (Bidar) & custom portal (Exir) diagnostics include status, URL & guidance
        for (kind, path, expected_status, expect_spa_hint) in [
            (BrokerKind::BidarTrader, "/bidar/login", "403", true),
            (BrokerKind::BidarTrader, "/bidar/spa", "200", true),
            (BrokerKind::ExirWeb, "/exir/login", "404", false),
        ] {
            let mut cfg = BrokerEndpointConfig::default_for(kind);
            cfg.dry_run = false;
            cfg.base_url = base_url.clone();
            cfg.login_path = path.to_string();
            let adapter = HttpBrokerAdapter::new(cfg);
            let acc = Account::new("t".into(), "c".into(), kind, "u".into(), "p".into());
            let err = adapter.login(&acc, None).await.unwrap_err().to_string();
            assert!(err.contains(expected_status), "missing status in: {err}");
            assert!(err.contains(&base_url), "missing URL in: {err}");
            assert!(!err.contains("<html>"), "raw HTML leaked in: {err}");
            if expect_spa_hint {
                assert!(err.contains("SPA"), "missing SPA hint in: {err}");
                assert!(err.contains("مرورگر"), "missing browser fallback hint in: {err}");
            } else {
                assert!(err.contains("پرتال"), "missing custom portal hint in: {err}");
            }
        }

        // Unconfigured Omex returns clear Persian error without touching omex.ir
        let mut omex_cfg = BrokerEndpointConfig::default_for(BrokerKind::Omex);
        omex_cfg.dry_run = false;
        let omex_adapter = HttpBrokerAdapter::new(omex_cfg);
        let omex_acc = Account::new(
            "امکس".into(),
            "سهام".into(),
            BrokerKind::Omex,
            "u".into(),
            "p".into(),
        );
        let omex_err = omex_adapter.login(&omex_acc, None).await.unwrap_err().to_string();
        assert!(omex_err.contains("امکس"));
        assert!(!omex_err.contains("omex.ir"));

        handle.abort();
    }

    #[tokio::test]
    async fn test_strict_buying_power_and_manual_session_validation() {
        let mode = Arc::new(RwLock::new("401".to_string()));
        let m = Arc::clone(&mode);
        let (base_url, handle) = spawn_mock_server(move |_req| {
            let cur = m.read().unwrap().clone();
            match cur.as_str() {
                "401" => MockHttpResp::text(401, "Unauthorized"),
                "403" => MockHttpResp::text(403, "Forbidden"),
                "html" => MockHttpResp::html(200, "<html><title>Login</title></html>"),
                "text" => MockHttpResp::text(200, "Up and running  + http://api.com:8044"),
                "false_env" => MockHttpResp::json(
                    200,
                    json!({ "IsSuccessfull": false, "MessageDesc": "توکن نامعتبر" }),
                ),
                _ => MockHttpResp::json(200, json!({ "Data": { "RealPower": 90_000_000 } })),
            }
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::DanayanTrader);
        cfg.dry_run = false;
        cfg.base_url = base_url;
        cfg.cookie_header = Some("ASP.NET_SessionId=stale".into());
        let adapter = HttpBrokerAdapter::new(cfg);
        let acc = Account::new(
            "t".into(),
            "c".into(),
            BrokerKind::DanayanTrader,
            "u".into(),
            "p".into(),
        );
        let sess = SessionState {
            account_id: acc.id.clone(),
            broker: BrokerKind::DanayanTrader,
            token: "tok".into(),
            cookie_header: Some("ASP.NET_SessionId=stale".into()),
            buying_power: 12345,
            bourse_code: None,
            logged_in_at: Utc::now(),
            dry_run: false,
        };

        for bad in ["401", "403", "html", "text", "false_env"] {
            *mode.write().unwrap() = bad.to_string();
            assert!(
                adapter.fetch_buying_power(&sess).await.is_err(),
                "expected Err for mode {bad}"
            );
            assert!(
                adapter.login(&acc, None).await.is_err(),
                "expected manual login Err for mode {bad}"
            );
        }

        *mode.write().unwrap() = "ok".to_string();
        let bp = adapter.fetch_buying_power(&sess).await.unwrap();
        assert_eq!(bp, 90_000_000);
        let manual_sess = adapter.login(&acc, None).await.unwrap();
        assert_eq!(manual_sess.buying_power, 90_000_000);

        handle.abort();
    }

    #[tokio::test]
    async fn test_safe_place_order_rejects_unconfirmed_and_html_responses() {
        let mode = Arc::new(RwLock::new("html".to_string()));
        let m = Arc::clone(&mode);
        let (base_url, handle) = spawn_mock_server(move |_req| {
            let cur = m.read().unwrap().clone();
            match cur.as_str() {
                "html" => MockHttpResp::html(200, "<html><title>Login</title></html>"),
                "text" => MockHttpResp::text(200, "Up and running"),
                "empty_json" => MockHttpResp::json(200, json!({})),
                "rejected" => MockHttpResp::json(
                    200,
                    json!({ "IsSuccessfull": false, "MessageDesc": "رد شد" }),
                ),
                "401" => MockHttpResp::text(401, "Unauthorized"),
                _ => MockHttpResp::json(
                    200,
                    json!({ "IsSuccessfull": true, "Data": { "OrderId": "T-99" } }),
                ),
            }
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::DanayanTrader);
        cfg.dry_run = false;
        cfg.base_url = base_url;
        let adapter = HttpBrokerAdapter::new(cfg);
        let acc = Account::new(
            "t".into(),
            "c".into(),
            BrokerKind::DanayanTrader,
            "u".into(),
            "p".into(),
        );
        let sess = SessionState {
            account_id: acc.id.clone(),
            broker: BrokerKind::DanayanTrader,
            token: "tok".into(),
            cookie_header: None,
            buying_power: 0,
            bourse_code: None,
            logged_in_at: Utc::now(),
            dry_run: false,
        };
        let req = OrderRequest {
            symbol_isin: "IRO1FOLD0001".into(),
            symbol_name: "فولاد".into(),
            side: OrderSide::Buy,
            price: 4500,
            quantity: 100,
            validity: OrderValidity::Day,
            use_buying_power: false,
        };

        for bad in ["html", "text", "empty_json", "rejected", "401"] {
            *mode.write().unwrap() = bad.to_string();
            let res = adapter.place_order(&sess, &acc, &req).await.unwrap();
            assert!(!res.success, "mode {bad} should not succeed");
        }
        *mode.write().unwrap() = "rejected".to_string();
        assert_eq!(
            adapter
                .place_order(&sess, &acc, &req)
                .await
                .unwrap()
                .message,
            "رد شد"
        );

        *mode.write().unwrap() = "ok".to_string();
        let ok_res = adapter.place_order(&sess, &acc, &req).await.unwrap();
        assert!(ok_res.success);
        assert_eq!(ok_res.broker_order_id.as_deref(), Some("T-99"));

        handle.abort();
    }

    #[tokio::test]
    async fn test_tadbir_non_captcha_failure_returns_auth_failed_with_url() {
        let (base_url, handle) = spawn_mock_server(move |req| match req.path.as_str() {
            "/Web/V2/Authenticate/GetFailedLoginIpAddress" => {
                MockHttpResp::json(200, json!({ "Data": false, "IsSuccessfull": true }))
            }
            "/Web/V1/Authenticate/GetCaptchaImage/Captcha" => MockHttpResp::json(
                200,
                json!({
                    "Data": { "Captcha": "AAAA", "CaptchaKey": "ck-1" },
                    "IsSuccessfull": true
                }),
            ),
            "/Web/V2/Authenticate/Login" => MockHttpResp::json(
                200,
                json!({
                    "Data": null,
                    "IsSuccessfull": false,
                    "MessageDesc": "نام کاربری یا کلمه عبور اشتباه است"
                }),
            ),
            _ => MockHttpResp::text(404, "not found"),
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::DanayanTrader);
        cfg.dry_run = false;
        cfg.base_url = base_url.clone();
        let adapter = HttpBrokerAdapter::new(cfg);
        let acc = Account::new(
            "دانایان".into(),
            "سهام".into(),
            BrokerKind::DanayanTrader,
            "u1".into(),
            "wrong_pass".into(),
        );

        let err = adapter.login(&acc, None).await.unwrap_err();
        match err {
            BrokerError::AuthFailed(msg) => {
                assert!(msg.contains("نام کاربری یا کلمه عبور اشتباه است"), "msg: {msg}");
                assert!(msg.contains(&base_url), "missing URL in: {msg}");
                assert!(
                    msg.contains("/Web/V2/Authenticate/Login"),
                    "missing login path in: {msg}"
                );
            }
            other => panic!("expected AuthFailed, got {other:?}"),
        }

        handle.abort();
    }

    #[tokio::test]
    async fn test_buying_power_rejects_empty_json_and_unconfirmed_order_has_no_id() {
        let (base_url, handle) = spawn_mock_server(move |req| match req.path.as_str() {
            "/Web/V1/Customer/GetRemain" => MockHttpResp::json(200, json!({})),
            "/Web/V1/Order/Post" => MockHttpResp::json(
                200,
                json!({
                    "IsSuccessfull": false,
                    "Data": { "OrderId": "UNCONFIRMED-123" },
                    "MessageDesc": "اعتبار کافی نیست"
                }),
            ),
            _ => MockHttpResp::text(404, "not found"),
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::DanayanTrader);
        cfg.dry_run = false;
        cfg.base_url = base_url;
        let adapter = HttpBrokerAdapter::new(cfg);
        let acc = Account::new(
            "t".into(),
            "c".into(),
            BrokerKind::DanayanTrader,
            "u".into(),
            "p".into(),
        );
        let sess = SessionState {
            account_id: acc.id.clone(),
            broker: BrokerKind::DanayanTrader,
            token: "tok".into(),
            cookie_header: None,
            buying_power: 50_000,
            bourse_code: None,
            logged_in_at: Utc::now(),
            dry_run: false,
        };

        let bp_err = adapter.fetch_buying_power(&sess).await.unwrap_err();
        assert!(
            matches!(bp_err, BrokerError::Protocol(_)),
            "expected Protocol error for empty {{}}, got {bp_err:?}"
        );

        let req = OrderRequest {
            symbol_isin: "IRO1FOLD0001".into(),
            symbol_name: "فولاد".into(),
            side: OrderSide::Buy,
            price: 4500,
            quantity: 100,
            validity: OrderValidity::Day,
            use_buying_power: false,
        };
        let ord_res = adapter.place_order(&sess, &acc, &req).await.unwrap();
        assert!(!ord_res.success);
        assert_eq!(ord_res.broker_order_id, None);
        assert_eq!(ord_res.message, "اعتبار کافی نیست");

        handle.abort();
    }

    #[tokio::test]
    async fn test_opaque_colon_tokens_and_single_merged_cookie_header() {
        let recorded = Arc::new(RwLock::new(Vec::<MockHttpReq>::new()));
        let rec = Arc::clone(&recorded);
        let (base_url, handle) = spawn_mock_server(move |req| {
            rec.write().unwrap().push(req.clone());
            match req.path.as_str() {
                "/Web/V2/Authenticate/GetFailedLoginIpAddress" => {
                    MockHttpResp::json(200, json!({ "Data": false, "IsSuccessfull": true }))
                }
                "/Web/V2/Authenticate/Login" => MockHttpResp::json(
                    200,
                    json!({
                        "Data": { "UserName": "u1", "Token": "uid42:hmac_secret_xyz" },
                        "IsSuccessfull": true
                    }),
                ),
                "/Account/SetCookie" => {
                    MockHttpResp::html(302, "").with_header("Set-Cookie", "ASP.NET_SessionId=s1; HttpOnly")
                }
                "/Web/V1/Customer/GetRemain" | "/easy/api/money" | "/api/v1/oms/remain" => {
                    MockHttpResp::json(200, json!({ "Data": { "RealPower": 77_000_000 }, "IsSuccessfull": true }))
                }
                "/Web/V1/Order/Post" => {
                    MockHttpResp::json(200, json!({ "IsSuccessfull": true, "Data": { "OrderId": "OK-1" } }))
                }
                _ => MockHttpResp::text(404, "not found"),
            }
        })
        .await;

        // 1) Tadbir token containing ':' must remain Authorization: BasicAuthentication uid42:hmac_secret_xyz
        let mut tadbir_cfg = BrokerEndpointConfig::default_for(BrokerKind::DanayanTrader);
        tadbir_cfg.dry_run = false;
        tadbir_cfg.base_url = base_url.clone();
        let tadbir_adapter = HttpBrokerAdapter::new(tadbir_cfg);
        let acc = Account::new("t".into(), "c".into(), BrokerKind::DanayanTrader, "u1".into(), "p1".into());
        let sess = tadbir_adapter.login(&acc, None).await.unwrap();
        assert_eq!(sess.token, "uid42:hmac_secret_xyz");
        assert_eq!(tadbir_adapter.fetch_buying_power(&sess).await.unwrap(), 77_000_000);

        let valid_req = OrderRequest {
            symbol_isin: "IRO1FOLD0001".into(),
            symbol_name: "فولاد".into(),
            side: OrderSide::Buy,
            price: 4500,
            quantity: 100,
            validity: OrderValidity::Day,
            use_buying_power: false,
        };
        let ord = tadbir_adapter.place_order(&sess, &acc, &valid_req).await.unwrap();
        assert!(ord.success);

        {
            let reqs = recorded.read().unwrap();
            let remain_req = reqs.iter().find(|r| r.path == "/Web/V1/Customer/GetRemain").unwrap();
            assert_eq!(
                remain_req.headers.get("authorization").map(String::as_str),
                Some("BasicAuthentication uid42:hmac_secret_xyz")
            );
            assert!(!remain_req.headers.contains_key("uid42"));
            let order_req = reqs.iter().find(|r| r.path == "/Web/V1/Order/Post").unwrap();
            assert_eq!(
                order_req.headers.get("authorization").map(String::as_str),
                Some("BasicAuthentication uid42:hmac_secret_xyz")
            );
            assert!(!order_req.headers.contains_key("uid42"));
        }

        // 2) Mofid/GenericRest opaque token containing ':' must remain Authorization: Bearer urn:oauth2:tok
        recorded.write().unwrap().clear();
        let mut mofid_cfg = BrokerEndpointConfig::default_for(BrokerKind::MofidEasyTrader);
        mofid_cfg.dry_run = false;
        mofid_cfg.base_url = base_url.clone();
        mofid_cfg.api_base_url = Some(base_url.clone());
        let mofid_adapter = HttpBrokerAdapter::new(mofid_cfg);
        let mofid_sess = SessionState {
            account_id: "m1".into(),
            broker: BrokerKind::MofidEasyTrader,
            token: "urn:oauth2:opaque_token_abc".into(),
            cookie_header: None,
            buying_power: 0,
            bourse_code: None,
            logged_in_at: Utc::now(),
            dry_run: false,
        };
        assert_eq!(mofid_adapter.fetch_buying_power(&mofid_sess).await.unwrap(), 77_000_000);
        {
            let reqs = recorded.read().unwrap();
            let remain_req = reqs.last().unwrap();
            assert_eq!(
                remain_req.headers.get("authorization").map(String::as_str),
                Some("Bearer urn:oauth2:opaque_token_abc")
            );
            assert!(!remain_req.headers.contains_key("urn"));
        }

        // 3) custom_auth_header = "Cookie: b=2" + cookie_header = "a=1" emits ONE merged Cookie header
        recorded.write().unwrap().clear();
        let mut cookie_cfg = BrokerEndpointConfig::default_for(BrokerKind::DanayanTrader);
        cookie_cfg.dry_run = false;
        cookie_cfg.base_url = base_url;
        cookie_cfg.cookie_header = Some("a=1; shared=old".into());
        cookie_cfg.custom_auth_header = Some("Cookie: shared=new; b=2".into());
        let cookie_adapter = HttpBrokerAdapter::new(cookie_cfg);
        let manual_sess = cookie_adapter.login(&acc, None).await.unwrap();
        assert_eq!(manual_sess.buying_power, 77_000_000);
        {
            let reqs = recorded.read().unwrap();
            let remain_req = reqs.last().unwrap();
            let cookie_headers: Vec<&str> = remain_req
                .raw_headers
                .iter()
                .filter(|(k, _)| k == "cookie")
                .map(|(_, v)| v.as_str())
                .collect();
            assert_eq!(cookie_headers.len(), 1, "expected single merged Cookie header, got {cookie_headers:?}");
            let merged = cookie_headers[0];
            assert!(merged.contains("a=1"), "missing a=1 in {merged}");
            assert!(merged.contains("b=2"), "missing b=2 in {merged}");
            assert!(merged.contains("shared=new"), "missing shared=new in {merged}");
            assert!(!merged.contains("shared=old"), "stale shared=old in {merged}");
        }

        handle.abort();
    }

    #[tokio::test]
    async fn test_place_and_edit_order_reject_invalid_inputs_without_http() {
        let hit_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hc = Arc::clone(&hit_count);
        let (base_url, handle) = spawn_mock_server(move |_req| {
            hc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            MockHttpResp::json(200, json!({ "IsSuccessfull": true, "Data": { "OrderId": "SHOULD-NOT-FIRE" } }))
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::DanayanTrader);
        cfg.dry_run = false;
        cfg.base_url = base_url;
        let adapter = HttpBrokerAdapter::new(cfg);
        let acc = Account::new("t".into(), "c".into(), BrokerKind::DanayanTrader, "u".into(), "p".into());
        let sess = SessionState {
            account_id: acc.id.clone(),
            broker: BrokerKind::DanayanTrader,
            token: "tok".into(),
            cookie_header: None,
            buying_power: 0,
            bourse_code: None,
            logged_in_at: Utc::now(),
            dry_run: false,
        };

        for bad_order in [
            OrderRequest {
                symbol_isin: "   ".into(),
                symbol_name: "فولاد".into(),
                side: OrderSide::Buy,
                price: 4500,
                quantity: 100,
                validity: OrderValidity::Day,
                use_buying_power: false,
            },
            OrderRequest {
                symbol_isin: "IRO1FOLD0001".into(),
                symbol_name: "فولاد".into(),
                side: OrderSide::Buy,
                price: 0,
                quantity: 100,
                validity: OrderValidity::Day,
                use_buying_power: false,
            },
            OrderRequest {
                symbol_isin: "IRO1FOLD0001".into(),
                symbol_name: "فولاد".into(),
                side: OrderSide::Buy,
                price: 4500,
                quantity: 0,
                validity: OrderValidity::Day,
                use_buying_power: false,
            },
            OrderRequest {
                symbol_isin: "IRO1FOLD0001".into(),
                symbol_name: "فولاد".into(),
                side: OrderSide::Sell,
                price: -10,
                quantity: -5,
                validity: OrderValidity::Day,
                use_buying_power: false,
            },
        ] {
            let res = adapter.place_order(&sess, &acc, &bad_order).await.unwrap();
            assert!(!res.success, "expected rejection for {bad_order:?}");
            assert_eq!(res.broker_order_id, None);
        }

        assert!(adapter.edit_order(&sess, "", 4500, 100).await.is_err());
        assert!(adapter.edit_order(&sess, "ORD-1", 0, 100).await.is_err());
        assert!(adapter.edit_order(&sess, "ORD-1", 4500, 0).await.is_err());
        assert_eq!(hit_count.load(std::sync::atomic::Ordering::SeqCst), 0);

        handle.abort();
    }

    #[tokio::test]
    async fn test_cancel_order_rejects_empty_order_id_without_http() {
        let hit_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hc = Arc::clone(&hit_count);
        let (base_url, handle) = spawn_mock_server(move |_req| {
            hc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            MockHttpResp::json(200, json!({ "IsSuccessfull": true }))
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::DanayanTrader);
        cfg.dry_run = false;
        cfg.base_url = base_url;
        let adapter = HttpBrokerAdapter::new(cfg);
        let sess = SessionState {
            account_id: "acc-1".into(),
            broker: BrokerKind::DanayanTrader,
            token: "tok".into(),
            cookie_header: None,
            buying_power: 0,
            bourse_code: None,
            logged_in_at: Utc::now(),
            dry_run: false,
        };

        for bad_id in ["", "   ", "\t\n"] {
            let err = adapter.cancel_order(&sess, bad_id).await.unwrap_err();
            assert!(
                matches!(err, BrokerError::Protocol(_)),
                "expected BrokerError::Protocol for {bad_id:?}, got {err:?}"
            );
        }
        assert_eq!(hit_count.load(std::sync::atomic::Ordering::SeqCst), 0);

        handle.abort();
    }

    fn parse_form_urlencoded(body: &str) -> HashMap<String, String> {
        Url::parse(&format!("https://placeholder.local/?{body}"))
            .map(|u| {
                u.query_pairs()
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect()
            })
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn mofid_oidc_direct_login_full_pkce_flow() {
        let pkce_challenge = Arc::new(RwLock::new(String::new()));
        let seen_token_form = Arc::new(RwLock::new(HashMap::<String, String>::new()));
        let seen_post_form = Arc::new(RwLock::new(HashMap::<String, String>::new()));
        let same_login_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let pc = Arc::clone(&pkce_challenge);
        let stf = Arc::clone(&seen_token_form);
        let spf = Arc::clone(&seen_post_form);
        let slh = Arc::clone(&same_login_hits);

        let (base_url, handle) = spawn_mock_server(move |req| {
            let path_only = req.path.split('?').next().unwrap_or("");
            match (req.method.as_str(), path_only) {
                ("GET", "/connect/authorize") => {
                    if let Some(cc) = extract_query_param(&req.path, "code_challenge") {
                        *pc.write().unwrap() = cc;
                    }
                    let redir = extract_query_param(&req.path, "redirect_uri").unwrap_or_default();
                    let state = extract_query_param(&req.path, "state").unwrap_or_default();
                    let ret = format!(
                        "/connect/authorize/callback?client_id=easy_pkce&redirect_uri={}&state={state}",
                        redir
                    );
                    MockHttpResp::html(302, "")
                        .with_header(
                            "Location",
                            &format!("/Login?ReturnUrl={}", ret.replace('&', "%26").replace('?', "%3F").replace('=', "%3D")),
                        )
                        .with_header("Set-Cookie", "idsrv.xsrf=xs1; Path=/; HttpOnly")
                }
                ("GET", "/Login") => {
                    let ret = extract_query_param(&req.path, "ReturnUrl").unwrap_or_default();
                    MockHttpResp::html(
                        200,
                        &format!(
                            r#"<!doctype html><html><body>
                            <form method="post" action="/Login">
                              <input name="Username" type="text" />
                              <input name="Password" type="password" />
                              <input name="ReturnUrl" type="hidden" value="{ret}" />
                              <input name="__RequestVerificationToken" type="hidden" value="rv-mofid-1" />
                            </form></body></html>"#
                        ),
                    )
                    .with_header("Set-Cookie", ".AspNetCore.Antiforgery=af1; Path=/; HttpOnly")
                }
                ("POST", "/Login") => {
                    let form = parse_form_urlencoded(&req.body);
                    *spf.write().unwrap() = form.clone();
                    let cookie = req.headers.get("cookie").cloned().unwrap_or_default();
                    if form.get("Username").map(String::as_str) == Some("0011223344")
                        && form.get("Password").map(String::as_str) == Some("mofid-pass")
                        && form.get("__RequestVerificationToken").map(String::as_str)
                            == Some("rv-mofid-1")
                        && cookie.contains("af1")
                    {
                        MockHttpResp::html(302, "")
                            .with_header(
                                "Location",
                                "/connect/authorize/callback?client_id=easy_pkce",
                            )
                            .with_header("Set-Cookie", ".AspNetCore.Identity.Application=id-mofid; HttpOnly")
                    } else {
                        MockHttpResp::html(200, r#"<div class="validation-summary-errors">نام کاربری اشتباه است</div>"#)
                    }
                }
                ("GET", "/connect/authorize/callback") => {
                    let cookie = req.headers.get("cookie").cloned().unwrap_or_default();
                    if cookie.contains("id-mofid") {
                        MockHttpResp::html(302, "").with_header(
                            "Location",
                            "https://d.easytrader.ir/auth-callback?code=mofid-code-777&state=ok",
                        )
                    } else {
                        MockHttpResp::text(401, "missing session cookie")
                    }
                }
                ("POST", "/connect/token") => {
                    let form = parse_form_urlencoded(&req.body);
                    *stf.write().unwrap() = form.clone();
                    MockHttpResp::json(
                        200,
                        json!({
                            "access_token": "jwt.mofid.access.token",
                            "token_type": "Bearer",
                            "expires_in": 3600
                        }),
                    )
                }
                ("POST", "/easy/api/account/same-login") => {
                    assert_eq!(
                        req.headers.get("authorization").map(String::as_str),
                        Some("Bearer jwt.mofid.access.token")
                    );
                    assert!(
                        !req.headers.contains_key("cookie"),
                        "SSO cookies must not be forwarded to api-mts Bearer calls"
                    );
                    slh.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    MockHttpResp::json(200, json!({}))
                }
                _ => MockHttpResp::text(404, "not found"),
            }
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::MofidEasyTrader);
        cfg.dry_run = false;
        cfg.web_login_url = Some(base_url.clone());
        cfg.api_base_url = Some(base_url.clone());
        let adapter = HttpBrokerAdapter::new(cfg);
        let acc = Account::new(
            "مفید".into(),
            "سهام".into(),
            BrokerKind::MofidEasyTrader,
            "0011223344".into(),
            "mofid-pass".into(),
        );

        let sess = adapter.login(&acc, None).await.unwrap();
        assert_eq!(sess.token, "jwt.mofid.access.token");
        assert_eq!(same_login_hits.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(sess
            .cookie_header
            .as_deref()
            .unwrap_or("")
            .contains("id-mofid"));

        // Verify SHA-256 PKCE code_verifier matches code_challenge sent to /connect/authorize
        let token_form = seen_token_form.read().unwrap().clone();
        assert_eq!(
            token_form.get("grant_type").map(String::as_str),
            Some("authorization_code")
        );
        assert_eq!(token_form.get("client_id").map(String::as_str), Some("easy_pkce"));
        assert_eq!(token_form.get("code").map(String::as_str), Some("mofid-code-777"));
        let verifier = token_form.get("code_verifier").unwrap();
        let expected_cc = B64_URL.encode(Sha256::digest(verifier.as_bytes()));
        assert_eq!(expected_cc, *pkce_challenge.read().unwrap());

        handle.abort();
    }

    #[tokio::test]
    async fn mofid_oidc_otp_challenge_and_submit() {
        let (base_url, handle) = spawn_mock_server(move |req| {
            let path_only = req.path.split('?').next().unwrap_or("");
            match (req.method.as_str(), path_only) {
                ("GET", "/connect/authorize") => MockHttpResp::html(302, "")
                    .with_header("Location", "/Login?ReturnUrl=%2Fconnect%2Fauthorize%2Fcallback"),
                ("GET", "/Login") => MockHttpResp::html(
                    200,
                    r#"<form method="post" action="/Login">
                        <input name="Username" type="text" />
                        <input name="Password" type="password" />
                        <input name="ReturnUrl" type="hidden" value="/connect/authorize/callback" />
                        <input name="__RequestVerificationToken" type="hidden" value="rv-1" />
                    </form>"#,
                )
                .with_header("Set-Cookie", "af=1; HttpOnly"),
                ("POST", "/Login") => MockHttpResp::html(302, "")
                    .with_header("Location", "/Account/LoginWith2fa?ReturnUrl=%2Fconnect%2Fauthorize%2Fcallback")
                    .with_header("Set-Cookie", "Identity.TwoFactorUserId=u2fa; HttpOnly"),
                ("GET", "/Account/LoginWith2fa") => MockHttpResp::html(
                    200,
                    r#"<form method="post" action="/Account/LoginWith2fa">
                        <input name="TwoFactorCode" type="text" />
                        <input name="ReturnUrl" type="hidden" value="/connect/authorize/callback" />
                        <input name="__RequestVerificationToken" type="hidden" value="rv-otp" />
                    </form>"#,
                ),
                ("POST", "/Account/LoginWith2fa") => {
                    let form = parse_form_urlencoded(&req.body);
                    if form.get("TwoFactorCode").map(String::as_str) == Some("654321")
                        && form.get("__RequestVerificationToken").map(String::as_str) == Some("rv-otp")
                    {
                        MockHttpResp::html(302, "")
                            .with_header("Location", "/connect/authorize/callback")
                            .with_header("Set-Cookie", ".AspNetCore.Identity.Application=ok2fa; HttpOnly")
                    } else {
                        MockHttpResp::html(200, r#"<div class="alert-danger">کد دو مرحله‌ای اشتباه است</div>"#)
                    }
                }
                ("GET", "/connect/authorize/callback") => MockHttpResp::html(302, "")
                    .with_header("Location", "https://d.easytrader.ir/auth-callback?code=mofid-otp-code"),
                ("POST", "/connect/token") => MockHttpResp::json(
                    200,
                    json!({ "access_token": "jwt.mofid.after.otp" }),
                ),
                ("POST", "/easy/api/account/same-login") => MockHttpResp::json(200, json!({})),
                _ => MockHttpResp::text(404, "not found"),
            }
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::MofidEasyTrader);
        cfg.dry_run = false;
        cfg.web_login_url = Some(base_url.clone());
        cfg.api_base_url = Some(base_url);
        let adapter = HttpBrokerAdapter::new(cfg);
        let acc = Account::new(
            "مفید 2FA".into(),
            "سهام".into(),
            BrokerKind::MofidEasyTrader,
            "user".into(),
            "pass".into(),
        );

        let err = adapter.login(&acc, None).await.unwrap_err();
        assert!(
            matches!(err, BrokerError::OtpRequired { .. }),
            "expected OtpRequired, got {err:?}"
        );

        let sess = adapter.submit_otp(&acc, "654321").await.unwrap();
        assert_eq!(sess.token, "jwt.mofid.after.otp");

        handle.abort();
    }

    #[tokio::test]
    async fn agah_oidc_direct_login_captcha_refresh_and_pkce_flow() {
        let cap_counter = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen_post_form = Arc::new(RwLock::new(HashMap::<String, String>::new()));
        let cc = Arc::clone(&cap_counter);
        let spf = Arc::clone(&seen_post_form);

        let (base_url, handle) = spawn_mock_server(move |req| {
            let path_only = req.path.split('?').next().unwrap_or("");
            match (req.method.as_str(), path_only) {
                ("GET", "/connect/authorize") => MockHttpResp::html(302, "").with_header(
                    "Location",
                    "/Account/Login?ReturnUrl=%2Fconnect%2Fauthorize%2Fcallback",
                ),
                ("GET", "/Account/Login") => MockHttpResp::html(
                    200,
                    r#"<form method="post" action="/?handler=Login">
                        <input name="Username" type="text" />
                        <input name="Password" type="password" />
                        <input name="Captcha" type="text" />
                        <input name="CapId" type="hidden" />
                        <input name="InvokerSystemKey" type="hidden" value="" />
                        <input name="RequestTypeId" type="hidden" value="1" />
                        <input name="ReturnUrl" type="hidden" value="/connect/authorize/callback" />
                        <input name="__RequestVerificationToken" type="hidden" value="rv-agah-1" />
                    </form>"#,
                )
                .with_header("Set-Cookie", "agah.af=ok; HttpOnly"),
                ("GET", "/Captcha/Captcha") => {
                    let n = cc.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                    MockHttpResp::json(
                        200,
                        json!({
                            "image": null,
                            "base64": "/9j/4AAQSkZJRgABAQAAAQABAAD/",
                            "id": format!("cap-uuid-{n}")
                        }),
                    )
                }
                ("POST", "/") => {
                    let form = parse_form_urlencoded(&req.body);
                    *spf.write().unwrap() = form.clone();
                    if form.get("CapId").map(String::as_str) == Some("cap-uuid-2")
                        && form.get("Captcha").map(String::as_str) == Some("7890")
                        && form.get("__RequestVerificationToken").map(String::as_str)
                            == Some("rv-agah-1")
                    {
                        MockHttpResp::html(302, "")
                            .with_header("Location", "/connect/authorize/callback")
                            .with_header("Set-Cookie", "agah.auth=sess2; HttpOnly")
                    } else {
                        MockHttpResp::html(200, r#"<div class="text-danger">کد امنیتی نامعتبر است</div>"#)
                    }
                }
                ("GET", "/connect/authorize/callback") => MockHttpResp::html(302, "")
                    .with_header("Location", "https://online.agah.com?code=agah-code-999"),
                ("POST", "/connect/token") => {
                    let form = parse_form_urlencoded(&req.body);
                    if form.get("client_id").map(String::as_str) == Some("tse_online_client_spa")
                        && form.get("code").map(String::as_str) == Some("agah-code-999")
                    {
                        MockHttpResp::json(200, json!({ "access_token": "jwt.agah.live" }))
                    } else {
                        MockHttpResp::text(400, "invalid token request")
                    }
                }
                ("POST", "/api/v1/users/oidc-authenticate") => {
                    let body_json: Value = serde_json::from_str(&req.body).unwrap_or(Value::Null);
                    assert_eq!(body_json["clientKey"], AGAH_CLIENT_KEY);
                    assert_eq!(
                        req.headers.get("authorizationoidc").map(String::as_str),
                        Some("Bearer jwt.agah.live")
                    );
                    MockHttpResp::json(
                        200,
                        json!({
                            "errorCode": -1,
                            "data": {
                                "accessToken": "agah.oms.exchanged",
                                "refreshToken": "agah.ref.1",
                                "bourseCode": "AGH-101",
                                "userIdentifier": "agah-uid-1"
                            }
                        }),
                    )
                }
                _ => MockHttpResp::text(404, "not found"),
            }
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::AgahWeb);
        cfg.dry_run = false;
        cfg.web_login_url = Some(base_url.clone());
        cfg.api_base_url = Some(base_url);
        let adapter = HttpBrokerAdapter::new(cfg);
        let acc = Account::new(
            "آگاه".into(),
            "سهام".into(),
            BrokerKind::AgahWeb,
            "agah-u".into(),
            "agah-p".into(),
        );

        let err = adapter.login(&acc, None).await.unwrap_err();
        match err {
            BrokerError::CaptchaRequired {
                captcha_image_base64,
                ..
            } => {
                assert_eq!(
                    captcha_image_base64.as_deref(),
                    Some("/9j/4AAQSkZJRgABAQAAAQABAAD/")
                );
            }
            other => panic!("expected CaptchaRequired, got {other:?}"),
        }

        let refreshed = adapter.fetch_captcha(&acc.id).await.unwrap();
        assert!(refreshed.captcha_image_base64.starts_with("/9j/"));

        let sess = adapter.login(&acc, Some("7890")).await.unwrap();
        assert_eq!(sess.token, "agah.oms.exchanged");
        assert_eq!(sess.bourse_code.as_deref(), Some("AGH-101"));
        let posted = seen_post_form.read().unwrap().clone();
        assert_eq!(posted.get("CapId").map(String::as_str), Some("cap-uuid-2"));
        assert_eq!(posted.get("Captcha").map(String::as_str), Some("7890"));

        handle.abort();
    }

    #[tokio::test]
    async fn farabi_oidc_direct_login_captcha_mfa_and_pkce_flow() {
        let (base_url, handle) = spawn_mock_server(move |req| {
            let path_only = req.path.split('?').next().unwrap_or("");
            match (req.method.as_str(), path_only) {
                ("GET", "/connect/authorize") => MockHttpResp::html(302, "").with_header(
                    "Location",
                    "/Account/Login?ReturnUrl=%2Fconnect%2Fauthorize%2Fcallback",
                ),
                ("GET", "/api/v1/captcha/image") => MockHttpResp::json(
                    200,
                    json!({
                        "statusCode": 200,
                        "result": {
                            "captchaId": "farabi-cap-id",
                            "image": "iVBORw0KGgoAAAANSUhEUg=="
                        }
                    }),
                ),
                ("POST", "/api/v1/identity/login-password") => {
                    let v: Value = serde_json::from_str(&req.body).unwrap();
                    if v["captchaId"] == "farabi-cap-id" && v["captchaValue"] == "4321" {
                        MockHttpResp::json(
                            200,
                            json!({
                                "result": {
                                    "isMfa": true,
                                    "challenge": "mfa-ch-42",
                                    "mobileNumber": "0912***8900"
                                }
                            }),
                        )
                    } else {
                        MockHttpResp::json(400, json!({ "message": "کد امنیتی اشتباه است" }))
                    }
                }
                ("POST", "/api/v1/identity/login/mfa/otp") => {
                    let v: Value = serde_json::from_str(&req.body).unwrap();
                    if v["challenge"] == "mfa-ch-42" && v["otp"] == "112233" {
                        MockHttpResp::json(
                            200,
                            json!({
                                "result": {
                                    "returnUrl": "/connect/authorize/callback"
                                }
                            }),
                        )
                        .with_header("Set-Cookie", "farabi.sid=fok; HttpOnly")
                    } else {
                        MockHttpResp::json(400, json!({ "message": "کد OTP نادرست است" }))
                    }
                }
                ("GET", "/connect/authorize/callback") => MockHttpResp::html(302, "")
                    .with_header(
                        "Location",
                        "https://farabixo.irfarabi.com/auth/callback?code=farabi-code-555",
                    ),
                ("POST", "/connect/token") => MockHttpResp::json(
                    200,
                    json!({ "access_token": "jwt.farabi.access" }),
                ),
                _ => MockHttpResp::text(404, "not found"),
            }
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::FarabiHelium);
        cfg.dry_run = false;
        cfg.web_login_url = Some(base_url);
        let adapter = HttpBrokerAdapter::new(cfg);
        let acc = Account::new(
            "فارابی".into(),
            "سهام".into(),
            BrokerKind::FarabiHelium,
            "farabi-u".into(),
            "farabi-p".into(),
        );

        let err1 = adapter.login(&acc, None).await.unwrap_err();
        assert!(matches!(err1, BrokerError::CaptchaRequired { .. }));

        let err2 = adapter.login(&acc, Some("4321")).await.unwrap_err();
        match err2 {
            BrokerError::OtpRequired { destination, .. } => {
                assert_eq!(destination.as_deref(), Some("0912***8900"));
            }
            other => panic!("expected OtpRequired, got {other:?}"),
        }

        let sess = adapter.submit_otp(&acc, "112233").await.unwrap();
        assert_eq!(sess.token, "jwt.farabi.access");
        assert!(sess
            .cookie_header
            .as_deref()
            .unwrap_or("")
            .contains("farabi.sid=fok"));

        handle.abort();
    }

    #[tokio::test]
    async fn nahayat_direct_login_and_otp_confirm() {
        let mode = Arc::new(std::sync::atomic::AtomicU8::new(0));
        let m = Arc::clone(&mode);
        let (base_url, handle) = spawn_mock_server(move |req| {
            let cur = m.load(std::sync::atomic::Ordering::SeqCst);
            match (req.method.as_str(), req.path.as_str()) {
                ("POST", "/online/v2/api/auth") => {
                    let form = parse_form_urlencoded(&req.body);
                    assert_eq!(form.get("username").map(String::as_str), Some("nh-u"));
                    assert_eq!(form.get("password").map(String::as_str), Some("nh-p"));
                    if cur == 0 {
                        MockHttpResp::json(
                            200,
                            json!({ "needConfirm": true, "mobile": "0912***0011" }),
                        )
                        .with_header("Set-Cookie", "ERSHAN_PRE=p1; Path=/; HttpOnly")
                    } else {
                        MockHttpResp::text(204, "")
                            .with_header("Set-Cookie", "ERSHAN_AUTH=direct204; Path=/; HttpOnly")
                    }
                }
                ("POST", "/online/v2/api/auth/confirm") => {
                    let form = parse_form_urlencoded(&req.body);
                    assert_eq!(form.get("code").map(String::as_str), Some("998877"));
                    MockHttpResp::json(200, json!({ "token": "nahayat-tok-1" }))
                        .with_header("Set-Cookie", "ERSHAN_SESSION=confirmed; Path=/; HttpOnly")
                }
                _ => MockHttpResp::text(404, "not found"),
            }
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::NahayatNeoTrader);
        cfg.dry_run = false;
        cfg.api_base_url = Some(base_url);
        let adapter = HttpBrokerAdapter::new(cfg);
        let acc = Account::new(
            "نهایت‌نگر".into(),
            "سهام".into(),
            BrokerKind::NahayatNeoTrader,
            "nh-u".into(),
            "nh-p".into(),
        );

        let err = adapter.login(&acc, None).await.unwrap_err();
        assert!(matches!(err, BrokerError::OtpRequired { .. }));

        let sess = adapter.submit_otp(&acc, "998877").await.unwrap();
        assert_eq!(sess.token, "nahayat-tok-1");
        assert!(sess
            .cookie_header
            .as_deref()
            .unwrap_or("")
            .contains("ERSHAN_SESSION=confirmed"));

        // Verify direct HTTP 204 cookie-only flow as well
        mode.store(1, std::sync::atomic::Ordering::SeqCst);
        let sess_204 = adapter.login(&acc, None).await.unwrap();
        assert!(sess_204
            .cookie_header
            .as_deref()
            .unwrap_or("")
            .contains("ERSHAN_AUTH=direct204"));

        handle.abort();
    }

    #[tokio::test]
    async fn agah_v062_oidc_exchange_two_factor_put_edit_and_cancel_path() {
        let two_factor = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let tf = Arc::clone(&two_factor);
        let log = Arc::new(RwLock::new(Vec::<(String, String, String)>::new()));
        let log_c = Arc::clone(&log);

        let (base_url, handle) = spawn_mock_server(move |req| {
            let path = req.path.split('?').next().unwrap_or("").to_string();
            log_c
                .write()
                .unwrap()
                .push((req.method.clone(), path.clone(), req.body.clone()));
            match (req.method.as_str(), path.as_str()) {
                ("GET", "/connect/authorize") => MockHttpResp::html(302, "")
                    .with_header("Location", "https://online.agah.com?code=imm-code-1"),
                ("POST", "/connect/token") => {
                    MockHttpResp::json(200, json!({ "access_token": "oidc.agah.1" }))
                }
                ("POST", "/api/v1/users/oidc-authenticate") => {
                    if tf.load(std::sync::atomic::Ordering::SeqCst) {
                        MockHttpResp::json(
                            200,
                            json!({
                                "errorCode": 3007,
                                "message": "نیاز به کد دو مرحله‌ای آگاه",
                                "data": { "token": "tfa-1" }
                            }),
                        )
                    } else {
                        MockHttpResp::json(
                            200,
                            json!({
                                "errorCode": -1,
                                "data": {
                                    "accessToken": "agah.oms.v2",
                                    "bourseCode": "AGH-77",
                                    "userIdentifier": "uid-77"
                                }
                            }),
                        )
                    }
                }
                ("POST", "/api/v1/users/sendLoginOtp") => {
                    let v: Value = serde_json::from_str(&req.body).unwrap_or(Value::Null);
                    assert_eq!(v["Identifier"], "tfa-1");
                    assert_eq!(
                        req.headers.get("authorizationoidc").map(String::as_str),
                        Some("Bearer oidc.agah.1")
                    );
                    MockHttpResp::json(
                        200,
                        json!({ "isSuccess": true, "errorCode": -1, "message": "رمز یکبار مصرف ارسال شد" }),
                    )
                }
                ("POST", "/api/v1/users/verifyTfaOtp") => {
                    let v: Value = serde_json::from_str(&req.body).unwrap_or(Value::Null);
                    assert_eq!(v["Identifier"], "tfa-1");
                    assert_eq!(
                        req.headers.get("authorizationoidc").map(String::as_str),
                        Some("Bearer oidc.agah.1")
                    );
                    if v["otp"] == "12345" {
                        MockHttpResp::json(
                            200,
                            json!({
                                "errorCode": -1,
                                "data": {
                                    "accessToken": "agah.oms.v2",
                                    "bourseCode": "AGH-77",
                                    "userIdentifier": "uid-77"
                                }
                            }),
                        )
                    } else {
                        MockHttpResp::json(
                            400,
                            json!({ "isSuccess": false, "errorCode": 9003, "message": "کد تایید اشتباه است" }),
                        )
                    }
                }
                ("GET", "/api/v1/financialaccounts/balances") => {
                    assert_eq!(
                        req.headers.get("authorizationoidc").map(String::as_str),
                        Some("Bearer oidc.agah.1")
                    );
                    assert_eq!(
                        req.headers.get("useridentifier").map(String::as_str),
                        Some("uid-77")
                    );
                    MockHttpResp::json(
                        200,
                        json!({ "isSuccess": true, "data": { "tradableBalanceT1": 55_000_000 } }),
                    )
                }
                ("GET", "/api/v1/order/liveDecisions") => MockHttpResp::json(
                    200,
                    json!({
                        "isSuccess": true,
                        "data": [{
                            "decisionId": "DEC-42",
                            "nscId": "IRO1FOLD0001",
                            "price": 4500,
                            "remainingQuantity": 500,
                            "orderSideId": 1
                        }]
                    }),
                ),
                ("PUT", "/api/v1/order") => {
                    MockHttpResp::json(200, json!({ "isSuccess": true, "data": { "decisionId": "DEC-42" } }))
                }
                ("POST", "/api/v1/order/DEC-42/cancel") => {
                    MockHttpResp::json(200, json!({ "isSuccess": true }))
                }
                _ => MockHttpResp::text(404, "not found"),
            }
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::AgahWeb);
        cfg.dry_run = false;
        cfg.web_login_url = Some(base_url.clone());
        cfg.api_base_url = Some(base_url);
        let adapter = HttpBrokerAdapter::new(cfg);
        let acc = Account::new("آگاه".into(), "سهام".into(), BrokerKind::AgahWeb, "u".into(), "p".into());

        // TwoFactorLogin (3007) auto-requests the SMS and surfaces as OtpRequired
        let err = adapter.login(&acc, None).await.unwrap_err();
        assert!(matches!(err, BrokerError::OtpRequired { .. }), "got {err:?}");

        // Wrong SMS code (9003) keeps the pending step so the user can retry
        let wrong = adapter.submit_otp(&acc, "00000").await.unwrap_err();
        assert!(wrong.to_string().contains("اشتباه"), "got {wrong}");

        // Correct SMS code completes login through verifyTfaOtp
        let tfa_sess = adapter.submit_otp(&acc, "12345").await.unwrap();
        assert_eq!(tfa_sess.token, "agah.oms.v2");
        assert_eq!(tfa_sess.bourse_code.as_deref(), Some("AGH-77"));

        // Normal OIDC exchange succeeds and yields OMS accessToken
        two_factor.store(false, std::sync::atomic::Ordering::SeqCst);
        let sess = adapter.login(&acc, None).await.unwrap();
        assert_eq!(sess.token, "agah.oms.v2");

        let bp = adapter.fetch_buying_power(&sess).await.unwrap();
        assert_eq!(bp, 55_000_000);

        let orders = adapter.fetch_active_orders(&sess, &acc).await.unwrap();
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].order_id, "DEC-42");
        assert_eq!(orders[0].symbol_isin, "IRO1FOLD0001");
        assert_eq!(orders[0].quantity, 500);

        adapter.edit_order(&sess, "DEC-42", 4600, 300).await.unwrap();
        adapter.cancel_order(&sess, "DEC-42").await.unwrap();

        let recorded = log.read().unwrap();
        assert!(recorded
            .iter()
            .any(|(m, p, b)| m == "PUT" && p == "/api/v1/order" && b.contains("\"decisionId\":\"DEC-42\"")));
        assert!(recorded
            .iter()
            .any(|(m, p, b)| m == "POST" && p == "/api/v1/order/DEC-42/cancel" && b.contains("\"creationDate\"")));

        handle.abort();
    }

    #[tokio::test]
    async fn mofid_v062_order_wrapper_put_edit_and_delete_cancel() {
        let log = Arc::new(RwLock::new(Vec::<(String, String, String)>::new()));
        let log_c = Arc::clone(&log);

        let (base_url, handle) = spawn_mock_server(move |req| {
            let path = req.path.split('?').next().unwrap_or("").to_string();
            log_c
                .write()
                .unwrap()
                .push((req.method.clone(), path.clone(), req.body.clone()));
            match (req.method.as_str(), path.as_str()) {
                ("POST", "/core/api/v2/order") => {
                    MockHttpResp::json(200, json!({ "isSuccessful": true, "id": "MOF-99" }))
                }
                ("PUT", "/core/api/v2/order") => {
                    MockHttpResp::json(200, json!({ "isSuccessful": true, "id": "MOF-99" }))
                }
                ("DELETE", "/core/api/v2/delete-order") => {
                    MockHttpResp::json(200, json!({ "isSuccessful": true }))
                }
                ("GET", "/easy/api/money") => MockHttpResp::json(
                    200,
                    json!({ "buyingPower": 40_000_000, "credits": [{ "amount": 10_000_000 }] }),
                ),
                _ => MockHttpResp::text(404, "not found"),
            }
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::MofidEasyTrader);
        cfg.dry_run = false;
        cfg.api_base_url = Some(base_url);
        let adapter = HttpBrokerAdapter::new(cfg);
        let acc = Account::new("مفید".into(), "سهام".into(), BrokerKind::MofidEasyTrader, "u".into(), "p".into());
        let sess = SessionState {
            account_id: acc.id.clone(),
            broker: BrokerKind::MofidEasyTrader,
            token: "mofid.jwt".into(),
            cookie_header: None,
            buying_power: 0,
            bourse_code: None,
            logged_in_at: Utc::now(),
            dry_run: false,
        };

        let order = OrderRequest {
            symbol_isin: "IRO1FOLD0001".into(),
            symbol_name: "فولاد".into(),
            side: OrderSide::Buy,
            price: 4400,
            quantity: 200,
            validity: OrderValidity::Day,
            use_buying_power: false,
        };
        let res = adapter.place_order(&sess, &acc, &order).await.unwrap();
        assert!(res.success);
        assert_eq!(res.broker_order_id.as_deref(), Some("MOF-99"));

        assert_eq!(adapter.fetch_buying_power(&sess).await.unwrap(), 50_000_000);
        adapter.edit_order(&sess, "MOF-99", 4500, 150).await.unwrap();
        adapter.cancel_order(&sess, "MOF-99").await.unwrap();

        let recorded = log.read().unwrap();
        assert!(recorded
            .iter()
            .any(|(m, p, b)| m == "POST" && p == "/core/api/v2/order" && b.contains("\"order\"")));
        assert!(recorded
            .iter()
            .any(|(m, p, b)| m == "PUT" && p == "/core/api/v2/order" && b.contains("\"modifyOrder\"")));
        assert!(recorded.iter().any(|(m, p, b)| {
            m == "DELETE"
                && p == "/core/api/v2/delete-order"
                && b.contains("\"orderId\":\"MOF-99\"")
                && b.contains("\"orderFrom\":34")
        }));

        handle.abort();
    }

    #[tokio::test]
    async fn farabi_v062_orders_put_edit_and_post_cancel_path() {
        let log = Arc::new(RwLock::new(Vec::<(String, String, String)>::new()));
        let log_c = Arc::clone(&log);

        let (base_url, handle) = spawn_mock_server(move |req| {
            let path = req.path.split('?').next().unwrap_or("").to_string();
            log_c
                .write()
                .unwrap()
                .push((req.method.clone(), path.clone(), req.body.clone()));
            match (req.method.as_str(), path.as_str()) {
                ("POST", "/orders") => MockHttpResp::json(
                    200,
                    json!({ "isSuccess": true, "result": { "orderId": "FAR-11" } }),
                ),
                ("PUT", "/orders") => MockHttpResp::json(200, json!({ "isSuccess": true })),
                ("POST", "/orders/cancel") => MockHttpResp::json(200, json!({ "isSuccess": true })),
                ("GET", "/oms-orders") => MockHttpResp::json(
                    200,
                    json!({
                        "items": [{
                            "orderId": "FAR-11",
                            "instrumentIdentification": "IRO1FOLD0001",
                            "instrumentTitle": "فولاد",
                            "price": 4300,
                            "remainingQuantity": 100,
                            "orderSideId": 1
                        }],
                        "totalCount": 1
                    }),
                ),
                _ => MockHttpResp::text(404, "not found"),
            }
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::FarabiHelium);
        cfg.dry_run = false;
        cfg.api_base_url = Some(base_url);
        let adapter = HttpBrokerAdapter::new(cfg);
        let acc = Account::new("فارابی".into(), "سهام".into(), BrokerKind::FarabiHelium, "u".into(), "p".into());
        let sess = SessionState {
            account_id: acc.id.clone(),
            broker: BrokerKind::FarabiHelium,
            token: "far.jwt".into(),
            cookie_header: None,
            buying_power: 0,
            bourse_code: None,
            logged_in_at: Utc::now(),
            dry_run: false,
        };

        let order = OrderRequest {
            symbol_isin: "IRO1FOLD0001".into(),
            symbol_name: "فولاد".into(),
            side: OrderSide::Buy,
            price: 4300,
            quantity: 100,
            validity: OrderValidity::Day,
            use_buying_power: false,
        };
        let placed = adapter.place_order(&sess, &acc, &order).await.unwrap();
        assert!(placed.success);
        assert_eq!(placed.broker_order_id.as_deref(), Some("FAR-11"));

        let active = adapter.fetch_active_orders(&sess, &acc).await.unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].order_id, "FAR-11");

        adapter.edit_order(&sess, "FAR-11", 4350, 90).await.unwrap();
        adapter.cancel_order(&sess, "FAR-11").await.unwrap();

        let recorded = log.read().unwrap();
        assert!(recorded
            .iter()
            .any(|(m, p, b)| m == "POST" && p == "/orders" && b.contains("\"instrumentIdentification\"")));
        assert!(recorded.iter().any(|(m, p, _)| m == "PUT" && p == "/orders"));
        assert!(recorded
            .iter()
            .any(|(m, p, b)| m == "POST" && p == "/orders/cancel" && b.contains("\"orderId\":\"FAR-11\"")));

        handle.abort();
    }

    #[tokio::test]
    async fn apply_auth_sets_origin_from_web_login_url() {
        let seen_origin = Arc::new(RwLock::new(Option::<String>::None));
        let seen_ref = Arc::new(RwLock::new(Option::<String>::None));
        let so = Arc::clone(&seen_origin);
        let sr = Arc::clone(&seen_ref);

        let (base_url, handle) = spawn_mock_server(move |req| {
            *so.write().unwrap() = req.headers.get("origin").cloned();
            *sr.write().unwrap() = req.headers.get("referer").cloned();
            MockHttpResp::json(200, json!({ "buyingPower": 12_345_000 }))
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::MofidEasyTrader);
        cfg.dry_run = false;
        cfg.api_base_url = Some(base_url);
        cfg.web_login_url = Some("https://d.easytrader.ir".into());
        let adapter = HttpBrokerAdapter::new(cfg);
        let sess = SessionState {
            account_id: "acc-1".into(),
            broker: BrokerKind::MofidEasyTrader,
            token: "tok-origin".into(),
            cookie_header: None,
            buying_power: 0,
            bourse_code: None,
            logged_in_at: Utc::now(),
            dry_run: false,
        };

        let bp = adapter.fetch_buying_power(&sess).await.unwrap();
        assert_eq!(bp, 12_345_000);
        assert_eq!(
            seen_origin.read().unwrap().as_deref(),
            Some("https://d.easytrader.ir")
        );
        assert_eq!(
            seen_ref.read().unwrap().as_deref(),
            Some("https://d.easytrader.ir/")
        );

        handle.abort();
    }

    #[test]
    fn extract_html_error_fa_reads_mofid_alert_item_span_and_script() {
        let span_html = r#"<div id="alert" style="display:none;"><span id="alert-item">نام کاربری یا کلمه عبور اشتباه است</span></div>"#;
        assert_eq!(
            extract_html_error_fa(span_html).as_deref(),
            Some("نام کاربری یا کلمه عبور اشتباه است")
        );

        let script_html = r#"<div id="alert"><span id="alert-item"></span></div><script>$('#alert-item').text('حساب کاربری شما مسدود شده است');</script>"#;
        assert_eq!(
            extract_html_error_fa(script_html).as_deref(),
            Some("حساب کاربری شما مسدود شده است")
        );

        let waf_html = r#"<html><head><title>WAF</title></head><body><h1 class="title">کاربر گرامی، درخواست شما معتبر نمی‌باشد.</h1><div class="support">14043891037204748049</div></body></html>"#;
        let waf_err = extract_html_error_fa(waf_html).unwrap();
        assert!(waf_err.contains("WAF"));
        assert!(waf_err.contains("14043891037204748049"));

        let debug_sample = r#"<form><input name="__RequestVerificationToken" type="hidden" value="secret-rv-999" /></form>"#;
        let written_path = save_login_debug_html(
            BrokerKind::MofidEasyTrader,
            "unit_test_redact",
            "https://login.emofid.com/Login",
            200,
            debug_sample,
        )
        .unwrap();
        let saved = std::fs::read_to_string(&written_path).unwrap();
        assert!(!saved.contains("secret-rv-999"));
        assert!(saved.contains("[REDACTED]"));
        let _ = std::fs::remove_file(&written_path);
    }

    #[tokio::test]
    async fn mofid_oidc_login_surfaces_alert_item_error() {
        let (base_url, handle) = spawn_mock_server(move |req| {
            let path_only = req.path.split('?').next().unwrap_or("");
            match (req.method.as_str(), path_only) {
                ("GET", "/connect/authorize") => MockHttpResp::html(302, "")
                    .with_header("Location", "/Login?ReturnUrl=%2Fconnect%2Fauthorize%2Fcallback")
                    .with_header("Set-Cookie", "idsrv.xsrf=xs1; Path=/; HttpOnly"),
                ("GET", "/Login") => MockHttpResp::html(
                    200,
                    r#"<!doctype html><html><body>
                        <div id="alert" style="display:none;"><span id="alert-item"></span></div>
                        <form method="post" action="/Login">
                            <input name="Username" type="text" />
                            <input name="Password" type="password" />
                            <input name="__RequestVerificationToken" type="hidden" value="rv-1" />
                        </form></body></html>"#,
                )
                .with_header("Set-Cookie", ".AspNetCore.Antiforgery=af1; Path=/; HttpOnly"),
                ("POST", "/Login") => MockHttpResp::html(
                    200,
                    r#"<!doctype html><html><body>
                        <div id="alert" style="display:flex;"><span id="alert-item">کلمه عبور نامعتبر است</span></div>
                        <form method="post" action="/Login">
                            <input name="Username" type="text" />
                            <input name="Password" type="password" />
                            <input name="__RequestVerificationToken" type="hidden" value="rv-2" />
                        </form></body></html>"#,
                ),
                _ => MockHttpResp::text(404, "not found"),
            }
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::MofidEasyTrader);
        cfg.dry_run = false;
        cfg.web_login_url = Some(base_url.clone());
        cfg.api_base_url = Some(base_url);
        let adapter = HttpBrokerAdapter::new(cfg);
        let acc = Account::new(
            "مفید".into(),
            "سهام".into(),
            BrokerKind::MofidEasyTrader,
            "0011223344".into(),
            "wrong".into(),
        );

        let err = adapter.login(&acc, None).await.unwrap_err();
        match err {
            BrokerError::AuthFailed(msg) => {
                assert!(
                    msg.contains("کلمه عبور نامعتبر است"),
                    "expected Mofid alert-item Persian message in: {msg}"
                );
            }
            other => panic!("expected AuthFailed, got {other:?}"),
        }

        handle.abort();
    }

    #[tokio::test]
    async fn mofid_oidc_does_not_inject_duplicate_return_url_into_post_body() {
        let seen_form = Arc::new(RwLock::new(HashMap::<String, String>::new()));
        let seen_ua = Arc::new(RwLock::new(String::new()));
        let sf = Arc::clone(&seen_form);
        let sua = Arc::clone(&seen_ua);

        let (base_url, handle) = spawn_mock_server(move |req| {
            let path_only = req.path.split('?').next().unwrap_or("");
            match (req.method.as_str(), path_only) {
                ("GET", "/connect/authorize") => MockHttpResp::html(302, "")
                    .with_header("Location", "/Login?ReturnUrl=%2Fconnect%2Fauthorize%2Fcallback%3Fclient_id%3Deasy_pkce"),
                ("GET", "/Login") => MockHttpResp::html(
                    200,
                    r#"<!doctype html><html><body>
                        <form id="primary_form" method="post" action="/Login?ReturnUrl=%2Fconnect%2Fauthorize%2Fcallback%3Fclient_id%3Deasy_pkce">
                            <input name="Username" type="text" />
                            <input name="Password" type="password" />
                            <input name="__RequestVerificationToken" type="hidden" value="rv-waf-1" />
                        </form></body></html>"#,
                ),
                ("POST", "/Login") => {
                    *sua.write().unwrap() = req.headers.get("user-agent").cloned().unwrap_or_default();
                    *sf.write().unwrap() = parse_form_urlencoded(&req.body);
                    MockHttpResp::html(302, "")
                        .with_header("Location", "https://d.easytrader.ir/auth-callback?code=ok-1")
                }
                ("POST", "/connect/token") => {
                    MockHttpResp::json(200, json!({ "access_token": "mofid-waf-clean-jwt" }))
                }
                _ => MockHttpResp::text(404, "not found"),
            }
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::MofidEasyTrader);
        cfg.dry_run = false;
        cfg.web_login_url = Some(base_url.clone());
        cfg.api_base_url = Some(base_url);
        let adapter = HttpBrokerAdapter::new(cfg);
        let acc = Account::new("مفید".into(), "سهام".into(), BrokerKind::MofidEasyTrader, "u".into(), "p@123".into());
        let sess = adapter.login(&acc, None).await.unwrap();
        assert_eq!(sess.token, "mofid-waf-clean-jwt");

        let form = seen_form.read().unwrap().clone();
        assert!(!form.contains_key("ReturnUrl"), "unexpected ReturnUrl in POST body: {form:?}");
        assert_eq!(form.get("Username").map(String::as_str), Some("u"));
        assert_eq!(form.get("Password").map(String::as_str), Some("p@123"));
        assert_eq!(form.get("__RequestVerificationToken").map(String::as_str), Some("rv-waf-1"));
        assert!(seen_ua.read().unwrap().starts_with("Mozilla/5.0"), "expected standard browser UA");

        handle.abort();
    }

    #[tokio::test]
    async fn agah_pin_otp_page_full_form_replay_and_retry() {
        let otp_page = |otp_login: &str, err: &str| {
            format!(
                r#"<!doctype html><html><body>
                <form method="post" action="/Account/LoginOtp?handler=Verify">
                    {err}
                    <input type="hidden" id="duration" value="120" />
                    <div class="flex">
                        <input type="text" inputmode="numeric" maxlength="1" class="otp-input form-input" />
                        <input type="text" inputmode="numeric" maxlength="1" class="otp-input form-input" />
                        <input type="text" inputmode="numeric" maxlength="1" class="otp-input form-input" />
                        <input type="text" inputmode="numeric" maxlength="1" class="otp-input form-input" />
                        <input type="text" inputmode="numeric" maxlength="1" class="otp-input form-input" />
                    </div>
                    <input type="hidden" id="otpValue" name="OtpValue" />
                    <input type="hidden" id="OtpLogin" name="OtpLogin" value="{otp_login}" />
                    <input type="hidden" id="ReturnUrl" name="ReturnUrl" value="/connect/authorize/callback?client_id=tse_online_client_spa" />
                    <button type="button" id="verify-otp-btn" class="primary-btn">تایید</button>
                    <input name="__RequestVerificationToken" type="hidden" value="rv-otp-{otp_login}" />
                </form></body></html>"#
            )
        };
        let seen_otp_posts = Arc::new(RwLock::new(Vec::<HashMap<String, String>>::new()));
        let sop = Arc::clone(&seen_otp_posts);

        let (base_url, handle) = spawn_mock_server(move |req| {
            let path_only = req.path.split('?').next().unwrap_or("");
            match (req.method.as_str(), path_only) {
                ("GET", "/connect/authorize") => MockHttpResp::html(302, "")
                    .with_header("Location", "/Account/Login?ReturnUrl=%2Fconnect%2Fauthorize%2Fcallback"),
                ("GET", "/Account/Login") => MockHttpResp::html(
                    200,
                    r#"<form method="post" action="/?handler=Login">
                        <input name="Username" type="text" />
                        <input name="Password" type="password" />
                        <input name="Captcha" type="text" />
                        <input name="CapId" type="hidden" />
                        <input name="__RequestVerificationToken" type="hidden" value="rv-login" />
                    </form>"#,
                ),
                ("GET", "/Captcha/Captcha") => MockHttpResp::json(
                    200,
                    json!({ "base64": "iVBORw0KGgoAAAANSUhEUg==", "id": "cap-1" }),
                ),
                ("POST", "/") => MockHttpResp::html(302, "")
                    .with_header("Location", "/Account/LoginOtp?ReturnUrl=%2Fconnect%2Fauthorize%2Fcallback")
                    .with_header("Set-Cookie", "agah.2fa=pending; HttpOnly"),
                ("GET", "/Account/LoginOtp") => MockHttpResp::html(200, &otp_page("tok-1", "")),
                ("POST", "/Account/LoginOtp") => {
                    let form = parse_form_urlencoded(&req.body);
                    sop.write().unwrap().push(form.clone());
                    let ok = form.get("OtpValue").map(String::as_str) == Some("12345")
                        && form.get("OtpLogin").map(String::as_str) == Some("tok-2")
                        && form.get("__RequestVerificationToken").map(String::as_str) == Some("rv-otp-tok-2")
                        && req.headers.get("cookie").is_some_and(|c| c.contains("agah.2fa=pending"));
                    if ok {
                        MockHttpResp::html(
                            200,
                            r#"<html><head><meta http-equiv="refresh" content="0;url=/connect/authorize/callback?client_id=tse_online_client_spa" /></head><body>در حال انتقال...</body></html>"#,
                        )
                        .with_header("Set-Cookie", "agah.auth=done; HttpOnly")
                    } else {
                        MockHttpResp::html(
                            200,
                            &otp_page("tok-2", r#"<div class="text-danger">کد وارد شده صحیح نمی‌باشد</div>"#),
                        )
                    }
                }
                ("GET", "/connect/authorize/callback") => {
                    let cookie = req.headers.get("cookie").cloned().unwrap_or_default();
                    if cookie.contains("agah.auth=done") {
                        MockHttpResp::html(302, "")
                            .with_header("Location", "https://online.agah.com?code=agah-otp-code")
                    } else {
                        MockHttpResp::html(302, "").with_header("Location", "/Account/Login")
                    }
                }
                ("POST", "/connect/token") => {
                    MockHttpResp::json(200, json!({ "access_token": "oidc.agah.otp" }))
                }
                ("POST", "/api/v1/users/oidc-authenticate") => MockHttpResp::json(
                    200,
                    json!({ "errorCode": -1, "data": { "accessToken": "agah.oms.otp", "bourseCode": "AGH-5" } }),
                ),
                _ => MockHttpResp::text(404, "not found"),
            }
        })
        .await;

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::AgahWeb);
        cfg.dry_run = false;
        cfg.web_login_url = Some(base_url.clone());
        cfg.api_base_url = Some(base_url);
        let adapter = HttpBrokerAdapter::new(cfg);
        let acc = Account::new("آگاه".into(), "سهام".into(), BrokerKind::AgahWeb, "u".into(), "p".into());

        assert!(matches!(
            adapter.login(&acc, None).await.unwrap_err(),
            BrokerError::CaptchaRequired { .. }
        ));
        let otp_err = adapter.login(&acc, Some("4321")).await.unwrap_err();
        assert!(matches!(otp_err, BrokerError::OtpRequired { .. }), "got {otp_err:?}");

        // First attempt is rejected (stale OtpLogin): page error is surfaced and the step stays open
        let wrong = adapter.submit_otp(&acc, "12345").await.unwrap_err().to_string();
        assert!(wrong.contains("صحیح نمی"), "got {wrong}");

        // Retry replays the refreshed hidden tokens + OtpValue and follows the meta-refresh page
        let sess = adapter.submit_otp(&acc, "12345").await.unwrap();
        assert_eq!(sess.token, "agah.oms.otp");
        assert_eq!(sess.bourse_code.as_deref(), Some("AGH-5"));

        let posts = seen_otp_posts.read().unwrap().clone();
        assert_eq!(posts.len(), 2);
        assert_eq!(posts[0].get("OtpValue").map(String::as_str), Some("12345"));
        assert_eq!(posts[0].get("OtpLogin").map(String::as_str), Some("tok-1"));
        assert_eq!(posts[1].get("OtpLogin").map(String::as_str), Some("tok-2"));
        assert!(!posts[1].contains_key("Code"), "must not invent a Code field: {:?}", posts[1]);

        handle.abort();
    }

    #[tokio::test]
    #[ignore]
    async fn live_mofid_and_agah_smoke_from_env() {
        let Ok(user) = std::env::var("ALCHIMIST_TEST_USER") else {
            return;
        };
        let Ok(pass) = std::env::var("ALCHIMIST_TEST_PASS") else {
            return;
        };

        let mut mofid_cfg = BrokerEndpointConfig::default_for(BrokerKind::MofidEasyTrader);
        mofid_cfg.dry_run = false;
        let mofid = HttpBrokerAdapter::new(mofid_cfg);
        let mofid_acc = Account::new(
            "مفید تست".into(),
            "سهام".into(),
            BrokerKind::MofidEasyTrader,
            user.clone(),
            pass.clone(),
        );
        let sess = mofid
            .login(&mofid_acc, None)
            .await
            .expect("live Mofid OIDC login should succeed");
        assert!(!sess.token.is_empty());
        assert!(sess.bourse_code.is_some());

        let bp = mofid
            .fetch_buying_power(&sess)
            .await
            .expect("live Mofid fetch_buying_power should succeed after same-login");
        assert!(bp >= 0, "unexpected negative buying power: {bp}");

        let orders = mofid
            .fetch_active_orders(&sess, &mofid_acc)
            .await
            .expect("live Mofid fetch_active_orders should succeed after same-login");
        println!(
            "MOFID END-TO-END OK: token_len={} bourse_code_present={} buying_power={bp} active_orders={}",
            sess.token.len(),
            sess.bourse_code.is_some(),
            orders.len()
        );

        let mut agah_cfg = BrokerEndpointConfig::default_for(BrokerKind::AgahWeb);
        agah_cfg.dry_run = false;
        let agah = HttpBrokerAdapter::new(agah_cfg);
        let agah_acc = Account::new(
            "آگاه تست".into(),
            "سهام".into(),
            BrokerKind::AgahWeb,
            user,
            pass,
        );
        match agah.login(&agah_acc, None).await {
            Ok(agah_sess) => {
                println!("AGAH IMMEDIATE LOGIN OK: token_len={}", agah_sess.token.len());
            }
            Err(BrokerError::CaptchaRequired {
                captcha_image_base64,
                detail,
            }) => {
                let img_len = captcha_image_base64.as_deref().map(str::len).unwrap_or(0);
                assert!(img_len > 100, "expected non-empty Agah CAPTCHA image");
                println!("AGAH CAPTCHA CHALLENGE OK: img_len={img_len} detail={detail}");
            }
            Err(other) => panic!("unexpected Agah login result: {other:?}"),
        }
    }
}
