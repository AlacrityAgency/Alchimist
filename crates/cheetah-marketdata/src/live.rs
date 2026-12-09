use cheetah_core::SymbolState;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SymbolStateEvent {
    pub isin: String,
    pub state: SymbolState,
}

#[derive(Clone)]
pub struct SymbolStateMonitor {
    tx: broadcast::Sender<SymbolStateEvent>,
}

impl Default for SymbolStateMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl SymbolStateMonitor {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(64);
        Self { tx }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<SymbolStateEvent> {
        self.tx.subscribe()
    }

    pub fn publish(&self, isin: String, state: SymbolState) {
        let _ = self.tx.send(SymbolStateEvent { isin, state });
    }
}
