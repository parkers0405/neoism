//! Per-WebSocket agent replies. Overflow invalidates the entire stream so the
//! client reconnects and reconciles from a baseline instead of missing deltas.
use neoism_protocol::agent::AgentServerMessage;
use parking_lot::Mutex;
use std::{io, sync::Arc};
use tokio::sync::{mpsc, Notify};

const MAX_MESSAGES: usize = 256;
const MAX_BYTES: usize = 32 * 1024 * 1024;

#[derive(Default)]
struct State {
    messages: usize,
    bytes: usize,
    closed: bool,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    closed: Notify,
    drained: Notify,
}

struct Envelope {
    message: Option<AgentServerMessage>,
    bytes: usize,
    shared: Arc<Shared>,
}

impl Drop for Envelope {
    fn drop(&mut self) {
        let mut state = self.shared.state.lock();
        state.messages -= 1;
        state.bytes -= self.bytes;
        drop(state);
        self.shared.drained.notify_waiters();
    }
}

#[derive(Clone)]
pub struct AgentReplySender {
    tx: mpsc::UnboundedSender<Envelope>,
    shared: Arc<Shared>,
}

pub struct AgentReplyReceiver {
    rx: mpsc::UnboundedReceiver<Envelope>,
    shared: Arc<Shared>,
}

pub fn channel() -> (AgentReplySender, AgentReplyReceiver) {
    let (tx, rx) = mpsc::unbounded_channel();
    let shared = Arc::new(Shared::default());
    (
        AgentReplySender {
            tx,
            shared: shared.clone(),
        },
        AgentReplyReceiver { rx, shared },
    )
}

struct CountBytes(usize);
impl io::Write for CountBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_add(bytes.len())
            .ok_or_else(|| io::Error::other("agent reply size overflow"))?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl AgentReplySender {
    // Catalog attach replays two records per root, independent of page size.
    // Pace that producer before taking the activity lock. Leave room for live
    // events and concurrent history replies; send still enforces the hard caps.
    pub(super) async fn catalog_ready(&self) -> bool {
        loop {
            let drained = self.shared.drained.notified();
            {
                let state = self.shared.state.lock();
                if state.closed {
                    return false;
                }
                if state.messages < MAX_MESSAGES / 2 && state.bytes < MAX_BYTES / 2 {
                    return true;
                }
            }
            drained.await;
        }
    }

    pub fn is_closed(&self) -> bool {
        self.shared.state.lock().closed || self.tx.is_closed()
    }

    pub(super) async fn closed(&self) {
        let notified = self.shared.closed.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if !self.is_closed() { notified.await; }
    }

    pub fn send(
        &self,
        message: AgentServerMessage,
    ) -> Result<(), mpsc::error::SendError<AgentServerMessage>> {
        if self.is_closed() {
            return Err(mpsc::error::SendError(message));
        }
        // Count JSON without allocating a serialized copy of large histories.
        let mut count = CountBytes(0);
        let counted = serde_json::to_writer(&mut count, &message).is_ok();
        let mut state = self.shared.state.lock();
        let bytes = state.bytes.checked_add(count.0);
        // One oversized response can make progress, but only in an empty queue.
        if state.closed
            || !counted
            || state.messages >= MAX_MESSAGES
            || bytes.is_none()
            || (state.messages != 0 && bytes.unwrap() > MAX_BYTES)
        {
            if !state.closed {
                tracing::warn!(pending = state.messages, bytes = state.bytes, incoming = count.0, counted, "agent reply queue invalidated");
            }
            state.closed = true;
            drop(state);
            self.shared.drained.notify_waiters();
            self.shared.closed.notify_waiters();
            return Err(mpsc::error::SendError(message));
        }
        state.messages += 1;
        state.bytes = bytes.unwrap();
        let result = self.tx.send(Envelope {
            message: Some(message),
            bytes: count.0,
            shared: self.shared.clone(),
        });
        // Never drop an envelope while holding its accounting mutex.
        drop(state);
        result
            .map_err(|mut error| mpsc::error::SendError(error.0.message.take().unwrap()))
    }
}

impl AgentReplyReceiver {
    /// Also usable while the socket is awaiting a stalled outbound write.
    pub async fn closed(&self) {
        loop {
            let notified = self.shared.closed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.shared.state.lock().closed {
                return;
            }
            notified.await;
        }
    }

    pub async fn recv(&mut self) -> Option<AgentServerMessage> {
        let shared = self.shared.clone();
        let notified = shared.closed.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if shared.state.lock().closed {
            return None;
        }
        let mut envelope = tokio::select! {
            biased;
            _ = &mut notified => return None,
            envelope = self.rx.recv() => envelope?,
        };
        if shared.state.lock().closed {
            return None;
        }
        envelope.message.take()
    }

    #[cfg(test)]
    pub fn try_recv(&mut self) -> Result<AgentServerMessage, mpsc::error::TryRecvError> {
        if self.shared.state.lock().closed {
            return Err(mpsc::error::TryRecvError::Disconnected);
        }
        let mut envelope = self.rx.try_recv()?;
        Ok(envelope.message.take().unwrap())
    }
}

impl Drop for AgentReplyReceiver {
    fn drop(&mut self) {
        self.shared.state.lock().closed = true;
        self.shared.drained.notify_waiters();
        self.shared.closed.notify_waiters();
        // rx's subsequent drop releases all queued envelopes and their budgets.
    }
}
