use cheetah_core::{
    decrypt_secret, encrypt_secret, Account, ActiveOrder, BrokerEndpointConfig, BrokerKind,
    BrokerProtocol, CryptoError, OrderResult, ProfileConfig, ScheduleConfig,
};
use chrono::{DateTime, Utc};
use directories::BaseDirs;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("Serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("Crypto error: {0}")]
    Crypto(#[from] CryptoError),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Lock poisoned")]
    Lock,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupBundle {
    pub version: u32,
    pub exported_at: DateTime<Utc>,
    pub accounts: Vec<Account>,
    pub broker_configs: Vec<BrokerEndpointConfig>,
}

pub type AccountSessionRecord = (String, Option<String>, Option<String>);

#[derive(Clone)]
pub struct Storage {
    conn: Arc<Mutex<Connection>>,
    key_seed: String,
}

impl Storage {
    pub fn default_db_path() -> PathBuf {
        if let Some(dirs) = BaseDirs::new() {
            dirs.data_local_dir().join("CheetahRust").join("data.db")
        } else {
            PathBuf::from("cheetah-rust-data.db")
        }
    }

    pub fn open_default() -> Result<Self, StorageError> {
        let path = Self::default_db_path();
        Self::open_path(&path)
    }

    pub fn open_path(path: &Path) -> Result<Self, StorageError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        let seed = Self::machine_key_seed();
        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
            key_seed: seed,
        };
        store.init_schema()?;
        Ok(store)
    }

    pub fn open_in_memory() -> Result<Self, StorageError> {
        let conn = Connection::open_in_memory()?;
        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
            key_seed: "in-memory-test-seed".to_string(),
        };
        store.init_schema()?;
        Ok(store)
    }

    fn machine_key_seed() -> String {
        let user = std::env::var("USERNAME")
            .or_else(|_| std::env::var("USER"))
            .unwrap_or_else(|_| "default-user".into());
        let comp = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "localhost".into());
        format!("{comp}:{user}:CheetahRust")
    }

    fn init_schema(&self) -> Result<(), StorageError> {
        let mut conn = self.conn.lock().map_err(|_| StorageError::Lock)?;
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS accounts (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                category TEXT NOT NULL,
                broker_json TEXT NOT NULL,
                username TEXT NOT NULL,
                password_enc TEXT NOT NULL,
                bourse_code TEXT,
                buying_power INTEGER NOT NULL DEFAULT 0,
                is_logged_in INTEGER NOT NULL DEFAULT 0,
                enabled INTEGER NOT NULL DEFAULT 1,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS broker_configs (
                broker_id TEXT PRIMARY KEY,
                config_json TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS account_sessions (
                account_id TEXT PRIMARY KEY,
                token_enc TEXT NOT NULL DEFAULT '',
                cookie_header_enc TEXT,
                session_url TEXT,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS order_logs (
                id TEXT PRIMARY KEY,
                account_id TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                timestamp TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS profiles (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                payload_json TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS app_settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS active_orders (
                order_id TEXT PRIMARY KEY,
                account_id TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            "#,
        )?;
        let user_version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if user_version < 2 {
            Self::migrate_broker_configs_to(&mut conn, 2)?;
        }
        let user_version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if user_version < 3 {
            Self::migrate_v2_to_v3_live_default(&mut conn)?;
        }
        let user_version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if user_version < 4 {
            Self::migrate_v3_to_v4_endpoints(&mut conn)?;
        }
        Ok(())
    }

    fn normalize_url_key(url: &str) -> String {
        let trimmed = url.trim().trim_end_matches('/').to_ascii_lowercase();
        if let Some(rest) = trimmed.strip_prefix("http://") {
            format!("https://{rest}")
        } else {
            trimmed
        }
    }

    fn stale_base_urls(kind: BrokerKind) -> &'static [&'static str] {
        match kind {
            BrokerKind::MofidTitan => &["https://titan.emofid.com", "https://login.emofid.com"],
            BrokerKind::AgahOld => &["https://bourse.agah.com", "https://sso.agah.com"],
            BrokerKind::FarabiHelium => &["https://helium.farabixo.com"],
            BrokerKind::NahayatNahaRokh => &[
                "https://naharokh.nahayatnegar.com",
                "https://neotrader.nahayatnegar.com",
            ],
            BrokerKind::DanayanTrader => &["https://danayantrader.ir"],
            BrokerKind::HafezTrader => &["https://trader.hafezbroker.ir"],
            BrokerKind::SkyTrader => &["https://skytrader.ir"],
            BrokerKind::ExirWeb => &["https://exir.ir"],
            BrokerKind::ExirOld => &["https://old.exir.ir"],
            BrokerKind::OnlinePlus => &["https://onlineplus.ir"],
            BrokerKind::Chogan => &["https://chogantrader.ir"],
            BrokerKind::Omex => &["https://omex.ir"],
            BrokerKind::Smart => &["https://smarttrader.ir"],
            BrokerKind::Lomino => &["https://mdpusher.lomino.ir"],
            _ => &[],
        }
    }

    fn is_stale_base_url(kind: BrokerKind, url: &str) -> bool {
        let norm = Self::normalize_url_key(url);
        Self::stale_base_urls(kind)
            .iter()
            .any(|stale| Self::normalize_url_key(stale) == norm)
    }

    fn normalize_broker_config(mut cfg: BrokerEndpointConfig) -> (BrokerEndpointConfig, bool) {
        let fresh = BrokerEndpointConfig::default_for(cfg.broker);
        let mut changed = false;

        let was_stale_base = Self::is_stale_base_url(cfg.broker, &cfg.base_url);
        if was_stale_base && cfg.base_url != fresh.base_url {
            cfg.base_url = fresh.base_url.clone();
            changed = true;
        }

        if cfg.broker == BrokerKind::DanayanTrader && cfg.protocol == BrokerProtocol::ExirRayan {
            cfg.protocol = BrokerProtocol::TadbirOnlinePlus;
            if cfg.order_path == "/api/v1/order" {
                cfg.order_path = fresh.order_path.clone();
            }
            if cfg.orders_path == "/api/v1/order/open" {
                cfg.orders_path = fresh.orders_path.clone();
            }
            if cfg.edit_order_path == "/api/v1/order/edit" {
                cfg.edit_order_path = fresh.edit_order_path.clone();
            }
            if cfg.cancel_order_path == "/api/v1/order/cancel" {
                cfg.cancel_order_path = fresh.cancel_order_path.clone();
            }
            if cfg.remain_path == "/api/v1/accounting/remain" {
                cfg.remain_path = fresh.remain_path.clone();
            }
            changed = true;
        }

        if (cfg.login_path.trim().is_empty() || cfg.login_path.trim() == "/api/v1/auth/login")
            && cfg.login_path != fresh.login_path
        {
            cfg.login_path = fresh.login_path.clone();
            changed = true;
        }

        let is_custom_base = !was_stale_base
            && !cfg.base_url.trim().is_empty()
            && Self::normalize_url_key(&cfg.base_url)
                != Self::normalize_url_key(cfg.broker.default_base_url());

        if was_stale_base {
            if cfg.web_login_url != fresh.web_login_url {
                cfg.web_login_url = fresh.web_login_url.clone();
                changed = true;
            }
            if cfg.api_base_url != fresh.api_base_url {
                cfg.api_base_url = fresh.api_base_url.clone();
                changed = true;
            }
        } else {
            if cfg
                .web_login_url
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
            {
                let target_web = if is_custom_base {
                    Some(cfg.base_url.trim().to_string())
                } else {
                    fresh.web_login_url.clone()
                };
                if cfg.web_login_url != target_web {
                    cfg.web_login_url = target_web;
                    changed = true;
                }
            }
            if cfg
                .api_base_url
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
                || (cfg.broker == BrokerKind::FarabiHelium
                    && cfg
                        .api_base_url
                        .as_deref()
                        .is_some_and(|s| {
                            Self::normalize_url_key(s) == "https://farabixo.irfarabi.com"
                        }))
            {
                let target_api = if is_custom_base {
                    Some(cfg.base_url.trim().to_string())
                } else {
                    fresh.api_base_url.clone()
                };
                if cfg.api_base_url != target_api {
                    cfg.api_base_url = target_api;
                    changed = true;
                }
            }
        }

        if cfg.captcha_path.trim().is_empty() {
            cfg.captcha_path = fresh.captcha_path.clone();
            changed = true;
        }
        if cfg.otp_path.trim().is_empty() {
            cfg.otp_path = fresh.otp_path.clone();
            changed = true;
        }
        if cfg.set_cookie_path.trim().is_empty() {
            cfg.set_cookie_path = fresh.set_cookie_path.clone();
            changed = true;
        }

        (cfg, changed)
    }

    fn migrate_broker_configs_to(
        conn: &mut Connection,
        target_version: i64,
    ) -> Result<(), StorageError> {
        let tx = conn.transaction()?;
        let rows: Vec<(String, String)> = {
            let mut stmt = tx.prepare("SELECT broker_id, config_json FROM broker_configs")?;
            let mapped = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            let mut items = Vec::new();
            for item in mapped {
                items.push(item?);
            }
            items
        };

        for (broker_id, config_json) in rows {
            let Ok(raw_cfg) = serde_json::from_str::<BrokerEndpointConfig>(&config_json) else {
                continue;
            };
            let (cfg, changed) = Self::normalize_broker_config(raw_cfg);
            if changed {
                let updated_json = serde_json::to_string(&cfg)?;
                tx.execute(
                    "UPDATE broker_configs SET config_json = ?1 WHERE broker_id = ?2",
                    params![updated_json, broker_id],
                )?;
            }
        }

        tx.execute_batch(&format!("PRAGMA user_version = {target_version};"))?;
        tx.commit()?;
        Ok(())
    }

    /// Ensures upgrading from earlier versions (where Dry-Run simulator was the default)
    /// switches persisted broker_configs and profile schedules to real Live mode.
    fn migrate_v2_to_v3_live_default(conn: &mut Connection) -> Result<(), StorageError> {
        let tx = conn.transaction()?;

        let broker_rows: Vec<(String, String)> = {
            let mut stmt = tx.prepare("SELECT broker_id, config_json FROM broker_configs")?;
            let mapped =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            let mut items = Vec::new();
            for item in mapped {
                items.push(item?);
            }
            items
        };

        for (broker_id, config_json) in broker_rows {
            let Ok(mut cfg) = serde_json::from_str::<BrokerEndpointConfig>(&config_json) else {
                continue;
            };
            if cfg.dry_run {
                cfg.dry_run = false;
                let updated_json = serde_json::to_string(&cfg)?;
                tx.execute(
                    "UPDATE broker_configs SET config_json = ?1 WHERE broker_id = ?2",
                    params![updated_json, broker_id],
                )?;
            }
        }

        let profile_rows: Vec<(String, String)> = {
            let mut stmt = tx.prepare("SELECT id, payload_json FROM profiles")?;
            let mapped =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            let mut items = Vec::new();
            for item in mapped {
                items.push(item?);
            }
            items
        };

        for (profile_id, payload_json) in profile_rows {
            let Ok(mut val) = serde_json::from_str::<serde_json::Value>(&payload_json) else {
                continue;
            };
            let changed = if let Some(sched) =
                val.get_mut("schedule").and_then(|s| s.as_object_mut())
            {
                if sched.get("dry_run").and_then(|d| d.as_bool()) == Some(true) {
                    sched.insert("dry_run".into(), serde_json::Value::Bool(false));
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if changed {
                let updated_json = serde_json::to_string(&val)?;
                tx.execute(
                    "UPDATE profiles SET payload_json = ?1 WHERE id = ?2",
                    params![updated_json, profile_id],
                )?;
            }
        }

        tx.execute_batch("PRAGMA user_version = 3;")?;
        tx.commit()?;
        Ok(())
    }

    /// Updates old guessed default hosts/paths for Agah, Mofid, Farabi, and Smart to the
    /// verified v0.6.2 endpoints while leaving any user-customized paths/URLs and accounts untouched.
    fn migrate_v3_to_v4_endpoints(conn: &mut Connection) -> Result<(), StorageError> {
        let tx = conn.transaction()?;
        let rows: Vec<(String, String)> = {
            let mut stmt = tx.prepare("SELECT broker_id, config_json FROM broker_configs")?;
            let mapped =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            let mut items = Vec::new();
            for item in mapped {
                items.push(item?);
            }
            items
        };

        for (broker_id, config_json) in rows {
            let Ok(mut cfg) = serde_json::from_str::<BrokerEndpointConfig>(&config_json) else {
                continue;
            };
            let fresh = BrokerEndpointConfig::default_for(cfg.broker);
            let mut changed = false;

            if matches!(cfg.broker, BrokerKind::AgahWeb | BrokerKind::AgahOld)
                || cfg.protocol == BrokerProtocol::AgahAsa
            {
                if cfg
                    .api_base_url
                    .as_deref()
                    .is_some_and(|u| Self::normalize_url_key(u) == "https://online.agah.com")
                    && cfg.api_base_url != fresh.api_base_url
                {
                    cfg.api_base_url = fresh.api_base_url.clone();
                    changed = true;
                }
                if cfg.order_path == "/api/v1/Order/Send" {
                    cfg.order_path = fresh.order_path.clone();
                    changed = true;
                }
                if cfg.orders_path == "/api/v1/Order/OpenOrders" {
                    cfg.orders_path = fresh.orders_path.clone();
                    changed = true;
                }
                if cfg.edit_order_path == "/api/v1/Order/Edit" {
                    cfg.edit_order_path = fresh.edit_order_path.clone();
                    changed = true;
                }
                if cfg.cancel_order_path == "/api/v1/Order/Cancel" {
                    cfg.cancel_order_path = fresh.cancel_order_path.clone();
                    changed = true;
                }
                if cfg.remain_path == "/api/v1/Account/Remain" {
                    cfg.remain_path = fresh.remain_path.clone();
                    changed = true;
                }
            } else if matches!(cfg.broker, BrokerKind::MofidEasyTrader | BrokerKind::MofidTitan)
                || cfg.protocol == BrokerProtocol::MofidEasyTrader
            {
                if cfg.order_path == "/api/v1/oms/order" {
                    cfg.order_path = fresh.order_path.clone();
                    changed = true;
                }
                if cfg.orders_path == "/api/v1/oms/orders/open" {
                    cfg.orders_path = fresh.orders_path.clone();
                    changed = true;
                }
                if cfg.edit_order_path == "/api/v1/oms/order/edit" {
                    cfg.edit_order_path = fresh.edit_order_path.clone();
                    changed = true;
                }
                if cfg.cancel_order_path == "/api/v1/oms/order/cancel" {
                    cfg.cancel_order_path = fresh.cancel_order_path.clone();
                    changed = true;
                }
                if cfg.remain_path == "/api/v1/oms/remain" {
                    cfg.remain_path = fresh.remain_path.clone();
                    changed = true;
                }
            } else if cfg.broker == BrokerKind::FarabiHelium {
                if cfg.order_path == "/api/v1/order" {
                    cfg.order_path = fresh.order_path.clone();
                    changed = true;
                }
                if cfg.orders_path == "/api/v1/orders" {
                    cfg.orders_path = fresh.orders_path.clone();
                    changed = true;
                }
                if cfg.edit_order_path == "/api/v1/order/edit" {
                    cfg.edit_order_path = fresh.edit_order_path.clone();
                    changed = true;
                }
                if cfg.cancel_order_path == "/api/v1/order/cancel" {
                    cfg.cancel_order_path = fresh.cancel_order_path.clone();
                    changed = true;
                }
            } else if cfg.broker == BrokerKind::Smart
                && cfg
                    .web_login_url
                    .as_deref()
                    .is_some_and(|u| Self::normalize_url_key(u) == "https://mobinsb.ir")
                && cfg.web_login_url != fresh.web_login_url
            {
                cfg.web_login_url = fresh.web_login_url.clone();
                changed = true;
            }

            if changed {
                let updated_json = serde_json::to_string(&cfg)?;
                tx.execute(
                    "UPDATE broker_configs SET config_json = ?1 WHERE broker_id = ?2",
                    params![updated_json, broker_id],
                )?;
            }
        }

        tx.execute_batch("PRAGMA user_version = 4;")?;
        tx.commit()?;
        Ok(())
    }

    pub fn list_accounts(&self) -> Result<Vec<Account>, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Lock)?;
        let mut stmt = conn.prepare(
            "SELECT id, title, category, broker_json, username, password_enc, bourse_code, buying_power, is_logged_in, enabled, created_at
             FROM accounts ORDER BY category, title",
        )?;
        let rows = stmt.query_map([], |row| {
            let broker_json: String = row.get(3)?;
            let password_enc: String = row.get(5)?;
            let created_str: String = row.get(10)?;
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                broker_json,
                row.get::<_, String>(4)?,
                password_enc,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, i64>(8)? != 0,
                row.get::<_, i64>(9)? != 0,
                created_str,
            ))
        })?;

        let mut out = Vec::new();
        for item in rows {
            let (
                id,
                title,
                category,
                broker_json,
                username,
                password_enc,
                bourse_code,
                buying_power,
                is_logged_in,
                enabled,
                created_str,
            ) = item?;
            let broker: BrokerKind = serde_json::from_str(&broker_json)?;
            let password = decrypt_secret(&self.key_seed, &password_enc).unwrap_or_default();
            let created_at = DateTime::parse_from_rfc3339(&created_str)
                .map(|d| d.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
            out.push(Account {
                id,
                title,
                category,
                broker,
                username,
                password,
                bourse_code,
                buying_power,
                is_logged_in,
                enabled,
                created_at,
            });
        }
        Ok(out)
    }

    pub fn upsert_account(&self, account: &Account) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Lock)?;
        let broker_json = serde_json::to_string(&account.broker)?;
        let password_enc = encrypt_secret(&self.key_seed, &account.password)?;
        conn.execute(
            r#"
            INSERT INTO accounts (id, title, category, broker_json, username, password_enc, bourse_code, buying_power, is_logged_in, enabled, created_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
            ON CONFLICT(id) DO UPDATE SET
                title = excluded.title,
                category = excluded.category,
                broker_json = excluded.broker_json,
                username = excluded.username,
                password_enc = excluded.password_enc,
                bourse_code = excluded.bourse_code,
                buying_power = excluded.buying_power,
                is_logged_in = excluded.is_logged_in,
                enabled = excluded.enabled
            "#,
            params![
                account.id,
                account.title,
                account.category,
                broker_json,
                account.username,
                password_enc,
                account.bourse_code,
                account.buying_power,
                if account.is_logged_in { 1 } else { 0 },
                if account.enabled { 1 } else { 0 },
                account.created_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn delete_account(&self, account_id: &str) -> Result<(), StorageError> {
        let mut conn = self.conn.lock().map_err(|_| StorageError::Lock)?;
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM accounts WHERE id = ?1", params![account_id])?;
        tx.execute(
            "DELETE FROM account_sessions WHERE account_id = ?1",
            params![account_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn save_account_session(
        &self,
        account_id: &str,
        token: &str,
        cookie_header: Option<&str>,
        session_url: Option<&str>,
    ) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Lock)?;
        let token_enc = encrypt_secret(&self.key_seed, token)?;
        let cookie_header_enc = match cookie_header {
            Some(c) if !c.trim().is_empty() => Some(encrypt_secret(&self.key_seed, c)?),
            _ => None,
        };
        let session_url_clean = session_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        conn.execute(
            r#"
            INSERT INTO account_sessions (account_id, token_enc, cookie_header_enc, session_url, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5)
            ON CONFLICT(account_id) DO UPDATE SET
                token_enc = excluded.token_enc,
                cookie_header_enc = excluded.cookie_header_enc,
                session_url = excluded.session_url,
                updated_at = excluded.updated_at
            "#,
            params![
                account_id,
                token_enc,
                cookie_header_enc,
                session_url_clean,
                Utc::now().to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn load_account_session(
        &self,
        account_id: &str,
    ) -> Result<Option<AccountSessionRecord>, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Lock)?;
        let mut stmt = conn.prepare(
            "SELECT token_enc, cookie_header_enc, session_url FROM account_sessions WHERE account_id = ?1",
        )?;
        let mut rows = stmt.query_map(params![account_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })?;
        if let Some(row) = rows.next() {
            let (token_enc, cookie_enc, session_url) = row?;
            let token = decrypt_secret(&self.key_seed, &token_enc)?;
            let cookie_header = match cookie_enc {
                Some(enc) if !enc.trim().is_empty() => {
                    let dec = decrypt_secret(&self.key_seed, &enc)?;
                    if dec.trim().is_empty() {
                        None
                    } else {
                        Some(dec)
                    }
                }
                _ => None,
            };
            return Ok(Some((token, cookie_header, session_url)));
        }
        Ok(None)
    }

    pub fn clear_account_session(&self, account_id: &str) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Lock)?;
        conn.execute(
            "DELETE FROM account_sessions WHERE account_id = ?1",
            params![account_id],
        )?;
        Ok(())
    }

    pub fn append_order_log(&self, log: &OrderResult) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Lock)?;
        let payload_json = serde_json::to_string(log)?;
        conn.execute(
            "INSERT OR REPLACE INTO order_logs (id, account_id, payload_json, timestamp) VALUES (?1, ?2, ?3, ?4)",
            params![log.id, log.account_id, payload_json, log.timestamp.to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn list_order_logs(&self, limit: usize) -> Result<Vec<OrderResult>, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Lock)?;
        let mut stmt = conn.prepare(
            "SELECT payload_json FROM order_logs ORDER BY timestamp DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            let json_str = r?;
            if let Ok(item) = serde_json::from_str::<OrderResult>(&json_str) {
                out.push(item);
            }
        }
        Ok(out)
    }

    pub fn clear_order_logs(&self) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Lock)?;
        conn.execute("DELETE FROM order_logs", [])?;
        Ok(())
    }

    pub fn list_profiles(&self) -> Result<Vec<ProfileConfig>, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Lock)?;
        let mut stmt = conn.prepare("SELECT payload_json FROM profiles ORDER BY id")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            if let Ok(p) = serde_json::from_str::<ProfileConfig>(&r?) {
                out.push(p);
            }
        }
        if out.is_empty() {
            out.push(ProfileConfig {
                id: "profile-1".into(),
                name: "پروفایل ۱".into(),
                schedule: ScheduleConfig::default(),
                default_order: None,
            });
        }
        Ok(out)
    }

    pub fn upsert_profile(&self, profile: &ProfileConfig) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Lock)?;
        let json_str = serde_json::to_string(profile)?;
        conn.execute(
            "INSERT OR REPLACE INTO profiles (id, name, payload_json) VALUES (?1, ?2, ?3)",
            params![profile.id, profile.name, json_str],
        )?;
        Ok(())
    }

    pub fn delete_profile(&self, profile_id: &str) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Lock)?;
        conn.execute("DELETE FROM profiles WHERE id = ?1", params![profile_id])?;
        Ok(())
    }

    pub fn get_broker_configs(&self) -> Result<Vec<BrokerEndpointConfig>, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Lock)?;
        let mut stmt = conn.prepare("SELECT config_json FROM broker_configs")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut saved = std::collections::HashMap::new();
        for r in rows {
            if let Ok(cfg) = serde_json::from_str::<BrokerEndpointConfig>(&r?) {
                saved.insert(cfg.broker, cfg);
            }
        }
        let mut result = Vec::with_capacity(BrokerKind::ALL.len());
        for kind in BrokerKind::ALL {
            result.push(
                saved
                    .remove(&kind)
                    .unwrap_or_else(|| BrokerEndpointConfig::default_for(kind)),
            );
        }
        Ok(result)
    }

    pub fn save_broker_config(&self, cfg: &BrokerEndpointConfig) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Lock)?;
        let json_str = serde_json::to_string(cfg)?;
        conn.execute(
            "INSERT OR REPLACE INTO broker_configs (broker_id, config_json) VALUES (?1, ?2)",
            params![cfg.broker.id(), json_str],
        )?;
        Ok(())
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<String>, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Lock)?;
        let mut stmt = conn.prepare("SELECT value FROM app_settings WHERE key = ?1")?;
        let mut rows = stmt.query_map(params![key], |r| r.get::<_, String>(0))?;
        if let Some(row) = rows.next() {
            return Ok(Some(row?));
        }
        Ok(None)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Lock)?;
        conn.execute(
            "INSERT OR REPLACE INTO app_settings (key, value) VALUES (?1, ?2)",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn list_active_orders(
        &self,
        account_id: Option<&str>,
    ) -> Result<Vec<ActiveOrder>, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Lock)?;
        let mut out = Vec::new();
        if let Some(acc_id) = account_id {
            let mut stmt = conn.prepare(
                "SELECT payload_json FROM active_orders WHERE account_id = ?1 ORDER BY updated_at DESC",
            )?;
            let rows = stmt.query_map(params![acc_id], |r| r.get::<_, String>(0))?;
            for r in rows {
                if let Ok(item) = serde_json::from_str::<ActiveOrder>(&r?) {
                    out.push(item);
                }
            }
        } else {
            let mut stmt =
                conn.prepare("SELECT payload_json FROM active_orders ORDER BY updated_at DESC")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            for r in rows {
                if let Ok(item) = serde_json::from_str::<ActiveOrder>(&r?) {
                    out.push(item);
                }
            }
        }
        Ok(out)
    }

    pub fn upsert_active_order(&self, order: &ActiveOrder) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Lock)?;
        let json_str = serde_json::to_string(order)?;
        conn.execute(
            "INSERT OR REPLACE INTO active_orders (order_id, account_id, payload_json, updated_at) VALUES (?1, ?2, ?3, ?4)",
            params![order.order_id, order.account_id, json_str, order.updated_at.to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn delete_active_order(&self, order_id: &str) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Lock)?;
        conn.execute("DELETE FROM active_orders WHERE order_id = ?1", params![order_id])?;
        Ok(())
    }

    pub fn export_backup_json(&self) -> Result<String, StorageError> {
        let accounts = self.list_accounts()?;
        let broker_configs = self.get_broker_configs()?;
        let bundle = BackupBundle {
            version: 1,
            exported_at: Utc::now(),
            accounts,
            broker_configs,
        };
        Ok(serde_json::to_string_pretty(&bundle)?)
    }

    pub fn import_backup_json(&self, json: &str) -> Result<usize, StorageError> {
        let bundle: BackupBundle = serde_json::from_str(json)?;
        let mut conn = self.conn.lock().map_err(|_| StorageError::Lock)?;
        let tx = conn.transaction()?;

        for cfg in &bundle.broker_configs {
            let (normalized, _) = Self::normalize_broker_config(cfg.clone());
            let json_str = serde_json::to_string(&normalized)?;
            tx.execute(
                "INSERT OR REPLACE INTO broker_configs (broker_id, config_json) VALUES (?1, ?2)",
                params![normalized.broker.id(), json_str],
            )?;
        }

        for acc in &bundle.accounts {
            let broker_json = serde_json::to_string(&acc.broker)?;
            let password_enc = encrypt_secret(&self.key_seed, &acc.password)?;
            tx.execute(
                r#"
                INSERT INTO accounts (id, title, category, broker_json, username, password_enc, bourse_code, buying_power, is_logged_in, enabled, created_at)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                ON CONFLICT(id) DO UPDATE SET
                    title = excluded.title,
                    category = excluded.category,
                    broker_json = excluded.broker_json,
                    username = excluded.username,
                    password_enc = excluded.password_enc,
                    bourse_code = excluded.bourse_code,
                    buying_power = excluded.buying_power,
                    is_logged_in = excluded.is_logged_in,
                    enabled = excluded.enabled
                "#,
                params![
                    acc.id,
                    acc.title,
                    acc.category,
                    broker_json,
                    acc.username,
                    password_enc,
                    acc.bourse_code,
                    acc.buying_power,
                    if acc.is_logged_in { 1 } else { 0 },
                    if acc.enabled { 1 } else { 0 },
                    acc.created_at.to_rfc3339(),
                ],
            )?;
        }

        tx.commit()?;
        Ok(bundle.accounts.len())
    }

    #[cfg(test)]
    fn from_conn_for_test(conn: Connection) -> Result<Self, StorageError> {
        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
            key_seed: "in-memory-test-seed".to_string(),
        };
        store.init_schema()?;
        Ok(store)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cheetah_core::OrderSide;

    #[test]
    fn test_storage_account_and_backup_roundtrip() {
        let store = Storage::open_in_memory().unwrap();
        let mut acc = Account::new(
            "حساب اصلی".into(),
            "سهام".into(),
            BrokerKind::MofidEasyTrader,
            "09120000000".into(),
            "SecretPass!1".into(),
        );
        acc.buying_power = 50_000_000;
        store.upsert_account(&acc).unwrap();

        let list = store.list_accounts().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].password, "SecretPass!1");
        assert_eq!(list[0].buying_power, 50_000_000);

        let backup = store.export_backup_json().unwrap();

        let store2 = Storage::open_in_memory().unwrap();
        let imported = store2.import_backup_json(&backup).unwrap();
        assert_eq!(imported, 1);
        assert_eq!(store2.list_accounts().unwrap()[0].username, "09120000000");

        let log = OrderResult {
            id: "log-1".into(),
            account_id: acc.id.clone(),
            account_title: acc.title.clone(),
            broker: acc.broker,
            symbol_isin: "IRO1FOLD0001".into(),
            symbol_name: "فولاد".into(),
            side: OrderSide::Buy,
            price: 10000,
            quantity: 500,
            success: true,
            broker_order_id: Some("DRY-1".into()),
            message: "ok".into(),
            latency_ms: 12,
            dry_run: true,
            timestamp: Utc::now(),
        };
        store.append_order_log(&log).unwrap();
        assert_eq!(store.list_order_logs(10).unwrap().len(), 1);

        // Settings & active orders roundtrip
        store.set_setting("ntp_server", "ir.pool.ntp.org").unwrap();
        assert_eq!(
            store.get_setting("ntp_server").unwrap().as_deref(),
            Some("ir.pool.ntp.org")
        );

        let ao = ActiveOrder {
            order_id: "ORD-1".into(),
            account_id: acc.id.clone(),
            account_title: acc.title.clone(),
            broker: acc.broker,
            symbol_isin: "IRO1FOLD0001".into(),
            symbol_name: "فولاد".into(),
            side: OrderSide::Buy,
            price: 4410,
            quantity: 1000,
            filled_quantity: 0,
            order_book_row: Some(1),
            queue_position: Some(5),
            queue_total: Some(180),
            status: cheetah_core::ActiveOrderStatus::Open,
            dry_run: true,
            updated_at: Utc::now(),
        };
        store.upsert_active_order(&ao).unwrap();
        assert_eq!(store.list_active_orders(Some(&acc.id)).unwrap().len(), 1);
        store.delete_active_order("ORD-1").unwrap();
        assert!(store.list_active_orders(None).unwrap().is_empty());
    }

    #[test]
    fn test_v0_to_v1_migration_upgrades_stale_defaults_and_preserves_custom_and_data() {
        let conn = Connection::open_in_memory().unwrap();
        // Simulate v0.3/v0.4 schema at PRAGMA user_version = 0
        conn.execute_batch(
            r#"
            CREATE TABLE accounts (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                category TEXT NOT NULL,
                broker_json TEXT NOT NULL,
                username TEXT NOT NULL,
                password_enc TEXT NOT NULL,
                bourse_code TEXT,
                buying_power INTEGER NOT NULL DEFAULT 0,
                is_logged_in INTEGER NOT NULL DEFAULT 0,
                enabled INTEGER NOT NULL DEFAULT 1,
                created_at TEXT NOT NULL
            );
            CREATE TABLE broker_configs (
                broker_id TEXT PRIMARY KEY,
                config_json TEXT NOT NULL
            );
            CREATE TABLE order_logs (
                id TEXT PRIMARY KEY,
                account_id TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                timestamp TEXT NOT NULL
            );
            CREATE TABLE profiles (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                payload_json TEXT NOT NULL
            );
            CREATE TABLE app_settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            CREATE TABLE active_orders (
                order_id TEXT PRIMARY KEY,
                account_id TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            "#,
        )
        .unwrap();

        let seed = "in-memory-test-seed";
        let pw_enc = encrypt_secret(seed, "KeepMySecret!").unwrap();
        conn.execute(
            "INSERT INTO accounts (id, title, category, broker_json, username, password_enc, bourse_code, buying_power, is_logged_in, enabled, created_at)
             VALUES ('acc-1', 'حساب قدیمی', 'سهام', '\"danayan_trader\"', 'u1', ?1, 'B-1', 12000000, 0, 1, '2025-01-01T00:00:00Z')",
            params![pw_enc],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO app_settings (key, value) VALUES ('ntp_server', 'time.google.com')",
            [],
        )
        .unwrap();
        let profile_json = serde_json::to_string(&ProfileConfig {
            id: "p1".into(),
            name: "پروفایل تست".into(),
            schedule: ScheduleConfig::default(),
            default_order: None,
        })
        .unwrap();
        conn.execute(
            "INSERT INTO profiles (id, name, payload_json) VALUES ('p1', 'پروفایل تست', ?1)",
            params![profile_json],
        )
        .unwrap();

        // Stale v0.3/v0.4 configs (including mixed case, http://, trailing slash, missing new fields)
        let stale_entries = [
            (
                "danayan_trader",
                r#"{"broker":"danayan_trader","protocol":"exir_rayan","base_url":"http://DanayanTrader.ir/","order_path":"/api/v1/order","login_path":"/api/v1/auth/login","orders_path":"/api/v1/order/open","edit_order_path":"/api/v1/order/edit","cancel_order_path":"/api/v1/order/cancel","remain_path":"/api/v1/accounting/remain","dry_run":false,"timeout_ms":5000}"#,
            ),
            (
                "mofid_titan",
                r#"{"broker":"mofid_titan","protocol":"mofid_easy_trader","base_url":"https://titan.emofid.com/","order_path":"/api/v1/oms/order","login_path":"/api/v1/auth/login","dry_run":true,"timeout_ms":5000}"#,
            ),
            (
                "agah_old",
                r#"{"broker":"agah_old","protocol":"agah_asa","base_url":"https://sso.agah.com","order_path":"/api/v1/Order/Send","login_path":"/api/v1/auth/login","dry_run":true,"timeout_ms":5000}"#,
            ),
            (
                "hafez_trader",
                r#"{"broker":"hafez_trader","protocol":"tadbir_online_plus","base_url":"https://trader.hafezbroker.ir","order_path":"/Web/V1/Order/Post","login_path":"/api/v1/auth/login","dry_run":true,"timeout_ms":5000}"#,
            ),
            (
                "sky_trader",
                r#"{"broker":"sky_trader","protocol":"tadbir_online_plus","base_url":"https://skytrader.ir","order_path":"/Web/V1/Order/Post","login_path":"/api/v1/auth/login","dry_run":true,"timeout_ms":5000}"#,
            ),
            (
                "omex",
                r#"{"broker":"omex","protocol":"exir_rayan","base_url":"https://omex.ir","order_path":"/api/v1/order","login_path":"/api/v1/auth/login","dry_run":true,"timeout_ms":5000}"#,
            ),
            (
                "lomino",
                r#"{"broker":"lomino","protocol":"generic_rest","base_url":"https://mdpusher.lomino.ir","order_path":"/api/v1/order","login_path":"/api/v1/auth/login","dry_run":true,"timeout_ms":5000}"#,
            ),
            // User-customized portal URL must NOT be overwritten
            (
                "exir_web",
                r#"{"broker":"exir_web","protocol":"exir_rayan","base_url":"https://custom.parsian-exir.ir","order_path":"/api/v1/order","login_path":"/api/v1/auth/login","dry_run":false,"timeout_ms":4000}"#,
            ),
        ];
        for (bid, json_str) in stale_entries {
            conn.execute(
                "INSERT INTO broker_configs (broker_id, config_json) VALUES (?1, ?2)",
                params![bid, json_str],
            )
            .unwrap();
        }

        let store = Storage::from_conn_for_test(conn).unwrap();

        // Check PRAGMA user_version == 4
        {
            let guard = store.conn.lock().unwrap();
            let ver: i64 = guard
                .query_row("PRAGMA user_version", [], |r| r.get(0))
                .unwrap();
            assert_eq!(ver, 4);
        }

        let cfgs = store.get_broker_configs().unwrap();
        let find = |k: BrokerKind| cfgs.iter().find(|c| c.broker == k).unwrap().clone();

        let danayan = find(BrokerKind::DanayanTrader);
        assert_eq!(danayan.protocol, BrokerProtocol::TadbirOnlinePlus);
        assert_eq!(danayan.base_url, "https://api.danayan.broker");
        assert_eq!(
            danayan.web_login_url.as_deref(),
            Some("https://online.danayan.broker")
        );
        assert_eq!(danayan.login_path, "/Web/V2/Authenticate/Login");
        assert_eq!(danayan.order_path, "/Web/V1/Order/Post");
        assert!(!danayan.dry_run);

        assert_eq!(find(BrokerKind::MofidTitan).base_url, "https://d.easytrader.ir");
        assert_eq!(find(BrokerKind::AgahOld).base_url, "https://online.agah.com");
        assert_eq!(
            find(BrokerKind::HafezTrader).base_url,
            "https://api.hafezbroker.ir"
        );
        assert_eq!(
            find(BrokerKind::HafezTrader).login_path,
            "/Web/V2/Authenticate/Login"
        );
        assert_eq!(
            find(BrokerKind::SkyTrader).base_url,
            "https://api.samanbourse.ir"
        );
        assert_eq!(find(BrokerKind::Omex).base_url, "");
        assert_eq!(find(BrokerKind::Omex).web_login_url, None);
        assert_eq!(find(BrokerKind::Lomino).base_url, "https://lomino.ir");

        // User-customized URL & settings preserved
        let custom_exir = find(BrokerKind::ExirWeb);
        assert_eq!(custom_exir.base_url, "https://custom.parsian-exir.ir");
        assert_eq!(
            custom_exir.web_login_url.as_deref(),
            Some("https://custom.parsian-exir.ir")
        );
        assert_eq!(
            custom_exir.api_base_url.as_deref(),
            Some("https://custom.parsian-exir.ir")
        );
        assert!(!custom_exir.dry_run);
        assert_eq!(custom_exir.timeout_ms, 4000);

        // Accounts, encrypted passwords, profiles, settings preserved
        let accounts = store.list_accounts().unwrap();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].password, "KeepMySecret!");
        assert_eq!(accounts[0].buying_power, 12_000_000);
        assert_eq!(
            store.get_setting("ntp_server").unwrap().as_deref(),
            Some("time.google.com")
        );
        assert_eq!(store.list_profiles().unwrap()[0].id, "p1");

        // Migration is idempotent when re-run
        store.init_schema().unwrap();
        let ver_after: i64 = store
            .conn
            .lock()
            .unwrap()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ver_after, 4);
    }

    #[test]
    fn db_v1_to_v2_migration_preserves_user_data() {
        let conn = Connection::open_in_memory().unwrap();
        let initial = Storage::from_conn_for_test(conn).unwrap();
        // Seed a v1 DB state: Farabi with old api_base_url, custom Farabi custom base, and an account.
        let acc = Account::new(
            "حساب فارابی".into(),
            "سهام".into(),
            BrokerKind::FarabiHelium,
            "09120000000".into(),
            "SecretPass!".into(),
        );
        initial.upsert_account(&acc).unwrap();
        initial
            .save_account_session(&acc.id, "old-tok", Some("sid=1"), None)
            .unwrap();
        {
            let guard = initial.conn.lock().unwrap();
            let v1_farabi = r#"{"broker":"farabi_helium","protocol":"generic_rest","base_url":"https://farabixo.irfarabi.com","web_login_url":"https://farabixo.irfarabi.com","api_base_url":"https://farabixo.irfarabi.com","order_path":"/api/v1/order","login_path":"/api/v1/auth/login","dry_run":false,"timeout_ms":5000}"#;
            guard
                .execute(
                    "INSERT OR REPLACE INTO broker_configs (broker_id, config_json) VALUES ('farabi_helium', ?1)",
                    params![v1_farabi],
                )
                .unwrap();
            let custom_mofid = r#"{"broker":"mofid_easy_trader","protocol":"mofid_easy_trader","base_url":"https://custom.easy.local","web_login_url":"https://custom.login.local","api_base_url":"https://custom.api.local","order_path":"/api/v1/oms/order","login_path":"/api/v1/auth/login","dry_run":false,"timeout_ms":5000}"#;
            guard
                .execute(
                    "INSERT OR REPLACE INTO broker_configs (broker_id, config_json) VALUES ('mofid_easytrader', ?1)",
                    params![custom_mofid],
                )
                .unwrap();
            guard.execute_batch("PRAGMA user_version = 1;").unwrap();
        }

        // Re-run init_schema to trigger v1 -> v2 migration
        initial.init_schema().unwrap();

        let ver: i64 = initial
            .conn
            .lock()
            .unwrap()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ver, 4);

        let cfgs = initial.get_broker_configs().unwrap();
        let farabi = cfgs
            .iter()
            .find(|c| c.broker == BrokerKind::FarabiHelium)
            .unwrap();
        assert_eq!(
            farabi.api_base_url.as_deref(),
            Some("https://gateway.farabixo.com/api/v2")
        );

        let mofid = cfgs
            .iter()
            .find(|c| c.broker == BrokerKind::MofidEasyTrader)
            .unwrap();
        assert_eq!(mofid.base_url, "https://custom.easy.local");
        assert_eq!(
            mofid.web_login_url.as_deref(),
            Some("https://custom.login.local")
        );
        assert_eq!(
            mofid.api_base_url.as_deref(),
            Some("https://custom.api.local")
        );

        let accounts = initial.list_accounts().unwrap();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].password, "SecretPass!");
        assert_eq!(
            initial.load_account_session(&acc.id).unwrap().unwrap().0,
            "old-tok"
        );
    }

    #[test]
    fn db_v2_to_v3_forces_live_mode_and_preserves_data() {
        let conn = Connection::open_in_memory().unwrap();
        let store = Storage::from_conn_for_test(conn).unwrap();

        let acc = Account::new(
            "حساب تست".into(),
            "سهام".into(),
            BrokerKind::MofidEasyTrader,
            "0011223344".into(),
            "MySecretPass".into(),
        );
        store.upsert_account(&acc).unwrap();
        store
            .save_account_session(&acc.id, "tok-live", Some("sid=live"), None)
            .unwrap();

        {
            let guard = store.conn.lock().unwrap();
            let old_mofid = r#"{"broker":"mofid_easy_trader","protocol":"mofid_easy_trader","base_url":"https://custom.mofid.local","order_path":"/api/v1/oms/order","login_path":"/api/v1/auth/login","dry_run":true,"timeout_ms":5000}"#;
            guard
                .execute(
                    "INSERT OR REPLACE INTO broker_configs (broker_id, config_json) VALUES ('mofid_easytrader', ?1)",
                    params![old_mofid],
                )
                .unwrap();
            let old_profile = r#"{"id":"p-dry","name":"پروفایل ۱","schedule":{"start_time":"08:44:58.000","end_time":"08:45:10.000","dry_run":true},"default_order":null}"#;
            guard
                .execute(
                    "INSERT OR REPLACE INTO profiles (id, name, payload_json) VALUES ('p-dry', 'پروفایل ۱', ?1)",
                    params![old_profile],
                )
                .unwrap();
            guard.execute_batch("PRAGMA user_version = 2;").unwrap();
        }

        store.init_schema().unwrap();

        let ver: i64 = store
            .conn
            .lock()
            .unwrap()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ver, 4);

        let cfgs = store.get_broker_configs().unwrap();
        assert!(cfgs.iter().all(|c| !c.dry_run));
        let mofid = cfgs
            .iter()
            .find(|c| c.broker == BrokerKind::MofidEasyTrader)
            .unwrap();
        assert_eq!(mofid.base_url, "https://custom.mofid.local");

        let profs = store.list_profiles().unwrap();
        let p = profs.iter().find(|p| p.id == "p-dry").unwrap();
        assert!(!p.schedule.dry_run);

        let accounts = store.list_accounts().unwrap();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].password, "MySecretPass");
        assert_eq!(
            store.load_account_session(&acc.id).unwrap().unwrap().0,
            "tok-live"
        );
    }

    #[test]
    fn test_account_sessions_encrypted_roundtrip_and_delete() {
        let store = Storage::open_in_memory().unwrap();
        let acc = Account::new(
            "حساب نشست".into(),
            "سهام".into(),
            BrokerKind::DanayanTrader,
            "user1".into(),
            "pass1".into(),
        );
        store.upsert_account(&acc).unwrap();

        assert!(store.load_account_session(&acc.id).unwrap().is_none());

        store
            .save_account_session(
                &acc.id,
                "secret-jwt-token-123",
                Some("ASP.NET_SessionId=xyz; HttpOnly"),
                Some("https://online.danayan.broker"),
            )
            .unwrap();

        // Confirm stored values are encrypted in SQLite
        {
            let guard = store.conn.lock().unwrap();
            let (tok_enc, cookie_enc): (String, Option<String>) = guard
                .query_row(
                    "SELECT token_enc, cookie_header_enc FROM account_sessions WHERE account_id = ?1",
                    params![acc.id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert!(tok_enc.starts_with("enc:v1:"));
            assert!(!tok_enc.contains("secret-jwt-token-123"));
            let c_enc = cookie_enc.unwrap();
            assert!(c_enc.starts_with("enc:v1:"));
            assert!(!c_enc.contains("ASP.NET_SessionId"));
        }

        let loaded = store.load_account_session(&acc.id).unwrap().unwrap();
        assert_eq!(loaded.0, "secret-jwt-token-123");
        assert_eq!(
            loaded.1.as_deref(),
            Some("ASP.NET_SessionId=xyz; HttpOnly")
        );
        assert_eq!(
            loaded.2.as_deref(),
            Some("https://online.danayan.broker")
        );

        // Clear removes session
        store.clear_account_session(&acc.id).unwrap();
        assert!(store.load_account_session(&acc.id).unwrap().is_none());

        // Re-save and verify delete_account cascades to account_sessions
        store
            .save_account_session(&acc.id, "tok2", None, None)
            .unwrap();
        assert!(store.load_account_session(&acc.id).unwrap().is_some());
        store.delete_account(&acc.id).unwrap();
        assert!(store.load_account_session(&acc.id).unwrap().is_none());
    }

    #[test]
    fn test_import_backup_normalizes_stale_v04_configs_and_is_atomic() {
        let store = Storage::open_in_memory().unwrap();
        let legacy_backup = r#"{
            "version": 1,
            "exported_at": "2025-01-01T00:00:00Z",
            "accounts": [],
            "broker_configs": [
                {
                    "broker": "danayan_trader",
                    "protocol": "exir_rayan",
                    "base_url": "https://danayantrader.ir",
                    "order_path": "/api/v1/order",
                    "login_path": "/api/v1/auth/login",
                    "orders_path": "/api/v1/order/open",
                    "edit_order_path": "/api/v1/order/edit",
                    "cancel_order_path": "/api/v1/order/cancel",
                    "remain_path": "/api/v1/accounting/remain",
                    "dry_run": false,
                    "timeout_ms": 5000
                },
                {
                    "broker": "exir_web",
                    "protocol": "exir_rayan",
                    "base_url": "https://custom.parsian-exir.ir",
                    "order_path": "/api/v1/order",
                    "login_path": "/api/v1/auth/login",
                    "dry_run": false,
                    "timeout_ms": 4000
                }
            ]
        }"#;
        let count = store.import_backup_json(legacy_backup).unwrap();
        assert_eq!(count, 0);
        let cfgs = store.get_broker_configs().unwrap();
        let danayan = cfgs
            .iter()
            .find(|c| c.broker == BrokerKind::DanayanTrader)
            .unwrap();
        assert_eq!(danayan.protocol, BrokerProtocol::TadbirOnlinePlus);
        assert_eq!(danayan.base_url, "https://api.danayan.broker");
        assert_eq!(
            danayan.web_login_url.as_deref(),
            Some("https://online.danayan.broker")
        );
        assert_eq!(danayan.order_path, "/Web/V1/Order/Post");
        assert!(!danayan.dry_run);

        let exir = cfgs.iter().find(|c| c.broker == BrokerKind::ExirWeb).unwrap();
        assert_eq!(exir.base_url, "https://custom.parsian-exir.ir");
        assert_eq!(
            exir.web_login_url.as_deref(),
            Some("https://custom.parsian-exir.ir")
        );
    }

    #[test]
    fn db_v3_to_v4_migrates_guessed_defaults_and_preserves_custom() {
        let conn = Connection::open_in_memory().unwrap();
        let store = Storage::from_conn_for_test(conn).unwrap();

        let acc = Account::new(
            "حساب آگاه".into(),
            "سهام".into(),
            BrokerKind::AgahWeb,
            "0011223344".into(),
            "AgahPass!".into(),
        );
        store.upsert_account(&acc).unwrap();
        store
            .save_account_session(&acc.id, "tok-keep", Some("sid=keep"), None)
            .unwrap();

        {
            let guard = store.conn.lock().unwrap();
            let old_agah = r#"{
                "broker": "agah_web",
                "protocol": "agah_asa",
                "base_url": "https://online.agah.com",
                "web_login_url": "https://online.agah.com",
                "api_base_url": "https://online.agah.com",
                "order_path": "/api/v1/Order/Send",
                "login_path": "/api/v1/auth/login",
                "orders_path": "/api/v1/Order/OpenOrders",
                "edit_order_path": "/api/v1/Order/Edit",
                "cancel_order_path": "/api/v1/Order/Cancel",
                "remain_path": "/api/v1/Account/Remain",
                "dry_run": false,
                "timeout_ms": 5000
            }"#;
            let custom_mofid = r#"{
                "broker": "mofid_easy_trader",
                "protocol": "mofid_easy_trader",
                "base_url": "https://custom.mofid.local",
                "web_login_url": "https://custom.mofid.local",
                "api_base_url": "https://custom.api.mofid.local",
                "order_path": "/my/custom/order",
                "login_path": "/api/v1/auth/login",
                "orders_path": "/api/v1/oms/orders/open",
                "edit_order_path": "/api/v1/oms/order/edit",
                "cancel_order_path": "/my/custom/cancel",
                "remain_path": "/api/v1/oms/remain",
                "dry_run": false,
                "timeout_ms": 5000
            }"#;
            let old_farabi = r#"{
                "broker": "farabi_helium",
                "protocol": "generic_rest",
                "base_url": "https://farabixo.irfarabi.com",
                "web_login_url": "https://farabixo.irfarabi.com",
                "api_base_url": "https://gateway.farabixo.com/api/v2",
                "order_path": "/api/v1/order",
                "login_path": "/api/v1/auth/login",
                "orders_path": "/api/v1/orders",
                "edit_order_path": "/api/v1/order/edit",
                "cancel_order_path": "/api/v1/order/cancel",
                "remain_path": "/api/v1/remain",
                "dry_run": false,
                "timeout_ms": 5000
            }"#;
            let old_smart = r#"{
                "broker": "smart",
                "protocol": "tadbir_online_plus",
                "base_url": "https://mobinsb.ir",
                "web_login_url": "https://mobinsb.ir",
                "api_base_url": "https://mobinsb.ir",
                "order_path": "/Web/V1/Order/Post",
                "login_path": "/Web/V2/Authenticate/Login",
                "orders_path": "/Web/V1/Order/GetOpenOrders",
                "edit_order_path": "/Web/V1/Order/Edit",
                "cancel_order_path": "/Web/V1/Order/Cancel",
                "remain_path": "/Web/V1/Customer/GetRemain",
                "dry_run": false,
                "timeout_ms": 5000
            }"#;
            guard
                .execute(
                    "INSERT OR REPLACE INTO broker_configs (broker_id, config_json) VALUES ('agah_web', ?1)",
                    params![old_agah],
                )
                .unwrap();
            guard
                .execute(
                    "INSERT OR REPLACE INTO broker_configs (broker_id, config_json) VALUES ('mofid_easy_trader', ?1)",
                    params![custom_mofid],
                )
                .unwrap();
            guard
                .execute(
                    "INSERT OR REPLACE INTO broker_configs (broker_id, config_json) VALUES ('farabi_helium', ?1)",
                    params![old_farabi],
                )
                .unwrap();
            guard
                .execute(
                    "INSERT OR REPLACE INTO broker_configs (broker_id, config_json) VALUES ('smart', ?1)",
                    params![old_smart],
                )
                .unwrap();
            guard.execute_batch("PRAGMA user_version = 3;").unwrap();
        }

        store.init_schema().unwrap();

        let ver: i64 = store
            .conn
            .lock()
            .unwrap()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ver, 4);

        let cfgs = store.get_broker_configs().unwrap();
        let find = |k: BrokerKind| cfgs.iter().find(|c| c.broker == k).unwrap().clone();

        let agah = find(BrokerKind::AgahWeb);
        assert_eq!(
            agah.api_base_url.as_deref(),
            Some("https://tseonlineapi.agah.com")
        );
        assert_eq!(agah.order_path, "/api/v1/order");
        assert_eq!(agah.orders_path, "/api/v1/order/liveDecisions");
        assert_eq!(agah.edit_order_path, "/api/v1/order");
        assert_eq!(agah.cancel_order_path, "/api/v1/order/{id}/cancel");
        assert_eq!(agah.remain_path, "/api/v1/financialaccounts/balances");

        let mofid = find(BrokerKind::MofidEasyTrader);
        assert_eq!(mofid.base_url, "https://custom.mofid.local");
        assert_eq!(
            mofid.api_base_url.as_deref(),
            Some("https://custom.api.mofid.local")
        );
        assert_eq!(mofid.order_path, "/my/custom/order");
        assert_eq!(mofid.cancel_order_path, "/my/custom/cancel");
        assert_eq!(mofid.orders_path, "/core/api/order");
        assert_eq!(mofid.edit_order_path, "/core/api/v2/order");
        assert_eq!(mofid.remain_path, "/easy/api/money");

        let farabi = find(BrokerKind::FarabiHelium);
        assert_eq!(farabi.order_path, "/orders");
        assert_eq!(farabi.orders_path, "/oms-orders");
        assert_eq!(farabi.edit_order_path, "/orders");
        assert_eq!(farabi.cancel_order_path, "/orders/cancel");

        let smart = find(BrokerKind::Smart);
        assert_eq!(
            smart.web_login_url.as_deref(),
            Some("https://online.mobinsb.ir")
        );

        let accounts = store.list_accounts().unwrap();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].password, "AgahPass!");
        assert_eq!(
            store.load_account_session(&acc.id).unwrap().unwrap().0,
            "tok-keep"
        );
    }
}
