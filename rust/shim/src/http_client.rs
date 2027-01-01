//! Where every `reqwest` client of this crate comes from (`clippy.toml`
//! refuses another way).
//!
//! The proxy variables of the environment (`HTTP_PROXY`, `HTTPS_PROXY`,
//! `ALL_PROXY`, `NO_PROXY`) name a proxy for other computers. This
//! computer's own loopback addresses are never asked for through it: the
//! proxy's 127.0.0.1 is another computer's, so a bank here would not answer.
//! The rule is applied to each request by the address it is about to go to,
//! redirects included; every other address keeps the environment's rules.
use crate::daemon_url::is_loopback;
use reqwest::redirect;

#[path = "../../shared/proxy_rules.rs"]
mod proxy_rules;

/// A client builder with the proxy rules above.
pub fn builder() -> reqwest::ClientBuilder {
    proxy_rules::builder(|url| is_loopback(url.as_str()))
}

/// Whether a client from [`builder`] sends a request for `url` through a
/// proxy.
pub(crate) fn proxied(url: &str) -> bool {
    proxy_rules::proxied(|url| is_loopback(url.as_str()), url)
}

/// Redirects as reqwest follows them, except that a request to a loopback
/// address stays on loopback: elsewhere another computer would answer for
/// the bank that was asked.
pub(crate) fn redirects() -> redirect::Policy {
    redirect::Policy::custom(|attempt| {
        let start = attempt.previous().first().unwrap_or(attempt.url());
        if leaves_loopback(start.as_str(), attempt.url().as_str()) {
            attempt.error("the redirect leaves this computer")
        } else {
            redirect::Policy::default().redirect(attempt)
        }
    })
}

/// Whether a redirect from `start` to `next` leaves this computer's loopback
/// addresses.
pub(crate) fn leaves_loopback(start: &str, next: &str) -> bool {
    is_loopback(start) && !is_loopback(next)
}

#[cfg(test)]
#[path = "http_client_tests.rs"]
pub(crate) mod tests;
