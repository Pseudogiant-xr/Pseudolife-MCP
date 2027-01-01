//! Where every `reqwest` client of the daemon comes from (`clippy.toml`
//! refuses another way).
//!
//! The proxy variables of the environment name a proxy for other computers.
//! A model server on this computer is never asked for through it: the
//! proxy's 127.0.0.1 is another computer's, and it knows no name that only
//! this computer or its containers use, so every dream would fail. Every
//! other address keeps the environment's rules.
use reqwest::Url;

#[path = "../../shared/proxy_rules.rs"]
mod proxy_rules;

/// The names under which our Compose files and installers write a model
/// server on this computer: from inside a container, the computer that runs
/// it, and the service in the daemon's own stack.
const HERE: [&str; 2] = ["host.docker.internal", "pseudolife-extractor"];

/// A client builder with the proxy rules above.
pub(crate) fn builder() -> reqwest::ClientBuilder {
    proxy_rules::builder(on_this_computer)
}

/// Whether a client from [`builder`] sends a request for `url` through a
/// proxy.
pub(crate) fn proxied(url: &str) -> bool {
    proxy_rules::proxied(on_this_computer, url)
}

fn on_this_computer(url: &Url) -> bool {
    url.host_str().is_some_and(|host| {
        let host = host.trim_start_matches('[').trim_end_matches(']');
        loopback_host(host) || HERE.contains(&host)
    })
}

/// `localhost` or a loopback IP literal, IPv4-mapped included. The client's
/// `daemon_url::is_loopback` gives the same answers
/// (`rust/shared/loopback_cases.rs`).
pub(crate) fn loopback_host(host: &str) -> bool {
    if host == "localhost" {
        return true;
    }
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => ip.is_loopback(),
        Ok(std::net::IpAddr::V6(ip)) => {
            ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        Err(_) => false,
    }
}

#[cfg(test)]
#[path = "http_client_tests.rs"]
mod tests;
