use cheetah_brokers::{BrokerRegistry, SessionState};
use cheetah_core::{
    Account, BrokerKind, CommissionEngine, OrderRequest, OrderResult, OrderSide, ScheduleConfig,
    StaggerScope, StopAfterUnit, StopOnAcceptMode, VolumeStepMode,
};
use chrono::{Local, NaiveTime, Timelike};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ScheduleEvent {
    Started {
        total_accounts: usize,
        wait_ms: u64,
    },
    WarmupSent {
        total_sent: usize,
    },
    OrderCompleted {
        result: OrderResult,
    },
    Finished {
        total_sent: usize,
        cancelled: bool,
    },
}

#[derive(Clone)]
pub struct SchedulerEngine {
    registry: BrokerRegistry,
    commissions: CommissionEngine,
}

impl SchedulerEngine {
    pub fn new(registry: BrokerRegistry, commissions: CommissionEngine) -> Self {
        Self {
            registry,
            commissions,
        }
    }

    /// Parses "HH:MM:SS.mmm" or "HH:MM:SS" into today's target delay in milliseconds, adjusted by NTP offset.
    pub fn compute_wait_ms(time_str: &str, ntp_offset_ms: i64) -> u64 {
        let normalized = time_str.trim().replace(':', ":");
        let parsed = NaiveTime::parse_from_str(&normalized, "%H:%M:%S%.f")
            .or_else(|_| NaiveTime::parse_from_str(&normalized, "%H:%M:%S"));
        let Ok(target) = parsed else {
            return 0;
        };

        let now_local = Local::now().time();
        let now_ms = (now_local.num_seconds_from_midnight() as i64) * 1000
            + (now_local.nanosecond() as i64) / 1_000_000
            + ntp_offset_ms;
        let target_ms = (target.num_seconds_from_midnight() as i64) * 1000
            + (target.nanosecond() as i64) / 1_000_000;

        if target_ms <= now_ms {
            0
        } else {
            (target_ms - now_ms) as u64
        }
    }

