use super::*;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio_rustls::TlsAcceptor;

fn fixtures() -> PathBuf {
    std::env::current_dir()
        .unwrap()
        .join("rust/shim/tests/fixtures/pg_tls")
}

fn tls() -> TlsAcceptor {
    let read = |name| fs::read(fixtures().join(name)).unwrap();
    let certs = rustls_pemfile::certs(&mut read("server.pem").as_slice())
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let key = rustls_pemfile::private_key(&mut read("server-key.pem").as_slice())
        .unwrap()
        .unwrap();
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(certs, key)
    .unwrap();
    TlsAcceptor::from(Arc::new(config))
}

async fn answer(stream: impl AsyncRead + AsyncWrite + Unpin) -> std::io::Result<()> {
    let mut stream = BufReader::new(stream);
    let mut request = String::new();
    stream.read_line(&mut request).await?;
    let mut size = 0;
    loop {
        let mut header = String::new();
        if stream.read_line(&mut header).await? == 0 {
            return Ok(());
        }
        if header == "\r\n" {
            break;
        }
        if let Some(n) = header.to_lowercase().strip_prefix("content-length: ") {
            size = n.trim().parse::<usize>().unwrap();
        }
    }
    stream.read_exact(&mut vec![0; size]).await?;
    let fingerprint = format!("{:x}", Sha256::digest(b"fixture"));
    let body = match request.split_whitespace().nth(1) {
        Some("/health") => {
            serde_json::json!({"status":"ok","auth":true,"schema":59,"bank":&fingerprint[..16]})
        }
        Some("/api/pair") => {
            serde_json::json!({"principal":"laptop","tier":"core","bank":&fingerprint[..16]})
        }
        Some("/api/episodes?limit=1") => serde_json::json!([]),
        _ => return Ok(()),
    }
    .to_string();
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    stream.shutdown().await
}

// Each test has its own runtime, which drops its listeners on return.
async fn serve(acceptor: Option<TlsAcceptor>) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            if let Some(tls) = &acceptor {
                if let Ok(stream) = tls.accept(socket).await {
                    let _ = answer(stream).await;
                }
            } else {
                let _ = answer(socket).await;
            }
        }
    });
    port
}

async fn invite(b: &Bank, port: u16, args: &[&str]) -> Output {
    let mut cmd = b.command(&["invite", "--port", &port.to_string()]);
    cmd.args(args)
        .env("PSEUDOLIFE_MCP_CONFIG", b.home.join("absent.yaml"));
    let output = tokio::process::Command::from(cmd).output().await.unwrap();
    assert!(output.status.success());
    output
}

async fn host() -> (Bank, u16) {
    let b = Bank::new(bank_for_tests::CURRENT).await;
    b.sql(
        r#"INSERT INTO meta (key,value) VALUES ('coordination_bank_id','"fixture"')
             ON CONFLICT (key) DO UPDATE SET value=excluded.value"#,
    )
    .await;
    (b, serve(None).await)
}

/// defer-invite-config-env, invite-empty-url, revoke-again. A missing config
/// doesn't stop an invitation. An empty URL acts like an omitted one.
#[tokio::test]
#[ignore = "database_tests.py with a disposable bank"]
async fn invites_work_without_config_or_an_address() {
    let (b, port) = host().await;
    for args in [&["desk", "--url", "", "--json"][..], &["laptop", "--json"]] {
        let out = invite(&b, port, args).await;
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["url"], "<daemon-url>");
        assert!(report["code"].as_str().is_some_and(|s| !s.is_empty()));
    }
    for _ in 0..2 {
        let result = invite(&b, port, &["--revoke", "desk", "--yes"]).await;
        assert!(String::from_utf8_lossy(&result.stdout).contains("desk: revoked"));
        b.check("SELECT revoked_at IS NOT NULL AND code_hash IS NULL FROM principals WHERE principal='desk'").await;
    }
}

/// paired-someone-else, paired-mine-json. Changing just the owner must
/// preserve the existing pairing and issue no replacement code.
#[tokio::test]
#[ignore = "database_tests.py with a disposable bank"]
async fn changing_ownership_keeps_a_paired_machine() {
    let (b, port) = host().await;
    b.sql(
        "INSERT INTO principals (principal,token_hash,created_at,paired_at,board,tier)
           VALUES ('laptop','original',1,2,false,'core')",
    )
    .await;
    let same = "SELECT token_hash='original' AND paired_at=2 AND NOT board AND tier='core'
                AND code_hash IS NULL AND code_expires_at IS NULL FROM principals WHERE principal='laptop'";
    invite(&b, port, &["laptop", "--someone-else"]).await;
    b.check(same).await;
    b.check("SELECT NOT owned FROM principals WHERE principal='laptop'")
        .await;
    let out = invite(&b, port, &["laptop", "--mine", "--json"]).await;
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["owned"], true);
    assert_eq!(report["state"], "paired");
    assert!(report["code"].is_null());
    b.check(same).await;
    b.check("SELECT owned FROM principals WHERE principal='laptop'")
        .await;
}

/// reinvite-keeps-someone-else, reinvite-keeps-someone-else-json,
/// reinvite-mine. Only an explicit ownership change overrides a prior choice.
#[tokio::test]
#[ignore = "database_tests.py with a disposable bank"]
async fn reinvitation_preserves_ownership_by_default() {
    let (b, port) = host().await;
    invite(&b, port, &["laptop", "--someone-else"]).await;
    invite(&b, port, &["laptop"]).await;
    let kept =
        "SELECT NOT owned AND code_hash IS NOT NULL FROM principals WHERE principal='laptop'";
    b.check(kept).await;
    let out = invite(&b, port, &["laptop", "--json"]).await;
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["owned"], false);
    b.check(kept).await;
    invite(&b, port, &["laptop", "--mine"]).await;
    b.check("SELECT owned FROM principals WHERE principal='laptop'")
        .await;
}

/// http-empty-ca, http-missing-ca, https-empty-ca, https-missing-ca,
/// https-untrusted, https-verified. The same local service accepts a pairing
/// over HTTP, but over TLS its CA has to be in the supplied trust store.
#[tokio::test]
#[ignore = "Linux command checks in database_tests.py"]
async fn pairing_checks_the_trust_store_only_for_https() {
    let b = Bank::new(bank_for_tests::CURRENT).await;
    let plain = format!("http://127.0.0.1:{}", serve(None).await);
    let secure = format!("https://localhost:{}", serve(Some(tls())).await);
    let empty = b.home.join("empty.pem");
    File::create(&empty).unwrap();
    let missing = b.home.join("missing.pem");
    for (i, (url, ca, allowed)) in [
        (&plain, empty.clone(), true),
        (&plain, missing.clone(), true),
        (&secure, empty, false),
        (&secure, missing, false),
        (&secure, fixtures().join("other-ca.pem"), false),
        (&secure, fixtures().join("ca.pem"), true),
    ]
    .into_iter()
    .enumerate()
    {
        let file = format!("machine-{i}.token");
        let mut cmd = b.command(&["pair", url, "ABCDEFGHJKMN", "--token-file", &file, "--json"]);
        cmd.env("SSL_CERT_FILE", ca)
            .env("SSL_CERT_DIR", b.home.join("no-certs"));
        let out = tokio::process::Command::from(cmd).output().await.unwrap();
        assert_eq!(
            out.status.code(),
            Some(if allowed { 0 } else { 4 }),
            "case {i}"
        );
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["state"], if allowed { "paired" } else { "refused" });
        assert_eq!(b.home.join(file).exists(), allowed);
    }
}
