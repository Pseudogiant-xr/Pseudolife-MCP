// How the memory daemon and its client treat the proxy variables of the
// environment (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`). Each
// program says which addresses it asks directly (`Direct`), whatever the
// variables say; every other address keeps the environment's rules. The rule
// is applied to each request by the address it is about to go to, redirects
// included.
use hyper_util::client::proxy::matcher::{Intercept, Matcher};
use reqwest::{Proxy, Url};
use std::sync::Arc;

/// Whether a program asks for this address without a proxy. The address is
/// parsed, so the question is about the one that is dialled (`127.1` is
/// 127.0.0.1).
pub type Direct = fn(&Url) -> bool;

/// A client builder with the proxy rules above.
#[allow(
    clippy::disallowed_methods,
    reason = "the one place that applies the proxy rules"
)]
pub fn builder(direct: Direct) -> reqwest::ClientBuilder {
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
                    .then(|| proxy_for(&environment, direct, url))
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
pub fn proxied(direct: Direct, url: &str) -> bool {
    Url::parse(url).is_ok_and(|url| proxy_for(&Matcher::from_system(), direct, &url).is_some())
}

fn proxy_for(environment: &Matcher, direct: Direct, url: &Url) -> Option<Intercept> {
    if direct(url) {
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
