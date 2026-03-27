use std::{
    future::Future,
    sync::{atomic::AtomicBool, Arc},
};

use tokio::{sync::Mutex, task::JoinSet};

#[derive(Clone, Default)]
pub struct BackgroundHandler {
    set: Arc<Mutex<JoinSet<()>>>,
    cancel: Arc<AtomicBool>,
}

impl BackgroundHandler {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn try_start_task<F>(&self, fut: F) -> Result<(), String>
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let mut handlers = self.set.lock().await;
        if self.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("system is shutting down, can't enqueue more task".to_string());
        }

        // Clean-up the existing join task when adding one
        while let Some(res) = handlers.try_join_next() {
            if let Err(err) = res {
                tracing::error!(
                    error = &err as &dyn std::error::Error,
                    "error while joining task"
                )
            }
        }
        handlers.spawn(fut);
        Ok(())
    }

    /// Shutdown and await completion of all tasks before exiting. Any additional call to
    /// `try_start_task` will fail once this is called. Used during gracefull shutdown.
    pub async fn shutdown(self) {
        self.cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
        // From this point onwards, we know that either:
        // - They already got the lock, in which case this is safe because we will wait for the
        // lock to be drop before continuing, preventing any kind of after-the-fact mutation of the
        // handlers vec.
        // - They don't have the lock, in which case the next time they get it, `self.cancel` will
        // be true, preventing them for spawning additional tasks.
        let mut set = std::mem::take(&mut *self.set.lock().await);

        while let Some(res) = set.join_next().await {
            if let Err(err) = res {
                tracing::error!(
                    error = &err as &dyn std::error::Error,
                    "error while waiting for future completion"
                )
            }
        }
    }
}

#[cfg(test)]
mod test {
    use tokio::sync::oneshot;

    use crate::orchestrator::BackgroundHandler;

    #[tokio::test]
    async fn test_background_handler_correctly_wait() {
        let bg = BackgroundHandler::new();

        let (tx, rx) = oneshot::channel::<()>();

        // Starting a task should succeed
        bg.try_start_task(async move {
            let _ = rx.await;
        })
        .await
        .unwrap();

        // Awaiting the completion should not finished after yielding (should yield on
        // join_next().await)
        let jh = tokio::spawn(bg.clone().shutdown());
        tokio::task::yield_now().await;
        assert!(!jh.is_finished());

        // Starting a task now should fail because `cancel` has been set to `true`
        let res = bg.try_start_task(async {}).await;
        tokio::task::yield_now().await;
        assert!(res.is_err());

        // Until the waiting future complete, this shouldn't hang.
        assert!(!jh.is_finished());

        // Await will complete right after
        let _ = tx.send(());
        let _ = jh.await;
    }
}
