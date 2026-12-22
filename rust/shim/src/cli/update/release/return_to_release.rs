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

// Defensive fallbacks only: option validation requires a tag and a Rust
// deployment cannot continue with an incomplete backup.
fn conflict() -> UpdateError {
    UpdateError::usage(
        "cannot verify the selected Rust checkout, Compose project and bank. Restore the original checkout configuration and running daemon before retrying",
    )
}

fn checkout_identity_error() -> UpdateError {
    UpdateError::usage(
        "cannot verify the checkout daemon identity and bank. Check the running container, its activation labels and mounts against the accepted checkout before switching",
    )
}

fn project_error() -> UpdateError {
    UpdateError::usage(
        "cannot verify the Compose project for this switch. Compare the project files, images, selections and database with the running deployment before proceeding",
    )
}

fn health_error() -> UpdateError {
    UpdateError::usage(
        "cannot verify daemon health and bank access. Check the configured endpoint, schema and bearer with the running daemon before continuing",
    )
}

fn record_error() -> UpdateError {
    UpdateError::usage(
        "cannot verify the return record. Check the receipt and any pending-return journal for matching, complete activation records within the size limit",
    )
}

fn image_error() -> UpdateError {
    UpdateError::usage(
        "cannot verify the Docker image or rollback selection. Check the image ID, tag and overlay against the deployment record before proceeding",
    )
}

fn daemon_identity_error() -> UpdateError {
    UpdateError::usage(
        "cannot verify the daemon for this return. Compare the project container and its activation with the return receipt before continuing",
    )
}

fn stale_receipt() -> UpdateError {
    UpdateError::usage(
        "this rollback receipt does not match the running daemon. The checkout may already be restored. Check the current deployment before using any rollback command",
    )
}

