//! Mail between sessions: whom a message reaches, what a refused call leaves
//! behind, and how a mailbox is read, waited on, delivered, acknowledged and
//! looked back on. Together these tests take over the harness scenario
//! `mail` (#2547), 71 calls recorded from the deleted Python daemon
//! (`rust/daemon/harness/board/scenarios.py` at `b6c7355aa`). Run through
//! `python -m board.boundary --mail`.
//!
//! What must happen comes from `docs/guide/configuration.md` (sending under
//! "An active task should use", "Initial limits" and what follows it, the
//! table of `wake.decision`, "Secret-shaped text", "Audit log"), the board
//! section of `rust/daemon/spec.md` (BT2, BD1, BD2, BD5, BH1, BH2, BA1 to
//! BA3, BS1, BS4, BS6), CHANGELOG.md (above all "Receive and acknowledge
//! board mail in one call") and two designs:
//! `docs/specs/2026-12-09-board-wake-across-hosts.md` for the minute an
//! attachment lasts, and
//! `docs/superpowers/specs/2026-10-02-maintainer-wake-design.md` for
//! `recipient_reserved`.
//!
//! Some names stand in none of them, only in the recording and the code: the
//! refusals `invalid_reply`, `invalid_urgent`, `invalid_ack`,
//! `invalid_recipient`, `message_not_pending`, `attempts_exhausted` and
//! `stale_attachment`, `wake_disabled` as the refusal of an attempt, the
//! states `queued` and `attempted` of a receipt, and the fields
//! `acknowledged_at`, `recipient_sequence` and `sender_label`. A client goes
//! by these names, so the tests hold them too. So do three expectations: a
//! second report of an attempt under one attachment neither counts nor is
//! logged, a second acknowledgement answers with the first receipt, and the
//! note of a receive that acknowledges says that the mail is marked read.
//!
//! Refusals and waits go through the HTTP route, as a client makes them;
//! the calls that must succeed go through `dispatch`.

use super::*;
use crate::board::canon::{self, AuditRow};
use std::time::Duration;

/// The id each session attaches under, and the project A and B share.
const ADAPTER: &str = "adapter";
const PROJECT: &str = "mail-one";
/// An id no message or session has.
const UNKNOWN: &str = "0123456789abcdef0123456789abcdef";

/// A writes to B, of its own project and open to live delivery, and to C, of
/// another project and not. Each has a bearer of its own; B and C are
/// attached.
struct Room {
    f: Fixture,
    a: Session,
    b: Session,
    /// A second session of B's bearer, in B's project and not attached. What
    /// is B's alone must be closed to it as well.
    twin: Session,
    c: Session,
    /// B's and C's attachment generations.
    b_at: i64,
    c_at: i64,
}

impl Room {
    async fn new(configure: impl FnOnce(&mut CoordinationConfig)) -> Self {
        let f = Fixture::new(|c| {
            c.allowed_principals
                .extend(["alice".to_string(), "bob".to_string()]);
            configure(c);
        })
        .await;
        // A send to `all` would also reach what earlier tests left attached.
        f.sql(
            "UPDATE coordination_agents SET attachment_id=NULL,lease_until=NULL",
            &[],
        )
        .await;
        let a = f.session("writer", PROJECT, json!({})).await;
        let b = f.session_of("alice", "reader", PROJECT, json!({})).await;
        let twin = f.session_of("alice", "twin", PROJECT, json!({})).await;
        let c = f.session_of("bob", "visitor", "mail-two", json!({})).await;
        let b_at = f.join(&b, true).await;
        let c_at = f.join(&c, false).await;
        Self {
            f,
            a,
            b,
            twin,
            c,
            b_at,
            c_at,
        }
    }

    /// A plain message, with a request id of its own: its id.
    async fn note(&self, from: &Session, to: &Session, text: &str) -> String {
        let sent = self.f.sent(from, json!({"to": to.id, "text": text})).await;
        id(&sent)
    }
}

impl Fixture {
    /// Attach `s`, open to live delivery or not: its generation.
    async fn join(&self, s: &Session, wake_enabled: bool) -> i64 {
        self.call(
            s,
            "attach",
            json!({"attachment_id": ADAPTER, "wake_enabled": wake_enabled}),
        )
        .await["generation"]
            .as_i64()
            .unwrap()
    }

    /// Send `params` with a request id of its own: the answer.
    async fn sent(&self, from: &Session, mut params: Value) -> Value {
        params["request_id"] = json!(uuid::Uuid::new_v4().simple().to_string());
        self.call(from, "send", params).await
    }

    /// `action` over HTTP: the status and the answer.
    async fn post(&self, s: &Session, action: &str, params: &Value) -> (u16, Value) {
        let path = format!("/api/coordination/{action}");
        self.request("POST", &path, s.principal, &s.headers, Some(params))
            .await
    }

    /// `action` is refused as `code` with each of `says` in its detail, and
    /// no row in [`Fixture::rows`] changes. The answer. The daemon's own
    /// clean-up (BD4, at most once a minute) ran when the sessions registered.
    async fn declined(
        &self,
        s: &Session,
        action: &str,
        params: Value,
        code: &str,
        says: &[&str],
    ) -> Value {
        let before = self.rows().await;
        let (status, answer) = self.post(s, action, &params).await;
        assert_eq!(status, 400, "{action} {params}: {answer}");
        assert_eq!(answer["error"], code, "{action} {params}: {answer}");
        let detail = answer["detail"].as_str().unwrap_or_default();
        for word in says {
            assert!(detail.contains(word), "{action} {params}: {answer}");
        }
        assert_eq!(
            self.rows().await,
            before,
            "{action} {params}: a refused call changed rows"
        );
        answer
    }
}

