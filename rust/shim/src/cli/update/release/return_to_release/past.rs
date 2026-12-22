//! A return once its journal exists, and the rollback and recovery that read
//! it. A fault here can come after the daemon was replaced, so nothing in
//! this file is text and no function returns the shared error: each failure
//! names a [`Cause`], and [`Progress`] says what was changed.
use super::{
    ACTIVATION_LABEL, CHECKOUT_LABEL, Cause, DAEMON_CONTAINER, DAEMON_SERVICE, During,
    ENGINE_LABEL, Environment, Fault, IMPORT_RECOVERY_LIMIT, ImportRecovery, Path, Progress,
    RELEASE_LABEL, Ready, Return, Side, Stop, Update, UpdateLock, Value, compose_environment,
    data_dir, engine, fingerprint, pending, receipt, return_pending, seams, without_user,
};
use serde_json::json;

type Result<T> = std::result::Result<T, Stop>;

fn refuse<T>(cause: Cause) -> Result<T> {
    Err(Stop::check(cause))
}

/// The project's one daemon container.
fn listed_daemon(u: &Update, base: &[String], env: &Environment) -> Result<String> {
    let mut found = engine::containers(u, base, Some(env), DAEMON_SERVICE)
        .ok_or_else(|| Stop::check(Cause::FindDaemon))?;
    match (found.pop(), found.is_empty()) {
        (Some(id), true) => Ok(id),
        (None, _) => refuse(Cause::NoDaemonListed),
        (Some(_), false) => refuse(Cause::SeveralListed),
    }
}

fn image_id(u: &Update, image: &str) -> Result<String> {
    let (code, id) = u.docker_call(&["image", "inspect", "-f", "{{.Id}}", image]);
    if code != 0 || id.trim().is_empty() {
        return refuse(Cause::RollbackImage);
    }
    Ok(id.trim().into())
}

fn running(container: &Value) -> Result<()> {
    match container["State"]["Running"].as_bool() {
        Some(true) => Ok(()),
        Some(false) => refuse(Cause::Stopped),
        None => refuse(Cause::StateUnreadable),
    }
}

// The original files stay in Compose's labels for the next update. Override
// the whole services map and its storage with the resolved, checked values.
// Never print rendered config: it contains the daemon and database credentials.
fn recreate(
    u: &Update,
    progress: &mut Progress,
    side: Side,
    base: &[String],
    env: &Environment,
    config: &Value,
    service: &Value,
) -> Result<()> {
    let mut frozen = config.clone();
    let daemon = &mut frozen["services"][DAEMON_SERVICE];
    daemon["image"] = service["image"].clone();
    if !daemon["labels"].is_object() {
        daemon["labels"] = json!({});
    }
    for (k, v) in service["labels"]
        .as_object()
        .ok_or_else(|| Stop::check(Cause::ReleaseLabels))?
    {
        daemon["labels"][k] = v.clone();
    }
    let mut body = String::new();
    for field in ["services", "volumes", "networks", "configs", "secrets"] {
        if let Some(value) = frozen.get(field) {
            // Compose config already escaped literal dollars for a second parse.
            body.push_str(&format!("{field}: !override {value}\n"));
        }
    }
    let path = data_dir().join("update-engine").join(format!(
        "docker-compose.engine-frozen-{}.yml",
        uuid::Uuid::new_v4().simple()
    ));
    seams::write_atomic(&path, body.as_bytes()).during(Cause::WriteFrozen)?;
    let result = (|| {
        let mut args = base.to_vec();
        args.extend(["-f".into(), path.to_string_lossy().into_owned()]);
        let actual = engine::compose_config(u, &args, env, "").during(Cause::FrozenConfig)?;
        for field in ["volumes", "networks", "configs", "secrets"] {
            if actual[field] != frozen[field] {
                return refuse(Cause::FrozenDefinitions);
            }
        }
        if actual["services"][DAEMON_SERVICE] != frozen["services"][DAEMON_SERVICE] {
            return refuse(Cause::FrozenDaemon);
        }
        args.insert(0, "compose".into());
        args.extend(
            [
                "up",
                "-d",
                "--no-deps",
                "--no-build",
                "--pull",
                "never",
                DAEMON_SERVICE,
            ]
            .map(String::from),
        );
        progress.compose_up(u, side, &args, env)
    })();
    std::fs::remove_file(path).during(Cause::RemoveFrozen)?;
    result
}

impl Return {
    pub(super) fn read(path: &Path) -> Result<Self> {
        let fault = |fault| {
            Stop::check(Cause::Record {
                path: path.to_owned(),
                fault,
            })
        };
        let bytes = crate::board::state::read(path, IMPORT_RECOVERY_LIMIT).map_err(|_| {
            fault(match std::fs::symlink_metadata(path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Fault::Missing,
                _ => Fault::Unreadable,
            })
        })?;
        serde_json::from_slice(&bytes).map_err(|_| fault(Fault::Invalid))
    }

