//! An attended change of image provenance. The checkout still owns its
//! selection and project files, so the original daemon can be put back.
use super::*;
use engine::{ACTIVATION_LABEL, CHECKOUT_LABEL, ENGINE_LABEL, RELEASE_LABEL};

fn pending() -> PathBuf {
    data_dir().join("update-engine/pending-return")
}

pub(crate) fn return_pending() -> bool {
    !matches!(fs::symlink_metadata(pending()), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

#[derive(Serialize, Deserialize)]
struct Return {
    bank: (String, String, String),
    source: String,
    rollback_from: Option<String>,
    original: String,
    checkout: PathBuf,
    activation: String,
    candidate: Value,
    image_id: String,
    rollback: Value,
    restore_service: Value,
    commands: Vec<String>,
    base: Vec<String>,
    fingerprint: String,
    version: String,
    schema: i64,
    endpoint: String,
}

// Facts are literals or fixed field names. Never render Compose or inspection values.
const BEFORE: &str = "No daemon replacement or selection write by this check.";
const SAVED: &str = "Backup and rollback tag recorded. No daemon replacement started.";
const JOURNAL: &str = "The journal was written. Run update --check to inspect recovery.";
const RESTORED: &str = "Rollback recreation ran. The journal remains. Run update --check.";
const HELD: &str = "Recovery journal retained. No selection was overwritten.";

fn refusal(fact: &str, progress: &str) -> UpdateError {
    UpdateError::usage(format!("{fact}. {progress}"))
}

// Preserve the exit status of shared checks without echoing untrusted labels.
fn diagnostic(mut error: UpdateError, fact: &str, progress: &str) -> UpdateError {
    error.message = refusal(fact, progress).message;
    error
}

fn stale_receipt() -> UpdateError {
    refusal(
        "receipt: expected matching release, found different daemon and no journal. Nothing here to roll back with this receipt",
        BEFORE,
    )
}

fn daemon_settings(config: &Value) -> Result<Value> {
    let mut service = config["services"][DAEMON_SERVICE].clone();
    let fields = service.as_object_mut().ok_or_else(|| {
        refusal(
            "Compose daemon: expected a service object, found missing or unreadable",
            BEFORE,
        )
    })?;
    for key in ["image", "build", "pull_policy"] {
        fields.remove(key);
    }
    if let Some(labels) = fields.get_mut("labels").and_then(Value::as_object_mut) {
        if labels.get(ENGINE_LABEL).is_some_and(|v| v != "rust") {
            return Err(refusal(
                "Compose engine: expected Rust or no override, found another value",
                BEFORE,
            ));
        }
        for key in [CHECKOUT_LABEL, ACTIVATION_LABEL, RELEASE_LABEL] {
            if labels.contains_key(key) {
                return Err(refusal(
                    &format!("Compose labels: expected no reserved {key}, found override"),
                    BEFORE,
                ));
            }
        }
        labels.remove(ENGINE_LABEL);
    }
    Ok(service)
}

fn fingerprint(config: &Value) -> String {
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(config).expect("compose config"))
    )
}

fn receipt(id: &str) -> PathBuf {
    data_dir()
        .join("update-engine")
        .join(format!("return-{id}.json"))
}

