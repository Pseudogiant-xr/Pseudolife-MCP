//! Which requests the shim answers: those of programs, the Pseudolife
//! daemon first, that ask for this computer by an address or a name it is
//! known by.
//!
//! The daemon sends neither `User-Agent`, `Origin`, `Accept-Encoding` nor
//! `Accept-Language`, and its `Host` is whatever name the user configured, so
//! an unknown name alone never refuses it. A Go proxy in between adds
//! `Accept-Encoding: gzip`. A browser always sends both `Accept-*` headers,
//! and a page cannot take them away.
use hyper::{
    HeaderMap,
    header::{ACCEPT_ENCODING, ACCEPT_LANGUAGE, HOST, HeaderName, ORIGIN, USER_AGENT},
    http::request::Parts,
};
use std::net::IpAddr;

const PROGRAMS_ONLY: &str = "the extractor shim answers programs such as the Pseudolife daemon, not web pages or browsers. To look at this address yourself, use curl";

/// Why this request gets no answer, as its status and text; `None` serves
/// it. `bound` is the shim's own `--host`.
pub(super) fn refusal(request: &Parts, bound: &str) -> Option<(u16, String)> {
    let headers = &request.headers;
    if headers.contains_key(ORIGIN)
        || headers.contains_key(HeaderName::from_static("sec-fetch-site"))
        || browser_agent(headers)
    {
        return Some((403, PROGRAMS_ONLY.into()));
    }
    let hosts: Vec<_> = headers.get_all(HOST).iter().collect();
    let named = hosts
        .iter()
        .map(|host| host.to_str().unwrap_or(""))
        .chain(request.uri.authority().map(|a| a.as_str()));
    let known = !hosts.is_empty() && named.clone().all(|name| known_name(name, bound));
    if hosts.len() > 1 || !(known || plain_client(headers)) {
        let name = named.collect::<Vec<_>>().join(", ");
        return Some((
            421,
            format!(
                "the extractor shim is not known by the name '{}'. Use this computer's IP address in the URL instead of the name",
                super::json::head(&name, 100)
            ),
        ));
    }
    None
}

/// A browser's `User-Agent`. PowerShell's own starts like one, and the
/// Windows autostart check uses it.
fn browser_agent(headers: &HeaderMap) -> bool {
    headers.get_all(USER_AGENT).iter().any(|agent| {
        let agent = String::from_utf8_lossy(agent.as_bytes()).to_ascii_lowercase();
        agent.starts_with("mozilla/") && !agent.contains("powershell/")
    })
}

/// An IP address, `localhost` or the name the shim was told to listen on:
/// names nobody else's name server answers for.
fn known_name(authority: &str, bound: &str) -> bool {
    let (host, port) = match authority.strip_prefix('[') {
        Some(rest) => match rest.split_once(']') {
            Some((host, port)) => (host, port),
            None => return false,
        },
        None => authority.split_at(authority.find(':').unwrap_or(authority.len())),
    };
    let port = port.strip_prefix(':').unwrap_or(port);
    port.bytes().all(|b| b.is_ascii_digit())
        && (host.parse::<IpAddr>().is_ok()
            || host.eq_ignore_ascii_case("localhost")
            || (!host.is_empty() && host.eq_ignore_ascii_case(bound)))
}

