//! An attended change of image provenance. The checkout still owns its
//! selection and project files, so the original daemon can be put back.
//!
//! This file prepares the switch, before its journal is written: the daemon,
//! its selection files and the bank are untouched, so a shared helper's
//! message may pass, and [`Update::return_to_release`] adds what holds.
//! `past.rs` is everything after that, and `stop.rs` holds its words.
use super::*;
use engine::{ACTIVATION_LABEL, CHECKOUT_LABEL, ENGINE_LABEL, RELEASE_LABEL};

mod past;
mod stop;
pub(in crate::cli::update) use stop::lock_refused;
pub(crate) use stop::refuse_install;
use stop::{Cause, During, Fault, Progress, Side, Stop, rollback_command, without_user};

fn pending() -> PathBuf {
    data_dir().join("update-engine").join("pending-return")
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
/// Everything the switch needs once it has been prepared.
struct Ready {
    prepared: PreparedRelease,
    record: Return,
    target: String,
    commit: String,
    postgres: String,
    /// The labels of the checkout daemon, and the selection they name.
    labels: Value,
    selected: Value,
    previous_release: Option<Value>,
    source_env: Environment,
    source_config: Value,
}

/// Facts are literals or fixed field names. Never render Compose or
/// inspection values. The caller adds what was not changed.
fn refusal(fact: &str) -> UpdateError {
    UpdateError::usage(format!("{fact}."))
}

// Preserve the exit status of shared checks without echoing untrusted labels.
fn diagnostic(mut error: UpdateError, fact: &str) -> UpdateError {
    error.message = refusal(fact).message;
    error
}

fn daemon_settings(config: &Value) -> Result<Value> {
    let mut service = config["services"][DAEMON_SERVICE].clone();
    let fields = service.as_object_mut().ok_or_else(|| {
        refusal("Compose daemon: expected a service object, found missing or unreadable")
    })?;
    for key in ["image", "build", "pull_policy"] {
        fields.remove(key);
    }
    if let Some(labels) = fields.get_mut("labels").and_then(Value::as_object_mut) {
        if labels.get(ENGINE_LABEL).is_some_and(|v| v != "rust") {
            return Err(refusal(
                "Compose engine: expected Rust or no override, found another value",
            ));
        }
        for key in [CHECKOUT_LABEL, ACTIVATION_LABEL, RELEASE_LABEL] {
            if labels.contains_key(key) {
                return Err(refusal(&format!(
                    "Compose labels: expected no reserved {key}, found override"
                )));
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

impl Update {
    /// Finishes a recorded return whose daemon passes every check, or says
    /// how to go back. Runs in front of every other update.
    pub(crate) fn check_return_recovery(&mut self) -> Result<()> {
        self.recover_return(|_| None)
    }

    /// `log` records a failure and answers with what went wrong if it cannot.
    pub(crate) fn recover_return(&mut self, log: fn(&str) -> Option<String>) -> Result<()> {
        if !return_pending() {
            return Ok(());
        }
        let mut progress = Progress::new();
        match past::recover(self, &mut progress) {
            // Say it: a later refusal of the same command speaks for itself only.
            Ok(side) => {
                self.step(match side {
                    Side::Checkout => {
                        "The checkout daemon passed its checks, so the record of the unfinished switch was removed."
                    }
                    Side::Release => {
                        "The release daemon passed its checks, so the switch to it is finished."
                    }
                });
                Ok(())
            }
            Err(stop) => {
                let halted = progress.report(stop);
                let note = log(&halted.text());
                Err(halted.error(note))
            }
        }
    }

    pub(crate) fn rollback_return(&mut self, id: &str, lock: &UpdateLock) -> Result<()> {
        let mut progress = Progress::new();
        past::rollback(self, id, lock, &mut progress)
            .map_err(|stop| progress.report(stop).error(None))?;
        self.step("Restored the original checkout daemon and verified bank access.");
        Ok(())
    }

    pub(crate) fn return_to_release(&mut self, lock: &UpdateLock) -> Result<()> {
        // A user part never chose the daemon. Drop it before anything can
        // record, compare or print it.
        self.o.daemon_url = without_user(&self.o.daemon_url);
        let (ready, journal) = self.prepare_return(lock).map_err(|mut error| {
            error.message = format!(
                "{}. The switch did not start. It did not replace the daemon or change its selection files or the bank's contents.",
                error.message.trim_end_matches('.')
            );
            error
        })?;
        // `run_with` repeats these after any error, for an update that left
        // the daemon alone. Each was already a step when it happened.
        self.ownership_changes.clear();
        let mut progress = Progress::new();
        progress.know(&ready.record);
        past::switch(self, &ready, &journal, &mut progress)
            .map_err(|stop| progress.report(stop).error(None))?;
        self.step("Release management is active. Keep the checkout's Compose overrides and ops/.env for updates and rollback.");
        Ok(())
    }

    fn return_image(&self, target: &str) -> Result<(String, String)> {
        let bytes = seams::download(&format!(
            "{}/RELEASE-READY.json",
            Self::release_base(target)?
        ))?
        .ok_or_else(|| refusal("release marker: expected download, found no asset"))?;
        let marker: Value = serde_json::from_slice(&bytes)
            .map_err(|_| refusal("release marker: expected JSON, found invalid document"))?;
        let digest = marker["images"]["pseudolife-daemon-rust"]
            .as_str()
            .ok_or_else(|| {
                refusal("release digest: expected a string, found missing or unreadable")
            })?;
        let commit = marker["commit"].as_str().ok_or_else(|| {
            refusal("release commit: expected a string, found missing or unreadable")
        })?;
        if marker["version"] != target {
            return Err(refusal(
                "release marker version: expected requested version, found mismatch",
            ));
        }
        if !digest
            .strip_prefix("sha256:")
            .is_some_and(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(refusal(
                "release digest format: expected SHA-256, found invalid digest",
            ));
        }
        if commit.len() != 40 {
            return Err(refusal(
                "release commit length: expected 40 characters, found wrong length",
            ));
        }
        if !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(refusal(
                "release commit format: expected hexadecimal, found invalid characters",
            ));
        }
        Ok((format!("{RUST_IMAGE}@{digest}"), commit.into()))
    }
    /// Everything up to the journal. The daemon, its selection files and the
    /// bank stay as they are. A backup, an image, its tag, a receipt or a
    /// cached Compose bundle may remain.
    fn prepare_return(&mut self, lock: &UpdateLock) -> Result<(Ready, Vec<u8>)> {
        lock.inherit_by_children()?;
        let target = self
            .o
            .tag
            .clone()
            .ok_or_else(|| refusal("return target: expected release tag, found none"))?;
        if self.inspect_import()?.is_some() {
            return Err(refusal(
                "bank import: expected no unfinished import, found pending import",
            ));
        }
        if version_key(&target).is_none() {
            return Err(refusal(
                "target version: expected release number, found unsupported format",
            ));
        }
        if version_key(&target) > version_key(env!("CARGO_PKG_VERSION")) {
            return Err(refusal(
                "client version: expected support for the target, found newer target",
            ));
        }
        let presence = self.daemon_presence().map_err(|e| {
            diagnostic(e, "return Docker check: expected a response, found Docker unavailable. Check access or start Docker and retry")
        })?;
        match presence {
            Some(true) => {}
            Some(false) => {
                return Err(refusal(
                    "return container: expected present, found absent. Verify the selected deployment before restoring its container",
                ));
            }
            None => {
                return Err(refusal(
                    "local Docker: expected a local container lookup, found no local result",
                ));
            }
        }
        let running = engine::inspect(self, DAEMON_CONTAINER).map_err(|_| {
            refusal("return inspection: expected container details, found unreadable response")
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
                )
            })?;
            return Err(refusal(
                "return mode: expected checkout, found daemon already release-managed. Run pseudolife-mcp update without --return-to-release",
            ));
        }
        let repo = PathBuf::from(labels[CHECKOUT_LABEL].as_str().ok_or_else(|| {
            refusal("checkout label: expected a path, found missing or unreadable")
        })?);
        let activation = labels[ACTIVATION_LABEL].as_str().ok_or_else(|| {
            refusal("activation label: expected a string, found missing or unreadable")
        })?;
        if !ImportRecovery::valid_activation(activation) {
            return Err(refusal(
                "activation format: expected a valid ID, found invalid ID",
            ));
        }
        let selected = engine::validated(labels).map_err(|e| {
            diagnostic(
                e,
                "checkout selection: expected accepted activation, found no verifiable match",
            )
        })?;
        if !repo.is_absolute() {
            return Err(refusal(
                "checkout path: expected absolute path, found relative path",
            ));
        }
        if running["State"]["Running"] != true {
            let ours = labels[ENGINE_LABEL] == "rust"
                && labels.get(RELEASE_LABEL).is_none()
                && selected["labels"][CHECKOUT_LABEL] == labels[CHECKOUT_LABEL]
                && selected["labels"].get(RELEASE_LABEL).is_none();
            return Err(refusal(match running["State"]["Running"].as_bool() {
                Some(_) if ours => {
                    "checkout state: expected running, found stopped. Start the daemon and retry"
                }
                Some(_) => "checkout state: expected running, found a stopped container",
                None => "checkout state: expected running, found unreadable state",
            }));
        }
        if labels[ENGINE_LABEL] != "rust" {
            return Err(refusal(
                "daemon engine: expected Rust, found different or missing label",
            ));
        }
        if labels.get(RELEASE_LABEL).is_some() {
            return Err(refusal(
                "checkout labels: expected no release label, found release label",
            ));
        }
        if selected["labels"][CHECKOUT_LABEL] != labels[CHECKOUT_LABEL] {
            return Err(refusal(
                "checkout selection: expected matching checkout path, found mismatch",
            ));
        }
        if selected["labels"].get(RELEASE_LABEL).is_some() {
            return Err(refusal(
                "selection labels: expected no release label, found release label",
            ));
        }
        self.refuse_unsupported_daemon_host()?;
        let previous_release = engine::selection(&engine::release_accepted())?;
        let before = self.daemon_health();
        // Preparation checks the published port before diagnosing missing health.
        let prepared = self.prepare_release("rust", true, &target, before.as_ref())?;
        let before = before.ok_or_else(|| {
            refusal("daemon health: expected response, found unreadable response")
        })?;
        let current = before["version"].as_str().ok_or_else(|| {
            refusal("health version: expected a string, found missing or unreadable")
        })?;
        if !plain_release(current) {
            return Err(refusal(
                "health version: expected a release version, found invalid version",
            ));
        }
        self.refuse_downgrade(Some(current), &target)?;
        self.report.current = Some(current.into());
        self.report.target = Some(target.clone());
        let schema = before["schema"].as_i64().ok_or_else(|| {
            refusal("health schema: expected an integer, found missing or unreadable")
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
            ));
        }
        if context.env_files != [original_env.clone()] {
            return Err(refusal(
                "Compose environment: expected only checkout ops/.env, found different file list",
            ));
        }
        if !original_env.is_file() {
            return Err(refusal(
                "checkout ops/.env: expected regular file, found missing or inaccessible file",
            ));
        }
        if labels["com.docker.compose.project.environment_file"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && Path::new(s) != original_env)
        {
            return Err(refusal(
                "environment file: expected checkout ops/.env, found a different file",
            ));
        }
        if running["Id"] != daemon {
            return Err(refusal(
                "prepared daemon: expected original ID, found mismatch",
            ));
        }
        if running["Config"] != context.running["Config"] {
            return Err(refusal(
                "prepared configuration: expected original settings, found differences",
            ));
        }
        if running["Image"] != context.running["Image"] {
            return Err(refusal(
                "prepared image: expected original image ID, found mismatch",
            ));
        }
        if prepared.import_status(self)?.pending() {
            return Err(refusal(
                "prepared import: expected complete import, found pending import",
            ));
        }
        model_volumes(config)?;
        let files: Vec<_> = labels["com.docker.compose.project.config_files"]
            .as_str()
            .ok_or_else(|| {
                refusal("Compose file label: expected file list, found missing or unreadable")
            })?
            .split(',')
            .map(PathBuf::from)
            .filter(|p| !engine_overlay(p) || *p == ops.join("docker-compose.rust-daemon.yml"))
            .collect();
        if files.first() != Some(&ops.join("docker-compose.yml")) {
            return Err(refusal(
                "Compose base: expected checkout docker-compose.yml first, found different file list",
            ));
        }
        if files.iter().any(|p| !p.is_file()) {
            return Err(refusal(
                "Compose inputs: expected regular files, found missing or inaccessible file",
            ));
        }
        if !files.contains(&ops.join("docker-compose.rust-daemon.yml")) {
            return Err(refusal(
                "Compose files: expected the Rust override, found no Rust override",
            ));
        }
        let mut base = vec![
            "-p".into(),
            config["name"]
                .as_str()
                .ok_or_else(|| {
                    refusal("Compose project: expected project name, found missing or unreadable")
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
            ));
        }
        if engine::container(self, &context.args, Some(env), DAEMON_SERVICE)? != source_id {
            return Err(refusal(
                "release project: expected checkout daemon ID, found different ID",
            ));
        }
        let pg = self
            .release_disk(&prepared)?
            .ok_or_else(|| refusal("bank storage: expected database container, found none"))?;
        let (image, commit) = self.return_image(&target)?;
        self.pull_release_image(&image, "rust", &target)?;
        let (code, image_id) = self.docker_call(&["image", "inspect", "-f", "{{.Id}}", &image]);
        let image_id = image_id.trim().to_owned();
        if code != 0 || image_id.is_empty() {
            return Err(refusal(
                "published image: expected readable ID, found inspection failure",
            ));
        }
        if self.release_image_schema(&image, "rust")? != schema {
            return Err(refusal(
                "release schema: expected running bank schema, found mismatch",
            ));
        }
        self.selected_engine = "rust".into();
        let ownership = self.ownership_preflight(&running)?;
        let backups = self.backup_around_ownership(ownership.as_ref(), &running, |u| {
            u.builtin_backup(&pg, daemon, &data_dir().join("backups"))
        })?;
        if backups["state_archive"].is_null() {
            return Err(refusal("backup: expected state_archive, found none"));
        }
        if backups["dump"].is_null() {
            return Err(refusal("backup: expected dump, found none"));
        }
        self.check_config(&image, config, true)?;
        self.provision_models(&image, config)?;
        let original = running["Image"].as_str().ok_or_else(|| {
            refusal("checkout image: expected image ID, found missing or unreadable")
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
        self.rollback_lines = vec![rollback_command(
            &std::env::current_exe()?,
            &new_id,
            &self.o.daemon_url,
        )];
        self.report.rollback = json!({"tag":rollback,"image_id":original,"state":"tagged","overlay":overlay,"backup":backups});
        let candidate = json!({"image":image,"labels":{ENGINE_LABEL:"rust",RELEASE_LABEL:target,ACTIVATION_LABEL:new_id}});
        let record = Return {
            bank: ImportRecovery::bank(&running).ok_or_else(|| {
                refusal("bank identity: expected recorded mounts, found unverifiable mounts")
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
            base,
            fingerprint: fingerprint(&original_config),
            version: current.into(),
            schema,
            endpoint: self.o.daemon_url.clone(),
        };
        self.report.rollback["commands"] = json!(self.rollback_lines);
        let daemon = daemon.to_owned();
        let ready = Ready {
            labels: labels.clone(),
            prepared,
            record,
            target,
            commit,
            postgres: pg,
            selected,
            previous_release,
            source_env,
            source_config: original_config,
        };
        past::recheck(self, &ready).map_err(Stop::before_switch)?;
        let last = engine::inspect(self, DAEMON_CONTAINER).map_err(|e| {
            diagnostic(
                e,
                "checkout inspection recheck: expected daemon details, found unreadable response",
            )
        })?;
        // A stopped replacement is not ours to start.
        let original_daemon = ready.record.matches(&last, Side::Checkout)
            && last["Config"] == running["Config"]
            && last["Id"] == daemon;
        if last["State"]["Running"] != true {
            return Err(refusal(match last["State"]["Running"].as_bool() {
                Some(_) if original_daemon => {
                    "checkout state recheck: expected running, found stopped. Start the daemon and retry"
                }
                Some(_) => "checkout state recheck: expected running, found a stopped container",
                None => "checkout state recheck: expected running, found unreadable state",
            }));
        }
        if !ready.record.matches(&last, Side::Checkout) {
            return Err(refusal(
                "checkout identity recheck: expected original checkout, found mismatch",
            ));
        }
        if last["Config"] != running["Config"] {
            return Err(refusal(
                "container configuration recheck: expected original settings, found change",
            ));
        }
        if last["Id"] != daemon {
            return Err(refusal(
                "daemon ID recheck: expected original ID, found replacement",
            ));
        }
        if let Some(previous) = ready.previous_release.as_ref() {
            engine::write_overlay(
                &directory.join(format!("previous-release-{new_id}.json")),
                previous,
            )?;
        }
        seams::write_atomic(
            &receipt(&new_id),
            &serde_json::to_vec(&ready.record).expect("return record"),
        )?;
        let journal = ready.record.journal(false).map_err(Stop::before_switch)?;
        Ok((ready, journal))
    }
}