fn daemon_settings(config: &Value) -> Result<Value> {
    let mut service = config["services"][DAEMON_SERVICE].clone();
    let fields = service.as_object_mut().ok_or_else(project_error)?;
    for key in ["image", "build", "pull_policy"] {
        fields.remove(key);
    }
    if let Some(labels) = fields.get_mut("labels").and_then(Value::as_object_mut) {
        if labels.get(ENGINE_LABEL).is_some_and(|v| v != "rust")
            || [CHECKOUT_LABEL, ACTIVATION_LABEL, RELEASE_LABEL]
                .iter()
                .any(|k| labels.contains_key(*k))
        {
            return Err(project_error());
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
    for (k, v) in service["labels"].as_object().ok_or_else(record_error)? {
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
        if ["volumes", "networks", "configs", "secrets"]
            .iter()
            .any(|k| actual[*k] != frozen[*k])
            || actual["services"][DAEMON_SERVICE] != frozen["services"][DAEMON_SERVICE]
        {
            return Err(project_error());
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
            return Err(UpdateError::new("daemon recreation failed"));
        }
        Ok(())
    })();
    fs::remove_file(path)?;
    result
}

impl Return {
    fn read(path: &Path) -> Result<Self> {
        let invalid = || {
            UpdateError::usage(format!(
                "cannot read the return record at {}. Restore its recovery record before updating",
                path.display()
            ))
        };
        let bytes =
            crate::board::state::read(path, IMPORT_RECOVERY_LIMIT).map_err(|_| invalid())?;
        serde_json::from_slice(&bytes).map_err(|_| invalid())
    }

    fn checked(&self, u: &Update) -> Result<(Environment, Value)> {
        // Compose can render config even when the engine is offline.
        // Confirm availability without requiring a container during recovery.
        u.daemon_present()?;
        let env = compose_environment(&[self.checkout.join("ops/.env")], &Environment::new());
        let config = engine::compose_config(
            u,
            &self.base,
            &env,
            "restore the original checkout configuration before rollback",
        )?;
        if self.endpoint != u.o.daemon_url {
            return Err(UpdateError::usage(format!(
                "retry with the original daemon endpoint: --daemon-url {}",
                self.endpoint
            )));
        }
        if fingerprint(&config) != self.fingerprint {
            return Err(UpdateError::usage(format!(
                "Restore the original checkout env file and overrides, then retry with --daemon-url {}",
                self.endpoint
            )));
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
            .ok_or_else(record_error)?;
        if !ImportRecovery::valid_activation(id)
            || engine::selection(&accepted.with_file_name(format!("previous-release-{id}.json")))?
                != Some(selection)
        {
            return Err(UpdateError::usage(
                "docker-compose.release-accepted.json conflicts with the return record. Neither selection was overwritten. Verify which activation owns the bank before completing recovery",
            ));
        }
        Ok(())
    }

    fn verify_rollback(&self, u: &Update) -> Result<()> {
        let overlay = self.rollback["overlay"].as_str().ok_or_else(record_error)?;
        if engine::selection(Path::new(overlay))?.as_ref() != Some(&self.restore_service)
            || engine::validated(&self.restore_service["labels"]).is_err()
            || u.return_image_id(self.rollback["tag"].as_str().ok_or_else(record_error)?)?
                != self.original
        {
            return Err(image_error());
        }
        Ok(())
    }

    fn settled(&self, u: &Update, env: &Environment, running: &Value) -> Result<()> {
        let id = engine::container(u, &self.base, Some(env), DAEMON_SERVICE).map_err(|_| {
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
                "Recovery is pending. Inspect docker compose {} ps -a. Keep the source daemon {source}. If Compose left a second, stopped replacement, verify its image {image} and activation {activation} before removing only that replacement without volumes. {retry}",
                display(&self.base)
            ))
        })?;
        if id != running["Id"] {
            return Err(daemon_identity_error());
        }
        Ok(())
    }

    fn matches(&self, running: &Value, released: bool) -> bool {
        let labels = &running["Config"]["Labels"];
        if labels[ENGINE_LABEL] != "rust"
            || ImportRecovery::bank(running).as_ref() != Some(&self.bank)
        {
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
        if bytes.len() > IMPORT_RECOVERY_LIMIT || return_pending() != replacing {
            return Err(record_error());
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
                if self
                    .daemon_health()
                    .is_none_or(|v| v["status"] != "ok" || v["schema"] != record.schema)
                    || !seams::authenticated_read(
                        &self.o.daemon_url,
                        &engine::daemon_token(&config)?,
                    )
                {
                    return Err(health_error());
                }
                if record.matches(&running, false) {
                    record.retire_release()?;
                }
                fs::remove_file(pending())?;
                return Ok(());
            }
            if !record.matches(&running, true) && !record.matches(&running, false) {
                return Err(daemon_identity_error());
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
            return Err(record_error());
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
                return Err(record_error());
            }
            record.rollback_from = prior.rollback_from;
        }
        if let Ok(running) = engine::inspect(self, DAEMON_CONTAINER) {
            record.settled(self, &env, &running)?;
            record.rollback_from = Some(
                running["Id"]
                    .as_str()
                    .ok_or_else(daemon_identity_error)?
                    .into(),
            );
            if !(record.matches(&running, true) || interrupted && record.matches(&running, false)) {
                return Err(if interrupted {
                    daemon_identity_error()
                } else {
                    stale_receipt()
                });
            }
            if !interrupted && engine::validated(&running["Config"]["Labels"])? != record.candidate
            {
                return Err(daemon_identity_error());
            }
        } else if !interrupted || self.daemon_present()? {
            return Err(daemon_identity_error());
        }
        // Record which side is being replaced before Compose can create a
        // second container, even when rolling back a failed forward switch.
        record.save(interrupted)?;
        recreate(self, &record.base, &env, &config, &record.restore_service)?;
        let restored = engine::inspect(self, DAEMON_CONTAINER)?;
        record.settled(self, &env, &restored)?;
        if !record.matches(&restored, false) || restored["State"]["Running"] != true {
            return Err(daemon_identity_error());
        }
        engine::verify_identity(self, &config, &restored, &self.o.daemon_url)?;
        self.wait_health(
            Some(&record.version),
            Some(record.schema),
            &engine::daemon_token(&config)?,
        )?;
        self.check_return_recovery()?;
        self.step("Restored the original checkout daemon and verified bank access.");
        Ok(())
    }

    fn return_image(&self, target: &str) -> Result<(String, String)> {
        let invalid = || {
            UpdateError::usage(
                "cannot verify the published Rust daemon digest. Choose a published release with a complete RELEASE-READY.json",
            )
        };
        let bytes = seams::download(&format!(
            "{}/RELEASE-READY.json",
            Self::release_base(target)?
        ))?
        .ok_or_else(invalid)?;
        let marker: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        let digest = marker["images"]["pseudolife-daemon-rust"]
            .as_str()
            .ok_or_else(invalid)?;
        let commit = marker["commit"].as_str().ok_or_else(invalid)?;
        if marker["version"] != target
            || !digest
                .strip_prefix("sha256:")
                .is_some_and(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()))
            || commit.len() != 40
            || !commit.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(invalid());
        }
        Ok((format!("{RUST_IMAGE}@{digest}"), commit.into()))
    }

    fn return_image_id(&self, image: &str) -> Result<String> {
        let (code, id) = self.docker_call(&["image", "inspect", "-f", "{{.Id}}", image]);
        if code != 0 || id.trim().is_empty() {
            return Err(image_error());
        }
        Ok(id.trim().into())
    }

    pub(crate) fn return_to_release(&mut self) -> Result<()> {
        let target = self.o.tag.clone().ok_or_else(conflict)?;
        if self.inspect_import()?.is_some()
            || version_key(&target).is_none()
            || version_key(&target) > version_key(env!("CARGO_PKG_VERSION"))
        {
            return Err(UpdateError::usage(
                "finish any pending bank import and use a client at least as new as the requested release before switching",
            ));
        }
        if !self.daemon_present()? {
            return Err(UpdateError::usage(
                "cannot find the daemon container. Check Docker access and the selected deployment before starting its daemon",
            ));
        }
        let running = engine::inspect(self, DAEMON_CONTAINER)?;
        let labels = &running["Config"]["Labels"];
        if labels[RELEASE_LABEL].is_string()
            && labels.get(CHECKOUT_LABEL).is_none()
            && labels[ENGINE_LABEL] == "rust"
        {
            engine::validated(labels)?;
            return Err(UpdateError::usage(
                "this daemon is already release-managed. Run pseudolife-mcp update without --return-to-release",
            ));
        }
        let repo = PathBuf::from(
            labels[CHECKOUT_LABEL]
                .as_str()
                .ok_or_else(checkout_identity_error)?,
        );
        let activation = labels[ACTIVATION_LABEL]
            .as_str()
            .filter(|s| ImportRecovery::valid_activation(s))
            .ok_or_else(checkout_identity_error)?;
        let selected = engine::validated(labels)?;
        if !repo.is_absolute()
            || running["State"]["Running"] != true
            || labels[ENGINE_LABEL] != "rust"
            || labels.get(RELEASE_LABEL).is_some()
            || selected["labels"][CHECKOUT_LABEL] != labels[CHECKOUT_LABEL]
            || selected["labels"].get(RELEASE_LABEL).is_some()
        {
            return Err(checkout_identity_error());
        }
        self.refuse_unsupported_daemon_host()?;
        let previous_release = engine::selection(&engine::release_accepted())?;
        let before = self.daemon_health();
        // Preparation checks the published port before diagnosing missing health.
        let prepared = self.prepare_release("rust", true, &target, before.as_ref())?;
        let before = before.ok_or_else(health_error)?;
        let current = before["version"]
            .as_str()
            .filter(|s| plain_release(s))
            .ok_or_else(health_error)?;
        self.refuse_downgrade(Some(current), &target)?;
        self.report.current = Some(current.into());
        self.report.target = Some(target.clone());
        let schema = before["schema"].as_i64().ok_or_else(health_error)?;
        self.schema_before = Some(schema);
        let context = &prepared.context;
        let env = &prepared.env;
        let config = &prepared.config;
        let daemon = prepared.daemon();
        let ops = repo.join("ops");
        let original_env = ops.join(".env");
        if context.checkout.as_deref().map(canonical) != Some(canonical(&repo))
            || context.env_files != [original_env.clone()]
            || !original_env.is_file()
            || labels["com.docker.compose.project.environment_file"]
                .as_str()
                .is_some_and(|s| !s.is_empty() && Path::new(s) != original_env)
            || running["Id"] != daemon
            || running["Config"] != context.running["Config"]
            || running["Image"] != context.running["Image"]
            || prepared.import_status(self)?.pending()
        {
            return Err(project_error());
        }
        model_volumes(config)?;
        let files: Vec<_> = labels["com.docker.compose.project.config_files"]
            .as_str()
            .ok_or_else(project_error)?
            .split(',')
            .map(PathBuf::from)
            .filter(|p| !engine_overlay(p) || *p == ops.join("docker-compose.rust-daemon.yml"))
            .collect();
        if files.first() != Some(&ops.join("docker-compose.yml"))
            || files.iter().any(|p| !p.is_file())
            || !files.contains(&ops.join("docker-compose.rust-daemon.yml"))
        {
            return Err(project_error());
        }
        let mut base = vec![
            "-p".into(),
            config["name"].as_str().ok_or_else(project_error)?.into(),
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
        if daemon_settings(&original_config)? != daemon_settings(config)?
            || engine::container(self, &context.args, Some(env), DAEMON_SERVICE)? != source_id
        {
            return Err(project_error());
        }
        let pg = self.release_disk(&prepared)?.ok_or_else(project_error)?;
        let (image, commit) = self.return_image(&target)?;
        self.pull_release_image(&image, "rust", &target)?;
        let image_id = self.return_image_id(&image)?;
        if self.release_image_schema(&image, "rust")? != schema {
            return Err(UpdateError::usage(
                "choose a release with the running bank's schema so the original checkout can resume without a restore",
            ));
        }
        self.selected_engine = "rust".into();
        let ownership = self.ownership_preflight(&running)?;
        let backups = self.backup_around_ownership(ownership.as_ref(), &running, |u| {
            u.builtin_backup(&pg, daemon, &data_dir().join("backups"))
        })?;
        if backups["state_archive"].is_null() || backups["dump"].is_null() {
            return Err(conflict());
        }
        self.check_config(&image, config, true)?;
        self.provision_models(&image, config)?;
        let original = running["Image"]
            .as_str()
            .ok_or_else(checkout_identity_error)?;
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
            bank: ImportRecovery::bank(&running).ok_or_else(checkout_identity_error)?,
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
        let check = |u: &Update| -> Result<()> {
            if prepared.postgres(u)? != pg
                || u.return_image_id(&rollback)? != original
                || engine::selection(&engine::release_accepted())? != previous_release
                || engine::selection(&overlay)?.as_ref() != Some(&record.restore_service)
                || engine::validated(labels)? != selected
                || engine::compose_config(u, &base, &source_env, "cannot recheck the checkout")?
                    != original_config
                || engine::compose_config(u, &context.args, env, "cannot recheck the release")?
                    != *config
            {
                return Err(project_error());
            }
            Ok(())
        };
        check(self)?;
        let last = engine::inspect(self, DAEMON_CONTAINER)?;
        if last["State"]["Running"] != true
            || !record.matches(&last, false)
            || last["Config"] != running["Config"]
            || last["Id"] != daemon
        {
            return Err(checkout_identity_error());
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
        record.save(false)?;
        let result = (|| {
            recreate(self, &context.args, env, config, &record.candidate)?;
            let health = self.wait_health(
                Some(&target),
                Some(schema),
                prepared.token.as_deref().ok_or_else(health_error)?,
            )?;
            check(self)?;
            let installed = engine::inspect(self, DAEMON_CONTAINER)?;
            if installed["State"]["Running"] != true
                || !record.matches(&installed, true)
                || health["build"]["source"] != "release"
                || health["build"]["git_sha"] != commit
                || installed["Id"]
                    != engine::container(self, &context.args, Some(env), DAEMON_SERVICE)?
            {
                return Err(UpdateError::new(
                    "the running daemon did not match the published release and activation",
                ));
            }
            engine::verify_identity(self, config, &installed, &self.o.daemon_url)?;
            engine::write_overlay(&engine::release_accepted(), &record.candidate)
        })();
        result.map_err(|e| self.rollback_error(e.message))?;
        fs::remove_file(pending())?;
        self.step("Release management is active. Keep the checkout's Compose overrides and ops/.env for updates and rollback.");
        Ok(())
    }
}
