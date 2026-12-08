//! An async work queue with a sliding-window rate gate and a concurrency
//! cap: `src/client/common/utils/Queue.ts`. Built for rate-limited external APIs:
//! only the operation that actually consumes a slot goes through it.

use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::sync::Mutex;
use std::time::Duration;

use tokio::sync::Semaphore;

use crate::js::JsDate;

/// The queue could not start the task within the wait budget. A caller
/// someone is waiting on should surface a retryable failure.
#[derive(Debug, Clone, Copy)]
pub struct QueueWaitTimeoutError {
    pub waited_ms: f64,
}

impl fmt::Display for QueueWaitTimeoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "No queue slot available within {}ms",
            crate::js::number_to_string(self.waited_ms)
        )
    }
}

impl std::error::Error for QueueWaitTimeoutError {}

pub struct Queue {
    /// Tasks that may start per window; zero or less disables the rate gate.
    /// A function, so an environment-driven cap is read on every `add`.
    capacity: Box<dyn Fn() -> i64 + Send + Sync>,
    window_ms: f64,
    timestamps: Mutex<VecDeque<f64>>,
    /// `None` leaves concurrency unbounded.
    inflight: Option<Semaphore>,
    default_max_wait_ms: f64,
}

impl Queue {
    pub fn new(capacity: impl Fn() -> i64 + Send + Sync + 'static, window_ms: f64) -> Self {
        Queue {
            capacity: Box::new(capacity),
            window_ms,
            timestamps: Mutex::new(VecDeque::new()),
            inflight: None,
            default_max_wait_ms: 0.0,
        }
    }

    /// At most `max` tasks run at once.
    pub fn with_max_inflight(mut self, max: usize) -> Self {
        self.inflight = if max > 0 {
            Some(Semaphore::new(max))
        } else {
            None
        };
        self
    }

    /// Runs `task` once the gates allow it. `max_wait_ms` bounds the wait for
    /// a rate slot and an in-flight slot combined (`None` takes the queue's
    /// default; zero or less waits indefinitely). A task that has started is
    /// never timed out.
    pub async fn add<T, F, Fut>(
        &self,
        task: F,
        max_wait_ms: Option<f64>,
    ) -> Result<T, QueueWaitTimeoutError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = T>,
    {
        let max_wait_ms = max_wait_ms.unwrap_or(self.default_max_wait_ms);
        let deadline = if max_wait_ms > 0.0 {
            JsDate::now_ms() + max_wait_ms
        } else {
            f64::INFINITY
        };
        self.wait_for_rate_slot(max_wait_ms, deadline).await?;
        let _permit = match &self.inflight {
            Some(semaphore) => Some(acquire_inflight(semaphore, max_wait_ms, deadline).await?),
            None => None,
        };
        Ok(task().await)
    }

    async fn wait_for_rate_slot(
        &self,
        max_wait_ms: f64,
        deadline: f64,
    ) -> Result<(), QueueWaitTimeoutError> {
        let cap = (self.capacity)();
        if cap <= 0 {
            return Ok(());
        }
        loop {
            let now = JsDate::now_ms();
            let sleep_ms = {
                let mut timestamps = self.timestamps.lock().unwrap();
                let cutoff = now - self.window_ms;
                while timestamps
                    .front()
                    .map(|oldest| *oldest <= cutoff)
                    .unwrap_or(false)
                {
                    timestamps.pop_front();
                }
                if (timestamps.len() as i64) < cap {
                    timestamps.push_back(now);
                    return Ok(());
                }
                let frees_at = timestamps[0] + self.window_ms;
                if frees_at > deadline {
                    return Err(QueueWaitTimeoutError {
                        waited_ms: max_wait_ms,
                    });
                }
                (frees_at - now).max(10.0)
            };
            tokio::time::sleep(Duration::from_millis(sleep_ms as u64)).await;
        }
    }

    /// How many in-flight slots are free, or `None` when concurrency is unbounded.
    pub fn available_inflight(&self) -> Option<usize> {
        self.inflight.as_ref().map(Semaphore::available_permits)
    }

