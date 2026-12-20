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
    original: String,
    checkout: PathBuf,
    activation: String,
    candidate: Value,
    image_id: String,
    rollback: Value,
    restore_service: Value,
    commands: Vec<String>,
}

fn conflict() -> UpdateError {
    UpdateError::usage(
        "cannot verify the selected Rust checkout, Compose project and bank. Restore the original checkout configuration and running daemon before retrying",
    )
}

fn daemon_settings(config: &Value) -> Result<Value> {
    let mut service = config["services"][DAEMON_SERVICE].clone();
    let fields = service.as_object_mut().ok_or_else(conflict)?;
    for key in ["image", "build", "pull_policy"] {
        fields.remove(key);
    }
    if let Some(labels) = fields.get_mut("labels").and_then(Value::as_object_mut) {
        if labels.get(ENGINE_LABEL).is_some_and(|v| v != "rust")
            || [CHECKOUT_LABEL, ACTIVATION_LABEL, RELEASE_LABEL]
                .iter()
                .any(|k| labels.contains_key(*k))
        {
            return Err(conflict());
        }
        labels.remove(ENGINE_LABEL);
    }
    Ok(service)
}

impl Return {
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

    fn save(&self) -> Result<()> {
        let bytes = serde_json::to_vec(self).expect("return record serializes");
        if bytes.len() > IMPORT_RECOVERY_LIMIT || return_pending() {
            return Err(conflict());
        }
        seams::write_atomic(&pending(), &bytes)
    }
}