fn id(message: &Value) -> String {
    message["message_id"].as_str().unwrap().to_string()
}

fn ids(messages: &Value) -> Vec<String> {
    messages.as_array().unwrap().iter().map(id).collect()
}

fn texts(messages: &[Value]) -> Vec<&str> {
    messages
        .iter()
        .map(|m| m["text"].as_str().unwrap())
        .collect()
}

/// A direct message is queued for a day in the mailbox it names, whether by
/// a full id or by the start of one, and a retried send adds nothing.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn a_direct_message_is_kept_once_for_its_recipient() {
    let r = Room::new(|_| {}).await;
    let request = json!({"to": r.b.id, "text": "please review", "request_id": "first"});
    let before = now();
    let sent = r.f.call(&r.a, "send", request.clone()).await;
    assert_eq!(sent["recipient_agent_id"], json!(r.b.id));
    assert_eq!(sent["state"], "queued");
    assert_eq!(sent["acknowledged_at"], Value::Null);
    assert_eq!(sent["path"], "live", "B is open to live delivery: {sent}");
    assert_eq!(wake(&sent["wake"]), ("hinted", "active"), "{sent}");
    let created = sent["created_at"].as_f64().unwrap();
    assert!((before..=now()).contains(&created), "{sent}");
    assert_eq!(sent["expires_at"].as_f64().unwrap(), created + DAY);

    assert_eq!(r.f.call(&r.a, "send", request).await, sent, "a retry");
    for changed in [
        json!({"to": r.b.id, "text": "something else", "request_id": "first"}),
        json!({"to": r.c.id, "text": "please review", "request_id": "first"}),
    ] {
        r.f.declined(&r.a, "send", changed, "request_conflict", &[])
            .await;
    }

    let by_prefix = json!({"to": &r.b.id[..8], "text": "second note"});
    let second = r.f.sent(&r.a, by_prefix).await;
    assert_eq!(second["recipient_agent_id"], json!(r.b.id));
    let elsewhere = json!({"to": r.c.id, "text": "to another project", "urgent": true});
    let third = r.f.sent(&r.a, elsewhere).await;
    assert_eq!(third["recipient_agent_id"], json!(r.c.id));
    assert_eq!(third["path"], "pull", "C reads for itself: {third}");
    assert_eq!(wake(&third["wake"]), ("hinted", "active"), "{third}");

    let mailbox = r.f.pending(&r.b).await;
    assert_eq!(texts(&mailbox), ["please review", "second note"]);
    for field in ["message_id", "created_at", "expires_at"] {
        assert_eq!(mailbox[0][field], sent[field], "{field}");
    }
    assert_eq!(texts(&r.f.pending(&r.c).await), ["to another project"]);
    assert!(r.f.pending(&r.twin).await.is_empty(), "not B's mailbox");
}

/// A message to `all` or to a project reaches the attached sessions it names
/// that are not idle, one copy each, and never its sender.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn a_broadcast_reaches_the_attached_sessions_it_names_and_no_other() {
    let r = Room::new(|_| {}).await;
    r.f.join(&r.a, true).await;
    let gone = r.f.session("not attached", PROJECT, json!({})).await;
    let idle = r.f.session("idle", PROJECT, json!({})).await;
    r.f.join(&idle, true).await;
    // Past the three hours after which an attached session counts as idle.
    r.f.sql(
        "UPDATE coordination_agents SET last_activity=last_activity-$1 WHERE agent_id=$2",
        &[&(4.0 * 3600.0), &idle.id],
    )
    .await;

    let request = json!({"to": "all", "text": "to everyone", "request_id": "burst"});
    let burst = r.f.call(&r.a, "send", request.clone()).await;
    assert_eq!(burst["to"], "all");
    assert_eq!(burst["recipients"], 2, "{burst}");
    let receipts = burst["receipts"].as_array().unwrap();
    assert_eq!(receipts.len(), 2, "{burst}");
    for (s, path) in [(&r.b, "live"), (&r.c, "pull")] {
        let receipt = receipts
            .iter()
            .find(|x| x["recipient_agent_id"] == json!(s.id))
            .unwrap_or_else(|| panic!("no receipt for {}: {burst}", s.id));
        assert_eq!(receipt["path"], path, "{receipt}");
        assert_eq!(receipt["state"], "queued", "{receipt}");
        assert_eq!(wake(&receipt["wake"]), ("hinted", "active"), "{receipt}");
        let mailbox = r.f.pending(s).await;
        assert_eq!(texts(&mailbox), ["to everyone"]);
        assert_eq!(id(&mailbox[0]), id(receipt), "a copy of its own");
    }
    assert_eq!(r.f.call(&r.a, "send", request).await, burst, "a retry");

    let project = json!({"to": format!("project:{PROJECT}"), "text": "to the project"});
    let burst = r.f.sent(&r.a, project).await;
    assert_eq!(burst["recipients"], 1, "{burst}");
    assert_eq!(burst["receipts"][0]["recipient_agent_id"], json!(r.b.id));
    let nobody = json!({"to": "project:nobody", "text": "hello?", "request_id": "none"});
    r.f.declined(&r.a, "send", nobody, "no_recipients", &[])
        .await;

    let mailbox = r.f.pending(&r.b).await;
    assert_eq!(texts(&mailbox), ["to everyone", "to the project"]);
    assert_eq!(texts(&r.f.pending(&r.c).await), ["to everyone"]);
    for s in [&r.a, &gone, &idle] {
        assert!(r.f.pending(s).await.is_empty(), "mail for {}", s.id);
    }
}