    /// Fires a single wave of orders immediately across the supplied accounts.
    pub async fn fire_once(
        &self,
        accounts: Vec<Account>,
        sessions: HashMap<String, SessionState>,
        base_order: OrderRequest,
        account_orders: HashMap<String, OrderRequest>,
        dry_run: bool,
        stagger_scope: StaggerScope,
        stagger_ms: u64,
    ) -> Vec<OrderResult> {
        self.dispatch_wave(
            &accounts,
            &sessions,
            &base_order,
            &account_orders,
            dry_run,
            stagger_scope,
            stagger_ms,
            0,
            VolumeStepMode::Disabled,
            50,
            false,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn dispatch_wave(
        &self,
        accounts: &[Account],
        sessions: &HashMap<String, SessionState>,
        base_order: &OrderRequest,
        account_orders: &HashMap<String, OrderRequest>,
        dry_run: bool,
        stagger_scope: StaggerScope,
        stagger_ms: u64,
        wave_idx: u32,
        volume_step_mode: VolumeStepMode,
        volume_reset_after: u32,
        is_warmup: bool,
    ) -> Vec<OrderResult> {
        let mut platform_slots: HashMap<BrokerKind, usize> = HashMap::new();
        let mut set = JoinSet::new();

        for (acc_idx, acc) in accounts.iter().cloned().enumerate() {
            let Some(adapter) = self.registry.as_trait(acc.broker) else {
                continue;
            };

            let slot = match stagger_scope {
                StaggerScope::Accounts => acc_idx,
                StaggerScope::Platforms => {
                    let next = platform_slots.len();
                    *platform_slots.entry(acc.broker).or_insert(next)
                }
            };
            let delay_ms = stagger_ms.saturating_mul(slot as u64);

            let mut order = account_orders
                .get(&acc.id)
                .cloned()
                .unwrap_or_else(|| base_order.clone());

            if order.use_buying_power && order.side == OrderSide::Buy && acc.buying_power > 0 {
                let max_qty = self.commissions.max_affordable_quantity(
                    &order.symbol_isin,
                    acc.buying_power,
                    order.price,
                );
                if max_qty > 0 {
                    order.quantity = max_qty;
                }
            }

            if !is_warmup && volume_step_mode != VolumeStepMode::Disabled {
                let cycle = volume_reset_after.max(1);
                let delta = (wave_idx % cycle) as i64;
                match volume_step_mode {
                    VolumeStepMode::Increment => order.quantity = order.quantity.saturating_add(delta),
                    VolumeStepMode::Decrement => {
                        order.quantity = order.quantity.saturating_sub(delta).max(1)
                    }
                    VolumeStepMode::Disabled => {}
                }
            }

            let existing_session = sessions.get(&acc.id).cloned();
            set.spawn(async move {
                if delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
                let session = match existing_session {
                    Some(mut s) => {
                        s.dry_run = s.dry_run || dry_run;
                        s
                    }
                    None if dry_run => SessionState {
                        account_id: acc.id.clone(),
                        broker: acc.broker,
                        token: format!("dry-token-{}", acc.id),
                        cookie_header: None,
                        buying_power: if acc.buying_power > 0 {
                            acc.buying_power
                        } else {
                            250_000_000
                        },
                        bourse_code: acc.bourse_code.clone(),
                        logged_in_at: chrono::Utc::now(),
                        dry_run: true,
                    },
                    None => {
                        return OrderResult {
                            id: format!("err-{}-{}", acc.id, wave_idx),
                            account_id: acc.id,
                            account_title: acc.title,
                            broker: acc.broker,
                            symbol_name: order.symbol_name.clone(),
                            symbol_isin: order.symbol_isin,
                            side: order.side,
                            price: order.price,
                            quantity: order.quantity,
                            success: false,
                            broker_order_id: None,
                            message: "حساب وارد نشده است؛ ابتدا دکمه ورود را بزنید".into(),
                            latency_ms: 0,
                            dry_run: false,
                            timestamp: chrono::Utc::now(),
                        };
                    }
                };

                match adapter.place_order(&session, &acc, &order).await {
                    Ok(mut res) => {
                        if is_warmup {
                            res.message = format!("[گرم‌کردن] {}", res.message);
                        }
                        res
                    }
                    Err(err) => OrderResult {
                        id: format!("err-{}-{}", acc.id, wave_idx),
                        account_id: acc.id,
                        account_title: acc.title,
                        broker: acc.broker,
                        symbol_name: order.symbol_name.clone(),
                            symbol_isin: order.symbol_isin,
                        side: order.side,
                        price: order.price,
                        quantity: order.quantity,
                        success: false,
                        broker_order_id: None,
                        message: err.to_string(),
                        latency_ms: 0,
                        dry_run,
                        timestamp: chrono::Utc::now(),
                    },
                }
            });
        }

        let mut results = Vec::new();
        while let Some(joined) = set.join_next().await {
            if let Ok(r) = joined {
                results.push(r);
            }
        }
        results
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn run_schedule(
        &self,
        accounts: Vec<Account>,
        sessions: HashMap<String, SessionState>,
        base_order: OrderRequest,
        account_orders: HashMap<String, OrderRequest>,
        config: ScheduleConfig,
        ntp_offset_ms: i64,
        mut cancel_rx: watch::Receiver<bool>,
        events_tx: mpsc::UnboundedSender<ScheduleEvent>,
    ) {
        let wait_ms = Self::compute_wait_ms(&config.start_time, ntp_offset_ms);
        let _ = events_tx.send(ScheduleEvent::Started {
            total_accounts: accounts.len(),
            wait_ms,
        });

        // Optional warmup order before start_time
        let mut remaining_wait_ms = wait_ms;
        if config.warmup_enabled && wait_ms > config.warmup_before_ms {
            let until_warmup = wait_ms - config.warmup_before_ms;
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(until_warmup)) => {}
                res = cancel_rx.changed() => {
                    if res.is_err() || *cancel_rx.borrow() {
                        let _ = events_tx.send(ScheduleEvent::Finished { total_sent: 0, cancelled: true });
                        return;
                    }
                }
            }
            let warmup_res = self
                .dispatch_wave(
                    &accounts,
                    &sessions,
                    &base_order,
                    &account_orders,
                    config.dry_run,
                    config.stagger_scope,
                    config.stagger_between_accounts_ms,
                    0,
                    VolumeStepMode::Disabled,
                    50,
                    true,
                )
                .await;
            let count = warmup_res.len();
            for r in warmup_res {
                let _ = events_tx.send(ScheduleEvent::OrderCompleted { result: r });
            }
            let _ = events_tx.send(ScheduleEvent::WarmupSent { total_sent: count });
            remaining_wait_ms = Self::compute_wait_ms(&config.start_time, ntp_offset_ms);
        }

        if remaining_wait_ms > 2 {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(remaining_wait_ms - 2)) => {}
                res = cancel_rx.changed() => {
                    if res.is_err() || *cancel_rx.borrow() {
                        let _ = events_tx.send(ScheduleEvent::Finished { total_sent: 0, cancelled: true });
                        return;
                    }
                }
            }
            let target_instant = tokio::time::Instant::now() + Duration::from_millis(2);
            while tokio::time::Instant::now() < target_instant {
                if cancel_rx.has_changed().is_err() || *cancel_rx.borrow() {
                    let _ = events_tx.send(ScheduleEvent::Finished {
                        total_sent: 0,
                        cancelled: true,
                    });
                    return;
                }
                std::hint::spin_loop();
            }
        }

