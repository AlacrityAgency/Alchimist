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
        let side_code = match side {
            OrderSide::Buy => 65u8,
            OrderSide::Sell => 66u8,
        };
        let gross = price.saturating_mul(quantity).max(0);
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
        let effective_rate = if gross > 0 {
            (comm_i + tax_i) as f64 / gross_f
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
        let sample = self.calculate(isin, OrderSide::Buy, price, 1000);
        let unit_cost_with_fee = (price as f64) * (1.0 + sample.effective_rate);
        let mut qty = ((buying_power as f64) / unit_cost_with_fee).floor() as i64;
        while qty > 0 && self.calculate(isin, OrderSide::Buy, price, qty).net_value > buying_power {
            qty -= 1;
        }
        qty.max(0)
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
}