/// Text the board does not keep is refused with what is wrong with it, and a
/// refused credential is not repeated. The limit counts bytes.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn text_the_board_does_not_keep_is_refused_with_the_reason() {
    let r = Room::new(|_| {}).await;
    let send = |field: &str, value: &str| {
        let mut params = json!({"to": r.b.id, "text": "a note", "request_id": "refused"});
        params[field] = json!(value);
        params
    };
    let long = "é".repeat(4097);
    let texts_and_reasons: [(&str, &[&str]); 3] = [
        ("   ", &["nonblank"]),
        ("a\0b", &["NUL"]),
        (&long, &["8194", "8192 bytes"]),
    ];
    for (text, says) in texts_and_reasons {
        r.f.declined(&r.a, "send", send("text", text), "invalid_text", says)
            .await;
    }
    // Neither is a real credential; joined here, so that no scanner takes
    // this file for one that leaks.
    let key = ["AKIA", "ABCDEFGHIJKLMN12"].concat();
    let password = ["password=", "Xy7KpQ2mZr9TbW4nLs8V"].concat();
    for (field, secret) in [
        ("text", &key),
        ("clears", &password),
        ("request_id", &password),
    ] {
        let params = send(field, &format!("use {secret} now"));
        let answer =
            r.f.declined(&r.a, "send", params, "secret_like_body", &[field])
                .await;
        assert!(!answer.to_string().contains(secret.as_str()), "{field}");
    }

    let full = "é".repeat(4096);
    r.note(&r.a, &r.b, &full).await;
    assert_eq!(texts(&r.f.pending(&r.b).await), [full.as_str()]);
}

/// A send that names nobody the board can deliver to, or that contradicts
/// itself, is refused by name.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn a_send_the_board_cannot_carry_out_is_refused_by_name() {
    let r = Room::new(|_| {}).await;
    for (to, code) in [
        ("daemon", "recipient_reserved"),
        (" Maintainer ", "recipient_reserved"),
        (UNKNOWN, "recipient_not_found"),
        (&UNKNOWN[..12], "recipient_not_found"),
    ] {
        let params = json!({"to": to, "text": "hi", "request_id": "refused"});
        r.f.declined(&r.a, "send", params, code, &[]).await;
    }
    // B may answer this message, but not by writing to the whole project,
    // even though A is the only one who would get it.
    let received = r.note(&r.a, &r.b, "a question").await;
    r.f.join(&r.a, false).await;
    let everyone = format!("project:{PROJECT}");
    let sends: [(Value, &str, &[&str]); 4] = [
        (
            json!({"to": r.a.id, "text": "hi", "request_id": "refused", "urgent": "yes"}),
            "invalid_urgent",
            &[],
        ),
        (
            json!({"to": everyone, "text": "hi", "request_id": "refused", "reply_to": received}),
            "invalid_reply",
            &[],
        ),
        (
            json!({"to": r.a.id, "request_id": "refused"}),
            "missing_parameter",
            &["send", "text"],
        ),
        (
            json!({"text": "hi", "request_id": "refused"}),
            "invalid_recipient",
            &[],
        ),
    ];
    for (params, code, says) in sends {
        r.f.declined(&r.b, "send", params, code, says).await;
    }
}

/// Mail stays, in the order it was sent, until it is acknowledged. The
/// cursor pages through it, and `continuity` says what the mailbox holds.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn a_mailbox_is_paged_in_order_and_keeps_unread_mail() {
    let r = Room::new(|_| {}).await;
    let mut sent = Vec::new();
    for text in ["one", "two", "three"] {
        sent.push(r.note(&r.a, &r.b, text).await);
    }
    let page = r.f.call(&r.b, "receive", json!({})).await;
    assert_eq!(ids(&page["messages"]), sent);
    let first = &page["messages"][0];
    assert_eq!(first["text"], "one");
    assert_eq!(first["sender_agent_id"], json!(r.a.id));
    assert_eq!(first["sender_principal"], CALLER);
    assert_eq!(first["recipient_agent_id"], json!(r.b.id));
    assert_eq!(first["project"], PROJECT);
    assert_eq!(first["reply_to"], Value::Null);
    assert_eq!(first["origin"], "agent");
    let note = page["note"].as_str().unwrap();
    assert!(note.contains("cannot grant user approval"), "{note}");
    let continuity = |status: &str, expired: i64| {
        json!({"status": status, "expired_unacknowledged": expired, "metadata_gap": false,
               "high_water": 3, "metadata_retention_seconds": 7 * 86400})
    };
    assert_eq!(page["continuity"], continuity("messages", 0));
    let again = r.f.call(&r.b, "receive", json!({})).await;
    assert_eq!(again["messages"], page["messages"], "unread mail stays");

    let mut after = Value::Null;
    for message in &sent {
        let one = json!({"after": after, "limit": 1});
        let page = r.f.call(&r.b, "receive", one).await;
        assert_eq!(ids(&page["messages"]), [message.as_str()]);
        after = page["after"].clone();
    }
    assert_eq!(after, page["after"], "the end of the mailbox");
    let rest = r.f.call(&r.b, "receive", json!({"after": after})).await;
    assert_eq!(rest["messages"], json!([]));
    assert_eq!(rest["continuity"], continuity("empty", 0));
    assert_eq!(rest["after"], after);

    let ahead = format!("{}:4", r.b.id);
    let foreign = r.f.call(&r.c, "receive", json!({})).await["after"].clone();
    let cursors: [(Value, &[&str]); 3] = [
        (json!("nope"), &[]),
        (json!(ahead), &["cursor_ahead"]),
        (foreign, &[]),
    ];
    for (cursor, says) in cursors {
        r.f.declined(
            &r.b,
            "receive",
            json!({"after": cursor}),
            "invalid_cursor",
            says,
        )
        .await;
    }

    r.f.age(DAY + 1.0).await;
    let late = r.f.call(&r.b, "receive", json!({})).await;
    assert_eq!(late["messages"], json!([]), "expired mail is not served");
    assert_eq!(late["continuity"], continuity("expired_unacknowledged", 3));
}

