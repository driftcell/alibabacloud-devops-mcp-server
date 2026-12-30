use std::{collections::HashMap, sync::Arc, time::Duration};

use asyncband::{
    mutex::Mutex,
    rwlock::RwLock,
    semaphore::{OwnedSemaphorePermit, Semaphore},
};
use sha2::{Digest, Sha256};
use tokio::time::{Instant, sleep};

use crate::ApiContext;

const MAX_TRACKED_USERS: usize = 4_096;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RequestGateConfig {
    pub max_concurrent: usize,
    pub requests_per_second: f64,
    pub burst: usize,
}

impl Default for RequestGateConfig {
    fn default() -> Self {
        Self { max_concurrent: 6, requests_per_second: 10.0, burst: 10 }
    }
}

impl RequestGateConfig {
    pub fn from_env() -> Self {
        let default = Self::default();
        Self {
            max_concurrent: env_usize("YUNXIAO_MAX_CONCURRENT_REQUESTS")
                .unwrap_or(default.max_concurrent),
            requests_per_second: env_f64("YUNXIAO_MAX_QPS").unwrap_or(default.requests_per_second),
            burst: env_usize("YUNXIAO_RATE_BURST").unwrap_or(default.burst),
        }
    }
}

/// Per-user token bucket and in-flight semaphore registry keyed by site and bearer token hash.
#[derive(Clone)]
pub struct PerUserRateLimiter {
    config: RequestGateConfig,
    gates: Arc<RwLock<HashMap<String, RequestGate>>>,
}

#[must_use = "hold the permit for the duration of the HTTP request"]
pub struct RequestGateGuard {
    _permit: OwnedSemaphorePermit,
}

#[derive(Clone)]
struct RequestGate {
    inner: Arc<RequestGateInner>,
}

struct RequestGateInner {
    semaphore: Arc<Semaphore>,
    rate_per_sec: f64,
    burst: f64,
    bucket: Mutex<TokenBucket>,
}

struct TokenBucket {
    tokens: f64,
    last_refill: Instant,
}

impl PerUserRateLimiter {
    pub fn new(config: RequestGateConfig) -> Self {
        Self { config, gates: Arc::new(RwLock::new(HashMap::new())) }
    }

    pub async fn acquire(&self, context: &ApiContext) -> RequestGateGuard {
        let gate = self.gate_for(context).await;
        gate.acquire().await
    }

    async fn gate_for(&self, context: &ApiContext) -> RequestGate {
        let key = user_key(context);
        {
            let gates = self.gates.read().await;
            if let Some(gate) = gates.get(&key) {
                return gate.clone();
            }
        }

        let mut gates = self.gates.write().await;
        if gates.len() >= MAX_TRACKED_USERS
            && let Some(oldest_key) = gates.keys().next().cloned()
        {
            gates.remove(&oldest_key);
        }
        gates.entry(key).or_insert_with(|| RequestGate::new(self.config)).clone()
    }
}

impl RequestGate {
    fn new(config: RequestGateConfig) -> Self {
        let max_concurrent = config.max_concurrent.max(1);
        let rate_per_sec =
            if config.requests_per_second.is_finite() && config.requests_per_second > 0.0 {
                config.requests_per_second
            } else {
                10.0
            };
        let burst = config.burst.max(1);
        Self {
            inner: Arc::new(RequestGateInner {
                semaphore: Arc::new(Semaphore::new(max_concurrent)),
                rate_per_sec,
                burst: burst as f64,
                bucket: Mutex::new(TokenBucket {
                    tokens: burst as f64,
                    last_refill: Instant::now(),
                }),
            }),
        }
    }

    async fn acquire(&self) -> RequestGateGuard {
        self.throttle().await;
        let permit = Arc::clone(&self.inner.semaphore).acquire_owned(1).await;
        RequestGateGuard { _permit: permit }
    }

    async fn throttle(&self) {
        let wait = {
            let now = Instant::now();
            let mut bucket = self.inner.bucket.lock().await;
            let elapsed = now.saturating_duration_since(bucket.last_refill).as_secs_f64();
            bucket.tokens =
                (bucket.tokens + elapsed * self.inner.rate_per_sec).min(self.inner.burst);
            bucket.last_refill = now;
            bucket.tokens -= 1.0;
            (-bucket.tokens > 0.0)
                .then(|| Duration::from_secs_f64(-bucket.tokens / self.inner.rate_per_sec))
        };
        if let Some(duration) = wait {
            sleep(duration).await;
        }
    }
}

fn user_key(context: &ApiContext) -> String {
    let digest = Sha256::digest(context.authorization().as_bytes());
    let hex = digest.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    format!("{}:{hex}", context.site().base_url())
}

fn env_usize(key: &str) -> Option<usize> {
    std::env::var(key).ok()?.trim().parse().ok()
}