    /// The journal's contents, checked before anything is written.
    pub(super) fn journal(&self, replacing: bool) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(self).expect("return record serializes");
        if bytes.len() > IMPORT_RECOVERY_LIMIT {
            return refuse(Cause::RecordTooLarge);
        }
        match (return_pending(), replacing) {
            (true, false) => refuse(Cause::JournalAppeared),
            (false, true) => refuse(Cause::JournalGone),
            _ => Ok(bytes),
        }
    }

    fn checked(&self, u: &Update) -> Result<(Environment, Value)> {
        // Compose can render config even when the engine is offline.
        // Confirm availability without requiring a container during recovery.
        u.daemon_present().during(Cause::DockerSilent)?;
        let env = compose_environment(&[self.checkout.join("ops/.env")], &Environment::new());
        let config =
            engine::compose_config(u, &self.base, &env, "").during(Cause::CheckoutConfig)?;
        let recorded = without_user(&self.endpoint);
        if recorded != without_user(&u.o.daemon_url) {
            return refuse(Cause::OtherAddress(recorded));
        }
        if fingerprint(&config) != self.fingerprint {
            return refuse(Cause::CheckoutConfigChanged);
        }
        Ok((env, config))
    }

    // With no container the installer orders selections by timestamp.
    // Retire our own acceptance before clearing the journal. A crash after
    // the rename leaves no acceptance to retire on the next invocation.
    fn retire_release(&self, progress: &mut Progress) -> Result<()> {
        let accepted = engine::release_accepted();
        let Some(selection) = engine::selection(&accepted).during(Cause::ReadAcceptance)? else {
            return Ok(());
        };
        if selection == self.candidate {
            return progress.retire_acceptance();
        }
        // A forward cut interrupted before acceptance can still have the
        // prior release selection. Never remove a competing writer's choice.
        let id = self.candidate["labels"][ACTIVATION_LABEL]
            .as_str()
            .filter(|id| ImportRecovery::valid_activation(id))
            .ok_or_else(|| Stop::check(Cause::CandidateId))?;
        let previous =
            engine::selection(&accepted.with_file_name(format!("previous-release-{id}.json")))
                .during(Cause::ReadPreviousAcceptance)?;
        if previous != Some(selection) {
            return refuse(Cause::AcceptanceConflict);
        }
        Ok(())
    }

    fn verify_rollback(&self, u: &Update) -> Result<()> {
        let overlay = self.rollback["overlay"]
            .as_str()
            .ok_or_else(|| Stop::check(Cause::RollbackOverlayPath))?;
        let service = engine::selection(Path::new(overlay)).during(Cause::ReadRollbackOverlay)?;
        if service.as_ref() != Some(&self.restore_service) {
            return refuse(Cause::RollbackOverlay);
        }
        if engine::validated(&self.restore_service["labels"]).is_err() {
            return refuse(Cause::RollbackActivation);
        }
        let tag = self.rollback["tag"]
            .as_str()
            .ok_or_else(|| Stop::check(Cause::RollbackTag))?;
        if image_id(u, tag)? != self.original {
            return refuse(Cause::RollbackImageChanged);
        }
        Ok(())
    }

    fn settled(&self, u: &Update, env: &Environment, running: &Value) -> Result<()> {
        let id = listed_daemon(u, &self.base, env).map_err(|stop| {
            if return_pending() {
                return stop.several_while_pending(|| self.leftovers());
            }
            if !self.matches(running, Side::Release) {
                return stop.because(Cause::StaleReceipt);
            }
            stop
        })?;
        if id != running["Id"] {
            return refuse(Cause::OtherDaemonListed);
        }
        Ok(())
    }

    /// The container to keep, and how to know the replacement beside it.
    fn leftovers(&self) -> super::stop::Several {
        let (source, image, activation) = match &self.rollback_from {
            Some(id) => (id, &self.original, self.activation.as_str()),
            None => (
                &self.source,
                &self.image_id,
                self.candidate["labels"][ACTIVATION_LABEL]
                    .as_str()
                    .unwrap_or_default(),
            ),
        };
        super::stop::Several {
            base: self.base.clone(),
            source: source.clone(),
            image: image.clone(),
            activation: activation.into(),
        }
    }

    pub(super) fn matches(&self, running: &Value, side: Side) -> bool {
        let labels = &running["Config"]["Labels"];
        if labels[ENGINE_LABEL] != "rust" {
            return false;
        }
        if ImportRecovery::bank(running).as_ref() != Some(&self.bank) {
            return false;
        }
        match side {
            Side::Release => {
                running["Image"] == self.image_id
                    && running["Id"] != self.source
                    && running["Config"]["Image"] == self.candidate["image"]
                    && labels.get(CHECKOUT_LABEL).is_none()
                    && labels[ACTIVATION_LABEL] == self.candidate["labels"][ACTIVATION_LABEL]
                    && labels[RELEASE_LABEL] == self.candidate["labels"][RELEASE_LABEL]
            }
            Side::Checkout => {
                running["Image"] == self.original
                    && (running["Id"] == self.source
                        || running["Config"]["Image"] == self.rollback["tag"])
                    && labels[ACTIVATION_LABEL] == self.activation
                    && labels[CHECKOUT_LABEL].as_str().map(Path::new) == Some(&self.checkout)
                    && labels.get(RELEASE_LABEL).is_none()
            }
        }
    }
}

