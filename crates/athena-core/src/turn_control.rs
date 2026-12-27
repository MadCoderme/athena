use std::sync::Arc;

use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;

/// Mid-turn steering command submitted while an agent turn is executing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SteerKind {
    /// Queued guidance drained before the next LLM step and after each tool batch.
    Soft(String),
    /// Hard interrupt cancelling the current streaming step or tool immediately to redirect.
    Hard(String),
}

/// Controller held by the CLI / GUI / test harness to steer or cancel an active turn.
#[derive(Clone)]
pub struct TurnHandle {
    steer_tx: mpsc::UnboundedSender<SteerKind>,
    hard_interrupt: Arc<Notify>,
    cancel: CancellationToken,
}

impl TurnHandle {
    pub fn steer_soft(&self, message: impl Into<String>) -> bool {
        let msg = message.into().trim().to_string();
        if msg.is_empty() {
            return false;
        }
        self.steer_tx.send(SteerKind::Soft(msg)).is_ok()
    }

    pub fn steer_hard(&self, message: impl Into<String>) -> bool {
        let msg = message.into().trim().to_string();
        if msg.is_empty() {
            return false;
        }
        let ok = self.steer_tx.send(SteerKind::Hard(msg)).is_ok();
        if ok {
            self.hard_interrupt.notify_waiters();
        }
        ok
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }
}

/// Receiver side consumed inside `athena-core`'s bounded node loop.
pub struct TurnControl {
    pub steer_rx: mpsc::UnboundedReceiver<SteerKind>,
    pub hard_interrupt: Arc<Notify>,
    pub cancel: CancellationToken,
}

impl TurnControl {
    /// Creates a paired `(TurnHandle, TurnControl)`.
    pub fn pair(cancel: CancellationToken) -> (TurnHandle, Self) {
        let (steer_tx, steer_rx) = mpsc::unbounded_channel();
        let hard_interrupt = Arc::new(Notify::new());
        let handle = TurnHandle {
            steer_tx,
            hard_interrupt: Arc::clone(&hard_interrupt),
            cancel: cancel.clone(),
        };
        let control = Self {
            steer_rx,
            hard_interrupt,
            cancel,
        };
        (handle, control)
    }

    /// Creates a `TurnControl` with no external steer sender (used by non-steered callers).
    pub fn cancel_only(cancel: CancellationToken) -> Self {
        let (_tx, steer_rx) = mpsc::unbounded_channel();
        Self {
            steer_rx,
            hard_interrupt: Arc::new(Notify::new()),
            cancel,
        }
    }

    /// Drains all currently queued steering messages non-blockingly.
    pub fn drain_steers(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        while let Ok(item) = self.steer_rx.try_recv() {
            match item {
                SteerKind::Soft(m) | SteerKind::Hard(m) => {
                    if !m.trim().is_empty() {
                        out.push(m);
                    }
                }
            }
        }
        out
    }
}