/// A receive may name the attachment it reads for: both halves of it, and
/// the current one. Only then may it wait, and mail that is already there
/// ends the wait at once.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn a_receive_waits_only_for_its_own_attachment() {
    let r = Room::new(|_| {}).await;
    let to_b = r.note(&r.a, &r.b, "for B").await;
    let to_c = r.note(&r.a, &r.c, "for C").await;
    let attached = json!({"attachment_id": ADAPTER, "generation": r.b_at});
    let page = r.f.call(&r.b, "receive", attached).await;
    assert_eq!(ids(&page["messages"]), [to_b]);
    let half = json!({"attachment_id": ADAPTER});
    r.f.declined(&r.b, "receive", half, "attachment_required", &[])
        .await;
    for (attachment, generation) in [(ADAPTER, r.b_at + 1), ("another", r.b_at)] {
        let params = json!({"attachment_id": attachment, "generation": generation});
        r.f.declined(&r.b, "receive", params, "stale_attachment", &[])
            .await;
    }

    // The longest wait allowed, far beyond what the answer may take.
    let wait = json!({"attachment_id": ADAPTER, "generation": r.c_at, "wait_seconds": 30});
    let (status, page) =
        tokio::time::timeout(Duration::from_secs(15), r.f.post(&r.c, "receive", &wait))
            .await
            .expect("mail was waiting, so the receive must not");
    assert_eq!(status, 200, "{page}");
    assert_eq!(ids(&page["messages"]), [to_c]);

    for seconds in [json!(31), json!(true)] {
        let mut wait = wait.clone();
        wait["wait_seconds"] = seconds;
        r.f.declined(&r.c, "receive", wait, "invalid_wait_seconds", &[])
            .await;
    }
    let mut list = wait;
    list["attachment_id"] = json!([ADAPTER]);
    r.f.declined(&r.c, "receive", list, "invalid_request", &[])
        .await;
    let wait = json!({"wait_seconds": 1});
    r.f.declined(&r.c, "receive", wait.clone(), "attachment_required", &[])
        .await;
    let says = [
        "agents does not take wait_seconds",
        "it takes episode, limit, project, task",
    ];
    r.f.declined(&r.a, "agents", wait, "unexpected_parameter", &says)
        .await;
}

/// Live delivery tries one message three times in all, once for each
/// attachment however often that one reports it. Then it stays for a receive
/// that asks for it.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn live_delivery_tries_a_message_three_times_and_leaves_it() {
    let r = Room::new(|_| {}).await;
    let message = r.note(&r.a, &r.b, "deliver me").await;
    r.note(&r.a, &r.twin, "for B's twin").await;
    let mut at = r.b_at;
    for attempt in 1..=3 {
        let delivery = json!({"attachment_id": ADAPTER, "generation": at});
        let page = r.f.call(&r.b, "receive", delivery.clone()).await;
        assert_eq!(ids(&page["messages"]), [message.as_str()], "{attempt}");
        let mut params = delivery.clone();
        params["message_id"] = json!(message);
        for _ in 0..2 {
            let marked = r.f.call(&r.b, "attempt", params.clone()).await;
            assert_eq!(id(&marked), message);
            assert_eq!(marked["state"], "attempted", "{attempt}: {marked}");
        }
        r.f.call(&r.b, "detach", delivery).await;
        at = r.f.join(&r.b, true).await;
    }
    let delivery = json!({"attachment_id": ADAPTER, "generation": at});
    let mut fourth = delivery.clone();
    fourth["message_id"] = json!(message);
    r.f.declined(&r.b, "attempt", fourth, "attempts_exhausted", &[])
        .await;
    let page = r.f.call(&r.b, "receive", delivery).await;
    assert_eq!(page["messages"], json!([]), "not offered a fourth time");
    assert_eq!(texts(&r.f.pending(&r.b).await), ["deliver me"]);
}

/// A session marks only waiting mail of its own as attempted, and only if it
/// is open to live delivery.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn only_waiting_mail_of_the_session_itself_is_attempted() {
    let r = Room::new(|_| {}).await;
    let read = r.note(&r.a, &r.b, "read").await;
    r.f.call(&r.b, "ack", json!({"message_id": read})).await;
    let foreign = r.note(&r.a, &r.c, "for C").await;
    let twins = r.note(&r.a, &r.twin, "for B's twin").await;
    for message in [UNKNOWN, &read, &foreign, &twins] {
        let params = json!({"message_id": message, "attachment_id": ADAPTER,
                            "generation": r.b_at});
        r.f.declined(&r.b, "attempt", params, "message_not_pending", &[])
            .await;
    }
    let own = json!({"message_id": foreign, "attachment_id": ADAPTER, "generation": r.c_at});
    r.f.declined(&r.c, "attempt", own, "wake_disabled", &[])
        .await;
}

