//! One lazy worker with one in-flight job and one revision-keyed result.
//! Calls from rendering only enqueue or poll; they never wait for the job.
use std::{
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

type Channels<I, O> = (mpsc::SyncSender<I>, mpsc::Receiver<(I, O)>);
pub(crate) struct Latest<I, O> {
    job: Option<Box<dyn FnMut(I) -> O + Send>>,
    channels: Option<Channels<I, O>>,
    wanted: Option<I>,
    cached: Option<(I, Arc<O>, Instant)>,
    pending: bool,
    ttl: Duration,
    /// The shorter lifetime of an expired result, until the next job starts.
    expired: Option<Duration>,
}
impl<I: Clone + PartialEq + Send + 'static, O: Send + Sync + 'static> Latest<I, O> {
    pub fn new(job: impl FnMut(I) -> O + Send + 'static) -> Self {
        Self {
            job: Some(Box::new(job)),
            channels: None,
            wanted: None,
            cached: None,
            pending: false,
            ttl: Duration::ZERO,
            expired: None,
        }
    }
    pub fn update(&mut self, input: I, ttl: Duration, now: Instant) -> bool {
        self.wanted = Some(input.clone());
        self.ttl = ttl;
        let changed = self.poll(now);
        let fresh = self.cached.as_ref().is_some_and(|(key, _, stamp)| {
            *key == input && now.saturating_duration_since(*stamp) < self.lifetime()
        });
        if !self.pending && !fresh {
            if self.channels.is_none()
                && let Some(mut job) = self.job.take()
            {
                let (tx, rx) = mpsc::sync_channel::<I>(1);
                let (result_tx, result_rx) = mpsc::sync_channel(1);
                if std::thread::Builder::new()
                    .name("spore-ui-worker".into())
                    .spawn(move || {
                        while let Ok(input) = rx.recv() {
                            let result = job(input.clone());
                            if result_tx.send((input, result)).is_err() {
                                break;
                            }
                        }
                    })
                    .is_ok()
                {
                    self.channels = Some((tx, result_rx));
                }
            }
            if let Some((tx, _)) = &self.channels {
                self.pending = tx.try_send(input).is_ok();
                if self.pending {
                    self.expired = None;
                }
            }
        }
        changed
    }
    /// Something may have changed the result. Run the job again once the result
    /// is `min_age` old. A job that is already running does not count.
    pub fn expire(&mut self, min_age: Duration) {
        self.expired = Some(min_age);
    }
    fn lifetime(&self) -> Duration {
        self.expired
            .map_or(self.ttl, |min_age| min_age.min(self.ttl))
    }
    pub fn poll(&mut self, now: Instant) -> bool {
        if let Some((_, rx)) = &self.channels
            && let Ok((key, value)) = rx.try_recv()
        {
            self.pending = false;
            if self.wanted.as_ref() == Some(&key) {
                self.cached = Some((key, Arc::new(value), now));
                return true;
            }
        }
        false
    }
    pub fn refresh(&mut self, now: Instant) -> bool {
        if let Some(input) = self.wanted.clone() {
            self.update(input, self.ttl, now)
        } else {
            self.poll(now)
        }
    }
    pub fn value(&self, input: &I) -> Option<Arc<O>> {
        self.cached
            .as_ref()
            .filter(|(key, _, _)| key == input)
            .map(|(_, value, _)| Arc::clone(value))
    }
    pub fn clear(&mut self) {
        self.wanted = None;
        self.cached = None;
    }
    pub fn deadline(&self, now: Instant) -> Option<Instant> {
        if self.pending {
            Some(now + Duration::from_millis(10))
        } else {
            self.cached
                .as_ref()
                .map(|(_, _, stamp)| *stamp + self.lifetime())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    #[test]
    fn blocked_work_is_bounded_and_stale_results_are_ignored() {
        let (release, gate) = mpsc::channel();
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        let mut worker = Latest::new(move |key: u32| {
            observed.fetch_add(1, Ordering::SeqCst);
            gate.recv().unwrap();
            key
        });
        let now = Instant::now();
        worker.update(1, Duration::from_secs(1), now);
        for _ in 0..100 {
            worker.update(2, Duration::from_secs(1), now);
        }
        assert!(worker.value(&2).is_none());
        release.send(()).unwrap();
        let limit = Instant::now() + Duration::from_secs(2);
        while worker.pending {
            assert!(Instant::now() < limit);
            worker.poll(now);
            std::thread::yield_now();
        }
        assert!(worker.value(&1).is_none());
        assert!(worker.value(&2).is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        worker.update(2, Duration::from_secs(1), now);
        release.send(()).unwrap();
        while worker.value(&2).is_none() {
            assert!(Instant::now() < limit);
            worker.poll(now);
            std::thread::yield_now();
        }
        assert_eq!(*worker.value(&2).unwrap(), 2);
        worker.update(2, Duration::from_secs(1), now);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        worker.clear();
        assert!(worker.value(&2).is_none());
    }
    #[test]
    fn an_idle_result_is_kept_and_an_expired_one_is_read_again() {
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        let mut worker = Latest::new(move |_: u8| observed.fetch_add(1, Ordering::SeqCst));
        let (idle, gap) = (Duration::from_secs(60), Duration::from_millis(750));
        let start = Instant::now();
        let settle = |worker: &mut Latest<u8, usize>, now| {
            worker.update(1, idle, now);
            let limit = Instant::now() + Duration::from_secs(2);
            while worker.pending {
                assert!(Instant::now() < limit);
                worker.poll(now);
                std::thread::yield_now();
            }
        };
        settle(&mut worker, start);
        // Nothing happens for almost a minute.
        for second in 1..60 {
            settle(&mut worker, start + Duration::from_secs(second));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(worker.deadline(start), Some(start + idle));
        // An event expires the result, but not before the minimum age.
        worker.expire(gap);
        assert_eq!(worker.deadline(start), Some(start + gap));
        settle(&mut worker, start + Duration::from_millis(500));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        settle(&mut worker, start + gap);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(worker.deadline(start), Some(start + gap + idle));
        // The idle interval picks up a change that no event reported.
        settle(&mut worker, start + gap + idle);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }
    #[test]
    fn failures_are_cached_until_the_refresh_deadline() {
        let mut worker = Latest::new(|_: u8| None::<u8>);
        let now = Instant::now();
        worker.update(1, Duration::from_millis(750), now);
        let limit = Instant::now() + Duration::from_secs(2);
        while worker.value(&1).is_none() {
            assert!(Instant::now() < limit);
            worker.poll(now);
            std::thread::yield_now();
        }
        assert!(worker.value(&1).unwrap().is_none());
        worker.update(1, Duration::from_millis(750), now);
        assert!(!worker.pending);
        assert_eq!(worker.deadline(now), Some(now + Duration::from_millis(750)));
    }
}
