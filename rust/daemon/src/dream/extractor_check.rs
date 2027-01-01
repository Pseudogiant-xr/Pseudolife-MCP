//! Whether the extractor that a dream would use now answers, asked for
//! `pseudolife-mcp doctor`. The stall record knows a dead extractor only
//! after dreams failed on it, and a new bank has nothing to dream about yet,
//! so this check asks the endpoint itself. It reads the settings, changes no
//! state, and neither opens nor closes a stall.
use super::super::stall_text::{self, cause};
use super::*;

/// The endpoint a dream would use answers its health check.
pub const ANSWERS: &str = "answers";
/// The primary does not, and the fallback does, so dreams go on.
pub const FALLBACK: &str = "fallback";
/// No dream can reach a model.
pub const UNREACHABLE: &str = "unreachable";
/// An answer came that a health check cannot judge (an error page, a refused
/// key): some servers serve the model and refuse the check.
pub const UNCLEAR: &str = "unclear";
/// The settings leave no extractor that a dream could use.
pub const NONE: &str = "none";
/// Dreaming is off.
pub const DISABLED: &str = "disabled";

/// Between the two tries of one endpoint.
const RETRY_DELAY: f64 = 0.5;

/// `{"state", "line"}`: one of the states above, and the cause with its one
/// fix where something is wrong (else null). `dreaming`: a dream is running.
pub async fn check(cfg: &DreamConfig, dreaming: bool) -> Value {
    check_with(cfg, dreaming, RETRY_DELAY, &process_env).await
}

/// Whether this failure means that no dream can use the endpoint. A server
/// busy with a dream may answer its health check late.
fn dead(found: &ProbeCause, dreaming: bool) -> bool {
    match found.cause {
        cause::CONNECTION_REFUSED | cause::UNRESOLVED | cause::UNREACHABLE | cause::SIGNED_OUT => {
            true
        }
        cause::TIMEOUT => !dreaming,
        _ => false,
    }
}

/// The stall wording for what the check found.
fn line(found: &ProbeCause, url: &str, reason: &str, fallback_endpoint: bool) -> String {
    let mut record = Map::new();
    record.insert("reason".into(), json!(reason));
    record.insert("cause".into(), json!(found.cause));
    record.insert(
        "last_error".into(),
        json!(format!("primary {}", found.error)),
    );
    if let Some(url) = stall_text::safe_url(url) {
        record.insert("endpoint".into(), json!(url));
    }
    if let Some(provider) = &found.provider {
        record.insert("provider".into(), json!(provider));
        record.insert("shim_user".into(), json!(found.shim_user));
        record.insert("shim_host".into(), json!(shim_host(Some(url))));
    }
    if fallback_endpoint {
        record.insert(stall_text::ENDPOINT_ROLE.into(), json!("fallback"));
    }
    stall_text::check_line(&record)
}