// The original files stay in Compose's labels for the next update. Override
// the whole services map and its storage with the resolved, checked values.
// Never print rendered config: it contains the daemon and database credentials.
fn recreate(
    u: &Update,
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
    for (k, v) in service["labels"].as_object().ok_or_else(|| {
        refusal(
            "replacement labels: expected a map, found missing or unreadable",
            JOURNAL,
        )
    })? {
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
    seams::write_atomic(&path, body.as_bytes())?;
    let result = (|| {
        let mut args = base.to_vec();
        args.extend(["-f".into(), path.to_string_lossy().into_owned()]);
        let actual = engine::compose_config(
            u,
            &args,
            env,
            "Compose must support !override to preserve the verified daemon configuration",
        )?;
        for field in ["volumes", "networks", "configs", "secrets"] {
            if actual[field] != frozen[field] {
                return Err(refusal(
                    &format!("frozen {field}: expected original definitions, found differences"),
                    JOURNAL,
                ));
            }
        }
        if actual["services"][DAEMON_SERVICE] != frozen["services"][DAEMON_SERVICE] {
            return Err(refusal(
                "frozen daemon: expected original service settings, found differences",
                JOURNAL,
            ));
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
        if u.command(&args, Some(env), 3600, false).0 != 0 {
            return Err(UpdateError::new(format!(
                "Compose up: expected success, found command failure. {JOURNAL}"
            )));
        }
        Ok(())
    })();
    fs::remove_file(path)?;
    result
}

impl Return {
    fn read(path: &Path) -> Result<Self> {
        let bytes = crate::board::state::read(path, IMPORT_RECOVERY_LIMIT).map_err(|_| {
            refusal(
                "cannot read the return record: expected readable file, found missing or unreadable file",
                BEFORE,
            )
        })?;
        serde_json::from_slice(&bytes).map_err(|_| {
            refusal(
                "cannot read the return record: expected valid record, found invalid contents",
                BEFORE,
            )
        })
    }

    fn checked(&self, u: &Update) -> Result<(Environment, Value)> {
        // Compose can render config even when the engine is offline.
        // Confirm availability without requiring a container during recovery.
        u.daemon_present().map_err(|e| {
            diagnostic(e, "recovery Docker check: expected a response, found Docker unavailable. Check access or start Docker and retry", "No selection was written by this check.")
        })?;
        let env = compose_environment(&[self.checkout.join("ops/.env")], &Environment::new());
        let config = engine::compose_config(
            u,
            &self.base,
            &env,
            "restore the original checkout configuration before rollback",
        )?;
        if self.endpoint != u.o.daemon_url {
            return Err(refusal(
                "daemon endpoint: expected recorded URL, found a different URL",
                BEFORE,
            ));
        }
        if fingerprint(&config) != self.fingerprint {
            return Err(refusal(
                "Compose fingerprint: expected recorded configuration, found changed configuration",
                BEFORE,
            ));
        }
        Ok((env, config))
    }

    // With no container the installer orders selections by timestamp.
    // Retire our own acceptance before clearing the journal. A crash after
    // the rename leaves no acceptance to retire on the next invocation.
    fn retire_release(&self) -> Result<()> {
        let accepted = engine::release_accepted();
        let Some(selection) = engine::selection(&accepted)? else {
            return Ok(());
        };
        if selection == self.candidate {
            let backup = accepted.with_file_name(format!(
                "rolled-back-release-{}.json",
                uuid::Uuid::new_v4().simple()
            ));
            fs::rename(accepted, backup)?;
            return Ok(());
        }
        // A forward cut interrupted before acceptance can still have the
        // prior release selection. Never remove a competing writer's choice.
        let id = self.candidate["labels"][ACTIVATION_LABEL]
            .as_str()
            .ok_or_else(|| {
                refusal(
                    "stored release activation: expected a string, found missing or unreadable",
                    HELD,
                )
            })?;
        if !ImportRecovery::valid_activation(id) {
            return Err(refusal(
                "stored release activation: expected valid ID, found invalid ID",
                HELD,
            ));
        }
        if engine::selection(&accepted.with_file_name(format!("previous-release-{id}.json")))?
            != Some(selection)
        {
            return Err(refusal(
                "docker-compose.release-accepted.json conflicts with the return record: expected candidate or previous selection, found neither",
                "Neither selection was overwritten. Recovery journal retained.",
            ));
        }
        Ok(())
    }

    fn verify_rollback(&self, u: &Update) -> Result<()> {
        let overlay = self.rollback["overlay"].as_str().ok_or_else(|| {
            refusal(
                "rollback overlay path: expected a string, found missing or unreadable",
                BEFORE,
            )
        })?;
        if engine::selection(Path::new(overlay))?.as_ref() != Some(&self.restore_service) {
            return Err(refusal(
                "rollback overlay: expected recorded service, found missing or different service",
                BEFORE,
            ));
        }
        if engine::validated(&self.restore_service["labels"]).is_err() {
            return Err(refusal(
                "rollback activation: expected accepted checkout, found unverifiable selection",
                BEFORE,
            ));
        }
        let tag = self.rollback["tag"].as_str().ok_or_else(|| {
            refusal(
                "rollback tag: expected a string, found missing or unreadable",
                BEFORE,
            )
        })?;
        if u.return_image_id(tag, "rollback image", BEFORE)? != self.original {
            return Err(refusal(
                "rollback image ID: expected original image, found different image",
                BEFORE,
            ));
        }
        Ok(())
    }

    fn settled(&self, u: &Update, env: &Environment, running: &Value) -> Result<()> {
        let id = engine::container(u, &self.base, Some(env), DAEMON_SERVICE).map_err(|_| {
            if !return_pending() {
                if !self.matches(running, true) {
                    return stale_receipt();
                }
                return refusal("Compose lookup: expected one daemon, found no unique readable result", BEFORE);
            }
            let (source, image, activation, retry) = match &self.rollback_from {
                Some(id) => (
                    id,
                    &self.original,
                    self.activation.as_str(),
                    format!("Then retry the rollback with this command.\n{}", self.commands.join("\n")),
                ),
                None => (
                    &self.source,
                    &self.image_id,
                    self.candidate["labels"][ACTIVATION_LABEL].as_str().unwrap_or_default(),
                    "Then retry update.".to_owned(),
                ),
            };
            UpdateError::usage(format!(
                "Recovery is pending. Compose lookup expected one daemon but found no unique readable result. Journal retained. Inspect docker compose {} ps -a. Keep the source daemon {source}. If Compose left a second, stopped replacement, verify its image {image} and activation {activation} before removing only that replacement without volumes. {retry}",
                display(&self.base)
            ))
        })?;
        if id != running["Id"] {
            return Err(refusal(
                "Compose identity: expected inspected container ID, found mismatch",
                if return_pending() { JOURNAL } else { BEFORE },
            ));
        }
        Ok(())
    }

    fn matches(&self, running: &Value, released: bool) -> bool {
        let labels = &running["Config"]["Labels"];
        if labels[ENGINE_LABEL] != "rust" {
            return false;
        }
        if ImportRecovery::bank(running).as_ref() != Some(&self.bank) {
            return false;
        }
        if released {
            running["Image"] == self.image_id
                && running["Id"] != self.source
                && running["Config"]["Image"] == self.candidate["image"]
                && labels.get(CHECKOUT_LABEL).is_none()
                && labels[ACTIVATION_LABEL] == self.candidate["labels"][ACTIVATION_LABEL]
                && labels[RELEASE_LABEL] == self.candidate["labels"][RELEASE_LABEL]
        } else {
            running["Image"] == self.original
                && (running["Id"] == self.source
                    || running["Config"]["Image"] == self.rollback["tag"])
                && labels[ACTIVATION_LABEL] == self.activation
                && labels[CHECKOUT_LABEL].as_str().map(Path::new) == Some(&self.checkout)
                && labels.get(RELEASE_LABEL).is_none()
        }
    }

    fn save(&self, replacing: bool) -> Result<()> {
        let bytes = serde_json::to_vec(self).expect("return record serializes");
        if bytes.len() > IMPORT_RECOVERY_LIMIT {
            return Err(refusal(
                "return journal: expected record within size limit, found oversized record",
                "Journal not written. Check the saved receipt.",
            ));
        }
        if return_pending() != replacing {
            return Err(refusal(
                "return journal: expected unchanged presence, found concurrent change",
                "Journal not written. Run update --check.",
            ));
        }
        seams::write_atomic(&pending(), &bytes)
    }
}

impl Update {
    pub(crate) fn check_return_recovery(&mut self) -> Result<()> {
        if !return_pending() {
            return Ok(());
        }
        let record = Return::read(&pending())?;
        let (env, config) = record.checked(self)?;
        if let Ok(running) = engine::inspect(self, DAEMON_CONTAINER) {
            record.settled(self, &env, &running)?;
            let labels = &running["Config"]["Labels"];
            if running["State"]["Running"] == true
                && ((record.matches(&running, false) && engine::validated(labels).is_ok())
                    || (record.matches(&running, true)
                        && engine::validated(labels).is_ok_and(|s| s == record.candidate)))
            {
                engine::verify_identity(self, &config, &running, &self.o.daemon_url)?;
                let health = self.daemon_health().ok_or_else(|| {
                    refusal(
                        "recovery health: expected response, found unreadable response",
                        HELD,
                    )
                })?;
                if health["status"] != "ok" {
                    return Err(refusal(
                        "recovery status: expected ok, found missing or unhealthy status",
                        HELD,
                    ));
                }
                if health["schema"] != record.schema {
                    return Err(refusal(
                        "recovery schema: expected recorded schema, found mismatch",
                        HELD,
                    ));
                }
                if !seams::authenticated_read(&self.o.daemon_url, &engine::daemon_token(&config)?) {
                    return Err(refusal(
                        "bank read: expected authenticated access, found failed read",
                        HELD,
                    ));
                }
                if record.matches(&running, false) {
                    record.retire_release()?;
                }
                fs::remove_file(pending())?;
                return Ok(());
            }
            if !record.matches(&running, true) && !record.matches(&running, false) {
                return Err(refusal(
                    "recovery identity: expected recorded checkout or release, found neither",
                    HELD,
                ));
            }
        }
        record.verify_rollback(self)?;
        self.report.rollback = record.rollback;
        self.rollback_lines = record.commands;
        Err(self.rollback_error("The return to release management was interrupted. Verify the original checkout and rollback tag, restore the checkout daemon below, then retry the switch."))
    }

    pub(crate) fn rollback_return(&mut self, id: &str) -> Result<()> {
        let mut record = Return::read(&receipt(id))?;
        if record.candidate["labels"][ACTIVATION_LABEL] != id {
            return Err(refusal(
                "receipt activation: expected requested ID, found mismatch",
                BEFORE,
            ));
        }
        // A later config edit or pruned tag must not send the owner of an
        // obsolete receipt chasing prerequisites for a rollback they cannot run.
        // This snapshot selects only the diagnostic. Keep the live checks below.
        let stale = !return_pending()
            && engine::inspect(self, DAEMON_CONTAINER)
                .is_ok_and(|running| !record.matches(&running, true));
        let (env, config) = record
            .checked(self)
            .and_then(|checked| {
                record.verify_rollback(self)?;
                Ok(checked)
            })
            .map_err(|mut error| {
                if stale {
                    error.message = stale_receipt().message;
                }
                error
            })?;

        let interrupted = return_pending();
        if interrupted {
            let prior = Return::read(&pending())?;
            if prior.candidate != record.candidate {
                return Err(refusal(
                    "pending activation: expected receipt candidate, found a different candidate",
                    HELD,
                ));
            }
            record.rollback_from = prior.rollback_from;
        }
        if let Ok(running) = engine::inspect(self, DAEMON_CONTAINER) {
            record.settled(self, &env, &running)?;
            record.rollback_from = Some(
                running["Id"]
                    .as_str()
                    .ok_or_else(|| {
                        refusal(
                            "rollback source ID: expected a string, found missing or unreadable",
                            BEFORE,
                        )
                    })?
                    .into(),
            );
            if !record.matches(&running, true) {
                if !interrupted {
                    return Err(stale_receipt());
                }
                if !record.matches(&running, false) {
                    return Err(refusal(
                        "interrupted rollback: expected recorded source or replacement, found neither",
                        HELD,
                    ));
                }
            }
            if !interrupted
                && engine::validated(&running["Config"]["Labels"]).map_err(|e| {
                    diagnostic(
                        e,
                        "rollback activation: expected accepted release, found no verifiable match",
                        BEFORE,
                    )
                })? != record.candidate
            {
                return Err(refusal(
                    "release selection: expected receipt candidate, found different selection",
                    BEFORE,
                ));
            }
        } else if !interrupted {
            return Err(match self.daemon_presence() {
                Ok(Some(false)) => refusal(
                    "rollback container: expected present, found absent. Verify the selected deployment before restoring its container",
                    BEFORE,
                ),
                Err(_) => refusal(
                    "rollback Docker check: expected a response, found Docker unavailable. Check access or start Docker and retry",
                    BEFORE,
                ),
                _ => refusal(
                    "rollback inspection: expected container details, found unreadable response",
                    BEFORE,
                ),
            });
        } else if self.daemon_present()? {
            return Err(refusal(
                "pending rollback: expected inspectable container, found present but unreadable container",
                HELD,
            ));
        }
        // Record which side is being replaced before Compose can create a
        // second container, even when rolling back a failed forward switch.
        record.save(interrupted)?;
        recreate(self, &record.base, &env, &config, &record.restore_service)?;
        let restored = engine::inspect(self, DAEMON_CONTAINER).map_err(|e| {
            diagnostic(
                e,
                "rollback result: expected checkout details, found unreadable response",
                RESTORED,
            )
        })?;
        record.settled(self, &env, &restored)?;
        if !record.matches(&restored, false) {
            return Err(refusal(
                "restored identity: expected original checkout, found mismatch",
                RESTORED,
            ));
        }
        if restored["State"]["Running"] != true {
            return Err(refusal(
                "restored state: expected running, found stopped or unreadable state",
                RESTORED,
            ));
        }
        engine::verify_identity(self, &config, &restored, &self.o.daemon_url)?;
        self.wait_health(
            Some(&record.version),
            Some(record.schema),
            &engine::daemon_token(&config)?,
        )?;
        self.check_return_recovery().map_err(|mut error| {
            // This check also runs independently, before any recreation.
            error.message = format!("Rollback recreation ran. {}", error.message);
            error
        })?;
        self.step("Restored the original checkout daemon and verified bank access.");
        Ok(())
    }

    fn return_image(&self, target: &str) -> Result<(String, String)> {
        let bytes = seams::download(&format!(
            "{}/RELEASE-READY.json",
            Self::release_base(target)?
        ))?
        .ok_or_else(|| refusal("release marker: expected download, found no asset", BEFORE))?;
        let marker: Value = serde_json::from_slice(&bytes).map_err(|_| {
            refusal(
                "release marker: expected JSON, found invalid document",
                BEFORE,
            )
        })?;
        let digest = marker["images"]["pseudolife-daemon-rust"]
            .as_str()
            .ok_or_else(|| {
                refusal(
                    "release digest: expected a string, found missing or unreadable",
                    BEFORE,
                )
            })?;
        let commit = marker["commit"].as_str().ok_or_else(|| {
            refusal(
                "release commit: expected a string, found missing or unreadable",
                BEFORE,
            )
        })?;
        if marker["version"] != target {
            return Err(refusal(
                "release marker version: expected requested version, found mismatch",
                BEFORE,
            ));
        }
        if !digest
            .strip_prefix("sha256:")
            .is_some_and(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(refusal(
                "release digest format: expected SHA-256, found invalid digest",
                BEFORE,
            ));
        }
        if commit.len() != 40 {
            return Err(refusal(
                "release commit length: expected 40 characters, found wrong length",
                BEFORE,
            ));
        }
        if !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(refusal(
                "release commit format: expected hexadecimal, found invalid characters",
                BEFORE,
            ));
        }
        Ok((format!("{RUST_IMAGE}@{digest}"), commit.into()))
    }

    fn return_image_id(&self, image: &str, check: &str, progress: &str) -> Result<String> {
        let (code, id) = self.docker_call(&["image", "inspect", "-f", "{{.Id}}", image]);
        if code != 0 {
            return Err(refusal(
                &format!("{check}: expected readable ID, found inspection failure"),
                progress,
            ));
        }
        if id.trim().is_empty() {
            return Err(refusal(
                &format!("{check}: expected nonempty ID, found empty response"),
                progress,
            ));
        }
        Ok(id.trim().into())
    }

    pub(crate) fn return_to_release(&mut self) -> Result<()> {
        let target =
            self.o.tag.clone().ok_or_else(|| {
                refusal("return target: expected release tag, found none", BEFORE)
            })?;
        if self.inspect_import()?.is_some() {
            return Err(refusal(
                "bank import: expected no unfinished import, found pending import",
                BEFORE,
            ));
        }
        if version_key(&target).is_none() {
            return Err(refusal(
                "target version: expected release number, found unsupported format",
                BEFORE,
            ));
        }
        if version_key(&target) > version_key(env!("CARGO_PKG_VERSION")) {
            return Err(refusal(
                "client version: expected support for the target, found newer target",
                BEFORE,
            ));
        }
        let presence = self.daemon_presence().map_err(|e| {
            diagnostic(e, "return Docker check: expected a response, found Docker unavailable. Check access or start Docker and retry", BEFORE)
        })?;
        match presence {
            Some(true) => {}
            Some(false) => {
                return Err(refusal(
                    "return container: expected present, found absent. Verify the selected deployment before restoring its container",
                    BEFORE,
                ));
            }
            None => {
                return Err(refusal(
                    "local Docker: expected a local container lookup, found no local result",
                    BEFORE,
                ));
            }
        }
        let running = engine::inspect(self, DAEMON_CONTAINER).map_err(|_| {
            refusal(
                "return inspection: expected container details, found unreadable response",
                BEFORE,
            )
        })?;
        let labels = &running["Config"]["Labels"];
        if labels[RELEASE_LABEL].is_string()
            && labels.get(CHECKOUT_LABEL).is_none()
            && labels[ENGINE_LABEL] == "rust"
        {
            engine::validated(labels).map_err(|e| {
                diagnostic(
                    e,
                    "release activation: expected recorded release, found no verifiable match",
                    BEFORE,
                )
            })?;
            return Err(refusal(
                "return mode: expected checkout, found daemon already release-managed. Run pseudolife-mcp update without --return-to-release",
                BEFORE,
            ));
        }
        let repo = PathBuf::from(labels[CHECKOUT_LABEL].as_str().ok_or_else(|| {
            refusal(
                "checkout label: expected a path, found missing or unreadable",
                BEFORE,
            )
        })?);
        let activation = labels[ACTIVATION_LABEL].as_str().ok_or_else(|| {
            refusal(
                "activation label: expected a string, found missing or unreadable",
                BEFORE,
            )
        })?;
        if !ImportRecovery::valid_activation(activation) {
            return Err(refusal(
                "activation format: expected a valid ID, found invalid ID",
                BEFORE,
            ));
        }
        let selected = engine::validated(labels).map_err(|e| {
            diagnostic(
                e,
                "checkout selection: expected accepted activation, found no verifiable match",
                BEFORE,
            )
        })?;
        if !repo.is_absolute() {
            return Err(refusal(
                "checkout path: expected absolute path, found relative path",
                BEFORE,
            ));
        }
        if running["State"]["Running"] != true {
            let fact = if running["State"]["Running"] == false {
                "checkout state: expected running, found stopped. Start the daemon and retry"
            } else {
                "checkout state: expected running, found unreadable state"
            };
            return Err(refusal(fact, BEFORE));
        }
        if labels[ENGINE_LABEL] != "rust" {
            return Err(refusal(
                "daemon engine: expected Rust, found different or missing label",
                BEFORE,
            ));
        }
        if labels.get(RELEASE_LABEL).is_some() {
            return Err(refusal(
                "checkout labels: expected no release label, found release label",
                BEFORE,
            ));
        }
        if selected["labels"][CHECKOUT_LABEL] != labels[CHECKOUT_LABEL] {
            return Err(refusal(
                "checkout selection: expected matching checkout path, found mismatch",
                BEFORE,
            ));
        }
        if selected["labels"].get(RELEASE_LABEL).is_some() {
            return Err(refusal(
                "selection labels: expected no release label, found release label",
                BEFORE,
            ));
        }
        self.refuse_unsupported_daemon_host()?;
        let previous_release = engine::selection(&engine::release_accepted())?;
        let before = self.daemon_health();
        // Preparation checks the published port before diagnosing missing health.
        let prepared = self.prepare_release("rust", true, &target, before.as_ref())?;
        let before = before.ok_or_else(|| {
            refusal(
                "daemon health: expected response, found unreadable response",
                BEFORE,
            )
        })?;
        let current = before["version"].as_str().ok_or_else(|| {
            refusal(
                "health version: expected a string, found missing or unreadable",
                BEFORE,
            )
        })?;
        if !plain_release(current) {
            return Err(refusal(
                "health version: expected a release version, found invalid version",
                BEFORE,
            ));
        }
        self.refuse_downgrade(Some(current), &target)?;
        self.report.current = Some(current.into());
        self.report.target = Some(target.clone());
        let schema = before["schema"].as_i64().ok_or_else(|| {
            refusal(
                "health schema: expected an integer, found missing or unreadable",
                BEFORE,
            )
        })?;
        self.schema_before = Some(schema);
        let context = &prepared.context;
        let env = &prepared.env;
        let config = &prepared.config;
        let daemon = prepared.daemon();
        let ops = repo.join("ops");
        let original_env = ops.join(".env");
        if context.checkout.as_deref().map(canonical) != Some(canonical(&repo)) {
            return Err(refusal(
                "project checkout: expected labelled path, found mismatch",
                BEFORE,
            ));
        }
        if context.env_files != [original_env.clone()] {
            return Err(refusal(
                "Compose environment: expected only checkout ops/.env, found different file list",
                BEFORE,
            ));
        }
        if !original_env.is_file() {
            return Err(refusal(
                "checkout ops/.env: expected regular file, found missing or inaccessible file",
                BEFORE,
            ));
        }
        if labels["com.docker.compose.project.environment_file"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && Path::new(s) != original_env)
        {
            return Err(refusal(
                "environment file: expected checkout ops/.env, found a different file",
                BEFORE,
            ));
        }
        if running["Id"] != daemon {
            return Err(refusal(
                "prepared daemon: expected original ID, found mismatch",
                BEFORE,
            ));
        }
        if running["Config"] != context.running["Config"] {
            return Err(refusal(
                "prepared configuration: expected original settings, found differences",
                BEFORE,
            ));
        }
        if running["Image"] != context.running["Image"] {
            return Err(refusal(
                "prepared image: expected original image ID, found mismatch",
                BEFORE,
            ));
        }
        if prepared.import_status(self)?.pending() {
            return Err(refusal(
                "prepared import: expected complete import, found pending import",
                BEFORE,
            ));
        }
        model_volumes(config)?;
        let files: Vec<_> = labels["com.docker.compose.project.config_files"]
            .as_str()
            .ok_or_else(|| {
                refusal(
                    "Compose file label: expected file list, found missing or unreadable",
                    BEFORE,
                )
            })?
            .split(',')
            .map(PathBuf::from)
            .filter(|p| !engine_overlay(p) || *p == ops.join("docker-compose.rust-daemon.yml"))
            .collect();
        if files.first() != Some(&ops.join("docker-compose.yml")) {
            return Err(refusal(
                "Compose base: expected checkout docker-compose.yml first, found different file list",
                BEFORE,
            ));
        }
        if files.iter().any(|p| !p.is_file()) {
            return Err(refusal(
                "Compose inputs: expected regular files, found missing or inaccessible file",
                BEFORE,
            ));
        }
        if !files.contains(&ops.join("docker-compose.rust-daemon.yml")) {
            return Err(refusal(
                "Compose files: expected the Rust override, found no Rust override",
                BEFORE,
            ));
        }
        let mut base = vec![
            "-p".into(),
            config["name"]
                .as_str()
                .ok_or_else(|| {
                    refusal(
                        "Compose project: expected project name, found missing or unreadable",
                        BEFORE,
                    )
                })?
                .into(),
        ];
        base.extend(compose_args(&files, &context.env_files));
        let source_env = compose_environment(&context.env_files, &Environment::new());
        let original_config = engine::compose_config(
            self,
            &base,
            &source_env,
            "cannot resolve the original checkout for rollback",
        )?;
        let source_id = engine::container(self, &base, Some(&source_env), DAEMON_SERVICE)?;
        engine::verify_checkout_identity(self, &original_config, &running, &source_id)?;
        if daemon_settings(&original_config)? != daemon_settings(config)? {
            return Err(refusal(
                "daemon settings: expected unchanged settings, found differences",
                BEFORE,
            ));
        }
        if engine::container(self, &context.args, Some(env), DAEMON_SERVICE)? != source_id {
            return Err(refusal(
                "release project: expected checkout daemon ID, found different ID",
                BEFORE,
            ));
        }
        let pg = self.release_disk(&prepared)?.ok_or_else(|| {
            refusal(
                "bank storage: expected database container, found none",
                BEFORE,
            )
        })?;
        let (image, commit) = self.return_image(&target)?;
        self.pull_release_image(&image, "rust", &target)?;
        let image_id = self.return_image_id(&image, "published image", BEFORE)?;
        if self.release_image_schema(&image, "rust")? != schema {
            return Err(refusal(
                "release schema: expected running bank schema, found mismatch",
                "Image pulled. No daemon replacement started.",
            ));
        }
        self.selected_engine = "rust".into();
        let ownership = self.ownership_preflight(&running)?;
        let backups = self.backup_around_ownership(ownership.as_ref(), &running, |u| {
            u.builtin_backup(&pg, daemon, &data_dir().join("backups"))
        })?;
        if backups["state_archive"].is_null() {
            return Err(refusal(
                "backup: expected state_archive, found none",
                "Backup attempted. No daemon replacement started.",
            ));
        }
        if backups["dump"].is_null() {
            return Err(refusal(
                "backup: expected dump, found none",
                "Backup attempted. No daemon replacement started.",
            ));
        }
        self.check_config(&image, config, true)?;
        self.provision_models(&image, config)?;
        let original = running["Image"].as_str().ok_or_else(|| {
            refusal(
                "checkout image: expected image ID, found missing or unreadable",
                "Backup recorded. No daemon replacement started.",
            )
        })?;
        let rollback = format!(
            "pseudolife-daemon-rust:{current}-{}",
            self.rollback_suffix()
        );
        engine::tag_validated(self, original, &rollback)?;
        let new_id = uuid::Uuid::new_v4().simple().to_string();
        let directory = data_dir().join("update-engine");
        let overlay = directory.join(format!("docker-compose.rollback-{new_id}.json"));
        let restore_service = engine::rollback_service(&running, &rollback, Some(&repo));
        engine::write_overlay(&overlay, &restore_service)?;
        // Keep the original checkout selection intact throughout the return.
        let invoke = if cfg!(windows) { "& " } else { "" };
        let updater = std::env::current_exe()?;
        self.rollback_lines = vec![format!(
            "{invoke}{} update --rollback-return {new_id} --daemon-url {}",
            seams::quote(&updater.to_string_lossy()),
            seams::quote(&self.o.daemon_url)
        )];
        self.report.rollback = json!({"tag":rollback,"image_id":original,"state":"tagged","overlay":overlay,"backup":backups});
        let candidate = json!({"image":image,"labels":{ENGINE_LABEL:"rust",RELEASE_LABEL:target,ACTIVATION_LABEL:new_id}});
        let record = Return {
            bank: ImportRecovery::bank(&running).ok_or_else(|| {
                refusal(
                    "bank identity: expected recorded mounts, found unverifiable mounts",
                    SAVED,
                )
            })?,
            source: source_id,
            rollback_from: None,
            original: original.into(),
            checkout: repo.clone(),
            activation: activation.into(),
            candidate,
            image_id,
            rollback: self.report.rollback.clone(),
            restore_service,
            commands: self.rollback_lines.clone(),
            base: base.clone(),
            fingerprint: fingerprint(&original_config),
            version: current.into(),
            schema,
            endpoint: self.o.daemon_url.clone(),
        };
        self.report.rollback["commands"] = json!(self.rollback_lines);
        let check = |u: &Update, progress: &str| -> Result<()> {
            if prepared.postgres(u)? != pg {
                return Err(refusal(
                    "database container recheck: expected original value, found change",
                    progress,
                ));
            }
            if u.return_image_id(&rollback, "rollback tag", progress)? != original {
                return Err(refusal(
                    "rollback tag image ID recheck: expected original value, found change",
                    progress,
                ));
            }
            if engine::selection(&engine::release_accepted())? != previous_release {
                return Err(refusal(
                    "release acceptance recheck: expected original value, found change",
                    progress,
                ));
            }
            if engine::selection(&overlay)?.as_ref() != Some(&record.restore_service) {
                return Err(refusal(
                    "rollback overlay recheck: expected original value, found change",
                    progress,
                ));
            }
            let current = engine::validated(labels).map_err(|e| {
                diagnostic(e, "checkout activation recheck: expected valid selection, found no verifiable match", progress)
            })?;
            if current != selected {
                return Err(refusal(
                    "checkout selection recheck: expected original value, found change",
                    progress,
                ));
            }
            if engine::compose_config(u, &base, &source_env, "cannot recheck the checkout")?
                != original_config
            {
                return Err(refusal(
                    "checkout configuration recheck: expected original value, found change",
                    progress,
                ));
            }
            if engine::compose_config(u, &context.args, env, "cannot recheck the release")?
                != *config
            {
                return Err(refusal(
                    "release configuration recheck: expected original value, found change",
                    progress,
                ));
            }
            Ok(())
        };
        check(self, SAVED)?;
        let last = engine::inspect(self, DAEMON_CONTAINER).map_err(|e| {
            diagnostic(
                e,
                "checkout inspection recheck: expected daemon details, found unreadable response",
                SAVED,
            )
        })?;
        if last["State"]["Running"] != true {
            let fact = if last["State"]["Running"] == false {
                "checkout state recheck: expected running, found stopped. Start the daemon and retry"
            } else {
                "checkout state recheck: expected running, found unreadable state"
            };
            return Err(refusal(fact, SAVED));
        }
        if !record.matches(&last, false) {
            return Err(refusal(
                "checkout identity recheck: expected original checkout, found mismatch",
                SAVED,
            ));
        }
        if last["Config"] != running["Config"] {
            return Err(refusal(
                "container configuration recheck: expected original settings, found change",
                SAVED,
            ));
        }
        if last["Id"] != daemon {
            return Err(refusal(
                "daemon ID recheck: expected original ID, found replacement",
                SAVED,
            ));
        }
        if let Some(previous) = previous_release.as_ref() {
            engine::write_overlay(
                &directory.join(format!("previous-release-{new_id}.json")),
                previous,
            )?;
        }
        seams::write_atomic(
            &receipt(&new_id),
            &serde_json::to_vec(&record).expect("return record"),
        )?;
        record.save(false).map_err(|mut error| {
            error.message = format!(
                "Return receipt saved. No replacement started. {}",
                error.message
            );
            error
        })?;
        let result = (|| {
            recreate(self, &context.args, env, config, &record.candidate)?;
            let health = self.wait_health(
                Some(&target),
                Some(schema),
                prepared.token.as_deref().ok_or_else(|| {
                    refusal(
                        "release authentication: expected bearer, found none",
                        JOURNAL,
                    )
                })?,
            )?;
            check(self, JOURNAL)?;
            let installed = engine::inspect(self, DAEMON_CONTAINER).map_err(|e| {
                diagnostic(
                    e,
                    "release inspection: expected replacement details, found unreadable response",
                    JOURNAL,
                )
            })?;
            if installed["State"]["Running"] != true {
                return Err(refusal(
                    "release state: expected running, found stopped or unreadable state",
                    JOURNAL,
                ));
            }
            if !record.matches(&installed, true) {
                return Err(refusal(
                    "release identity: expected candidate, found mismatch",
                    JOURNAL,
                ));
            }
            if health["build"]["source"] != "release" {
                return Err(refusal(
                    "build source: expected release, found missing or different source",
                    JOURNAL,
                ));
            }
            if health["build"]["git_sha"] != commit {
                return Err(refusal(
                    "build revision: expected published commit, found mismatch",
                    JOURNAL,
                ));
            }
            if installed["Id"] != engine::container(self, &context.args, Some(env), DAEMON_SERVICE)?
            {
                return Err(refusal(
                    "installed ID: expected project container, found mismatch",
                    JOURNAL,
                ));
            }
            engine::verify_identity(self, config, &installed, &self.o.daemon_url)?;
            engine::write_overlay(&engine::release_accepted(), &record.candidate)
        })();
        result.map_err(|e| {
            self.rollback_error(format!("Return receipt and journal saved. {}", e.message))
        })?;
        fs::remove_file(pending())?;
        self.step("Release management is active. Keep the checkout's Compose overrides and ops/.env for updates and rollback.");
        Ok(())
    }
}
