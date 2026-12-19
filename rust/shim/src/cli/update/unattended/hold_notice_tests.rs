//! The attended-hold notice on a host still running the retired Python
//! daemon names one command, the one that makes the move (issue #2064).

use super::*;

#[test]
fn python_host_hold_names_one_command() {
    assert_eq!(
        attended_notice(
            Some("0.26.0"),
            super::super::release::PYTHON_RETIRED_HOLD,
            false
        ),
        "Pseudolife-MCP: release 0.26.0 needs an attended update. The Python daemon is retired, and this host still runs it. The installed daemon stays in place. Run `pseudolife-mcp update --engine rust --tag 0.26.0`. Releases published after 1 February 2027 may stop upgrading hosts in this state directly, in which case you would need to upgrade to release 0.30.0 first."
    );
}

#[test]
fn python_host_hold_without_a_plain_release_names_the_untagged_command() {
    for target in [None, Some("0.26.0-rc1")] {
        let text = attended_notice(target, super::super::release::PYTHON_RETIRED_HOLD, false);
        assert_eq!(
            text,
            "Pseudolife-MCP: this update needs an attended update. The Python daemon is retired, and this host still runs it. The installed daemon stays in place. Run `pseudolife-mcp update --engine rust`. Releases published after 1 February 2027 may stop upgrading hosts in this state directly, in which case you would need to upgrade to release 0.30.0 first."
        );
        assert_eq!(text.matches("pseudolife-mcp update").count(), 1, "{text}");
    }
}