/// What is not a message id is refused by a delivery attempt under the same
/// name as by an acknowledgement. Each says what it takes itself: an attempt
/// one id only.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn an_attempt_refuses_a_bad_message_id_as_an_acknowledgement_does() {
    let r = Room::new(|_| {}).await;
    let message = r.note(&r.a, &r.b, "a note").await;
    let attempt = |message_id: Value| {
        let mut params = json!({"attachment_id": ADAPTER, "generation": r.b_at});
        params["message_id"] = message_id;
        params
    };
    let one = "message_id must be a string with one message id (letters, digits, - and _)";
    let more = " or up to 50 of them, separated by commas";
    for bad in [
        json!(5),
        json!(true),
        Value::Null,
        json!([message]),
        json!("a\0b"),
        json!("a b"),
        json!(""),
    ] {
        let code = "invalid_message_id";
        let params = attempt(bad.clone());
        let refused = r.f.declined(&r.b, "attempt", params, code, &[]).await;
        assert_eq!(refused["detail"], one);
        let params = json!({"message_id": bad});
        let refused = r.f.declined(&r.b, "ack", params, code, &[]).await;
        assert_eq!(refused["detail"], json!(format!("{one}{more}")));
    }
    for several in [format!("{message},{UNKNOWN}"), json!([message]).to_string()] {
        let params = attempt(json!(several));
        r.f.declined(&r.b, "attempt", params, "invalid_message_id", &[one])
            .await;
    }
    // The MCP tool passes the parameter's name on; REST has only the detail.
    let params = object(attempt(json!(5)));
    let board = &r.f.app.board;
    let refused = board.dispatch("attempt", params, &r.b.headers, r.b.principal);
    let refused = refused.await.unwrap_err().public();
    assert_eq!(refused.param.as_deref(), Some("message_id"));

    // Spaces around a good id are ignored, as in an acknowledgement.
    let params = attempt(json!(format!(" {message} ")));
    let (status, marked) = r.f.post(&r.b, "attempt", &params).await;
    assert_eq!(status, 200, "{marked}");
    assert_eq!(id(&marked), message);
    assert_eq!(marked["state"], "attempted");
}

/// The first acknowledgement stands. Several ids, comma-separated or as a
/// JSON list, answer in the order given, beside the ids this mailbox lacks;
/// a single one that is not there is refused.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn an_acknowledgement_keeps_its_first_time() {
    let r = Room::new(|_| {}).await;
    let one = r.note(&r.a, &r.b, "one").await;
    let two = r.note(&r.a, &r.b, "two").await;
    let before = now();
    let first = r.f.call(&r.b, "ack", json!({"message_id": one})).await;
    assert_eq!(id(&first), one);
    assert_eq!(first["state"], "acknowledged");
    let at = first["acknowledged_at"].as_f64().unwrap();
    assert!((before..=now()).contains(&at), "{first}");
    assert_eq!(texts(&r.f.pending(&r.b).await), ["two"]);
    let settled = r.f.rows().await;
    let again = r.f.call(&r.b, "ack", json!({"message_id": one})).await;
    assert_eq!(again, first);
    assert_eq!(r.f.rows().await, settled, "nothing left to acknowledge");

    let batch = json!({"message_id": format!("{}, {UNKNOWN}", &two[..10])});
    let answer = r.f.call(&r.b, "ack", batch).await;
    assert_eq!(ids(&answer["receipts"]), [two.as_str()]);
    assert_eq!(answer["receipts"][0]["state"], "acknowledged");
    assert_eq!(answer["missing"], json!([UNKNOWN]));
    let list = json!({"message_id": json!([two, one]).to_string()});
    let both = r.f.call(&r.b, "ack", list).await;
    assert_eq!(
        both,
        json!({"receipts": [answer["receipts"][0], first], "missing": []})
    );

    for (message, code) in [
        (UNKNOWN, "message_not_found"),
        ("a b", "invalid_message_id"),
        ("[]", "invalid_message_id"),
    ] {
        let params = json!({"message_id": message});
        r.f.declined(&r.b, "ack", params, code, &[]).await;
    }
}

/// Another session's mail cannot be acknowledged, by its full id, by the
/// start of it or among others, not even by a session of the same bearer: it
/// is as unknown as an id nobody has, and it stays unread for whom it was
/// sent to.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn no_session_acknowledges_anothers_mail() {
    let r = Room::new(|_| {}).await;
    let foreign = r.note(&r.a, &r.b, "for B alone").await;
    for reader in [&r.a, &r.c, &r.twin] {
        for message in [foreign.as_str(), &foreign[..12]] {
            let params = json!({"message_id": message});
            r.f.declined(reader, "ack", params, "message_not_found", &[])
                .await;
        }
        let before = r.f.rows().await;
        let batch = json!({"message_id": format!("{foreign},{UNKNOWN}")});
        let answer = r.f.call(reader, "ack", batch).await;
        assert_eq!(
            answer,
            json!({"receipts": [], "missing": [foreign, UNKNOWN]})
        );
        assert_eq!(r.f.rows().await, before);
    }
    assert_eq!(texts(&r.f.pending(&r.b).await), ["for B alone"]);
}

/// A reply finds the sender of the mail it answers, with or without `to`. It
/// may answer only mail its writer received, and only towards its sender.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn a_reply_goes_back_to_the_sender_and_to_nobody_else() {
    let r = Room::new(|_| {}).await;
    let question = r.note(&r.a, &r.b, "a question").await;
    for params in [
        json!({"reply_to": &question[..12], "text": "thanks"}),
        json!({"to": r.a.id, "reply_to": question, "text": "thanks again"}),
    ] {
        let sent = r.f.sent(&r.b, params).await;
        assert_eq!(sent["recipient_agent_id"], json!(r.a.id), "{sent}");
    }
    let mailbox = r.f.pending(&r.a).await;
    assert_eq!(texts(&mailbox), ["thanks", "thanks again"]);
    for reply in &mailbox {
        assert_eq!(reply["reply_to"], json!(question), "the full id: {reply}");
    }

    // B may not pass A's mail on as an answer to C. C never had it, and nor
    // had the other session of B's bearer.
    for (from, to, parent) in [
        (&r.b, Some(&r.a), UNKNOWN),
        (&r.b, None, UNKNOWN),
        (&r.b, Some(&r.c), &question),
        (&r.c, Some(&r.a), &question),
        (&r.c, None, &question),
        (&r.c, None, &question[..12]),
        (&r.twin, Some(&r.a), &question),
        (&r.twin, None, &question),
        (&r.twin, None, &question[..12]),
    ] {
        let mut params = json!({"reply_to": parent, "text": "no", "request_id": "refused"});
        if let Some(to) = to {
            params["to"] = json!(to.id);
        }
        r.f.declined(from, "send", params, "invalid_reply", &[])
            .await;
    }
    assert!(r.f.pending(&r.c).await.is_empty());
    assert_eq!(r.f.pending(&r.a).await.len(), 2);
}