        let started_at = Instant::now();
        let max_waves = if !config.burst_enabled {
            1u32
        } else if config.stop_after_unit == StopAfterUnit::Orders {
            config.stop_after_count.max(1)
        } else if config.burst_count > 1 {
            config.burst_count
        } else {
            u32::MAX
        };
        let max_duration_secs = if config.stop_after_unit == StopAfterUnit::Seconds {
            Some(config.stop_after_count.max(1) as u64)
        } else {
            None
        };

        let mut total_sent = 0usize;
        let mut cancelled = false;
        let mut accepted_accounts: HashSet<String> = HashSet::new();

        for wave_idx in 0..max_waves {
            if cancel_rx.has_changed().is_err() || *cancel_rx.borrow() {
                cancelled = true;
                break;
            }
            if let Some(secs) = max_duration_secs {
                if started_at.elapsed() >= Duration::from_secs(secs) {
                    break;
                }
            }

            let active_accounts: Vec<Account> = match config.stop_on_broker_accept {
                StopOnAcceptMode::PerAccount => accounts
                    .iter()
                    .filter(|a| !accepted_accounts.contains(&a.id))
                    .cloned()
                    .collect(),
                _ => accounts.clone(),
            };
            if active_accounts.is_empty() {
                break;
            }

            let wave_results = self
                .dispatch_wave(
                    &active_accounts,
                    &sessions,
                    &base_order,
                    &account_orders,
                    config.dry_run,
                    config.stagger_scope,
                    config.stagger_between_accounts_ms,
                    wave_idx,
                    config.volume_step_mode,
                    config.volume_reset_after,
                    false,
                )
                .await;

            let mut any_accepted = false;
            for result in wave_results {
                total_sent += 1;
                if result.success {
                    any_accepted = true;
                    accepted_accounts.insert(result.account_id.clone());
                }
                let _ = events_tx.send(ScheduleEvent::OrderCompleted { result });
            }

            if any_accepted && config.stop_on_broker_accept == StopOnAcceptMode::AllAccounts {
                break;
            }

            if config.stop_after_unit == StopAfterUnit::Orders
                && total_sent >= config.stop_after_count.max(1) as usize
            {
                break;
            }

            if wave_idx + 1 < max_waves && config.interval_ms > 0 {
                let sleep_dur = match max_duration_secs {
                    Some(secs) => {
                        let limit = Duration::from_secs(secs);
                        let elapsed = started_at.elapsed();
                        if elapsed >= limit {
                            break;
                        }
                        Duration::from_millis(config.interval_ms).min(limit - elapsed)
                    }
                    None => Duration::from_millis(config.interval_ms),
                };
                tokio::select! {
                    _ = tokio::time::sleep(sleep_dur) => {}
                    res = cancel_rx.changed() => {
                        if res.is_err() || *cancel_rx.borrow() {
                            cancelled = true;
                            break;
                        }
                    }
                }
            }
        }

