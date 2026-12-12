use crate::http_base::HttpBrokerAdapter;
use crate::traits::BrokerAdapter;
use cheetah_core::{BrokerEndpointConfig, BrokerKind};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone)]
pub struct BrokerRegistry {
    adapters: Arc<HashMap<BrokerKind, Arc<HttpBrokerAdapter>>>,
}

impl BrokerRegistry {
    pub fn new(configs: Vec<BrokerEndpointConfig>) -> Self {
        let mut by_kind: HashMap<BrokerKind, BrokerEndpointConfig> =
            configs.into_iter().map(|c| (c.broker, c)).collect();
        let mut adapters = HashMap::with_capacity(BrokerKind::ALL.len());
        for kind in BrokerKind::ALL {
            let cfg = by_kind
                .remove(&kind)
                .unwrap_or_else(|| BrokerEndpointConfig::default_for(kind));
            adapters.insert(kind, Arc::new(HttpBrokerAdapter::new(cfg)));
        }
        Self {
            adapters: Arc::new(adapters),
        }
    }

    pub fn with_defaults() -> Self {
        Self::new(Vec::new())
    }

    pub fn get(&self, kind: BrokerKind) -> Option<Arc<HttpBrokerAdapter>> {
        self.adapters.get(&kind).cloned()
    }

    pub fn update_config(&self, cfg: BrokerEndpointConfig) {
        if let Some(adapter) = self.adapters.get(&cfg.broker) {
            adapter.update_config(cfg);
        }
    }

    pub fn len(&self) -> usize {
        self.adapters.len()
    }

    pub fn is_empty(&self) -> bool {
        self.adapters.is_empty()
    }

    pub fn as_trait(&self, kind: BrokerKind) -> Option<Arc<dyn BrokerAdapter>> {
        self.adapters
            .get(&kind)
            .map(|a| Arc::clone(a) as Arc<dyn BrokerAdapter>)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cheetah_core::{Account, OrderRequest, OrderSide, OrderValidity};

    #[tokio::test]
    async fn test_all_22_brokers_registered_and_dry_run_order_works() {
        let mut dry_configs = Vec::with_capacity(BrokerKind::ALL.len());
        for kind in BrokerKind::ALL {
            let mut cfg = BrokerEndpointConfig::default_for(kind);
            cfg.dry_run = true;
            dry_configs.push(cfg);
        }
        let reg = BrokerRegistry::new(dry_configs);
        assert_eq!(reg.len(), 22);

        for kind in BrokerKind::ALL {
            let adapter = reg.as_trait(kind).expect("adapter must exist");
            let acc = Account::new(
                "تست".into(),
                "پیش‌فرض".into(),
                kind,
                "user1".into(),
                "pass1".into(),
            );
            let session = adapter.login(&acc, None).await.unwrap();
            assert!(session.dry_run);
            let res = adapter
                .place_order(
                    &session,
                    &acc,
                    &OrderRequest {
                        symbol_isin: "IRO1FOLD0001".into(),
                        symbol_name: "فولاد".into(),
                        side: OrderSide::Buy,
                        price: 5000,
                        quantity: 100,
                        validity: OrderValidity::Day,
                        use_buying_power: false,
                    },
                )
                .await
                .unwrap();
            assert!(res.success);
            assert!(res.dry_run);
            adapter.cancel_order(&session, res.broker_order_id.as_deref().unwrap()).await.unwrap();
        }
    }
}