/// What the switch rests on, read again just before the journal and once the
/// release daemon answers.
pub(super) fn recheck(u: &Update, ready: &Ready) -> Result<()> {
    let Ready {
        prepared, record, ..
    } = ready;
    if prepared.postgres(u).during(Cause::FindPostgres)? != ready.postgres {
        return refuse(Cause::PostgresChanged);
    }
    if image_id(u, record.rollback["tag"].as_str().unwrap_or_default())? != record.original {
        return refuse(Cause::RollbackImageChanged);
    }
    if engine::selection(&engine::release_accepted()).during(Cause::ReadAcceptance)?
        != ready.previous_release
    {
        return refuse(Cause::AcceptanceChanged);
    }
    let overlay = Path::new(record.rollback["overlay"].as_str().unwrap_or_default());
    if engine::selection(overlay)
        .during(Cause::ReadRollbackOverlay)?
        .as_ref()
        != Some(&record.restore_service)
    {
        return refuse(Cause::RollbackOverlay);
    }
    if engine::validated(&ready.labels).during(Cause::CheckoutSelection)? != ready.selected {
        return refuse(Cause::CheckoutSelectionChanged);
    }
    if engine::compose_config(u, &record.base, &ready.source_env, "")
        .during(Cause::CheckoutConfig)?
        != ready.source_config
    {
        return refuse(Cause::CheckoutConfigChanged);
    }
    if engine::compose_config(u, &prepared.context.args, &prepared.env, "")
        .during(Cause::ReleaseConfig)?
        != prepared.config
    {
        return refuse(Cause::ReleaseConfigChanged);
    }
    Ok(())
}

pub(super) fn switch(
    u: &mut Update,
    ready: &Ready,
    journal: &[u8],
    progress: &mut Progress,
) -> Result<()> {
    progress.journal(journal)?;
    cut_over(u, ready, progress).map_err(Stop::exiting_1)?;
    progress.clear_journal()
}

fn cut_over(u: &mut Update, ready: &Ready, progress: &mut Progress) -> Result<()> {
    let Ready {
        prepared, record, ..
    } = ready;
    let (args, env, config) = (&prepared.context.args, &prepared.env, &prepared.config);
    recreate(
        u,
        progress,
        Side::Release,
        args,
        env,
        config,
        &record.candidate,
    )?;
    let token = prepared
        .token
        .as_deref()
        .ok_or_else(|| Stop::check(Cause::ReadBearer))?;
    let health = u
        .wait_health(Some(&ready.target), Some(record.schema), token)
        .during(Cause::WaitHealth)?;
    recheck(u, ready)?;
    let installed = engine::inspect(u, DAEMON_CONTAINER).during(Cause::InspectDaemon)?;
    running(&installed)?;
    if !record.matches(&installed, Side::Release) {
        return refuse(Cause::NotRelease);
    }
    progress.daemon_verified();
    if health["build"]["source"] != "release" {
        return refuse(Cause::BuildSource);
    }
    if health["build"]["git_sha"] != ready.commit {
        return refuse(Cause::BuildCommit);
    }
    if installed["Id"] != listed_daemon(u, args, env)? {
        return refuse(Cause::OtherDaemonListed);
    }
    engine::verify_identity(u, config, &installed, &u.o.daemon_url).during(Cause::CompareDaemon)?;
    progress.accept(&record.candidate)
}