fn env_f64(key: &str) -> Option<f64> {
    std::env::var(key).ok()?.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use http::HeaderValue;

    use crate::ApiSite;

    use super::*;

    fn api_context(token: &str) -> ApiContext {
        ApiContext::new(
            ApiSite::Central,
            HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
        )
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn semaphore_caps_concurrent_in_flight_requests() {
        let limiter = PerUserRateLimiter::new(RequestGateConfig {
            max_concurrent: 3,
            requests_per_second: 1_000.0,
            burst: 100,
        });
        let context = api_context("concurrency-token");
        let in_flight = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));

        let tasks: Vec<_> = (0..24)
            .map(|_| {
                let limiter = limiter.clone();
                let context = context.clone();
                let in_flight = Arc::clone(&in_flight);
                let peak = Arc::clone(&peak);
                tokio::spawn(async move {
                    let _permit = limiter.acquire(&context).await;
                    let current = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(current, Ordering::SeqCst);
                    tokio::task::yield_now().await;
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                })
            })
            .collect();

        for task in tasks {
            task.await.expect("task joined");
        }
        assert!(peak.load(Ordering::SeqCst) <= 3, "peak = {}", peak.load(Ordering::SeqCst));
        assert_eq!(in_flight.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn token_bucket_serves_burst_then_paces_at_configured_rate() {
        let limiter = PerUserRateLimiter::new(RequestGateConfig {
            max_concurrent: 32,
            requests_per_second: 2.0,
            burst: 2,
        });
        let context = api_context("paced-token");
        let start = Instant::now();
        let stamps = Arc::new(Mutex::new(Vec::new()));

        let tasks: Vec<_> = (0..6)
            .map(|_| {
                let limiter = limiter.clone();
                let context = context.clone();
                let stamps = Arc::clone(&stamps);
                tokio::spawn(async move {
                    let _permit = limiter.acquire(&context).await;
                    stamps.lock().await.push(Instant::now());
                })
            })
            .collect();

        tokio::task::yield_now().await;
        tokio::task::yield_now().await;
        assert!(stamps.lock().await.len() >= 2, "burst tokens were not served immediately");

        sleep(Duration::from_millis(2_100)).await;
        for task in tasks {
            task.await.expect("task joined");
        }

        let mut times: Vec<f64> = stamps
            .lock()
            .await
            .iter()
            .map(|t| t.saturating_duration_since(start).as_secs_f64())
            .collect();
        times.sort_by(|a, b| a.total_cmp(b));
        assert_eq!(times.len(), 6);
        assert!(times[1] <= 0.001, "burst was not immediate: {times:?}");
        for pair in times[2..].windows(2) {
            assert!(
                (pair[1] - pair[0] - 0.5).abs() < 1e-3,
                "expected 500ms spacing between paced requests: {times:?}"
            );
        }
        assert!((times[2] - 0.5).abs() < 1e-3, "third request should run at +500ms: {times:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn different_bearer_tokens_have_isolated_token_buckets() {
        let limiter = PerUserRateLimiter::new(RequestGateConfig {
            max_concurrent: 16,
            requests_per_second: 1.0,
            burst: 1,
        });
        let start = Instant::now();
        let ctx_a = api_context("token-a");
        let ctx_b = api_context("token-b");
        let completed = Arc::new(Mutex::new(Vec::<(&'static str, Duration)>::new()));

        drop(limiter.acquire(&ctx_a).await);

        let spawn_probe = |label: &'static str, ctx: ApiContext| {
            let limiter = limiter.clone();
            let completed = Arc::clone(&completed);
            tokio::spawn(async move {
                let _permit = limiter.acquire(&ctx).await;
                completed
                    .lock()
                    .await
                    .push((label, Instant::now().saturating_duration_since(start)));
            })
        };

        let a_second = spawn_probe("a2", ctx_a);
        let b_first = spawn_probe("b1", ctx_b);
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }

        {
            let done = completed.lock().await;
            assert!(
                done.iter().any(|(label, _)| *label == "b1"),
                "user B should not share user A's bucket: {done:?}"
            );
            assert!(
                !done.iter().any(|(label, _)| *label == "a2"),
                "user A's second request should be throttled"
            );
        }

        sleep(Duration::from_millis(1_050)).await;
        a_second.await.expect("a2 joined");
        b_first.await.expect("b1 joined");
        let done = completed.lock().await;
        let b_elapsed = done.iter().find(|(label, _)| *label == "b1").unwrap().1;
        let a_elapsed = done.iter().find(|(label, _)| *label == "a2").unwrap().1;
        assert_eq!(b_elapsed, Duration::ZERO);
        assert!(a_elapsed >= Duration::from_millis(950));
    }
}
