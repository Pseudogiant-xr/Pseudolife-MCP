use super::*;
use sha2::{Digest, Sha256};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::process::Stdio;
use std::time::Duration;

const FIRST: &str = "aaaaaaaa000000000000000000000001";
const SECOND: &str = "aaaaaaaa000000000000000000000002";

async fn restored() -> Bank {
    let b = Bank::new(bank_for_tests::CURRENT).await;
    fs::write(
        b.home.join("config.yaml"),
        "coordination:\n  enabled: false\n  allowed_principals: [alice, bob]\n",
    )
    .unwrap();
    b.sql(&format!(
        "INSERT INTO coordination_agents
         (agent_id,principal,credential_hash,created_at,last_activity,wake_enabled,attachment_id,lease_until)
         VALUES ('{FIRST}','alice','old',1,1,true,'attached',100), ('{SECOND}','guest','other',1,1,true,'peer',100);
         INSERT INTO coordination_messages
         (message_id,sender_agent_id,recipient_agent_id,sender_principal,text,request_id,
          fingerprint,recipient_sequence,created_at,expires_at)
         VALUES ('note','{FIRST}','{SECOND}','alice','keep me','request','copy',1,1,4000000000);
         INSERT INTO coordination_leases (name,holder_agent_id,holder_principal,expires_at)
         VALUES ('check','{FIRST}','alice',4000000000);
         INSERT INTO coordination_lease_waiters (name,agent_id,principal,ttl,enqueued_at)
         VALUES ('check','{SECOND}','guest',60,1);
         INSERT INTO principals (principal, board, created_at) VALUES ('guest',false,1)"
    )).await;
    b
}

fn recover(b: &Bank) -> Output {
    b.run(
        &[
            "coordination-recovery",
            "recover",
            "--config",
            "config.yaml",
            "--confirm-daemon-stopped",
            "--confirm-restore",
        ],
        0,
    )
}

fn rebind(b: &Bank, agent: &str, owner: &str, path: &str) -> Command {
    b.command(&[
        "coordination-recovery",
        "rebind",
        "--config",
        "config.yaml",
        "--confirm-daemon-stopped",
        "--agent",
        agent,
        "--principal",
        owner,
        "--bank-url",
        "http://localhost:8765",
        "--state",
        path,
    ])
}

async fn revoked(b: &Bank) {
    b.check(
        "SELECT count(*) = 2 AND bool_and(credential_hash IS NULL AND NOT wake_enabled
             AND attachment_id IS NULL AND lease_until IS NULL AND lifecycle = 'revoked')
             FROM coordination_agents",
    )
    .await;
    b.check(
        "SELECT holder_agent_id IS NULL AND expires_at IS NULL AND freed_at IS NOT NULL
             FROM coordination_leases WHERE name = 'check'",
    )
    .await;
    b.check("SELECT NOT EXISTS (SELECT FROM coordination_lease_waiters)")
        .await;
    b.check(
        "SELECT text = 'keep me' AND acknowledged_at IS NULL
             FROM coordination_messages WHERE message_id = 'note'",
    )
    .await;
}

/// restored-recover, restored-repeat-recover, restored-rebind. Recovery
/// preserves pending mail and the chain across retries and a new attachment.
#[tokio::test]
#[ignore = "database_tests.py with a disposable bank"]
async fn recovery_keeps_mail_and_audits_each_change() {
    let b = restored().await;
    for n in 1..=2 {
        recover(&b);
        revoked(&b).await;
        b.check(&format!(
            "SELECT count(*) = {n} AND bool_and(event = 'recover')
                          FROM coordination_events"
        ))
        .await;
    }
    bound(&b, FIRST, "alice").await;
    b.check(
        "SELECT event = 'rebind' AND seq = 3 FROM coordination_events ORDER BY seq DESC LIMIT 1",
    )
    .await;
    b.run(&["board-audit", "verify"], 0);
}

