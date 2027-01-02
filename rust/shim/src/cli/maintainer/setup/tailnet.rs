//! Tailscale HTTPS ownership checks and rollback of this command's serve.
use super::{Args, Error, Result, SETUP, system};
use serde_json::{Value, json};
use std::{ffi::OsString, path::PathBuf};

pub(super) struct Tailnet {
    pub binary: PathBuf,
    pub dns: String,
    pub certs: Vec<String>,
}
async fn call(binary: &std::path::Path, args: &[&str]) -> system::Output {
    let mut command = vec![binary.as_os_str().to_owned()];
    command.extend(args.iter().map(OsString::from));
    system::run(&command, 30).await
}
pub(super) async fn detect() -> Result<Option<Tailnet>> {
    let Some(binary) = system::tailscale()? else {
        return Ok(None);
    };
    let output = call(&binary, &["status", "--json"]).await;
    let value: Value = serde_json::from_str(&output.out).unwrap_or(Value::Null);
    if !value.is_object() {
        return Err(Error::refused(format!(
            "tailscale is not running ({}): start Tailscale and run `tailscale up`; or pass --local to use http://localhost on this machine only",
            output.detail()
        )));
    }
    if value["BackendState"] != "Running" {
        return Err(Error::refused(format!(
            "tailscale reports BackendState {}, not 'Running': run `tailscale up` (and log in) first; or pass --local to use http://localhost on this machine only",
            value["BackendState"]
                .as_str()
                .map(super::python_repr)
                .unwrap_or_else(|| "None".into())
        )));
    }
    let dns = value["Self"]["DNSName"]
        .as_str()
        .unwrap_or("")
        .trim_end_matches('.')
        .to_lowercase();
    let certs = value["CertDomains"]
        .as_array()
        .map(|v| {
            v.iter()
                .filter_map(|v| v.as_str())
                .map(|v| v.trim_end_matches('.').to_lowercase())
                .collect()
        })
        .unwrap_or_default();
    Ok(Some(Tailnet { binary, dns, certs }))
}
pub(super) fn choose(args: &Args, ts: Option<&Tailnet>) -> Result<(String, String)> {
    if args.local || ts.is_none() {
        return Ok((
            "localhost".into(),
            format!(
                "http://localhost{}",
                if args.port == 80 {
                    String::new()
                } else {
                    format!(":{}", args.port)
                }
            ),
        ));
    }
    let ts = ts.unwrap();
    if ts.dns.is_empty() {
        return Err(Error::refused(
            "tailscale reports no DNS name for this host; pass --local to use http://localhost on this machine only",
        ));
    }
    if !ts.certs.contains(&ts.dns) {
        return Err(Error::refused(format!(
            "HTTPS certificates are off for this tailnet, so the Console cannot be served over HTTPS here: turn them on in the Tailscale admin console (DNS, HTTPS Certificates) and run this again, or pass --local to use http://localhost:{} on this machine only",
            args.port
        )));
    }
    Ok((
        ts.dns.clone(),
        format!(
            "https://{}{}",
            ts.dns,
            if args.https_port == 443 {
                String::new()
            } else {
                format!(":{}", args.https_port)
            }
        ),
    ))
}
pub(super) async fn configuration(ts: &Tailnet) -> Result<Value> {
    let output = call(&ts.binary, &["serve", "status", "--json"]).await;
    if output.code != 0 {
        return Err(Error::refused(format!(
            "could not read `tailscale serve status --json` ({})",
            output.detail()
        )));
    }
    if output.out.trim().is_empty() || output.out.trim() == "null" {
        return Ok(json!({}));
    }
    let value: Value = serde_json::from_str(&output.out).map_err(|_| {
        Error::refused("`tailscale serve status --json` printed something that is not JSON")
    })?;
    if !value.is_object() {
        return Err(Error::refused(
            "`tailscale serve status --json` printed an unexpected shape",
        ));
    }
    Ok(value)
}
pub(super) fn state(
    config: &Value,
    https: u16,
    dns: &str,
    port: u16,
) -> (&'static str, Option<String>) {
    let key = https.to_string();
    if config["AllowFunnel"].as_object().is_some_and(|m| {
        m.iter()
            .any(|(k, v)| k.ends_with(&format!(":{https}")) && truthy(v))
    }) {
        return (
            "foreign",
            Some(format!("Funnel (public internet) on port {https}")),
        );
    }
    let tcp = &config["TCP"][&key];
    let site = &config["Web"][format!("{dns}:{https}")];
    if tcp.is_null() && site.is_null() {
        if config["Foreground"]
            .as_object()
            .is_some_and(|m| m.values().any(|v| !v["TCP"][&key].is_null()))
        {
            return ("foreign", Some("a foreground serve".into()));
        }
        return ("none", None);
    }
    let handlers = &site["Handlers"];
    let proxy = handlers["/"]["Proxy"].as_str();
    let wanted = [
        format!("http://127.0.0.1:{port}"),
        format!("http://localhost:{port}"),
        format!("127.0.0.1:{port}"),
    ];
    if tcp.is_object()
        && truthy(&tcp["HTTPS"])
        && proxy.is_some_and(|v| wanted.iter().any(|w| w == v))
        && handlers
            .as_object()
            .is_some_and(|m| m.len() == 1 && m.contains_key("/"))
    {
        return ("ours", None);
    }
    if let Some(proxy) = proxy.filter(|v| !v.is_empty()) {
        return ("foreign", Some(format!("HTTPS proxying to {proxy}")));
    }
    let mut desc = Vec::new();
    if truthy(&tcp["TCPForward"]) {
        desc.push(format!(
            "a TCP forward to {}",
            tcp["TCPForward"].as_str().unwrap_or("")
        ));
    }
    if truthy(&tcp["TerminateTLS"]) {
        desc.push(format!(
            "TLS terminated for {}",
            tcp["TerminateTLS"].as_str().unwrap_or("")
        ));
    }
    if truthy(&tcp["HTTPS"]) {
        desc.push("HTTPS".into());
    }
    if truthy(&tcp["HTTP"]) {
        desc.push("HTTP".into());
    }
    if truthy(&tcp["ProxyProtocol"]) {
        desc.push(format!("PROXY protocol v{}", tcp["ProxyProtocol"]));
    }
    let detail = if tcp.is_null() {
        "another web serve".into()
    } else if !tcp.is_object() {
        "an unreadable handler".into()
    } else if desc.is_empty() {
        "a handler of an unknown kind".into()
    } else {
        desc.join(", ")
    };
    ("foreign", Some(detail))
}
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(v) => *v,
        Value::String(v) => !v.is_empty(),
        Value::Array(v) => !v.is_empty(),
        Value::Object(v) => !v.is_empty(),
        Value::Number(v) => v.as_f64() != Some(0.0),
    }
}
/// The HTTPS ports of this computer's tailnet name that lead to `port`: with
/// `true` as this command set them up, with `false` where the user has set
/// something else on them, too.
fn served(config: &Value, port: u16) -> Vec<(u16, bool)> {
    config["Web"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(address, site)| {
            let (dns, https) = address.rsplit_once(':')?;
            let https = https.parse().ok()?;
            let ours = state(config, https, dns, port).0 == "ours";
            let leads_here = site["Handlers"]["/"]["Proxy"] == format!("http://127.0.0.1:{port}");
            (ours || leads_here).then_some((https, ours))
        })
        .collect()
}
async fn serves_here(port: u16) -> Result<Option<(Tailnet, Vec<(u16, bool)>)>> {
    let Some(binary) = system::tailscale()? else {
        return Ok(None);
    };
    let ts = Tailnet {
        binary,
        dns: String::new(),
        certs: Vec::new(),
    };
    let ports = served(&configuration(&ts).await?, port);
    Ok(Some((ts, ports)))
}
fn blocking<T>(work: impl Future<Output = Result<T>>) -> std::result::Result<T, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?
        .block_on(work)
        .map_err(|error| error.to_string())
}
/// Where Tailscale serves the Console on this computer's `port` ([`served`]).
pub(crate) fn console_serves(port: u16) -> std::result::Result<Vec<(u16, bool)>, String> {
    Ok(blocking(serves_here(port))?.map_or_else(Vec::new, |(_, ports)| ports))
}
/// Takes the serve on port `https` back off when it still is this command's.
pub(crate) fn remove_console_serve(https: u16, port: u16) -> std::result::Result<(), String> {
    blocking(async {
        let Some((ts, ports)) = serves_here(port).await? else {
            return Ok(());
        };
        if !ports.contains(&(https, true)) {
            return Ok(());
        }
        let option = format!("--https={https}");
        let output = call(&ts.binary, &["serve", &option, "off"]).await;
        let left = served(&configuration(&ts).await?, port);
        if !left.contains(&(https, true)) {
            return Ok(());
        }
        Err(Error::refused(if refused_for_this_user(&output) {
            format!(
                "tailscale refused the change for this user ({}): {}",
                output.detail(),
                permission_fix(std::env::consts::OS)
            )
        } else {
            format!(
                "tailscale did not take the Console's address back ({}). Run `tailscale serve --https={https} off` yourself to see why",
                output.detail()
            )
        }))
    })
}
pub(super) async fn off(ts: &Tailnet, https: u16) -> bool {
    call(&ts.binary, &["serve", &format!("--https={https}"), "off"])
        .await
        .code
        == 0
}
/// The fix for a user Tailscale does not let change its serve config, by OS.
/// Forwarding a port needs neither root nor an Administrator console
/// (Tailscale's Serve documentation, "Limitations"); what it needs is a user
/// Tailscale trusts. On Linux that is its operator, a grant made once with
/// one privileged command; on Windows and macOS it is the account that owns
/// the Tailscale configuration, and there is no grant to give another one.
/// The one wording for `maintainer setup` and `expose` (which calls it as
/// [`super::tailscale_permission_fix`]), keyed by `std::env::consts::OS` so
/// either platform's text is testable anywhere.
pub(crate) fn permission_fix(os: &str) -> &'static str {
    match os {
        "windows" => {
            "run it as the Windows user that owns this device's Tailscale configuration (the one signed in to the Tailscale app, or the one that turned on unattended mode)"
        }
        "macos" => "run it as the macOS user logged in to the Tailscale app",
        _ => {
            "make this user Tailscale's operator once with `sudo tailscale set --operator=$USER` (the one privileged step; after it this user changes serves without sudo)"
        }
    }
}
/// Wordings of a refused change. "must be root/admin" is matched only so a
/// refusal worded that way is still recognised as a permission one: it
/// appears in the line only as Tailscale's own quoted detail, and the fix
/// given after it names no root step, because forwarding a port needs none
/// (see [`permission_fix`]).
fn refused_for_this_user(output: &system::Output) -> bool {
    let permission = regex::Regex::new(
        r"(?i)access denied|permission denied|not permitted|--operator\b|unauthori[sz]ed|must be (?:root|admin)",
    )
    .unwrap();
    output.code != 0 && permission.is_match(&output.err)
}
pub(super) async fn serve(ts: &Tailnet, https: u16, port: u16) -> Result<()> {
    let output = call(
        &ts.binary,
        &[
            "serve",
            "--bg",
            &format!("--https={https}"),
            &format!("http://127.0.0.1:{port}"),
        ],
    )
    .await;
    if refused_for_this_user(&output) {
        return Err(Error::refused(format!(
            "tailscale refused the change for this user ({}): {}",
            output.detail(),
            permission_fix(std::env::consts::OS)
        )));
    }
    let after=configuration(ts).await.map_err(|e|Error::new(format!("the serve command ran but its result could not be read ({e}): check `tailscale serve status`"),5))?;
    let (after, _) = state(&after, https, &ts.dns, port);
    if output.code == 0 && after == "ours" {
        println!(
            "served: https://{}{} -> http://127.0.0.1:{port}",
            ts.dns,
            if https == 443 {
                String::new()
            } else {
                format!(":{https}")
            }
        );
        return Ok(());
    }
    let undone = if after == "none" {
        "nothing to undo".into()
    } else if off(ts, https).await {
        "undone".into()
    } else {
        format!("the undo failed: run `tailscale serve --https={https} off` yourself")
    };
    let mut reason = if output.err.trim().is_empty() && output.code == 0 {
        "the serve status does not show it".into()
    } else {
        output.detail()
    };
    if let Some(link) = regex::Regex::new(r"https://login\.tailscale\.com/\S+")
        .unwrap()
        .find(&output.out)
    {
        reason.push_str(&format!(
            "; Serve may be off for this tailnet: turn it on at {}, then run `{SETUP}` again",
            link.as_str()
        ));
    }
    Err(Error::new(
        format!("the HTTPS serve did not take ({reason}); {undone}"),
        5,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_refused_serve_names_the_least_privilege_fix_and_never_root() {
        let linux = permission_fix("linux");
        assert!(
            linux.contains("`sudo tailscale set --operator=$USER`"),
            "{linux}"
        );
        assert!(linux.contains("once"), "{linux}");
        for os in ["linux", "windows", "macos", "freebsd"] {
            let fix = permission_fix(os).to_lowercase();
            for word in ["as root", "elevated", "administrator"] {
                assert!(!fix.contains(word), "{os}: {fix}");
            }
        }
        assert!(permission_fix("windows").contains("owns this device's Tailscale configuration"));
        assert!(permission_fix("macos").contains("logged in to the Tailscale app"));
    }
    #[test]
    fn foreign_serves_and_public_funnel_are_never_owned() {
        let ours = json!({"TCP":{"8443":{"HTTPS":true}},"Web":{"node.invalid:8443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:8765"}}}}});
        assert_eq!(state(&ours, 8443, "node.invalid", 8765).0, "ours");
        let mut foreign = ours.clone();
        foreign["AllowFunnel"] = json!({"node.invalid:8443":true});
        assert_eq!(state(&foreign, 8443, "node.invalid", 8765).0, "foreign");
        let mut foreign = ours;
        foreign["Web"]["node.invalid:8443"]["Handlers"]["/other"] = json!({"Text":"unrelated"});
        assert_eq!(state(&foreign, 8443, "node.invalid", 8765).0, "foreign");
        assert_eq!(
            state(
                &json!({"Foreground":{"session":{"TCP":{"8443":{"HTTPS":true}}}}}),
                8443,
                "node.invalid",
                8765
            )
            .0,
            "foreign"
        );
        assert_eq!(state(&json!({}), 8443, "node.invalid", 8765).0, "none");
    }
    #[test]
    fn a_serve_that_leads_to_the_console_is_found_by_where_it_leads() {
        let site = |proxy: &str| json!({"Handlers":{"/":{"Proxy":proxy}}});
        let mut config = json!({
            "TCP": {"443":{"HTTPS":true}, "8443":{"HTTPS":true}, "9443":{"HTTPS":true}},
            "Web": {
                "node.invalid:443": site("http://127.0.0.1:3000"),
                "node.invalid:8443": site("http://127.0.0.1:8765"),
                "node.invalid:9443": site("http://127.0.0.1:8765"),
            },
        });
        config["Web"]["node.invalid:9443"]["Handlers"]["/mine"] = json!({"Text":"mine"});
        assert_eq!(served(&config, 8765), [(8443, true), (9443, false)]);
        assert!(served(&json!({}), 8765).is_empty());
    }
}
