//! Where Tailscale passes other computers on to the bank here: the address
//! of `expose` and the one of the Console. Without the bank they lead
//! nowhere, and nothing else would ever take them back.
use super::Plan;
use crate::cli::expose;
use crate::cli::maintainer::setup;

const GROUP: &str = "Network";

pub(super) fn add(plan: &mut Plan<'_>) {
    let port = expose::DEFAULT_PORT;
    let mixed = |plan: &mut Plan<'_>, option: String| {
        plan.stays(
            GROUP,
            format!(
                "what Tailscale serves with {option} (you have set more there than Pseudolife did). To take all of it back: tailscale serve {option} off"
            ),
        );
    };
    match expose::forward() {
        Ok(None) => {}
        Ok(Some(true)) => plan.step(
            GROUP,
            format!("the bank's address for your other computers (Tailscale, port {port})"),
            expose::remove_forward,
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
        if ours {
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
