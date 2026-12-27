use async_trait::async_trait;
use athena_types::AgentEvent;
use tokio::sync::{Mutex, mpsc, oneshot};

/// Typed event sink consumed by CLI renderer, tests, and future Tauri desktop window.
#[async_trait]
pub trait EventSink: Send + Sync {
    async fn emit(&self, event: AgentEvent);
    /// Blocks until previously emitted events have been rendered/flushed (when supported).
    async fn flush(&self) {}
}

/// Forwards events over a bounded Tokio channel with an optional flush barrier.
pub struct ChannelEventSink {
    tx: mpsc::Sender<AgentEvent>,
    flush_tx: Option<mpsc::Sender<oneshot::Sender<()>>>,
}

impl ChannelEventSink {
    pub fn new(tx: mpsc::Sender<AgentEvent>) -> Self {
        Self { tx, flush_tx: None }
    }

    pub fn new_with_flush(
        tx: mpsc::Sender<AgentEvent>,
        flush_tx: mpsc::Sender<oneshot::Sender<()>>,
    ) -> Self {
        Self {
            tx,
            flush_tx: Some(flush_tx),
        }
    }
}

#[async_trait]
impl EventSink for ChannelEventSink {
    async fn emit(&self, event: AgentEvent) {
        let _ = self.tx.send(event).await;
    }

    async fn flush(&self) {
        if let Some(flush_tx) = &self.flush_tx {
            let (ack_tx, ack_rx) = oneshot::channel();
            if flush_tx.send(ack_tx).await.is_ok() {
                let _ = ack_rx.await;
            }
        }
    }
}

/// Drops all events silently.
#[derive(Debug, Default)]
pub struct NullEventSink;

#[async_trait]
impl EventSink for NullEventSink {
    async fn emit(&self, _event: AgentEvent) {}
}

/// Records all emitted events in memory (useful for tests and benchmark reports).
#[derive(Debug, Default)]
pub struct CollectingEventSink {
    events: Mutex<Vec<AgentEvent>>,
}

impl CollectingEventSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn events(&self) -> Vec<AgentEvent> {
        self.events.lock().await.clone()
    }
}

#[async_trait]
impl EventSink for CollectingEventSink {
    async fn emit(&self, event: AgentEvent) {
        self.events.lock().await.push(event);
    }
}
