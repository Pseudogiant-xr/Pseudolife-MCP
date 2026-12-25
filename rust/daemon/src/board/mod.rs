//! The coordination board (slice W2-F, `spec.md` "Contract spec:
//! coordination board"): the agent store, addressed mail, resource leases,
//! the audit chain, wake decisions and the async receive hub, served on
//! `POST /api/coordination/<action>` and the board hooks.

pub mod canon;
pub(crate) mod conductor;
pub mod console;
pub mod db;
pub mod dispatch;
pub mod error;
pub mod host;
pub mod http;
pub mod hub;
pub mod lease;
pub mod mail;
pub mod mcp;
pub mod notice;
pub mod store;
pub mod succession;
pub mod t3;
pub mod t3_ring;
pub mod text;
pub mod wake;

#[cfg(test)]
mod clock_retry_tests;
#[cfg(test)]
mod clock_tests;
#[cfg(test)]
pub(crate) mod fixture_dsn;
#[cfg(test)]
mod host_db_tests;
#[cfg(test)]
mod host_tests;
#[cfg(test)]
mod recovery_db_tests;
#[cfg(test)]
mod roster_db_tests;
#[cfg(test)]
mod succession_db_tests;
#[cfg(test)]
mod t3_db_tests;

// The shim's byte-exact credential-shape guard and its pinned CPython 3.11
// Unicode tables, compiled into this crate from the same source files.
#[path = "../../../shim/src/cli/lease/operator/secrets.rs"]
mod secrets;
#[path = "../../../shim/src/board/unicode14.rs"]
#[allow(dead_code)]
mod unicode14;
// The shim's exact file-claim names (`repository_claims.file_claim_name`).
#[path = "../../../shim/src/board/claim_name.rs"]
#[allow(dead_code)]
mod claim_name;

use crate::auth::PrincipalStore;
use crate::config::CoordinationConfig;
use crate::service::Service;
use error::Result;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use store::{Store, WakePolicy};

pub struct Board {
    pub config: CoordinationConfig,
    pub(crate) store: Store,
    /// The coordination lock and the board's own connection.
    pub(crate) conn: tokio::sync::Mutex<db::Conn>,
    /// The bank's DSN, for calls that open a connection of their own
    /// (pairing's redemption, `principal_store.redeem`).
    pub(crate) dsn: String,
    pub(crate) pruned_at: Mutex<Option<Instant>>,
    pub(crate) hub: hub::Hub,
    pub(crate) service: Arc<Service>,
    pub(crate) principals: Arc<PrincipalStore>,
    /// The maintainer's board address, registered by the first
    /// `/api/maintainer/send` or `/repudiate` request.
    pub(crate) maintainer_identity: Mutex<Option<(String, String)>>,
    /// The daemon's own board address, registered by its first notice.
    pub(crate) daemon_identity: Mutex<Option<(String, String)>>,
    pub(crate) lease_grant_refusals: Mutex<std::collections::HashSet<i64>>,
    pub(crate) conductor: Arc<conductor::Cache>,
    /// Test seam: a send's first attempt waits on this after it took its
    /// ready service and before it stamps (`clock_retry_tests`).
    #[cfg(test)]
    pub(crate) stamp_gate: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    /// Test seam: how many sends took the clock retry.
    #[cfg(test)]
    pub(crate) clock_retries: std::sync::atomic::AtomicUsize,
    /// Test seam: how many full-tier calls declined the published ready
    /// service and waited for the initialization.
    #[cfg(test)]
    pub(crate) tier_waits: std::sync::atomic::AtomicUsize,
}

type StoreCall<'a> = Pin<Box<dyn Future<Output = Result<serde_json::Value>> + Send + 'a>>;

impl Board {
    pub fn new(
        config: CoordinationConfig,
        dsn: String,
        service: Arc<Service>,
        principals: Arc<PrincipalStore>,
    ) -> Board {
        let wake = WakePolicy {
            per_recipient_per_hour: config.wake.per_recipient_per_hour,
            urgent_per_sender_per_hour: config.wake.urgent_per_sender_per_hour,
            nightly_total: config.wake.nightly_total,
            fan_out_stagger_seconds: config.wake.fan_out_stagger_seconds,
            active_seconds: config.wake.active_seconds,
            authority_per_sender_per_hour: config.wake.authority_per_sender_per_hour,
            maintainer_per_recipient_per_hour: config.maintainer_per_recipient_per_hour,
        };
        Board {
            store: Store {
                wake,
                maintainer_principals: config.maintainer_principals.clone(),
                owners: {
                    let config = config.clone();
                    let principals = principals.clone();
                    let service = service.clone();
                    store::Owners::new(
                        move || {
                            console::owner_principals(
                                &config,
                                &crate::auth::EnvTokens::from_env(),
                                &principals,
                            )
                        },
                        move || {
                            service.snapshot().ready.is_some_and(|ready| {
                                !service.config.read_only
                                    && !ready.startup.clock_state().hlc_reseed_pending
                                    && ready.storage.resident_invalidated().is_none()
                            })
                        },
                    )
                },
            },
            config,
            conn: tokio::sync::Mutex::new(
                db::Conn::new(dsn.clone()).with_read_only(service.config.read_only),
            ),
            dsn,
            pruned_at: Mutex::new(None),
            hub: hub::Hub::default(),
            service,
            principals,
            daemon_identity: Mutex::new(None),
            lease_grant_refusals: Mutex::new(Default::default()),
            maintainer_identity: Mutex::new(None),
            conductor: Arc::default(),
            #[cfg(test)]
            stamp_gate: Mutex::new(None),
            #[cfg(test)]
            clock_retries: Default::default(),
            #[cfg(test)]
            tier_waits: Default::default(),
        }
    }

    /// One store call under the coordination lock, after the storage tier
    /// is up (the hooks' path: no prune, no instance credentials).
    pub async fn with_store<F>(&self, f: F) -> Result<serde_json::Value>
    where
        F: for<'a> FnOnce(&'a Store, &'a mut tokio_postgres::Client) -> StoreCall<'a>,
    {
        self.service
            .storage_tier()
            .await
            .map_err(error::BoardError::Internal)?;
        let mut conn = self.conn.lock().await;
        let client = conn.client().await?;
        f(&self.store, client).await
    }

    /// `coordination.title_board_names`: name the board rows of a retitled
    /// session (`Store::title_names`) under the coordination lock, once the
    /// storage tier is up; a disabled board names nothing. The caller has
    /// released the write lock and ignores any failure.
    pub async fn title_names(
        &self,
        episodes: &[String],
        title: &str,
        principal: Option<&str>,
    ) -> Result<usize> {
        if !self.config.enabled {
            return Ok(0);
        }
        self.service
            .storage_tier()
            .await
            .map_err(error::BoardError::Internal)?;
        let mut conn = self.conn.lock().await;
        let client = conn.client().await?;
        self.store
            .title_names(client, episodes, title, principal)
            .await
    }
}
