//! Configuration for the reqwest client and its connection pool.

use std::time::Duration;

use http::HeaderValue;

/// Configuration used when constructing a [`RequestController`](crate::RequestController).
#[derive(Clone, Debug)]
pub struct Config {
    /// How long pooled idle connections are retained. `None` disables the timeout.
    pub pool_idle_timeout: Option<Duration>,
    /// Maximum number of idle connections retained for each host.
    pub pool_max_idle_per_host: usize,
    /// Optional `User-Agent` header applied to outgoing requests; defaults
    /// to [`common::USER_AGENT`].
    pub user_agent: Option<HeaderValue>,
    /// Optional `Accept-Language` header added to HTTP requests that do not
    /// set their own; defaults to the user's locale from the environment
    /// (see [`common::locale::user_accept_language`]). `None` sends none.
    pub accept_language: Option<HeaderValue>,
    /// Maximum number of requests allowed to execute concurrently.
    pub max_in_flight: usize,
    /// Maximum known request-body size, in bytes, for requests marked `keepalive`.
    pub max_keepalive_body_size: u64,
    /// Maximum response-body size, in bytes, captured by the process-local cache.
    pub max_cache_body_size: usize,
    /// Maximum response-body size, in bytes, buffered to verify subresource integrity.
    ///
    /// Requests with integrity metadata are not exposed until their complete
    /// body fits within this limit and matches a supported digest.
    pub max_integrity_body_size: usize,
    /// Maximum number of primary entries retained by the process-local response cache.
    ///
    /// A primary entry may contain multiple `Vary` variants. Zero disables
    /// response-cache storage while preserving normal network behavior.
    pub max_cache_entries: usize,
    /// Maximum total response-body bytes retained by the process-local cache.
    ///
    /// Zero disables response-cache storage. The limit applies across every
    /// partition and `Vary` variant held by this controller.
    pub max_cache_total_body_size: usize,
    /// Maximum lifetime accepted from `Access-Control-Max-Age`.
    pub max_preflight_cache_age: Duration,
}

impl Default for Config {
    /// Returns conservative browser defaults for pooling and identity.
    fn default() -> Self {
        Self {
            pool_idle_timeout: Some(Duration::from_secs(90)),
            pool_max_idle_per_host: 8,
            user_agent: Some(HeaderValue::from_static(common::USER_AGENT)),
            accept_language: HeaderValue::try_from(common::locale::user_accept_language()).ok(),
            max_in_flight: 32,
            max_keepalive_body_size: 65_536,
            max_cache_body_size: 8 * 1024 * 1024,
            max_integrity_body_size: 8 * 1024 * 1024,
            max_cache_entries: 256,
            max_cache_total_body_size: 64 * 1024 * 1024,
            max_preflight_cache_age: Duration::from_secs(2 * 60 * 60),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]

    fn creates_default_config() {
        let config = Config::default();

        assert_eq!(config.pool_max_idle_per_host, 8);
    }
}