pub(super) async fn check_with(
    cfg: &DreamConfig,
    dreaming: bool,
    retry_delay: f64,
    env: &(dyn Fn(&str) -> Option<String> + Sync),
) -> Value {
    let answer = |state: &str, line: Option<String>| json!({"state": state, "line": line});
    if !cfg.enabled {
        return answer(DISABLED, None);
    }
    let r = resolve_endpoints_with(cfg, env);
    let keys = extractor_keys_with(cfg, env);
    let primary = r
        .primary_url
        .as_deref()
        .filter(|_| r.has_primary() && r.mode != "fallback");
    let fallback = r
        .fallback_url
        .as_deref()
        .filter(|_| r.has_fallback() && r.mode != "primary");
    let mut first = None;
    if let Some(url) = primary {
        let key = check_key_with(cfg, env);
        let Some(found) = probe_primary(url, retry_delay, key.as_deref(), &keys).await else {
            return answer(ANSWERS, None);
        };
        // An older Codex shim's check tests its own launch model, not the
        // one a dream asks for (`tests_a_retired_model`).
        let own_model = [cause::CLI_ERROR, cause::CODEX_REFUSED_SHIM_MODEL].contains(&found.cause);
        if fallback.is_none() || own_model {
            let state = if dead(&found, dreaming) {
                UNREACHABLE
            } else {
                UNCLEAR
            };
            return answer(state, Some(line(&found, url, found.reason, false)));
        }
        first = Some((found, url));
    }
    let Some(url) = fallback else {
        return answer(
            NONE,
            r.missing().map(|cause| missing_setting_line(&r, cause)),
        );
    };
    let key = fallback_key_with(cfg, env);
    let second = probe_primary(url, retry_delay, key.as_deref(), &keys).await;
    match (first, second) {
        (None, None) => answer(ANSWERS, None),
        (Some((found, primary)), None) => answer(
            FALLBACK,
            Some(line(&found, primary, "served_by_fallback", false)),
        ),
        (first, Some(found)) => {
            // A dream never dials a fallback whose host does not resolve: it
            // runs on the primary, so the primary decides. Read from the
            // fallback's own check, because `url_resolves` caches what it
            // finds, and the next dream would choose by that.
            let used = match &first {
                Some((primary, _)) if found.cause == cause::UNRESOLVED => primary,
                _ => &found,
            };
            let state = if dead(used, dreaming) {
                UNREACHABLE
            } else {
                UNCLEAR
            };
            let own = line(&found, url, found.reason, true);
            let text = match first {
                Some((found, primary)) => {
                    format!("{}. And {own}", line(&found, primary, found.reason, false))
                }
                None => own,
            };
            answer(state, Some(text))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    /// An endpoint that answers every request with `status` and `body`.
    fn endpoint(status: &'static str, body: &'static str) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut seen = Vec::new();
                let mut part = [0u8; 1024];
                while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut part) {
                        Ok(n) if n > 0 => seen.extend_from_slice(&part[..n]),
                        _ => break,
                    }
                }
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        url
    }

    /// An address nothing listens on, with a port that the system hands to no
    /// other test.
    fn closed() -> String {
        "http://127.0.0.1:1/v1".into()
    }
    /// A second one.
    const CLOSED_TOO: &str = "http://127.0.0.1:9/v1";

    async fn ask(cfg: &DreamConfig, dreaming: bool, vars: &[(&str, &str)]) -> (String, String) {
        let vars: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| (format!("PSEUDOLIFE_DREAM_{k}"), (*v).to_string()))
            .collect();
        let env = move |name: &str| vars.get(name).cloned();
        let out = check_with(cfg, dreaming, 0.0, &env).await;
        (
            out["state"].as_str().unwrap().to_owned(),
            out["line"].as_str().unwrap_or("").to_owned(),
        )
    }

    fn primary<'a>(url: &'a str, mode: &'a str) -> Vec<(&'a str, &'a str)> {
        vec![
            ("BASE_URL", url),
            ("MODEL", "extractor"),
            ("EXTRACTOR_MODE", mode),
        ]
    }

    fn with_fallback<'a>(url: &'a str, fallback: &'a str) -> Vec<(&'a str, &'a str)> {
        let mut vars = primary(url, "auto");
        vars.extend([("FALLBACK_BASE_URL", fallback), ("FALLBACK_MODEL", "small")]);
        vars
    }

    #[tokio::test]
    async fn a_sole_extractor_nothing_listens_for_is_unreachable_before_any_dream() {
        let cfg = DreamConfig::default();
        for mode in ["primary", "auto"] {
            let url = closed();
            let (state, line) = ask(&cfg, false, &primary(&url, mode)).await;
            assert_eq!(state, UNREACHABLE, "{mode}: {line}");
            assert!(line.contains("refused the connection"), "{line}");
            assert!(line.contains("start it"), "{line}");
        }
    }

    #[tokio::test]
    async fn an_answering_extractor_has_nothing_to_say() {
        let cfg = DreamConfig::default();
        let url = endpoint("200 OK", "{}");
        for mode in ["primary", "auto"] {
            let found = ask(&cfg, false, &primary(&url, mode)).await;
            assert_eq!(found, (ANSWERS.to_owned(), String::new()));
        }
    }

    #[tokio::test]
    async fn a_signed_out_cli_is_unreachable_and_names_the_sign_in() {
        let url = endpoint(
            "503 Service Unavailable",
            r#"{"status":"login_required","provider":"claude"}"#,
        );
        let (state, line) = ask(&DreamConfig::default(), false, &primary(&url, "primary")).await;
        assert_eq!(state, UNREACHABLE, "{line}");
        assert!(line.contains("claude auth login"), "{line}");
    }

    #[tokio::test]
    async fn an_error_page_or_a_refused_check_is_not_called_unreachable() {
        let cfg = DreamConfig::default();
        for status in [
            "500 Internal Server Error",
            "401 Unauthorized",
            "404 Not Found",
        ] {
            let url = endpoint(status, "{}");
            let (state, line) = ask(&cfg, false, &primary(&url, "primary")).await;
            assert_eq!(state, UNCLEAR, "{status}: {line}");
            assert!(!line.is_empty(), "{status}");
        }
    }

    #[test]
    fn a_late_answer_counts_only_while_no_dream_keeps_the_server_busy() {
        let late = ProbeCause::plain("extractor_unreachable", cause::TIMEOUT, "timed out".into());
        assert!(dead(&late, false));
        assert!(!dead(&late, true));
        let gone = ProbeCause::plain(
            "extractor_unreachable",
            cause::CONNECTION_REFUSED,
            "".into(),
        );
        assert!(dead(&gone, true));
    }

    #[tokio::test]
    async fn a_fallback_that_answers_keeps_dreams_going() {
        let cfg = DreamConfig::default();
        let (down, up) = (closed(), endpoint("200 OK", "{}"));
        let (state, line) = ask(&cfg, false, &with_fallback(&down, &up)).await;
        assert_eq!(state, FALLBACK, "{line}");
        assert!(line.contains("the fallback is serving"), "{line}");
        let (state, line) = ask(&cfg, false, &with_fallback(&down, CLOSED_TOO)).await;
        assert_eq!(state, UNREACHABLE, "{line}");
        assert!(line.contains("the fallback extractor"), "{line}");
        // Mode `primary` never uses the fallback.
        let mut only = with_fallback(&down, &up);
        only.retain(|(k, _)| *k != "EXTRACTOR_MODE");
        only.push(("EXTRACTOR_MODE", "primary"));
        assert_eq!(ask(&cfg, false, &only).await.0, UNREACHABLE);
        // Mode `fallback` never uses the primary.
        only.retain(|(k, _)| *k != "EXTRACTOR_MODE");
        only.push(("EXTRACTOR_MODE", "fallback"));
        assert_eq!(ask(&cfg, false, &only).await.0, ANSWERS);
    }

    /// A dream never dials a fallback whose host does not resolve; it runs
    /// on the primary, so only the primary decides.
    #[tokio::test]
    async fn a_fallback_that_does_not_resolve_leaves_the_primary_to_decide() {
        let cfg = DreamConfig::default();
        let nowhere = "http://extractor-check.invalid/v1";
        let cached = || {
            resolves_cache()
                .lock()
                .unwrap()
                .contains_key("extractor-check.invalid")
        };
        let refuses_the_check = endpoint("401 Unauthorized", "{}");
        let (state, line) = ask(&cfg, false, &with_fallback(&refuses_the_check, nowhere)).await;
        assert_eq!(state, UNCLEAR, "{line}");
        assert!(line.contains("the fallback extractor"), "{line}");
        let (state, line) = ask(&cfg, false, &with_fallback(&closed(), nowhere)).await;
        assert_eq!(state, UNREACHABLE, "{line}");
        // The check leaves nothing behind that the next dream would choose by.
        assert!(!cached());
        // One that resolves and refuses is what the dream would dial.
        let (state, line) = ask(&cfg, false, &with_fallback(&refuses_the_check, &closed())).await;
        assert_eq!(state, UNREACHABLE, "{line}");
    }

    #[tokio::test]
    async fn an_incomplete_extractor_names_the_missing_setting() {
        let cfg = DreamConfig::default();
        let url = closed();
        for (vars, want) in [
            (
                vec![("BASE_URL", url.as_str())],
                "the extractor has an address but no model name",
            ),
            (
                vec![
                    ("BASE_URL", url.as_str()),
                    ("MODEL", "m"),
                    ("EXTRACTOR_MODE", "fallback"),
                ],
                "the fallback extractor has no address",
            ),
            (
                vec![
                    ("FALLBACK_BASE_URL", url.as_str()),
                    ("FALLBACK_MODEL", "m"),
                    ("EXTRACTOR_MODE", "primary"),
                ],
                "the extractor has no address",
            ),
        ] {
            let (state, line) = ask(&cfg, false, &vars).await;
            assert_eq!(state, NONE, "{line}");
            assert!(line.starts_with(want), "{line}");
        }
    }

    #[tokio::test]
    async fn no_extractor_and_dreaming_off_are_choices() {
        let on = DreamConfig::default();
        let (state, line) = ask(&on, false, &[]).await;
        assert_eq!(state, NONE);
        assert!(line.contains("has no address"), "{line}");
        let off = DreamConfig {
            enabled: false,
            ..DreamConfig::default()
        };
        let url = closed();
        assert_eq!(
            ask(&off, false, &primary(&url, "primary")).await.0,
            DISABLED
        );
    }
}