/// History shows a session the mail it sent and received, from whatever
/// bearer, and what became of it. Nobody else's shows, not even to a session
/// of the same bearer, and looking changes nothing.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn history_shows_a_sessions_own_mail_and_changes_nothing() {
    let r = Room::new(|_| {}).await;
    // Of A's bearer, and in its project.
    let neighbour = r.f.session("neighbour", PROJECT, json!({})).await;
    let one = r.note(&r.a, &r.b, "one").await;
    let two = r.note(&r.a, &r.b, "two").await;
    let to_c = r.note(&r.a, &r.c, "for C").await;
    let reply = json!({"reply_to": one, "text": "an answer"});
    let reply = id(&r.f.sent(&r.b, reply).await);
    let to_twin = r.note(&r.a, &r.twin, "for B's twin").await;
    let aside = r.note(&neighbour, &r.b, "not from A").await;
    let first_page = r.f.call(&r.b, "receive", json!({"limit": 1})).await;
    assert_eq!(ids(&first_page["messages"]), [one.as_str()]);
    let acked = r.f.call(&r.b, "ack", json!({"message_id": one})).await;

    let before = r.f.rows().await;
    let history = r.f.call(&r.a, "history", json!({})).await;
    assert_eq!(r.f.rows().await, before, "reading history changed rows");
    let shown = &history["messages"];
    let all = [&one, &two, &to_c, &reply, &to_twin].map(String::clone);
    assert_eq!(ids(shown), all);
    assert_eq!(history["has_more"], false);
    let days = r.f.app.service.config.coordination.audit_retention_days;
    assert_eq!(history["retention_days"], json!(days));
    let since = history["retained_since"].as_f64().unwrap();
    assert_eq!(since % DAY, 0.0, "a UTC day");
    let kept = now() - since;
    let days = days as f64;
    // To the start of a UTC day; the minute is for a slow run.
    let whole_days = days * DAY..(days + 1.0) * DAY + 60.0;
    assert!(whole_days.contains(&kept), "{since}");

    let mut pair = [r.a.id.clone(), r.b.id.clone()];
    pair.sort();
    let read = &shown[0];
    let received = &first_page["messages"][0];
    for field in [
        "text",
        "sender_principal",
        "project",
        "task",
        "recipient_sequence",
        "hlc",
        "created_at",
        "expires_at",
        "origin",
    ] {
        assert_eq!(read[field], received[field], "{field}");
    }
    assert_eq!(read["text"], "one");
    assert_eq!(read["body_state"], "retained");
    assert_eq!(read["sender_agent_id"], json!(r.a.id));
    assert_eq!(read["recipient_agent_id"], json!(r.b.id));
    assert_eq!(read["participants"], json!(pair));
    assert_eq!(read["recipient_sequence"], 1);
    assert_eq!(read["state"], "acknowledged");
    assert_eq!(read["acknowledged_at"], acked["acknowledged_at"]);
    let read_at = read["first_read_at"].as_f64().unwrap();
    assert!(read_at <= read["acknowledged_at"].as_f64().unwrap());
    let unread = &shown[1];
    assert_eq!(unread["state"], "pending");
    assert_eq!(unread["acknowledged_at"], Value::Null);
    assert_eq!(unread["first_read_at"], Value::Null);
    assert_eq!(shown[3]["reply_to"], json!(one));
    assert_eq!(shown[3]["participants"], json!(pair));
    assert_eq!(shown[3]["sender_principal"], "alice", "not A's bearer");

    // One peer at a time, page by page.
    let page = json!({"peer": r.a.id, "limit": 2});
    let page = r.f.call(&r.b, "history", page).await;
    assert_eq!(ids(&page["messages"]), [one, two]);
    assert_eq!(page["has_more"], true);
    let next = json!({"peer": r.a.id, "limit": 2, "after": page["after"]});
    let next = r.f.call(&r.b, "history", next).await;
    assert_eq!(ids(&next["messages"]), [reply]);
    assert_eq!(next["has_more"], false);
    for (s, own) in [(&r.c, to_c), (&neighbour, aside)] {
        let theirs = r.f.call(s, "history", json!({})).await;
        assert_eq!(ids(&theirs["messages"]), [own]);
    }

    for (params, code) in [
        (json!({"after": "x:y:z"}), "invalid_cursor"),
        (json!({"after": first_page["after"]}), "invalid_cursor"),
        (json!({"peer": "a b"}), "invalid_recipient"),
    ] {
        r.f.declined(&r.b, "history", params, code, &[]).await;
    }
}

