//! The local extractor's model: from the image that older installs built, with
//! the 5.3 GB model inside, to the Docker volume that the service uses now
//! (`pseudolife-extractor` in ops/docker-compose.yml).
//!
//! The installers run it before they start the stack, `update` after its
//! daemon step. The order keeps an extractor that works until the new one has
//! answered: the old image copies its own model into the volume, the
//! extractor alone is recreated, it answers one real extraction request, and
//! only then do the old image and the build cache's copies of the model go. A
//! run that was cut short is repeated from the start; what is there already is
//! kept. A model of the user's own (a mounted file, a `build:` in the override
//! file, another model in the image) stays as it is.
#[cfg(not(test))]
use super::update::schedules::cancelled;
use super::update::{
    Update,
    engine::{compose_config, inspect},
    postgres::no_such_image,
    seams::{Environment, write_atomic},
};
use serde_json::{Value, json};
use std::path::Path;
#[cfg(test)]
use tests::cancelled;

const SERVICE: &str = "pseudolife-extractor";
/// The tag that releases up to 0.35.0 gave the image they built.
const OLD_IMAGE: &str = "pseudolife-extractor:gemma4-e4b";
const STORE: &str = "/extractor-model";
const MODELS: &str = "/models";
/// The models that releases put into that image, by SHA-256: from 0.13.0, and
/// from 0.8.0 to 0.12.0. Any other one may be the user's.
const RELEASED: [&str; 2] = [
    "3d5930dd81308fadd4f461437d353abacce9c161d9e1dbb70d14c54c1e575980",
    "69ea042d3d5bc9e45b78d3a2705c6ab54ccfeebaf56bf985becf8599df6cc04d",
];
/// The image that releases name now, whatever its version.
const SERVER_IMAGE: &str = "ghcr.io/ggml-org/llama.cpp:";
const MODEL_GB: f64 = 5.335;
/// Runs the service in the old image (ops/docker-compose.keep-extractor.yml).
const KEEP: &str = "services:\n  pseudolife-extractor:\n    build: !reset null\n    image: pseudolife-extractor:gemma4-e4b\n";
/// The build steps that put the model into the build cache, as Docker
/// describes them there: the download of releases 0.34.0 and 0.35.0, that of
/// those from 0.27.0, that of those before (`EARLY`), and the `COPIED` layer
/// of those before 0.34.0.
const BUILD_STEPS: [&str; 4] = [
    r#"mount / from exec /bin/sh -c curl -fSL --create-dirs --retry 3 --retry-delay 5 "$MODEL_URL" -o /models/extractor.gguf && { echo "${MODEL_SHA256} /models/extractor.gguf" | sha256sum -c - || { echo "the GGUF does not match MODEL_SHA256: pass --build-arg MODEL_SHA256=<its sha256> with MODEL_URL" >&2; exit 1; }; }"#,
    r#"mount / from exec /bin/sh -c curl -fSL --retry 3 --retry-delay 5 "$MODEL_URL" -o /tmp/extractor.gguf && { echo "${MODEL_SHA256} /tmp/extractor.gguf" | sha256sum -c - || { echo "the GGUF does not match MODEL_SHA256: pass --build-arg MODEL_SHA256=<its sha256> with MODEL_URL" >&2; exit 1; }; }"#,
    r#"mount / from exec /bin/sh -c curl -fSL --retry 3 --retry-delay 5 "$MODEL_URL" -o /tmp/extractor.gguf"#,
    "[stage-1 2/2] COPY --from=fetch /tmp/extractor.gguf /models/extractor.gguf",
];
const EARLY: usize = 2;
const COPIED: usize = 3;
/// In the data folder during a move, with the step it is at, so that the next
/// run finishes one that was cut short.
const UNDER_WAY: &str = "extractor-move";
const COPYING: &str = "copying";
/// A run that ends here may leave no extractor running, which the next one
/// must not take for the user's wish.
const REPLACING: &str = "replacing";
/// The new extractor has answered, and the old image was ours.
const CLEARING: &str = "clearing";
/// On the containers that copy or download the model.
const STEP_LABEL: &str = "com.pseudolife.extractor-move";
const HEALTH_TRIES: u32 = 150;
/// A slow processor reads the model from disk and answers within minutes.
const ANSWER_SECONDS: u64 = 900;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Nothing of an older release is left to move.
    Current,
    Moved,
    /// The extractor stays on the old image.
    Kept,
    /// It stays on an image that the user built and named, and whose build no
    /// longer works.
    KeptBuild,
}