async fn bound(b: &Bank, agent: &str, owner: &str) {
    let result = rebind(b, agent, owner, "agent.json").output().unwrap();
    assert!(result.status.success());
    let file = b.home.join("agent.json");
    assert_eq!(file.metadata().unwrap().permissions().mode() & 0o077, 0);
    let state: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    assert_eq!(state["agent_id"], agent);
    assert_eq!(state["bank_url"], "http://localhost:8765");
    let credential = state["credential"].as_str().unwrap();
    assert!(!credential.is_empty());
    let hash = format!("{:x}", Sha256::digest(credential.as_bytes()));
    let row = b
        .session
        .client()
        .query_one(
            "SELECT credential_hash = $2 AND NOT wake_enabled AND lifecycle = 'registered'
         FROM coordination_agents WHERE agent_id = $1",
            &[&agent, &hash],
        )
        .await
        .unwrap();
    assert!(row.get::<_, bool>(0));
}

/// restored-old. A bank predating the audit table can still be recovered.
#[tokio::test]
#[ignore = "database_tests.py with a disposable bank"]
async fn recovery_works_before_the_audit_log() {
    let b = restored().await;
    b.sql("ALTER TABLE coordination_events RENAME TO unused_events")
        .await;
    let result = recover(&b);
    assert!(String::from_utf8_lossy(&result.stdout).contains("audit"));
    revoked(&b).await;
}

/// restored-unrevoked, restored-ambiguous, restored-owner-mismatch,
/// restored-invited-denied, restored-invited. Each refusal preserves the bank.
#[tokio::test]
#[ignore = "database_tests.py with a disposable bank"]
async fn rebind_needs_a_revoked_mailbox_and_its_admitted_owner() {
    let b = restored().await;
    let deny = |agent, owner, name| {
        let result = rebind(&b, agent, owner, name).output().unwrap();
        assert_eq!(result.status.code(), Some(1));
        let path = b.home.join(name);
        assert!(!path.exists() || path.metadata().unwrap().len() == 0);
        result
    };
    deny(FIRST, "alice", "active");
    b.check(
        "SELECT count(*) = 2 AND bool_and(credential_hash IN ('old','other')
             AND wake_enabled) FROM coordination_agents",
    )
    .await;
    b.check("SELECT NOT EXISTS (SELECT FROM coordination_events)")
        .await;
    recover(&b);
    let ambiguous = deny("aaaaaaaa", "alice", "ambiguous");
    assert!(String::from_utf8_lossy(&ambiguous.stderr).contains("longer prefix"));
    deny(FIRST, "bob", "mismatch");
    deny(SECOND, "guest", "disabled");
    revoked(&b).await;
    b.check("SELECT count(*) = 1 FROM coordination_events")
        .await;
    b.sql("UPDATE principals SET board = true WHERE principal = 'guest'")
        .await;
    bound(&b, SECOND, "guest").await;
}

/// restored-reservation-race. Hold the audit lock until the new credential
/// is staged, then replace the reservation before the file is published.
#[tokio::test]
#[ignore = "database_tests.py with a disposable bank"]
async fn a_changed_reservation_rolls_back_the_rebind() {
    let b = restored().await;
    recover(&b);
    b.sql("BEGIN; SELECT pg_advisory_xact_lock(hashtextextended('coordination-audit-chain',0))")
        .await;
    let mut child = rebind(&b, FIRST, "alice", "agent.json")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let ready =
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let row = b.session.client().query_one(
                "SELECT EXISTS (SELECT FROM pg_locks WHERE locktype='advisory' AND NOT granted
                 AND pg_backend_pid() = ANY(pg_blocking_pids(pid)))", &[]).await.unwrap();
                if row.get::<_, bool>(0) {
                    return true;
                }
                if child.try_wait().unwrap().is_some() {
                    return false;
                }
            }
        })
        .await
        .unwrap_or(false);
    let path = b.home.join("agent.json");
    if ready {
        fs::rename(&path, b.home.join("reserved")).unwrap();
        File::options()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
    }
    b.sql("ROLLBACK").await;
    let result = child.wait().unwrap();
    assert!(ready);
    assert_eq!(result.code(), Some(1));
    assert_eq!(path.metadata().unwrap().len(), 0);
    revoked(&b).await;
    b.check("SELECT count(*) = 1 FROM coordination_events")
        .await;
}