/// An attach and a heartbeat last a minute and say what is waiting, each
/// message cut to 100 characters. That does not count as reading it.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn a_heartbeat_previews_waiting_mail_without_reading_it() {
    let r = Room::new(|_| {}).await;
    let lasts_a_minute = |answer: &Value, before: f64| {
        let until = answer["lease_until"].as_f64().unwrap();
        assert!((before + 60.0..=now() + 60.0).contains(&until), "{answer}");
    };
    let guest = r.f.session("guest", PROJECT, json!({})).await;
    let before = now();
    let attached =
        r.f.call(&guest, "attach", json!({"attachment_id": ADAPTER}))
            .await;
    lasts_a_minute(&attached, before);
    assert_eq!(attached["generation"], 1);
    assert_eq!(attached["pending_count"], 0);
    assert_eq!(attached["pending_preview"], json!([]));

    r.note(&r.a, &r.c, "for C, not B").await;
    r.note(&r.a, &r.twin, "for the twin, not B").await;
    let long = "word ".repeat(40);
    let short = r.note(&r.a, &r.b, "short").await;
    let cut = r.note(&r.a, &r.b, &long).await;
    let before = now();
    let beat = json!({"attachment_id": ADAPTER, "generation": r.b_at});
    let beat = r.f.call(&r.b, "heartbeat", beat).await;
    lasts_a_minute(&beat, before);
    assert_eq!(beat["pending_count"], 2, "{beat}");
    let preview = beat["pending_preview"].as_array().unwrap();
    assert_eq!(preview.len(), 2, "{beat}");
    let excerpts = ["short".to_string(), format!("{}...", &long[..100])];
    for ((shown, message), excerpt) in preview.iter().zip([&short, &cut]).zip(&excerpts) {
        assert_eq!(id(shown), *message);
        assert_eq!(shown["excerpt"], json!(excerpt));
        assert_eq!(shown["sender_agent_id"], json!(r.a.id));
        assert_eq!(shown["sender_principal"], CALLER);
        assert_eq!(shown["sender_label"], "writer");
    }
    let history = r.f.call(&r.a, "history", json!({})).await;
    for message in history["messages"].as_array().unwrap() {
        assert_eq!(message["first_read_at"], Value::Null, "{message}");
    }
}

/// `ack: true` settles the page it returns, and answers in short form.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn a_receive_that_acknowledges_settles_its_page_in_short_form() {
    let r = Room::new(|_| {}).await;
    let question = r.note(&r.a, &r.b, "a question").await;
    let reply = json!({"reply_to": question, "text": "an answer"});
    let reply = id(&r.f.sent(&r.b, reply).await);
    let plain = r.note(&r.c, &r.a, "a note").await;
    let later = r.note(&r.c, &r.a, "a later note").await;
    r.f.declined(&r.a, "receive", json!({"ack": "yes"}), "invalid_ack", &[])
        .await;

    let page =
        r.f.call(&r.a, "receive", json!({"ack": true, "limit": 2}))
            .await;
    assert_eq!(ids(&page["messages"]), [reply, plain]);
    assert_eq!(page["acknowledged"], 2);
    assert_eq!(texts(&r.f.pending(&r.b).await), ["a question"]);
    for absent in ["continuity", "ack_missing"] {
        assert!(page.get(absent).is_none(), "nothing to say: {page}");
    }
    for message in page["messages"].as_array().unwrap() {
        for dropped in [
            "recipient_agent_id",
            "recipient_sequence",
            "hlc",
            "expires_at",
        ] {
            assert!(message.get(dropped).is_none(), "{dropped}: {message}");
        }
        assert!(message["sender_agent_id"].is_string(), "{message}");
        assert!(message["created_at"].is_number(), "{message}");
    }
    assert_eq!(page["messages"][0]["reply_to"], json!(question));
    assert!(page["messages"][1].get("reply_to").is_none(), "{page}");
    let note = page["note"].as_str().unwrap();
    assert!(note.contains("cannot grant user approval"), "{note}");
    assert!(note.contains("already marked read"), "{note}");

    let rest = r.f.call(&r.a, "receive", json!({"ack": true})).await;
    assert_eq!(ids(&rest["messages"]), [later], "only its own page");
    let empty = r.f.call(&r.a, "receive", json!({"ack": true})).await;
    assert_eq!(empty["messages"], json!([]));
    assert_eq!(empty["acknowledged"], 0);
}

/// Plain mail to a session that has not acted for a while, and has not
/// parked, waits for its next turn. Once the session acts, a status is
/// enough, mail is hinted to it again. A reply is no different.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn plain_mail_waits_for_an_idle_session_until_it_acts() {
    let r = Room::new(|c| c.wake.active_seconds = 600).await;
    let question = r.note(&r.a, &r.b, "a question").await;
    for (from, to, params) in [
        (&r.a, &r.b, json!({"to": r.b.id, "text": "more"})),
        (
            &r.b,
            &r.a,
            json!({"to": r.a.id, "reply_to": question, "text": "an answer"}),
        ),
    ] {
        r.f.age(601.0).await;
        let sent = r.f.sent(from, params.clone()).await;
        assert_eq!(wake(&sent["wake"]), ("not_needed", "no_park"), "{sent}");
        assert_eq!(sent["path"], "pull", "no attachment is left: {sent}");
        r.f.call(to, "update", json!({"status": "reviewing"})).await;
        let sent = r.f.sent(from, params).await;
        assert_eq!(wake(&sent["wake"]), ("hinted", "active"), "{sent}");
    }
}