/// Whether an image of an older release is here.
pub(crate) fn old_image(u: &Update) -> bool {
    matches!(image_id(u, OLD_IMAGE), Ok(Some(_)))
}

/// Whether a move was cut short.
pub(crate) fn cut_short(data: &Path) -> bool {
    data.join(UNDER_WAY).exists()
}

pub(crate) struct Move<'a> {
    /// The arguments after `docker compose`.
    pub compose: &'a [String],
    pub env: &'a Environment,
    /// Holds the overlay for the old image and the note of a move under way.
    pub data: &'a Path,
    /// The installers start the stack next and tell on stderr; `update`
    /// touches only an extractor that runs.
    pub installer: bool,
}

impl Move<'_> {
    /// `Err` only for the installers: starting the stack would not use the
    /// model that the user asked for.
    pub(crate) fn run(&self, u: &mut Update) -> Result<Outcome, String> {
        let Ok(config) = compose_config(u, self.compose, self.env, "") else {
            // What runs next says so and why.
            return Ok(Outcome::Current);
        };
        let service = &config["services"][SERVICE];
        let mounts = |target: &str| {
            service["volumes"]
                .as_array()
                .is_some_and(|v| v.iter().any(|m| m["target"] == target))
        };
        if !service.is_object() || !mounts(STORE) {
            return Ok(Outcome::Current);
        }
        let Ok(old) = image_id(u, OLD_IMAGE) else {
            return Ok(self.unknown(u));
        };
        if !service["build"].is_null() {
            return self.users_build(u, service, old.is_some());
        }
        if mounts(MODELS) || mounts("/models/extractor.gguf") {
            return Ok(Outcome::Current);
        }
        let image = service["image"].as_str().unwrap_or_default().to_owned();
        let under_way = self.under_way();
        let Some(old) = old else {
            if under_way == CLEARING {
                self.clear_cache(u);
            }
            // Neither extractor may run, and the old one cannot any more.
            if under_way == REPLACING && !self.installer && !self.up(u, None) {
                return Ok(self.kept(u, "the new extractor could not be started"));
            }
            if !cancelled() {
                self.forget();
            }
            if self.installer {
                self.first_model(u, &image);
            }
            return Ok(Outcome::Current);
        };
        if !image.starts_with(SERVER_IMAGE) {
            self.forget();
            self.say(
                u,
                &format!(
                    "Local extractor: your settings give it the image {image}, so it stays as it is"
                ),
            );
            return Ok(Outcome::Current);
        }
        if !self.installer && under_way != REPLACING {
            let Ok(running) = self.running(u) else {
                return Ok(self.unknown(u));
            };
            if running != Some(true) {
                self.forget();
            }
            match running {
                Some(true) => {}
                Some(false) => {
                    self.say(u, "Local extractor: it is stopped, so its model stays in the old image; start it (docker start pseudolife-mcp-extractor) and run pseudolife-mcp update again to move it to a Docker volume");
                    return Ok(Outcome::Current);
                }
                None => return Ok(Outcome::Current),
            }
        }
        let overlay = self
            .data
            .join("compose")
            .join("docker-compose.keep-extractor.yml");
        if write_atomic(&overlay, KEEP.as_bytes()).is_err()
            || (under_way != REPLACING && !self.note(COPYING))
        {
            return Ok(self.kept(u, &format!("cannot write to {}", self.data.display())));
        }
        self.say(u, "Local extractor: copying its model from the old image to a Docker volume of its own; it goes on working meanwhile");
        let (code, said) = self.model_step(u, Some(&overlay), "copy", false);
        match code {
            0 => {}
            10 => {
                let Some(has) = said.split_whitespace().find(|w| is_sha256(w)) else {
                    return Ok(self.kept(u, "the model in the old image could not be read"));
                };
                if !RELEASED.contains(&has) {
                    self.forget();
                    self.say(u, "Local extractor: its image holds a model that Pseudolife did not put there, so it stays as it is");
                    return Ok(Outcome::Kept);
                }
                self.say(u, "Local extractor: the settings name another model than the old image holds; downloading that one, once");
                let (code, said) = self.model_step(u, None, "fetch", self.installer);
                if code != 0 {
                    return Ok(self.kept(u, &reason(&said, "the model could not be downloaded")));
                }
            }
            _ => return Ok(self.kept(u, &reason(&said, "the model could not be copied"))),
        }
        if !self.pull(u, &image) {
            return Ok(self.kept(u, "the new image could not be downloaded"));
        }
        self.say(u, "Local extractor: starting it with the model in the volume and asking it one test question; a slow or busy processor needs some minutes");
        // Without the note, a run that ends from here on would not be repaired.
        if !self.note(REPLACING) {
            return Ok(self.kept(u, &format!("cannot write to {}", self.data.display())));
        }
        let answered = self.start(u);
        if let Err(why) = &answered {
            if cancelled() {
                // The next run goes on from here.
                return Ok(Outcome::Kept);
            }
            if self.up(u, Some(&overlay)) {
                self.forget();
                return Ok(self.kept(u, &format!("{why}, so the old one runs again")));
            }
            return Ok(self.kept(
                u,
                &format!("{why}, and the old one did not start again either"),
            ));
        }
        self.note(CLEARING);
        self.clear_old(u, &config, &old);
        // After Ctrl+C the next run clears the rest.
        if !cancelled() {
            self.forget();
        }
        Ok(Outcome::Moved)
    }

    /// Nothing is concluded from a Docker that did not answer: the note of a
    /// move under way stays for the next run.
    fn unknown(&self, u: &mut Update) -> Outcome {
        self.say(u, "Local extractor: Docker did not say what is here, so nothing of it was changed; the next run looks again");
        Outcome::Current
    }

    /// Recreates the extractor alone, on the old image with `overlay`.
    fn up(&self, u: &Update, overlay: Option<&Path>) -> bool {
        let mut args = self.with(overlay);
        args.extend(words("up -d --no-deps --no-build pseudolife-extractor"));
        u.command_holding_lock(&args, Some(self.env), 300, false).0 == 0
    }

    fn under_way(&self) -> String {
        std::fs::read_to_string(self.data.join(UNDER_WAY)).unwrap_or_default()
    }

    fn note(&self, step: &str) -> bool {
        self.under_way() == step
            || write_atomic(&self.data.join(UNDER_WAY), step.as_bytes()).is_ok()
    }

    fn forget(&self) {
        let _ = std::fs::remove_file(self.data.join(UNDER_WAY));
    }

    /// The user's override file builds an image of its own.
    fn users_build(&self, u: &mut Update, service: &Value, built: bool) -> Result<Outcome, String> {
        self.forget();
        let image = service["image"].as_str().unwrap_or_default();
        // One without a name of its own got the older releases' tag.
        let named = !image.starts_with(SERVER_IMAGE);
        let here = if named {
            matches!(image_id(u, image), Ok(Some(_)))
        } else {
            built
        };
        if here || !self.installer {
            self.say(u, "Local extractor: your override file has a build: for it, so it stays on the image that you built");
        }
        if !self.installer {
            return Ok(Outcome::Kept);
        }
        if named && can_build(&service["build"]) {
            return Ok(Outcome::Current);
        }
        match (here, named) {
            (true, true) => Ok(Outcome::KeptBuild),
            (true, false) => Ok(Outcome::Kept),
            (false, false) if service["build"]["args"]["MODEL_URL"].is_null() && can_build(&service["build"]) => Err("ops/docker-compose.override.yml has a build: for pseudolife-extractor that gives the image no name. Add a line with a name of your own beside that build:, for example image: my-extractor:1, then rerun the installer. Nothing was started.".into()),
            // The address is not repeated here, because it can hold a key.
            (false, _) => Err("ops/docker-compose.override.yml has a build: for pseudolife-extractor, and the extractor is no longer built here: it downloads its model. Remove that build: (and an image: beside it), put its MODEL_URL into ops/.env as PSEUDOLIFE_EXTRACTOR_MODEL_URL and its MODEL_SHA256 as PSEUDOLIFE_EXTRACTOR_MODEL_SHA256, then rerun the installer. Nothing was started.".into()),
        }
    }

    /// A first install downloads here, where the progress shows. The service
    /// gets the model by itself if this fails.
    fn first_model(&self, u: &mut Update, image: &str) {
        self.say(u, "Local extractor: making sure that its image and its model are here (5.3 GB, downloaded once; a download that stops goes on where it was)");
        if !self.pull(u, image) || self.model_step(u, None, "fetch", true).0 != 0 {
            self.warn(u, "the local extractor's model is not here yet. The extractor tries again by itself while it runs (docker logs pseudolife-mcp-extractor); notes are kept, and dreams start once it has the model");
        }
    }

    /// Recreate the extractor on the new image and have it extract something.
    fn start(&self, u: &Update) -> Result<(), String> {
        if !self.up(u, None) {
            return Err("the new extractor could not be started".into());
        }
        let id = self
            .container(u)
            .ok()
            .flatten()
            .ok_or("the new extractor's container was not found")?;
        for tried in 0..HEALTH_TRIES {
            let (code, _) =
                u.docker_call(&["exec", &id, "curl", "-fs", "http://localhost:8081/health"]);
            if code == 0 {
                break;
            }
            if cancelled() || tried + 1 == HEALTH_TRIES {
                let (_, log) = u.command_stderr(&words(&format!("logs --tail 5 {id}")), None, 60);
                return Err(reason(&log, "the new extractor did not become ready"));
            }
            pause();
        }
        let seconds = ANSWER_SECONDS.to_string();
        let request = extraction().to_string();
        let ask: Vec<String> = [
            "exec",
            &id,
            "curl",
            "-fsS",
            "--max-time",
            &seconds,
            "-H",
            "Content-Type: application/json",
            "-d",
            &request,
            "http://localhost:8081/v1/chat/completions",
        ]
        .map(str::to_owned)
        .to_vec();
        let (code, answer) = u.command(&ask, None, ANSWER_SECONDS + 30, false);
        if code == 0 && has_claims(&answer) {
            Ok(())
        } else {
            Err("the new extractor did not answer a test request".into())
        }
    }

    /// The old image and what its build left in the cache. The model in it was
    /// one of ours, and the new extractor has answered.
    fn clear_old(&self, u: &mut Update, config: &Value, old: &str) {
        // What a cut-short copy of ours left would hold the image.
        let project = config["name"].as_str().unwrap_or("pseudolife-mcp");
        let (code, left) = u.docker_call(&[
            "ps",
            "-aq",
            "--filter",
            &format!("label=com.docker.compose.project={project}"),
            "--filter",
            &format!("label={STEP_LABEL}"),
        ]);
        for id in left.split_whitespace().filter(|_| code == 0) {
            u.docker_call(&["rm", id]);
        }
        self.say(
            u,
            "Local extractor: its model is in its own Docker volume now, and it answers",
        );
        let same = matches!(image_id(u, OLD_IMAGE), Ok(Some(now)) if now == old);
        let gone = same && u.docker_call(&["image", "rm", OLD_IMAGE]).0 == 0;
        if cancelled() {
            return;
        }
        if !gone {
            self.say(u, &format!("Local extractor: Docker did not remove its old image, perhaps because another container uses it; Pseudolife does not need it any more: docker image rm {OLD_IMAGE}"));
            return;
        }
        self.clear_cache(u);
    }

    fn clear_cache(&self, u: &mut Update) {
        let found = cached_models(u);
        if cancelled() {
            return;
        }
        let Some((ours, unclear)) = found else {
            self.say(u, "Local extractor: its old image is gone. Copies of the model may still be in Docker's build cache, and this Docker does not name them clearly enough to remove them for you: docker builder prune clears what no build of yours needs");
            return;
        };
        let mut env = self.env.clone();
        // That list is the Docker engine's own; another builder has its own.
        env.insert("BUILDX_BUILDER".into(), "default".into());
        let mut stays = unclear;
        for (id, size) in ours {
            let mut prune = words("builder prune -af --filter");
            prune.push(format!("id={id}"));
            if u.command(&prune, Some(&env), 300, false).0 != 0 {
                stays.push((id, size));
            }
            if cancelled() {
                return;
            }
        }
        self.say(u, if stays.is_empty() {
            "Local extractor: its old image and the copies of the model in Docker's build cache are gone"
        } else {
            "Local extractor: its old image is gone"
        });
        for (id, size) in stays {
            self.say(u, &format!("Docker's build cache keeps {size} that may be another copy of the model; if you do not need it: docker builder prune -a --filter id={id}"));
        }
    }

    /// Runs the service's own script once, in the old image with `overlay`.
    fn model_step(
        &self,
        u: &Update,
        overlay: Option<&Path>,
        step: &str,
        show: bool,
    ) -> (i32, String) {
        let mut args = self.with(overlay);
        args.extend(words("run --rm --no-deps -T --label"));
        args.push(format!("{STEP_LABEL}=1"));
        args.push(SERVICE.into());
        args.push(step.into());
        u.command_holding_lock(&args, Some(self.env), 7200, show)
    }

    fn pull(&self, u: &Update, image: &str) -> bool {
        if matches!(image_id(u, image), Ok(Some(_))) {
            return true;
        }
        let mut args = self.with(None);
        args.extend(words("pull -q pseudolife-extractor"));
        u.command(&args, Some(self.env), 3600, false).0 == 0
    }

    fn with(&self, overlay: Option<&Path>) -> Vec<String> {
        let mut args = vec!["compose".to_owned()];
        args.extend_from_slice(self.compose);
        if let Some(overlay) = overlay {
            args.extend(["-f".into(), overlay.to_string_lossy().into_owned()]);
        }
        args
    }

    /// `Err` when Docker did not say.
    fn container(&self, u: &Update) -> Result<Option<String>, ()> {
        let mut args = self.with(None);
        args.extend(words("ps -a -q pseudolife-extractor"));
        let (code, ids) = u.command(&args, Some(self.env), 60, false);
        if code != 0 {
            return Err(());
        }
        Ok(ids.split_whitespace().next().map(str::to_owned))
    }

    /// Whether the extractor's container runs; `None` without one.
    fn running(&self, u: &Update) -> Result<Option<bool>, ()> {
        let Some(id) = self.container(u)? else {
            return Ok(None);
        };
        let container = inspect(u, &id).map_err(|_| ())?;
        container["State"]["Running"].as_bool().map(Some).ok_or(())
    }

    fn kept(&self, u: &mut Update, why: &str) -> Outcome {
        // After Ctrl+C the next run goes on, and so it does while none of the
        // two may be running.
        if !cancelled() && self.under_way() == COPYING {
            self.forget();
        }
        let again = if self.installer {
            "the installer"
        } else {
            "pseudolife-mcp update"
        };
        self.warn(u, &format!("the local extractor's model stays in the old image: {why}. Running {again} again tries once more"));
        Outcome::Kept
    }

    fn say(&self, u: &mut Update, text: &str) {
        if self.installer {
            eprintln!("  {text}");
        } else {
            u.step(text);
        }
    }

    fn warn(&self, u: &mut Update, text: &str) {
        if self.installer {
            eprintln!("  WARNING: {text}");
        } else {
            u.warn(text);
        }
    }
}