        let _ = events_tx.send(ScheduleEvent::Finished {
            total_sent,
            cancelled,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cheetah_core::OrderValidity;

    #[tokio::test]
    async fn test_staggered_dry_run_scheduler_and_volume_step() {
        let reg = BrokerRegistry::with_defaults();
        let engine = SchedulerEngine::new(reg, CommissionEngine::default_iranian_market());
        let accounts = vec![
            Account::new(
                "حساب ۱".into(),
                "عادی".into(),
                BrokerKind::MofidEasyTrader,
                "u1".into(),
                "p1".into(),
            ),
            Account::new(
                "حساب ۲".into(),
                "عادی".into(),
                BrokerKind::AgahWeb,
                "u2".into(),
                "p2".into(),
            ),
        ];
        let order = OrderRequest {
            symbol_isin: "IRO1FOLD0001".into(),
            symbol_name: "فولاد".into(),
            side: OrderSide::Buy,
            price: 4410,
            quantity: 1000,
            validity: OrderValidity::Day,
            use_buying_power: false,
        };
        let mut cfg = ScheduleConfig::default();
        cfg.start_time = "00:00:00.000".into();
        cfg.interval_ms = 5;
        cfg.stagger_between_accounts_ms = 2;
        cfg.burst_enabled = true;
        cfg.stop_after_count = 4;
        cfg.stop_after_unit = StopAfterUnit::Orders;
        cfg.volume_step_mode = VolumeStepMode::Increment;
        cfg.volume_reset_after = 10;
        cfg.dry_run = true;

        let (_tx_cancel, rx_cancel) = watch::channel(false);
        let (tx_ev, mut rx_ev) = mpsc::unbounded_channel();

        engine
            .run_schedule(
                accounts.clone(),
                HashMap::new(),
                order.clone(),
                HashMap::new(),
                cfg,
                0,
                rx_cancel,
                tx_ev,
            )
            .await;

        let mut quantities = Vec::new();
        let mut finished = false;
        while let Some(ev) = rx_ev.recv().await {
            match ev {
                ScheduleEvent::OrderCompleted { result } => {
                    assert!(result.success);
                    quantities.push(result.quantity);
                }
                ScheduleEvent::Finished {
                    total_sent,
                    cancelled,
                } => {
                    assert_eq!(total_sent, 4);
                    assert!(!cancelled);
                    finished = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(finished);
        assert!(quantities.contains(&1000));
        assert!(quantities.contains(&1001));

        // Also test one-shot fire_once
        let once = engine
            .fire_once(
                accounts,
                HashMap::new(),
                order,
                HashMap::new(),
                true,
                StaggerScope::Accounts,
                0,
            )
            .await;
        assert_eq!(once.len(), 2);
    }

    #[tokio::test]
    async fn test_watch_drop_during_pre_start_wait_cancels_cleanly() {
        let reg = BrokerRegistry::with_defaults();
        let engine = SchedulerEngine::new(reg, CommissionEngine::default_iranian_market());
        let accounts = vec![Account::new(
            "حساب".into(),
            "عادی".into(),
            BrokerKind::MofidEasyTrader,
            "u1".into(),
            "p1".into(),
        )];
        let order = OrderRequest {
            symbol_isin: "IRO1FOLD0001".into(),
            symbol_name: "فولاد".into(),
            side: OrderSide::Buy,
            price: 4410,
            quantity: 1000,
            validity: OrderValidity::Day,
            use_buying_power: false,
        };
        let target = (Local::now() + chrono::Duration::seconds(60))
            .format("%H:%M:%S%.3f")
            .to_string();
        let cfg = ScheduleConfig {
            start_time: target,
            interval_ms: 5000,
            stop_after_count: 5,
            stop_after_unit: StopAfterUnit::Orders,
            dry_run: true,
            ..Default::default()
        };

        let (tx_cancel, rx_cancel) = watch::channel(false);
        let (tx_ev, mut rx_ev) = mpsc::unbounded_channel();

        let started = Instant::now();
        let handle = tokio::spawn(async move {
            engine
                .run_schedule(
                    accounts,
                    HashMap::new(),
                    order,
                    HashMap::new(),
                    cfg,
                    0,
                    rx_cancel,
                    tx_ev,
                )
                .await;
        });

        tokio::time::sleep(Duration::from_millis(25)).await;
        drop(tx_cancel);
        handle.await.unwrap();
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "watch-drop cancellation took too long: {:?}",
            started.elapsed()
        );

        let mut got_finished = false;
        while let Some(ev) = rx_ev.recv().await {
            match ev {
                ScheduleEvent::OrderCompleted { .. } => {
                    panic!("no orders should fire after watch drop during pre-start wait");
                }
                ScheduleEvent::Finished {
                    total_sent,
                    cancelled,
                } => {
                    assert_eq!(total_sent, 0);
                    assert!(cancelled);
                    got_finished = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(got_finished);
    }

    #[tokio::test]
    async fn test_stop_after_seconds_burst_fires_multiple_waves_with_default_burst_count() {
        let reg = BrokerRegistry::with_defaults();
        let engine = SchedulerEngine::new(reg, CommissionEngine::default_iranian_market());
        let accounts = vec![Account::new(
            "حساب".into(),
            "عادی".into(),
            BrokerKind::MofidEasyTrader,
            "u1".into(),
            "p1".into(),
        )];
        let order = OrderRequest {
            symbol_isin: "IRO1FOLD0001".into(),
            symbol_name: "فولاد".into(),
            side: OrderSide::Buy,
            price: 4410,
            quantity: 1000,
            validity: OrderValidity::Day,
            use_buying_power: false,
        };
        let mut cfg = ScheduleConfig::default();
        assert_eq!(cfg.burst_count, 1);
        cfg.start_time = "00:00:00.000".into();
        cfg.burst_enabled = true;
        cfg.interval_ms = 20;
        cfg.stop_after_unit = StopAfterUnit::Seconds;
        cfg.stop_after_count = 1;
        cfg.dry_run = true;

        let (_tx_cancel, rx_cancel) = watch::channel(false);
        let (tx_ev, mut rx_ev) = mpsc::unbounded_channel();

        engine
            .run_schedule(
                accounts,
                HashMap::new(),
                order,
                HashMap::new(),
                cfg,
                0,
                rx_cancel,
                tx_ev,
            )
            .await;

        let mut total_orders = 0usize;
        let mut finished_total = None;
        let mut finished_cancelled = None;
        while let Some(ev) = rx_ev.recv().await {
            match ev {
                ScheduleEvent::OrderCompleted { .. } => total_orders += 1,
                ScheduleEvent::Finished {
                    total_sent,
                    cancelled,
                } => {
                    finished_total = Some(total_sent);
                    finished_cancelled = Some(cancelled);
                    break;
                }
                _ => {}
            }
        }
        assert!(
            total_orders >= 5,
            "expected multiple waves within 1s burst, got {total_orders}"
        );
        assert_eq!(finished_total, Some(total_orders));
        assert_eq!(finished_cancelled, Some(false));
    }

    #[tokio::test]
    async fn test_live_mode_missing_session_fails_fast_without_calling_login() {
        use cheetah_core::BrokerEndpointConfig;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_c = Arc::clone(&hits);
        let server_task = tokio::spawn(async move {
            loop {
                if let Ok((_sock, _)) = listener.accept().await {
                    hits_c.fetch_add(1, Ordering::SeqCst);
                }
            }
        });

        let mut cfg = BrokerEndpointConfig::default_for(BrokerKind::DanayanTrader);
        cfg.dry_run = false;
        cfg.base_url = format!("http://{addr}");
        cfg.web_login_url = Some(format!("http://{addr}"));
        cfg.api_base_url = Some(format!("http://{addr}"));

        let reg = BrokerRegistry::new(vec![cfg]);
        let engine = SchedulerEngine::new(reg, CommissionEngine::default_iranian_market());
        let accounts = vec![Account::new(
            "حساب لایو".into(),
            "سهام".into(),
            BrokerKind::DanayanTrader,
            "u1".into(),
            "p1".into(),
        )];
        let order = OrderRequest {
            symbol_isin: "IRO1FOLD0001".into(),
            symbol_name: "فولاد".into(),
            side: OrderSide::Buy,
            price: 4410,
            quantity: 1000,
            validity: OrderValidity::Day,
            use_buying_power: false,
        };

        let results = engine
            .fire_once(
                accounts,
                HashMap::new(),
                order,
                HashMap::new(),
                false,
                StaggerScope::Accounts,
                0,
            )
            .await;

        assert_eq!(results.len(), 1);
        assert!(!results[0].success);
        assert!(!results[0].dry_run);
        assert_eq!(
            results[0].message,
            "حساب وارد نشده است؛ ابتدا دکمه ورود را بزنید"
        );
        assert_eq!(hits.load(Ordering::SeqCst), 0);

        server_task.abort();
    }
}