/// Reads the journal's own daemon and finishes when it is verified. Runs in
/// front of every update, and at the end of a rollback with its `progress`.
pub(super) fn recover(u: &mut Update, progress: &mut Progress) -> Result<Side> {
    let record = Return::read(&pending())?;
    progress.know(&record);
    let (env, config) = record.checked(u)?;
    if let Ok(running) = engine::inspect(u, DAEMON_CONTAINER) {
        record.settled(u, &env, &running)?;
        let labels = &running["Config"]["Labels"];
        let checkout = record.matches(&running, Side::Checkout);
        let release = record.matches(&running, Side::Release);
        if running["State"]["Running"] == true
            && ((checkout && engine::validated(labels).is_ok())
                || (release && engine::validated(labels).is_ok_and(|s| s == record.candidate)))
        {
            engine::verify_identity(u, &config, &running, &u.o.daemon_url)
                .during(Cause::CompareDaemon)?;
            let health = u
                .daemon_health()
                .ok_or_else(|| Stop::check(Cause::HealthUnreadable))?;
            if health["status"] != "ok" {
                return refuse(Cause::NotHealthy);
            }
            if health["schema"] != record.schema {
                return refuse(Cause::SchemaMismatch);
            }
            let token = engine::daemon_token(&config).during(Cause::ReadBearer)?;
            if !seams::authenticated_read(&u.o.daemon_url, &token) {
                return refuse(Cause::BankRead);
            }
            progress.daemon_passed(if checkout {
                Side::Checkout
            } else {
                Side::Release
            });
            if checkout {
                record.retire_release(progress)?;
            }
            progress.clear_journal()?;
            return Ok(if checkout {
                Side::Checkout
            } else {
                Side::Release
            });
        }
        if !release && !checkout {
            return refuse(Cause::NeitherDaemon);
        }
    }
    record.verify_rollback(u)?;
    u.report.rollback = record.rollback;
    Err(Stop::check(Cause::Unfinished).exiting_1())
}

pub(super) fn rollback(
    u: &mut Update,
    id: &str,
    lock: &UpdateLock,
    progress: &mut Progress,
) -> Result<()> {
    lock.inherit_by_children().during(Cause::InheritLock)?;
    let mut record = Return::read(&receipt(id))?;
    if record.candidate["labels"][ACTIVATION_LABEL] != id {
        return refuse(Cause::ReceiptId);
    }
    progress.know(&record);
    // A later config edit or pruned tag must not send the owner of an
    // obsolete receipt chasing prerequisites for a rollback they cannot run.
    // This snapshot selects only the diagnostic. Keep the live checks below.
    let stale = !return_pending()
        && engine::inspect(u, DAEMON_CONTAINER)
            .is_ok_and(|running| !record.matches(&running, Side::Release));
    let (env, config) = record
        .checked(u)
        .and_then(|checked| {
            record.verify_rollback(u)?;
            Ok(checked)
        })
        .map_err(|stop| {
            if stale {
                stop.because(Cause::StaleReceipt)
            } else {
                stop
            }
        })?;

    let interrupted = return_pending();
    if interrupted {
        let prior = Return::read(&pending())?;
        if prior.candidate != record.candidate {
            return refuse(Cause::PendingOther);
        }
        record.rollback_from = prior.rollback_from;
    }
    if let Ok(running) = engine::inspect(u, DAEMON_CONTAINER) {
        record.settled(u, &env, &running)?;
        record.rollback_from = Some(
            running["Id"]
                .as_str()
                .ok_or_else(|| Stop::check(Cause::ContainerId))?
                .into(),
        );
        if !record.matches(&running, Side::Release) {
            if !interrupted {
                return refuse(Cause::StaleReceipt);
            }
            if !record.matches(&running, Side::Checkout) {
                return refuse(Cause::NeitherDaemon);
            }
        }
        if !interrupted
            && engine::validated(&running["Config"]["Labels"]).during(Cause::ReleaseSelection)?
                != record.candidate
        {
            return refuse(Cause::ReleaseNotSelected);
        }
    } else if !interrupted {
        return refuse(match u.daemon_presence() {
            Ok(Some(false)) => Cause::ContainerAbsent,
            Err(_) => Cause::DockerSilent,
            _ => Cause::InspectDaemon,
        });
    } else if u.daemon_present().during(Cause::DockerSilent)? {
        return refuse(Cause::InspectDaemon);
    }
    // Record which side is being replaced before Compose can create a
    // second container, even when rolling back a failed forward switch.
    let journal = record.journal(interrupted)?;
    progress.journal(&journal)?;
    recreate(
        u,
        progress,
        Side::Checkout,
        &record.base,
        &env,
        &config,
        &record.restore_service,
    )?;
    let restored = engine::inspect(u, DAEMON_CONTAINER).during(Cause::InspectDaemon)?;
    record.settled(u, &env, &restored)?;
    if !record.matches(&restored, Side::Checkout) {
        return refuse(Cause::NotCheckout);
    }
    progress.daemon_verified();
    running(&restored)?;
    engine::verify_identity(u, &config, &restored, &u.o.daemon_url).during(Cause::CompareDaemon)?;
    let token = engine::daemon_token(&config).during(Cause::ReadBearer)?;
    u.wait_health(Some(&record.version), Some(record.schema), &token)
        .during(Cause::WaitHealth)?;
    if return_pending() {
        recover(u, progress)?;
    }
    Ok(())
}