fn words(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_owned).collect()
}

fn is_sha256(word: &str) -> bool {
    word.len() == 64 && word.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `Ok(None)` when Docker has no such image, `Err` when it did not say.
fn image_id(u: &Update, image: &str) -> Result<Option<String>, ()> {
    let (code, said) = u.docker_call(&["image", "inspect", "-f", "{{.Id}}", image]);
    match said.trim() {
        id if code == 0 && !id.is_empty() => Ok(Some(id.to_owned())),
        said if no_such_image(said) => Ok(None),
        _ => Err(()),
    }
}

/// What the service's script gave as its reason, or `otherwise`.
fn reason(said: &str, otherwise: &str) -> String {
    said.lines()
        .rev()
        .find_map(|line| line.trim().strip_prefix("extractor model: "))
        .unwrap_or(otherwise)
        .trim_end_matches('.')
        .to_owned()
}

fn pause() {
    #[cfg(not(test))]
    std::thread::sleep(std::time::Duration::from_secs(2));
}

/// One note, asked as a dream asks (rust/daemon/src/dream/extractor.rs).
fn extraction() -> Value {
    json!({
        "messages": [
            {"role": "system", "content": "You consolidate numbered notes into canonical facts. Extract durable, current-state facts as JSON: {\"claims\":[{\"entity\":..,\"attribute\":..,\"value\":..,\"confidence\":0..1,\"source\":<number of the note the fact came from>}]}."},
            {"role": "user", "content": "[1] the deploy target is prod-eu."},
        ],
        "response_format": {"type": "json_object"},
        "max_tokens": 200,
        "temperature": 0,
        "chat_template_kwargs": {"enable_thinking": false},
    })
}

fn has_claims(answer: &str) -> bool {
    let answer: Option<Value> = serde_json::from_str(answer).ok();
    let content = answer
        .as_ref()
        .and_then(|a| a["choices"][0]["message"]["content"].as_str());
    let said: Option<Value> = content.and_then(|c| serde_json::from_str(c.trim()).ok());
    said.is_some_and(|s| s["claims"].as_array().is_some_and(|c| !c.is_empty()))
}

/// Whether the recipe that a rendered `build:` names is there. An address
/// instead of a folder is the user's business.
fn can_build(build: &Value) -> bool {
    let context = Path::new(build["context"].as_str().unwrap_or_default());
    let recipe = build["dockerfile"].as_str().unwrap_or("Dockerfile");
    !build["dockerfile_inline"].is_null()
        || !context.is_absolute()
        || context.join(recipe).is_file()
}

/// The build cache's records with this model, as (ID, size): those that are
/// certainly a release's, and those that a model of the user's own, built with
/// our file, may have left. Docker gives both the same text, so records are a
/// release's only when they have the model's size, each step is there once and
/// none is from before 0.27.0: the image that just went was a release's, and
/// the cache drops older records first. `None` when Docker does not say.
#[allow(clippy::type_complexity)]
fn cached_models(u: &Update) -> Option<(Vec<(String, String)>, Vec<(String, String)>)> {
    // The filter by ID was tried on Docker 24 and later.
    let (code, version) = u.docker_call(&["version", "-f", "{{.Server.Version}}"]);
    let major: u32 = version.trim().split('.').next()?.parse().ok()?;
    if code != 0 || major < 24 {
        return None;
    }
    let list = ["system", "df", "-v", "--format", "{{json .BuildCache}}"].map(str::to_owned);
    let (code, records) = u.command(&list, None, 300, false);
    let records: Vec<Value> = serde_json::from_str(records.trim())
        .ok()
        .filter(|_| code == 0)?;
    let (mut models, mut unclear) = (vec![], vec![]);
    for record in &records {
        let text = record["Description"].as_str().unwrap_or("");
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let (Some(id), Some(size)) = (record["ID"].as_str(), record["Size"].as_str()) else {
            continue;
        };
        let Some(step) = BUILD_STEPS.iter().position(|step| *step == text) else {
            continue;
        };
        if id.is_empty() {
            continue;
        }
        let gb = size
            .strip_suffix("GB")
            .and_then(|n| n.trim().parse::<f64>().ok());
        // The containerd image store keeps it packed too.
        let fits = gb.is_some_and(|gb| {
            [1.0, 2.0]
                .iter()
                .any(|n| (gb / (n * MODEL_GB) - 1.0).abs() < 0.02)
        });
        let record = (id.to_owned(), size.to_owned());
        if fits {
            models.push((step, record));
        } else {
            unclear.push(record);
        }
    }
    let copied = models.iter().filter(|(step, _)| *step == COPIED).count();
    let certain =
        copied <= 1 && models.len() - copied <= 1 && models.iter().all(|(step, _)| *step != EARLY);
    let mut ours: Vec<_> = models.into_iter().map(|(_, record)| record).collect();
    if !certain {
        unclear.append(&mut ours);
    }
    Some((ours, unclear))
}

#[cfg(test)]
#[path = "extractor_model_tests.rs"]
mod tests;
