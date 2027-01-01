//! Where Tailscale passes other computers on to the bank here: the address
//! of `expose` and the one of the Console. Without the bank they lead
//! nowhere, and nothing else would ever take them back.
use super::Plan;
use crate::cli::expose;
use crate::cli::maintainer::setup;

const GROUP: &str = "Network";

/// `port`: where the bank answered on this computer, as far as it is known.
/// `goes`: the bank's programs go, and so its addresses do.
pub(super) fn add(plan: &mut Plan<'_>, port: Option<u16>, goes: bool) {
    let port = port.unwrap_or(expose::DEFAULT_PORT);
    let kept = |plan: &mut Plan<'_>, option: String, ours: bool| {
        let (more, it) = if ours {
            ("", "it")
        } else {
            (
                ", and you have set more there than Pseudolife did",
                "all of it",
            )
        };
        plan.stays(
            GROUP,
            format!(
                "what Tailscale serves with {option} (it leads to the bank, which stays{more}). To take {it} back: tailscale serve {option} off"
            ),
        );
    };
    let mixed = |plan: &mut Plan<'_>, option: String| {
        plan.stays(
            GROUP,
            format!(
                "what Tailscale serves with {option} (you have set more there than Pseudolife did). To take all of it back: tailscale serve {option} off"
            ),
        );
    };
    match expose::forward(port) {
        Ok(None) => {}
        Ok(Some(ours)) if !goes => kept(plan, format!("--tcp={port}"), ours),
        Ok(Some(true)) => plan.step(
            GROUP,
            format!("the bank's address for your other computers (Tailscale, port {port})"),
            move || expose::remove_forward(port),
        ),
        Ok(Some(false)) => mixed(plan, format!("--tcp={port}")),
        Err(why) => plan.stays(
            GROUP,
            format!(
                "what Tailscale may pass on to the bank ({why}). tailscale serve status shows it; to take it back: tailscale serve --tcp={port} off"
            ),
        ),
    }
    let serves = setup::console_serves(port).unwrap_or_else(|why| {
        plan.stays(
            GROUP,
            format!(
                "what Tailscale may pass on to the Console ({why}). tailscale serve status shows it; to take it back: tailscale serve --https=<port> off"
            ),
        );
        Vec::new()
    });
    for (https, ours) in serves {
        if !goes {
            kept(plan, format!("--https={https}"), ours);
        } else if ours {
            plan.step(
                GROUP,
                format!("the Console's address for your other computers (Tailscale, port {https})"),
                move || setup::remove_console_serve(https, port),
            );
        } else {
            mixed(plan, format!("--https={https}"));
        }
    }
}
