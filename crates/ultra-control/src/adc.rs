//! Per-identity, per-scope single-flight ADC token refresh coordinator (P0-5 / Sec. 2.6).
//!
//! Ensures Colab and Notebook OAuth scopes never cross-contaminate, shares in-flight refresh
//! results across concurrent waiters, bounds refresh duration, and cleans up failed attempts.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{Mutex, broadcast};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ScopeKey {
    pub credential_id: String,
    pub quota_project: String,
    pub scope: String,
}

#[derive(Debug, Clone)]
pub struct CachedToken {
    pub opaque_token_id: String,
    pub expires_at: Instant,
}

pub struct SingleFlightAdc {
    cache: Mutex<HashMap<ScopeKey, CachedToken>>,
    in_flight: Mutex<HashMap<ScopeKey, broadcast::Sender<Result<CachedToken, String>>>>,
    timeout: Duration,
}

impl SingleFlightAdc {
    pub fn new(timeout: Duration) -> Arc<Self> {
        Arc::new(Self {
            cache: Mutex::new(HashMap::new()),
            in_flight: Mutex::new(HashMap::new()),
            timeout,
        })
    }

    pub async fn get_or_refresh<F, Fut>(
        &self,
        key: ScopeKey,
        refresh_fn: F,
    ) -> Result<CachedToken, String>
    where
        F: FnOnce(ScopeKey) -> Fut,
        Fut: std::future::Future<Output = Result<CachedToken, String>>,
    {
        // Fast path: cached token with >= 60s headroom.
        {
            let guard = self.cache.lock().await;
            if let Some(tok) = guard.get(&key)
                && tok.expires_at > Instant::now() + Duration::from_secs(60)
            {
                return Ok(tok.clone());
            }
        }

        // Single-flight join or become leader.
        let maybe_rx = {
            let mut flights = self.in_flight.lock().await;
            if let Some(tx) = flights.get(&key) {
                Some(tx.subscribe())
            } else {
                let (tx, _rx) = broadcast::channel(4);
                flights.insert(key.clone(), tx);
                None
            }
        };

        if let Some(mut rx) = maybe_rx {
            return tokio::time::timeout(self.timeout, rx.recv())
                .await
                .map_err(|_| "ADC refresh waiter timed out".to_string())?
                .map_err(|e| format!("ADC broadcast error: {e}"))?;
        }

        // Leader executes refresh within bounded timeout and ALWAYS removes in_flight entry.
        let res = match tokio::time::timeout(self.timeout, refresh_fn(key.clone())).await {
            Ok(inner) => inner,
            Err(_) => Err("ADC token refresh exceeded bounded timeout".to_string()),
        };

        if let Ok(ref tok) = res {
            let mut guard = self.cache.lock().await;
            guard.insert(key.clone(), tok.clone());
        }

        let tx = {
            let mut flights = self.in_flight.lock().await;
            flights.remove(&key)
        };
        if let Some(tx) = tx {
            let _ = tx.send(res.clone());
        }
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn single_flight_coalesces_waiters_and_isolates_scopes() {
        let adc = SingleFlightAdc::new(Duration::from_secs(2));
        let calls = Arc::new(AtomicUsize::new(0));

        let k_colab = ScopeKey {
            credential_id: "acct-1".into(),
            quota_project: "my-ai-searcher-1681174227601".into(),
            scope: "colab".into(),
        };
        let k_notebook = ScopeKey {
            credential_id: "acct-1".into(),
            quota_project: "my-ai-searcher-1681174227601".into(),
            scope: "notebook".into(),
        };

        let a1 = adc.clone();
        let c1 = calls.clone();
        let kc1 = k_colab.clone();
        let h1 = tokio::spawn(async move {
            a1.get_or_refresh(kc1, |_| async move {
                c1.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(40)).await;
                Ok(CachedToken {
                    opaque_token_id: "tok-colab".into(),
                    expires_at: Instant::now() + Duration::from_secs(300),
                })
            })
            .await
        });

        let a2 = adc.clone();
        let c2 = calls.clone();
        let kc2 = k_colab.clone();
        let h2 = tokio::spawn(async move {
            a2.get_or_refresh(kc2, |_| async move {
                c2.fetch_add(1, Ordering::SeqCst);
                Ok(CachedToken {
                    opaque_token_id: "tok-should-not-run".into(),
                    expires_at: Instant::now() + Duration::from_secs(300),
                })
            })
            .await
        });

        let (r1, r2) = tokio::join!(h1, h2);
        assert_eq!(r1.unwrap().unwrap().opaque_token_id, "tok-colab");
        assert_eq!(r2.unwrap().unwrap().opaque_token_id, "tok-colab");
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Notebook scope is strictly separate and triggers its own refresh.
        let rn = adc
            .get_or_refresh(k_notebook, |_| async {
                Ok(CachedToken {
                    opaque_token_id: "tok-notebook".into(),
                    expires_at: Instant::now() + Duration::from_secs(300),
                })
            })
            .await
            .unwrap();
        assert_eq!(rn.opaque_token_id, "tok-notebook");
    }
}