    /// Forgets every slot counted so far.
    pub fn reset(&self) {
        self.timestamps.lock().unwrap().clear();
    }
}

/// An in-flight slot, waiting for one until `deadline` at the latest. A free
/// slot is taken even past the deadline.
async fn acquire_inflight(
    semaphore: &Semaphore,
    max_wait_ms: f64,
    deadline: f64,
) -> Result<tokio::sync::SemaphorePermit<'_>, QueueWaitTimeoutError> {
    let timed_out = QueueWaitTimeoutError {
        waited_ms: max_wait_ms,
    };
    if let Ok(permit) = semaphore.try_acquire() {
        return Ok(permit);
    }
    // The semaphore is never closed, so `acquire` only ever answers a permit.
    if deadline == f64::INFINITY {
        return semaphore.acquire().await.map_err(|_| timed_out);
    }
    let remaining = deadline - JsDate::now_ms();
    if remaining <= 0.0 {
        return Err(timed_out);
    }
    match tokio::time::timeout(
        Duration::from_secs_f64(remaining / 1000.0),
        semaphore.acquire(),
    )
    .await
    {
        Ok(permit) => permit.map_err(|_| timed_out),
        Err(_) => Err(timed_out),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_full_window_times_out_within_the_budget() {
        let queue = Queue::new(|| 1, 60_000.0);
        assert_eq!(queue.add(|| async { 1 }, None).await.unwrap(), 1);
        let error = queue.add(|| async { 2 }, Some(50.0)).await.unwrap_err();
        assert_eq!(error.to_string(), "No queue slot available within 50ms");
    }

    #[tokio::test]
    async fn a_full_concurrency_gate_times_out_within_the_budget_and_frees_its_place() {
        let queue = std::sync::Arc::new(Queue::new(|| 0, 60_000.0).with_max_inflight(1));
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        let holder = {
            let queue = queue.clone();
            tokio::spawn(async move { queue.add(|| async { released.await.ok() }, None).await })
        };
        while queue.inflight.as_ref().unwrap().available_permits() > 0 {
            tokio::task::yield_now().await;
        }
        let started = std::time::Instant::now();
        let error = queue.add(|| async { 2 }, Some(50.0)).await.unwrap_err();
        assert_eq!(error.to_string(), "No queue slot available within 50ms");
        assert!(
            started.elapsed() >= Duration::from_millis(45),
            "{:?}",
            started.elapsed()
        );

        // The timed-out waiter left no claim behind: the next task runs once the slot frees.
        release.send(()).unwrap();
        holder.await.unwrap().unwrap();
        assert_eq!(queue.add(|| async { 3 }, Some(50.0)).await.unwrap(), 3);
    }

    #[tokio::test]
    async fn the_rate_wait_and_the_inflight_wait_share_one_budget() {
        // A rate slot frees after about 60 ms, inside the 100 ms budget; the
        // in-flight slot never does, so only the 40 ms left may be spent on it.
        let queue = std::sync::Arc::new(Queue::new(|| 1, 60.0).with_max_inflight(1));
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        let holder = {
            let queue = queue.clone();
            tokio::spawn(async move { queue.add(|| async { released.await.ok() }, None).await })
        };
        while queue.inflight.as_ref().unwrap().available_permits() > 0 {
            tokio::task::yield_now().await;
        }
        let started = std::time::Instant::now();
        let error = queue.add(|| async { 2 }, Some(100.0)).await.unwrap_err();
        assert_eq!(error.to_string(), "No queue slot available within 100ms");
        let waited = started.elapsed();
        assert!(
            waited >= Duration::from_millis(90) && waited < Duration::from_millis(160),
            "{waited:?}"
        );
        release.send(()).unwrap();
        holder.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_free_inflight_slot_is_taken_without_waiting() {
        let queue = Queue::new(|| 0, 60_000.0).with_max_inflight(2);
        assert_eq!(queue.add(|| async { 1 }, Some(1.0)).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn a_zero_capacity_disables_the_gate() {
        let queue = Queue::new(|| 0, 60_000.0);
        for i in 0..20 {
            assert_eq!(queue.add(|| async move { i }, Some(1.0)).await.unwrap(), i);
        }
    }
}