/// No header that a browser adds to every request it sends.
fn plain_client(headers: &HeaderMap) -> bool {
    !headers.contains_key(ACCEPT_LANGUAGE)
        && headers
            .get_all(ACCEPT_ENCODING)
            .iter()
            .all(|value| value == "gzip")
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIREFOX: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:146.0) Gecko/20100101 Firefox/146.0";
    const POWERSHELL: &str =
        "Mozilla/5.0 (Windows NT; Windows NT 10.0; en-AU) WindowsPowerShell/5.1.26100.2161";

    fn answer(uri: &str, headers: &[(&str, &str)]) -> Option<u16> {
        let mut request = hyper::Request::builder().method("POST").uri(uri);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let (parts, ()) = request.body(()).unwrap().into_parts();
        refusal(&parts, "shim.example.com").map(|(status, _)| status)
    }

    #[test]
    fn the_daemon_is_served_under_every_name_it_is_configured_with() {
        for host in [
            "127.0.0.1:8082",
            "172.17.0.1:8082",
            "[::1]:8082",
            "localhost:8082",
            "host.docker.internal:8082",
            "workstation.example.net:8082",
            "workstation",
            "shim.example.com:8082",
        ] {
            let daemon = [
                ("host", host),
                ("accept", "*/*"),
                ("content-type", "application/json"),
                ("authorization", "Bearer fixture"),
            ];
            assert_eq!(answer("/v1/chat/completions", &daemon), None, "{host}");
            // A Go reverse proxy adds this one header of its own.
            let proxied = [&daemon[..], &[("accept-encoding", "gzip")]].concat();
            assert_eq!(answer("/v1/chat/completions", &proxied), None, "{host}");
        }
        assert_eq!(answer("/health", &[]), None, "HTTP/1.0 without a Host");
    }

    #[test]
    fn command_line_tools_and_scripts_are_served_at_an_address() {
        for headers in [
            vec![("user-agent", "curl/8.14.1"), ("accept", "*/*")],
            vec![
                ("user-agent", POWERSHELL),
                ("accept-encoding", "gzip, deflate, br"),
            ],
            vec![
                ("user-agent", "Python-urllib/3.12"),
                ("accept-encoding", "identity"),
            ],
            // Node's fetch says how it was called, never where from.
            vec![
                ("user-agent", "node"),
                ("accept-language", "*"),
                ("sec-fetch-mode", "cors"),
                ("accept-encoding", "br, gzip, deflate"),
            ],
        ] {
            for host in ["127.0.0.1:8082", "localhost:8082", "SHIM.example.com:8082"] {
                let sent = [&headers[..], &[("host", host)]].concat();
                assert_eq!(answer("/health", &sent), None, "{sent:?}");
            }
        }
    }

    #[test]
    fn browsers_are_told_to_use_a_program() {
        let host = ("host", "127.0.0.1:8082");
        for header in [
            ("origin", "https://example.com"),
            ("origin", "null"),
            ("sec-fetch-site", "cross-site"),
            ("sec-fetch-site", "none"),
            ("user-agent", FIREFOX),
        ] {
            assert_eq!(answer("/health", &[host, header]), Some(403), "{header:?}");
        }
    }

    #[test]
    fn an_unknown_name_with_a_browsers_headers_is_told_the_address_to_use() {
        for host in [
            "pages.example.net:8082",
            "127.0.0.1.example.net:8082",
            "localhost.example.net",
            "host.docker.internal:8082",
            "localhost:8082@pages.example.net",
            "[::1].example.net",
            "[::1",
            "",
        ] {
            for header in [
                ("accept-encoding", "gzip, deflate"),
                // What a browser sends beside a Range header.
                ("accept-encoding", "identity"),
                ("accept-language", "en"),
            ] {
                let sent = [("host", host), ("user-agent", "curl/8.14.1"), header];
                assert_eq!(answer("/health", &sent), Some(421), "{sent:?}");
            }
        }
    }

    #[test]
    fn every_name_a_request_gives_counts() {
        let encoding = ("accept-encoding", "gzip, deflate");
        let local = ("host", "127.0.0.1:8082");
        let absolute = "http://pages.example.net:8082/health";
        assert_eq!(answer(absolute, &[local, encoding]), Some(421));
        assert_eq!(
            answer("http://127.0.0.1:8082/health", &[local, encoding]),
            None
        );
        assert_eq!(
            answer("/health", &[local, ("host", "pages.example.net")]),
            Some(421)
        );
    }

    /// The daemon reads a 403 and these words as a failed sign-in.
    #[test]
    fn a_refusal_does_not_read_as_a_failed_sign_in() {
        let (parts, ()) = hyper::Request::builder()
            .uri("/health")
            .header("host", "pages.example.net")
            .header("accept-language", "en")
            .body(())
            .unwrap()
            .into_parts();
        let (status, text) = refusal(&parts, "127.0.0.1").unwrap();
        assert_eq!(status, 421);
        assert!(
            text.contains("'pages.example.net'") && text.contains("IP address"),
            "{text}"
        );
        for words in ["log in", "unauthorized", "401"] {
            assert!(!text.to_lowercase().contains(words), "{text}");
            assert!(!PROGRAMS_ONLY.contains(words));
        }
    }
}
