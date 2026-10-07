//! Wake the egui loop whenever background state or queued UI work changes.
use crate::domain::{AppState, UiEvent};
use tokio::sync::{broadcast, mpsc, watch};

pub struct WakeSender<T> {
    sender: mpsc::UnboundedSender<T>,
    context: egui::Context,
}
impl<T> Clone for WakeSender<T> {
    fn clone(&self) -> Self {
        Self {
            sender: self.sender.clone(),
            context: self.context.clone(),
        }
    }
}
impl<T> WakeSender<T> {
    pub fn channel(context: egui::Context) -> (Self, mpsc::UnboundedReceiver<T>) {
        let (sender, receiver) = mpsc::unbounded_channel();
        (Self { sender, context }, receiver)
    }
    pub fn send(&self, value: T) -> Result<(), mpsc::error::SendError<T>> {
        self.sender.send(value)?;
        self.context.request_repaint();
        Ok(())
    }
}

pub async fn run_pump(
    mut state: watch::Receiver<AppState>,
    mut events: broadcast::Receiver<UiEvent>,
    context: egui::Context,
) {
    loop {
        tokio::select! {
            result = state.changed() => if result.is_err() { break; },
            result = events.recv() => if matches!(result, Err(broadcast::error::RecvError::Closed)) { break; },
        }
        context.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn background_intent_is_delivered_and_wakes_the_ui() {
        let context = egui::Context::default();
        let requests = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = requests.clone();
        context.set_request_repaint_callback(move |_| {
            seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        let (sender, mut receiver) = WakeSender::channel(context);
        tokio::spawn(async move {
            sender.send("loaded").unwrap();
        })
        .await
        .unwrap();
        assert_eq!(receiver.recv().await, Some("loaded"));
        assert!(requests.load(std::sync::atomic::Ordering::SeqCst) > 0);
    }
    #[tokio::test]
    async fn pump_stops_when_actor_channels_close() {
        let (state_tx, state) = watch::channel(AppState::default());
        let (events_tx, events) = broadcast::channel(8);
        let pump = tokio::spawn(run_pump(state, events, egui::Context::default()));
        drop(state_tx);
        drop(events_tx);
        tokio::time::timeout(std::time::Duration::from_secs(1), pump)
            .await
            .unwrap()
            .unwrap();
    }
}
