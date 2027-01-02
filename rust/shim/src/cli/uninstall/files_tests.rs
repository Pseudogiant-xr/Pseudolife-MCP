use super::*;

#[test]
fn what_holds_memory_and_what_nobody_knows_stays() {
    for name in [
        "backups",
        "documents",
        "embedded_pg",
        "moves",
        "ownership-repair",
    ] {
        assert_eq!(item(name), Item::Bank, "{name}");
    }
    for name in [
        "compose",
        "update-engine",
        "extractor-move",
        "backup-job.json",
        "backup-job.lock",
        "keep-volumes.off",
    ] {
        assert_eq!(item(name), Item::Stack, "{name}");
    }
    assert_eq!(item("kept-bank"), Item::Kept);
    for name in [
        "notes.txt",
        "token",
        "backups.old",
        "test-pg.env",
        "clients.log",
    ] {
        assert_eq!(item(name), Item::Unknown, "{name}");
    }
    for name in ["shared.token", "claude-code.token", "banks", "agent-state"] {
        assert_eq!(item(name), Item::Login, "{name}");
    }
    for name in [
        "extractor-shims.env",
        "digests",
        "client-update.0.34.0.incomplete",
    ] {
        assert_eq!(item(name), Item::Working, "{name}");
    }
}

#[test]
fn a_container_is_ours_also_after_an_update_that_was_cut_off() {
    for line in [
        "pseudolife-mcp-daemon\t\t",
        "0123456789ab_pseudolife-mcp-postgres\tother\tdb",
        "renamed\tpseudolife-mcp\tpseudolife-daemon",
        "pseudolife-mcp-keep-volumes-2\tpseudolife-mcp\t\tKeeps the volumes",
    ] {
        assert!(ours(line).is_some(), "{line}");
    }
    for line in [
        "pseudolife-mcp-daemon-2\t\t",
        "my_pseudolife-mcp-daemon\tmine\tweb",
        "web\tpseudolife-mcp\tweb\t",
        "web\tmine\tpseudolife-daemon",
    ] {
        assert!(ours(line).is_none(), "{line}");
    }
}