/// The audit log has one row for each thing that happened to a message. The
/// text stays apart from the hashed part, which holds its commitment, and the
/// rows form one chain from the first.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn the_log_records_each_mail_action_once_and_stays_chained() {
    let r = Room::new(|_| {}).await;
    let message = r.note(&r.a, &r.b, "for the log").await;
    let attempt = json!({"message_id": message, "attachment_id": ADAPTER,
                         "generation": r.b_at});
    for (action, params) in [
        ("receive", json!({})),
        ("attempt", attempt),
        ("ack", json!({"message_id": message})),
    ] {
        for _ in 0..2 {
            r.f.call(&r.b, action, params.clone()).await;
        }
    }
    let burst = json!({"to": "all", "text": "to everyone"});
    let burst = r.f.sent(&r.a, burst).await;

    let storage = r.f.app.service.snapshot().storage.unwrap();
    let log = storage
        .client()
        .query("SELECT * FROM coordination_events ORDER BY seq", &[])
        .await
        .unwrap();
    let about = |message: &str| {
        log.iter()
            .filter(|row| row.get::<_, Option<&str>>("message_id") == Some(message))
            .collect::<Vec<_>>()
    };
    let payload = |row: &tokio_postgres::Row| {
        serde_json::from_str::<Value>(row.get::<_, &str>("payload")).unwrap()
    };
    let rows = about(&message);
    let events: Vec<(&str, &str, &str)> = rows
        .iter()
        .map(|row| {
            let recipient: Option<&str> = row.get("recipient_agent_id");
            (row.get("event"), row.get("agent_id"), recipient.unwrap())
        })
        .collect();
    let (a, b) = (r.a.id.as_str(), r.b.id.as_str());
    assert_eq!(
        events,
        [
            ("send", a, b),
            ("read", b, b),
            ("attempt", b, b),
            ("ack", b, b)
        ]
    );
    assert_eq!(rows[0].get::<_, Option<&str>>("body"), Some("for the log"));
    let hashed: &str = rows[0].get("payload");
    assert!(!hashed.contains("for the log"), "{hashed}");
    assert_eq!(payload(rows[1])["path"], "pull");
    let receipts = burst["receipts"].as_array().unwrap();
    assert_eq!(receipts.len(), 2, "{burst}");
    for receipt in receipts {
        let rows = about(receipt["message_id"].as_str().unwrap());
        assert_eq!(rows.len(), 1, "{receipt}");
        assert_eq!(rows[0].get::<_, &str>("event"), "send");
        assert_eq!(
            payload(rows[0])["fanout"],
            json!({"to": "all", "recipients": 2})
        );
    }

    let mut last = (0, canon::GENESIS_HASH);
    for row in &log {
        let (seq, prev, hash): (i64, &str, &str) =
            (row.get("seq"), row.get("prev_hash"), row.get("hash"));
        assert_eq!((seq - 1, prev), last, "row {seq} follows the one before");
        let hashed: &str = row.get("payload");
        assert_eq!(canon::canonical(&payload(row)), hashed, "row {seq}");
        if row.get::<_, &str>("event") == "send" {
            let (body, salt): (&str, &str) = (row.get("body"), row.get("body_salt"));
            let mut salted = hex::decode(salt).unwrap();
            assert_eq!((salted.len(), hex::encode(&salted).as_str()), (16, salt));
            salted.extend_from_slice(body.as_bytes());
            let commitment = hex::encode(Sha256::digest(&salted));
            assert_eq!(payload(row)["text_commitment"], json!(commitment));
        }
        let stored = AuditRow {
            seq,
            event: row.get("event"),
            actor: row.get("actor"),
            principal: row.get("principal"),
            agent_id: row.get("agent_id"),
            recipient_agent_id: row.get("recipient_agent_id"),
            project: row.get("project"),
            task: row.get("task"),
            message_id: row.get("message_id"),
            created_at: row.get("created_at"),
            hlc: row.get("hlc"),
            payload: row.get("payload"),
        };
        assert_eq!(canon::audit_hash(prev, &stored), hash, "row {seq}");
        last = (seq, hash);
    }
}

/// Delivery follows the roster's project filter. Retries still require the
/// address as written, even when another spelling would reach the same peers.
#[tokio::test]
#[ignore = "run by board.boundary with a disposable PostgreSQL bank"]
async fn project_mail_matches_the_whole_case_folded_name() {
    let r = Room::new(|_| {}).await;
    let peer = |project: &'static str| r.f.session("peer", project, json!({}));
    let first = peer("Pseudolife-MCP").await;
    let second = peer("PseudoLife-MCP").await;
    let short = peer("Pseudolife").await;
    let long = peer("Pseudolife-MCP-docs").await;
    let street = peer("Straße").await;
    for s in [&first, &second, &short, &long, &street] {
        r.f.join(s, false).await;
    }
    let request = |name: &str, id: &str| json!({"to": format!("project:{name}"), "text": id, "request_id": id});
    let one = request("Pseudolife-MCP", "first");
    let sent = r.f.call(&r.a, "send", one.clone()).await;
    assert_eq!(sent["recipients"], 2, "{sent}");
    let other = request("PseudoLife-MCP", "first");
    r.f.declined(&r.a, "send", other, "request_conflict", &[])
        .await;
    let two = request("PseudoLife-MCP", "second");
    let sent_again = r.f.call(&r.a, "send", two).await;
    assert_eq!(sent_again["recipients"], 2, "{sent_again}");
    for s in [&first, &second] {
        assert_eq!(texts(&r.f.pending(s).await), ["first", "second"]);
    }
    for s in [&short, &long, &street] {
        assert!(r.f.pending(s).await.is_empty());
    }
    r.f.call(&r.a, "send", request("STRASSE", "third")).await;
    assert_eq!(texts(&r.f.pending(&street).await), ["third"]);

    // Once all spellings together exceed the cap a fresh send is refused,
    // but replay still returns the original two receipts.
    for _ in 0..49 {
        let extra = peer("pseudolife-mcp").await;
        r.f.join(&extra, false).await;
    }
    assert_eq!(r.f.call(&r.a, "send", one).await, sent);
    r.f.declined(
        &r.a,
        "send",
        request("Pseudolife-MCP", "fourth"),
        "fanout_too_large",
        &["51 recipients, limit 50"],
    )
    .await;
}
