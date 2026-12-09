use crate::models::OrderSide;
use regex::Regex;
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CommissionError {
    #[error("Invalid commission regex: {0}")]
    InvalidRegex(#[from] regex::Error),
    #[error("Failed to parse commission JSON: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct CommissionRule {
    pub market_unit_section: String,
    pub market_unit_expression: String,
    /// 65 = Buy ('A'), 66 = Sell ('B')
    pub order_side: u8,
    pub commission_value: f64,
    pub commission_max_value: f64,
    pub commission_min_value: f64,
    pub minimum_order_value_for_min_commission: f64,
    pub commission_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommissionBreakdown {
    pub gross_value: i64,
    pub total_commission: i64,
    pub total_tax: i64,
    pub net_value: i64,
    pub effective_rate: f64,
}

#[derive(Debug, Clone)]
struct CompiledRule {
    regex: Regex,
    rule: CommissionRule,
}

#[derive(Debug, Clone)]
pub struct CommissionEngine {
    rules: Vec<CompiledRule>,
}

impl CommissionEngine {
    pub fn from_json_str(json: &str) -> Result<Self, CommissionError> {
        let raw: Vec<CommissionRule> = serde_json::from_str(json)?;
        Self::from_rules(raw)
    }

    pub fn from_rules(raw: Vec<CommissionRule>) -> Result<Self, CommissionError> {
        let mut rules = Vec::with_capacity(raw.len());
        for rule in raw {
            let regex = Regex::new(&rule.market_unit_expression)?;
            rules.push(CompiledRule { regex, rule });
        }
        Ok(Self { rules })
    }

    /// Standard Iranian equity + ETF commission rates.
    pub fn default_iranian_market() -> Self {
        let defaults = vec![
            // Equity Buy (0.3712% total: 0.295% broker + fees, 0% tax)
            CommissionRule {
                market_unit_section: "Equity".into(),
                market_unit_expression: r"^IRO\w+".into(),
                order_side: 65,
                commission_value: 0.003712,
                commission_max_value: 99_999_999_999.0,
                commission_min_value: 0.0,
                minimum_order_value_for_min_commission: 0.0,
                commission_name: "BrokerAndMarketFee".into(),
            },
            // Equity Sell (0.38% fees + 0.5% tax = 0.88% total)
            CommissionRule {
                market_unit_section: "Equity".into(),
                market_unit_expression: r"^IRO\w+".into(),
                order_side: 66,
                commission_value: 0.0038,
                commission_max_value: 99_999_999_999.0,
                commission_min_value: 0.0,
                minimum_order_value_for_min_commission: 0.0,
                commission_name: "BrokerAndMarketFee".into(),
            },
            CommissionRule {
                market_unit_section: "Equity".into(),
                market_unit_expression: r"^IRO\w+".into(),
                order_side: 66,
                commission_value: 0.005,
                commission_max_value: 99_999_999_999.0,
                commission_min_value: 0.0,
                minimum_order_value_for_min_commission: 0.0,
                commission_name: "TAXPercent".into(),
            },
            // ETF Equity Buy (0.116% total)
            CommissionRule {
                market_unit_section: "ETF".into(),
                market_unit_expression: r"^IRT\w+".into(),
                order_side: 65,
                commission_value: 0.00116,
                commission_max_value: 99_999_999_999.0,
                commission_min_value: 0.0,
                minimum_order_value_for_min_commission: 0.0,
                commission_name: "ETFCommission".into(),
            },
            // ETF Equity Sell (0.11875% total)
            CommissionRule {
                market_unit_section: "ETF".into(),
                market_unit_expression: r"^IRT\w+".into(),
                order_side: 66,
                commission_value: 0.0011875,
                commission_max_value: 99_999_999_999.0,
                commission_min_value: 0.0,
                minimum_order_value_for_min_commission: 0.0,
                commission_name: "ETFCommission".into(),
            },
        ];
        Self::from_rules(defaults).expect("default commission regexes are valid")
    }

    pub fn calculate(&self, isin: &str, side: OrderSide, price: i64, quantity: i64) -> CommissionBreakdown {
        if price <= 0 || quantity <= 0 {
            return CommissionBreakdown {
                gross_value: 0,
                total_commission: 0,
                total_tax: 0,
                net_value: 0,
                effective_rate: 0.0,
            };
        }
        let side_code = match side {
            OrderSide::Buy => 65u8,
            OrderSide::Sell => 66u8,
        };
        let gross = price.saturating_mul(quantity);
        let gross_f = gross as f64;

        let mut total_comm = 0.0f64;
        let mut total_tax = 0.0f64;
        let mut matched_any = false;

        for item in &self.rules {
            if item.rule.order_side != side_code || !item.regex.is_match(isin) {
                continue;
            }
            matched_any = true;
            let mut fee = gross_f * item.rule.commission_value;
            if gross_f >= item.rule.minimum_order_value_for_min_commission
                && fee < item.rule.commission_min_value
            {
                fee = item.rule.commission_min_value;
            }
            if fee > item.rule.commission_max_value {
                fee = item.rule.commission_max_value;
            }
            if item.rule.commission_name.to_uppercase().contains("TAX") {
                total_tax += fee;
            } else {
                total_comm += fee;
            }
        }

        // Fallback if ISIN didn't match any pattern
        if !matched_any {
            match side {
                OrderSide::Buy => total_comm = gross_f * 0.003712,
                OrderSide::Sell => {
                    total_comm = gross_f * 0.0038;
                    total_tax = gross_f * 0.005;
                }
            }
        }

        let comm_i = total_comm.round() as i64;
        let tax_i = total_tax.round() as i64;
        let net = match side {
            OrderSide::Buy => gross.saturating_add(comm_i).saturating_add(tax_i),
            OrderSide::Sell => gross.saturating_sub(comm_i).saturating_sub(tax_i).max(0),
        };
        let total_comm_and_tax = (comm_i as i128).saturating_add(tax_i as i128);
        let effective_rate = if gross > 0 {
            total_comm_and_tax as f64 / gross_f
        } else {
            0.0
        };

        CommissionBreakdown {
            gross_value: gross,
            total_commission: comm_i,
            total_tax: tax_i,
            net_value: net,
            effective_rate,
        }
    }

    /// Computes maximum shares affordable given buying power, accounting for buy commissions.
    pub fn max_affordable_quantity(&self, isin: &str, buying_power: i64, price: i64) -> i64 {
        if buying_power <= 0 || price <= 0 {
            return 0;
        }
        let mut low: i64 = 1;
        let mut high: i64 = buying_power / price;
        let mut best: i64 = 0;
        while low <= high {
            let mid = low + (high - low) / 2;
            let bd = self.calculate(isin, OrderSide::Buy, price, mid);
            let net_i128 = (bd.gross_value as i128) + (bd.total_commission as i128) + (bd.total_tax as i128);
            if net_i128 <= buying_power as i128 {
                best = mid;
                low = match mid.checked_add(1) {
                    Some(n) => n,
                    None => break,
                };
            } else {
                high = mid - 1;
            }
        }
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_equity_buy_sell_commission() {
        let engine = CommissionEngine::default_iranian_market();
        let buy = engine.calculate("IRO1FOLD0001", OrderSide::Buy, 10_000, 1_000);
        assert_eq!(buy.gross_value, 10_000_000);
        assert_eq!(buy.total_commission, 37_120);
        assert_eq!(buy.total_tax, 0);
        assert_eq!(buy.net_value, 10_037_120);

        let sell = engine.calculate("IRO1FOLD0001", OrderSide::Sell, 10_000, 1_000);
        assert_eq!(sell.total_commission, 38_000);
        assert_eq!(sell.total_tax, 50_000);
        assert_eq!(sell.net_value, 9_912_000);
    }

    #[test]
    fn test_max_affordable_quantity() {
        let engine = CommissionEngine::default_iranian_market();
        let bp = 10_037_120;
        let qty = engine.max_affordable_quantity("IRO1FOLD0001", bp, 10_000);
        assert_eq!(qty, 1_000);
    }

    #[test]
    fn test_negative_inputs_zeroed_and_binary_search_performance() {
        let engine = CommissionEngine::default_iranian_market();
        for (p, q) in [(-100, -10), (-100, 10), (100, -10), (0, 10), (100, 0)] {
            let res = engine.calculate("IRO1FOLD0001", OrderSide::Buy, p, q);
            assert_eq!(res.gross_value, 0, "expected 0 gross for ({p}, {q})");
            assert_eq!(res.net_value, 0, "expected 0 net for ({p}, {q})");
            assert_eq!(res.total_commission, 0);
            assert_eq!(res.total_tax, 0);
        }
        assert_eq!(engine.max_affordable_quantity("IRO1FOLD0001", 1_000_000, 0), 0);
        assert_eq!(engine.max_affordable_quantity("IRO1FOLD0001", 1_000_000, -5), 0);
        assert_eq!(engine.max_affordable_quantity("IRO1FOLD0001", -100, 1000), 0);

        // Adversarial minimum_order_value_for_min_commission rule that used to trigger O(qty) scan
        let custom = CommissionEngine::from_rules(vec![CommissionRule {
            market_unit_section: "Equity".into(),
            market_unit_expression: r"^IRO\w+".into(),
            order_side: 65,
            commission_value: 0.003712,
            commission_max_value: 99_999_999_999.0,
            commission_min_value: 5_000_000.0,
            minimum_order_value_for_min_commission: 2_000.0,
            commission_name: "MinFee".into(),
        }])
        .unwrap();

        let started = std::time::Instant::now();
        let bp = 10_000_000;
        let qty = custom.max_affordable_quantity("IRO1FOLD0001", bp, 1);
        assert!(
            started.elapsed() < std::time::Duration::from_millis(20),
            "binary search took too long: {:?}",
            started.elapsed()
        );
        assert_eq!(qty, 5_000_000);
        assert!(custom.calculate("IRO1FOLD0001", OrderSide::Buy, 1, qty).net_value <= bp);
        assert!(custom.calculate("IRO1FOLD0001", OrderSide::Buy, 1, qty + 1).net_value > bp);
    }

    #[test]
    fn test_max_affordable_quantity_at_i64_max_does_not_panic_or_overflow() {
        let engine = CommissionEngine::default_iranian_market();
        let qty = engine.max_affordable_quantity("IRO1FOLD0001", i64::MAX, 1);
        assert!(qty > 0);
        let bd = engine.calculate("IRO1FOLD0001", OrderSide::Buy, 1, qty);
        let net_i128 =
            (bd.gross_value as i128) + (bd.total_commission as i128) + (bd.total_tax as i128);
        assert!(
            net_i128 <= i64::MAX as i128,
            "exact net {net_i128} exceeded i64::MAX"
        );
        if let Some(next_qty) = qty.checked_add(1) {
            let bd_next = engine.calculate("IRO1FOLD0001", OrderSide::Buy, 1, next_qty);
            let next_net_i128 = (bd_next.gross_value as i128)
                + (bd_next.total_commission as i128)
                + (bd_next.total_tax as i128);
            assert!(
                next_net_i128 > i64::MAX as i128,
                "qty + 1 should exceed i64::MAX, got {next_net_i128}"
            );
        }

        // Zero-commission engine at i64::MAX hits mid == i64::MAX and must break via checked_add(1)
        let zero_comm = CommissionEngine::from_rules(vec![CommissionRule {
            market_unit_section: "Equity".into(),
            market_unit_expression: r"^IRO\w+".into(),
            order_side: 65,
            commission_value: 0.0,
            commission_max_value: 0.0,
            commission_min_value: 0.0,
            minimum_order_value_for_min_commission: 0.0,
            commission_name: "ZeroFee".into(),
        }])
        .unwrap();
        assert_eq!(zero_comm.max_affordable_quantity("IRO1FOLD0001", i64::MAX, 1), i64::MAX);

        // Extreme rules where comm_i + tax_i would overflow i64 in effective_rate
        let extreme = CommissionEngine::from_rules(vec![
            CommissionRule {
                market_unit_section: "Equity".into(),
                market_unit_expression: r"^IRO\w+".into(),
                order_side: 65,
                commission_value: 1.0,
                commission_max_value: i64::MAX as f64,
                commission_min_value: i64::MAX as f64,
                minimum_order_value_for_min_commission: 0.0,
                commission_name: "ExtremeFee".into(),
            },
            CommissionRule {
                market_unit_section: "Equity".into(),
                market_unit_expression: r"^IRO\w+".into(),
                order_side: 65,
                commission_value: 1.0,
                commission_max_value: i64::MAX as f64,
                commission_min_value: i64::MAX as f64,
                minimum_order_value_for_min_commission: 0.0,
                commission_name: "ExtremeTAX".into(),
            },
        ])
        .unwrap();
        let extreme_bd = extreme.calculate("IRO1FOLD0001", OrderSide::Buy, 1_000_000, 1);
        assert!(extreme_bd.effective_rate.is_finite());
        assert_eq!(extreme.max_affordable_quantity("IRO1FOLD0001", i64::MAX, 1), 0);
    }
}