impl Update {
    pub(crate) fn check_return_recovery(&mut self) -> Result<()> {
        if !return_pending() {
            return Ok(());
        }
        let invalid = || {
            UpdateError::usage(format!(
                "cannot read the interrupted return at {}. Restore its recovery record before updating",
                pending().display()
            ))
        };
        let bytes =
            crate::board::state::read(&pending(), IMPORT_RECOVERY_LIMIT).map_err(|_| invalid())?;
        let record: Return = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        if let Ok(running) = engine::inspect(self, DAEMON_CONTAINER) {
            let labels = &running["Config"]["Labels"];
            if running["State"]["Running"] == true
                && ((record.matches(&running, false) && engine::validated(labels).is_ok())
                    || (record.matches(&running, true)
                        && engine::validated(labels).is_ok_and(|s| s == record.candidate)))
            {
                fs::remove_file(pending())?;
                return Ok(());
            }
            if !record.matches(&running, true) && !record.matches(&running, false) {
                return Err(conflict());
            }
        }
        let overlay = record.rollback["overlay"].as_str().ok_or_else(invalid)?;
        let restore = engine::selection(Path::new(overlay))?.ok_or_else(invalid)?;
        if restore != record.restore_service || engine::validated(&restore["labels"]).is_err() {
            return Err(conflict());
        }
        let tag = record.rollback["tag"].as_str().ok_or_else(invalid)?;
        if self.return_image_id(tag)? != record.original {
            return Err(UpdateError::usage(format!(
                "the checkout rollback tag changed. Restore the original image recorded at {} before retrying",
                pending().display()
            )));
        }
        self.report.rollback = record.rollback;
        self.rollback_lines = record.commands;
        Err(self.rollback_error("The return to release management was interrupted. Verify the original checkout and rollback tag, restore the checkout daemon below, then retry the switch."))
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
            return Err(conflict());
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
        let running = engine::inspect(self, DAEMON_CONTAINER)?;
        let labels = &running["Config"]["Labels"];
        let repo = PathBuf::from(labels[CHECKOUT_LABEL].as_str().ok_or_else(conflict)?);
        let activation = labels[ACTIVATION_LABEL]
            .as_str()
            .filter(|s| ImportRecovery::valid_activation(s))
            .ok_or_else(conflict)?;
        let selected = engine::validated(labels)?;
        if !repo.is_absolute()
            || running["State"]["Running"] != true
            || labels[ENGINE_LABEL] != "rust"
            || labels.get(RELEASE_LABEL).is_some()
            || selected["labels"][CHECKOUT_LABEL] != labels[CHECKOUT_LABEL]
            || selected["labels"].get(RELEASE_LABEL).is_some()
        {
            return Err(conflict());
        }
        self.refuse_unsupported_daemon_host()?;
        let previous_release = engine::selection(&engine::release_accepted())?;
        let before = self.daemon_health().ok_or_else(conflict)?;
        let current = before["version"]
            .as_str()
            .filter(|s| plain_release(s))
            .ok_or_else(conflict)?;
        self.refuse_downgrade(Some(current), &target)?;
        self.report.current = Some(current.into());
        self.report.target = Some(target.clone());
        let schema = before["schema"].as_i64().ok_or_else(conflict)?;
        self.schema_before = Some(schema);
        let prepared = self.prepare_release("rust", true, &target, Some(&before))?;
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
            return Err(conflict());
        }
        model_volumes(config)?;
        let files: Vec<_> = labels["com.docker.compose.project.config_files"]
            .as_str()
            .ok_or_else(conflict)?
            .split(',')
            .map(PathBuf::from)
            .filter(|p| !engine_overlay(p) || *p == ops.join("docker-compose.rust-daemon.yml"))
            .collect();
        if files.first() != Some(&ops.join("docker-compose.yml"))
            || files.iter().any(|p| !p.is_file())
            || !files.contains(&ops.join("docker-compose.rust-daemon.yml"))
        {
            return Err(conflict());
        }
        let mut base = vec![
            "-p".into(),
            config["name"].as_str().ok_or_else(conflict)?.into(),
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
            return Err(conflict());
        }
        let pg = self.release_disk(&prepared)?.ok_or_else(conflict)?;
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
        let original = running["Image"].as_str().ok_or_else(conflict)?;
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
        // The original acceptance still belongs to this checkout. Restoring
        // its labels is sufficient and must not overwrite a later selection.
        let mut restore = base.clone();
        restore.extend(["-f".into(), overlay.to_string_lossy().into_owned()]);
        self.rollback_lines = engine::restore_environment(
            &context.env_files,
            format!(
                "docker compose {} up -d --no-deps --no-build --pull never {DAEMON_SERVICE}",
                display(&restore)
            ),
        );
        self.report.rollback = json!({"tag":rollback,"image_id":original,"state":"tagged","overlay":overlay,"backup":backups});
        let candidate = json!({"image":image,"labels":{ENGINE_LABEL:"rust",RELEASE_LABEL:target,ACTIVATION_LABEL:new_id}});
        let path = directory.join(format!("docker-compose.engine-candidate-{new_id}.json"));
        engine::write_overlay(&path, &candidate)?;
        let record = Return {
            bank: ImportRecovery::bank(&running).ok_or_else(conflict)?,
            source: source_id,
            original: original.into(),
            checkout: repo.clone(),
            activation: activation.into(),
            candidate,
            image_id,
            rollback: self.report.rollback.clone(),
            restore_service,
            commands: self.rollback_lines.clone(),
        };
        let mut args = vec!["compose".into()];
        args.extend(context.args.clone());
        args.extend([
            "-f".into(),
            path.to_string_lossy().into_owned(),
            "up".into(),
            "-d".into(),
            "--no-deps".into(),
            "--no-build".into(),
            "--pull".into(),
            "never".into(),
            DAEMON_SERVICE.into(),
        ]);
        self.report.rollback["commands"] = json!(self.rollback_lines);
        let check = |u: &Update| -> Result<()> {
            if prepared.postgres(u)? != pg
                || u.return_image_id(&rollback)? != original
                || engine::selection(&engine::release_accepted())? != previous_release
                || engine::selection(&overlay)?.as_ref() != Some(&record.restore_service)
                || engine::selection(&path)?.as_ref() != Some(&record.candidate)
                || engine::validated(labels)? != selected
                || engine::compose_config(u, &base, &source_env, "cannot recheck the checkout")?
                    != original_config
                || engine::compose_config(u, &context.args, env, "cannot recheck the release")?
                    != *config
            {
                return Err(conflict());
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
            return Err(conflict());
        }
        if let Some(previous) = previous_release.as_ref() {
            engine::write_overlay(
                &directory.join(format!("previous-release-{new_id}.json")),
                previous,
            )?;
        }
        record.save()?;
        let result = (|| {
            if self.command(&args, Some(env), 3600, true).0 != 0 {
                return Err(UpdateError::new("daemon recreation failed"));
            }
            let health = self.wait_health(
                Some(&target),
                Some(schema),
                prepared.token.as_deref().ok_or_else(conflict)?,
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
        if fs::remove_file(path).is_err() {
            self.warn("could not remove the temporary release overlay");
        }
        self.step("Release management is active. Keep the checkout's Compose overrides and ops/.env for updates and rollback.");
        Ok(())
    }
}
