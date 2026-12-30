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
use hyper_util::client::proxy::matcher::{Intercept, Matcher};
use reqwest::{Proxy, Url, redirect};
use std::sync::Arc;

/// A client builder with the proxy rules above.
#[allow(
    clippy::disallowed_methods,
    reason = "the one place that applies the proxy rules"
)]
pub fn builder() -> reqwest::ClientBuilder {
    // Read once per client, as reqwest itself reads the environment.
    let environment = Arc::new(Matcher::from_system());
    // One rule per scheme, because reqwest takes the user part of a proxy's
    // address beside the rule.
    let addresses = proxies();
    ["http", "https"]
        .into_iter()
        .fold(reqwest::Client::builder(), |client, scheme| {
            let user = format!("{scheme}://host.invalid/")
                .parse()
                .ok()
                .and_then(|any| addresses.intercept(&any))
                .and_then(|proxy| proxy.basic_auth().cloned());
            let environment = environment.clone();
            let rule = Proxy::custom(move |url| {
                (url.scheme() == scheme)
                    .then(|| proxy_for(&environment, url))
                    .flatten()
                    .map(|proxy| address(&proxy))
            });
            client.proxy(match user {
                Some(user) => rule.custom_http_auth(user),
                None => rule,
            })
        })
}

/// Whether a client from [`builder`] sends a request for `url` through a
/// proxy.
pub(crate) fn proxied(url: &str) -> bool {
    Url::parse(url).is_ok_and(|url| proxy_for(&Matcher::from_system(), &url).is_some())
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

/// `url` is parsed, so the question is about the address that is dialled
/// (`127.1` is 127.0.0.1).
fn proxy_for(environment: &Matcher, url: &Url) -> Option<Intercept> {
    if is_loopback(url.as_str()) {
        return None;
    }
    environment.intercept(&url.as_str().parse().ok()?)
}

/// The environment's proxies without `NO_PROXY`, which can exclude any host
/// that would be asked about (`*` excludes every name, but no IP address).
fn proxies() -> Matcher {
    let read = |name: &str| {
        std::env::var(name)
            .or_else(|_| std::env::var(name.to_lowercase()))
            .unwrap_or_default()
    };
    Matcher::builder()
        .all(read("ALL_PROXY"))
        .http(read("HTTP_PROXY"))
        .https(read("HTTPS_PROXY"))
        .build()
}

/// The proxy's address. reqwest would take one that is no URL (a mistyped
/// `http://10.0.0.300:3128`) for "no proxy" and connect directly; this name
/// never resolves, so the request fails, as it does with the mistyped one.
fn address(proxy: &Intercept) -> Url {
    Url::parse(&proxy.uri().to_string())
        .unwrap_or_else(|_| Url::parse("http://unusable-proxy.invalid/").expect("a URL"))
}

#[cfg(test)]
#[path = "http_client_tests.rs"]
pub(crate) mod tests;
