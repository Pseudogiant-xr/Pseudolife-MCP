//! The requests behind [`super::folders`]: whether a bank answers, whether it
//! accepts a token, and the name it knows the token under. No request
//! follows a redirect, so a token reaches the address it is meant for only.
use super::folders::{Answer, Bank, Health};
use crate::bank_address::Address;
use crate::bank_store::TokenFor;
use crate::cli::hook_http::{self, Reply};
use serde_json::Value;
use std::time::Duration;

/// For one step of a request, and for all of it: an update that nobody
/// watches must end. Not measured; `update`'s own reads wait as long.
const STEP: Duration = Duration::from_secs(10);
const WHOLE: Duration = Duration::from_secs(20);

pub(in crate::cli) struct Http;

async fn within(request: impl Future<Output = Option<Reply>>) -> Option<(u16, Value)> {
    let reply = tokio::time::timeout(WHOLE, request).await.ok()??;
    let body = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
    Some((reply.status, body))
}

/// The address without the entry's own spelling.
fn plain(url: &str) -> Option<String> {
    Address::parse(url).ok().map(|url| url.to_string())
}

fn header(pair: &TokenFor) -> Vec<u8> {
    format!("Bearer {}", pair.token()).into_bytes()
}

impl Bank for Http {
    async fn health(&self, url: &str) -> Option<Health> {
        let url = plain(url)?;
        let (status, body) = within(hook_http::get(&url, "/health", None, STEP, false)).await?;
        ((200..300).contains(&status) && body["status"].is_string()).then(|| Health {
            auth: body["auth"] == true,
            bank: body["bank"].as_str().map(str::to_owned),
        })
    }

    async fn accepts(&self, pair: &TokenFor) -> Answer {
        let Some(url) = plain(pair.url()) else {
            return Answer::Unclear;
        };
        let bearer = header(pair);
        let request = hook_http::get(&url, "/api/facts?limit=1", Some(&bearer), STEP, false);
        match within(request).await {
            Some((200..300, body)) if body["entries"].is_array() && body["error"].is_null() => {
                Answer::Accepted
            }
            // A 403 is a proxy's or an origin rule's word, not the token's.
            Some((401, _)) => Answer::Refused,
            _ => Answer::Unclear,
        }
    }

    async fn principal(&self, pair: &TokenFor) -> Option<String> {
        let url = plain(pair.url())?;
        let bearer = header(pair);
        let request = hook_http::post_json(
            &url,
            "/api/coordination/context",
            Some(&bearer),
            b"{}",
            STEP,
        );
        let (status, body) = within(request).await?;
        (200..300)
            .contains(&status)
            .then(|| body["principal"].as_str().map(str::to_owned))
            .flatten()
            // It is printed, and a bank can send any text.
            .filter(|name| crate::cli::pairing::valid_principal_name(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    /// A bank that gives every request the same answer.
    fn answers(status: &str, body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let status = status.to_owned();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 2 {
                    line.clear();
                }
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        url
    }

    #[tokio::test]
    async fn only_the_banks_own_word_accepts_or_refuses_a_token() {
        let list = r#"{"entries": []}"#;
        for (status, body, answer) in [
            ("200 OK", list, Answer::Accepted),
            ("401 Unauthorized", "{}", Answer::Refused),
            ("403 Forbidden", "{}", Answer::Unclear),
            ("302 Found\r\nlocation: /elsewhere", "", Answer::Unclear),
            ("200 OK", "<html>", Answer::Unclear),
            (
                "200 OK",
                r#"{"entries": [], "error": "x"}"#,
                Answer::Unclear,
            ),
            ("503 Service Unavailable", "{}", Answer::Unclear),
        ] {
            let url = answers(status, body);
            let pair = crate::bank_store::given(&url, "synthetic");
            assert_eq!(Http.accepts(&pair).await, answer, "{status} {body}");
            assert_eq!(Http.principal(&pair).await, None);
            assert_eq!(Http.health(&url).await, None, "{status} {body}");
        }
        for (body, name) in [
            (r#"{"principal": "laptop"}"#, Some("laptop")),
            (r#"{"principal": "\u001b[2J"}"#, None),
            (r#"{"principal": ""}"#, None),
        ] {
            let pair = crate::bank_store::given(&answers("200 OK", body), "synthetic");
            assert_eq!(Http.principal(&pair).await.as_deref(), name, "{body}");
        }
        let url = answers("200 OK", r#"{"status": "ok", "auth": true, "bank": "0a"}"#);
        let health = Http.health(&url).await.unwrap();
        assert!(health.auth && health.bank.as_deref() == Some("0a"));
    }
}
