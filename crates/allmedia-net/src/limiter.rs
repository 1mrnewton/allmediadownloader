use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use url::Url;

use crate::NetError;

/// Caps open connections per host (`host:port`) across the whole app.
///
/// Cheap to clone; clones share the same limits.
#[derive(Debug, Clone)]
pub struct HostLimiter {
    max_per_host: usize,
    hosts: Arc<Mutex<HashMap<String, Arc<Semaphore>>>>,
}

/// A held connection slot for one host. The slot frees up when this is dropped.
#[derive(Debug)]
pub struct HostPermit {
    _permit: OwnedSemaphorePermit,
}

impl HostLimiter {
    pub fn new(max_per_host: usize) -> Self {
        Self {
            max_per_host: max_per_host.max(1),
            hosts: Arc::default(),
        }
    }

    pub fn max_per_host(&self) -> usize {
        self.max_per_host
    }

    /// Waits until a slot for `url`'s host is free.
    pub async fn acquire(&self, url: &Url) -> Result<HostPermit, NetError> {
        let semaphore = self.semaphore_for(url)?;
        let permit = semaphore
            .acquire_owned()
            .await
            // The semaphore is never closed; this can only fail if that changes.
            .map_err(|_| NetError::Config("host limiter closed".into()))?;
        Ok(HostPermit { _permit: permit })
    }

    /// Slots currently free for `url`'s host.
    pub fn available(&self, url: &Url) -> Result<usize, NetError> {
        Ok(self.semaphore_for(url)?.available_permits())
    }

    fn semaphore_for(&self, url: &Url) -> Result<Arc<Semaphore>, NetError> {
        let key = host_key(url)?;
        // A poisoned lock only means another thread panicked mid-insert; the
        // map itself is still usable.
        let mut hosts = self.hosts.lock().unwrap_or_else(|e| e.into_inner());
        Ok(hosts
            .entry(key)
            .or_insert_with(|| Arc::new(Semaphore::new(self.max_per_host)))
            .clone())
    }
}

fn host_key(url: &Url) -> Result<String, NetError> {
    let host = url
        .host_str()
        .ok_or_else(|| NetError::NoHost(url.clone()))?;
    let port = url.port_or_known_default().unwrap_or(0);
    Ok(format!("{}:{port}", host.to_ascii_lowercase()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[tokio::test]
    async fn limits_per_host_independently() {
        let limiter = HostLimiter::new(2);
        let a = url("https://a.example.com/x");
        let b = url("https://b.example.com/x");

        let _p1 = limiter.acquire(&a).await.unwrap();
        let _p2 = limiter.acquire(&a).await.unwrap();
        assert_eq!(limiter.available(&a).unwrap(), 0);
        assert_eq!(
            limiter.available(&b).unwrap(),
            2,
            "other hosts are unaffected"
        );
    }

    #[tokio::test]
    async fn permit_drop_frees_slot() {
        let limiter = HostLimiter::new(1);
        let a = url("https://a.example.com/x");
        let p = limiter.acquire(&a).await.unwrap();
        assert_eq!(limiter.available(&a).unwrap(), 0);
        drop(p);
        assert_eq!(limiter.available(&a).unwrap(), 1);
    }

    #[test]
    fn port_and_case_are_part_of_the_key() {
        assert_eq!(
            host_key(&url("https://EXAMPLE.com/")).unwrap(),
            "example.com:443"
        );
        assert_eq!(
            host_key(&url("http://example.com/")).unwrap(),
            "example.com:80"
        );
        assert_eq!(
            host_key(&url("http://example.com:8080/")).unwrap(),
            "example.com:8080"
        );
    }

    #[test]
    fn rejects_urls_without_host() {
        assert!(matches!(
            host_key(&url("data:text/plain,hi")),
            Err(NetError::NoHost(_))
        ));
    }

    #[test]
    fn zero_is_treated_as_one() {
        assert_eq!(HostLimiter::new(0).max_per_host(), 1);
    }
}
