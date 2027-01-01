//! The local extractor's model: from the image that older installs built, with
//! the 5.3 GB model inside, to the Docker volume that the service uses now
//! (`pseudolife-extractor` in ops/docker-compose.yml).
//!
//! The installers run it before they start the stack, `update` after its
//! daemon step. The order keeps an extractor that works until the new one has
//! answered: the old image copies its own model into the volume, the
//! extractor alone is recreated, it answers one real extraction request, and
//! only then does the old image go. Docker's build cache is the user's: a run
//! names the command that clears it and removes nothing there. A run that was
//! cut short is repeated from the start; what is there already is kept. A model
//! of the user's own (a mounted file, a `build:` in the override file, another
//! model in the image) stays as it is.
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
/// Runs the service in the old image (ops/docker-compose.keep-extractor.yml).
const KEEP: &str = "services:\n  pseudolife-extractor:\n    build: !reset null\n    image: pseudolife-extractor:gemma4-e4b\n";
/// In the data folder during a move, with the step it is at, so that the next
/// run finishes one that was cut short.
const UNDER_WAY: &str = "extractor-move";
const COPYING: &str = "copying";
/// A run that ends here may leave no extractor running, which the next one
/// must not take for the user's wish.
const REPLACING: &str = "replacing";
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
            return self.unknown(u);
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
            // Neither extractor may run, and the old one cannot any more.
            if under_way == REPLACING && !self.installer && !self.up(u, None) {
                return Ok(self.kept(u, "the new extractor could not be started"));
            }
            if !cancelled() {
                self.forget();
            }
            // An image of the user's own may start without our script and its
            // `fetch`.
            if self.installer && image.starts_with(SERVER_IMAGE) {
                self.first_model(u, &image)?;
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
                return self.unknown(u);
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
        // While the old image is here, the next update looks at it again.
        self.forget();
        self.clear_old(u, &config, &old);
        Ok(Outcome::Moved)
    }

    /// Nothing is concluded from a Docker that did not answer: the note of a
    /// move under way stays for the next run. The installers stop, because
    /// they would start the stack next, and with it an extractor that may not
    /// have its model.
    fn unknown(&self, u: &mut Update) -> Result<Outcome, String> {
        if self.installer {
            return Err("Docker did not say whether an older local extractor is here, so nothing was started or replaced. Check that Docker answers (docker info), then rerun the installer.".into());
        }
        self.say(u, "Local extractor: Docker did not say what is here, so nothing of it was changed; the next run looks again");
        Ok(Outcome::Current)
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
    /// gets the model by itself if this fails. An extractor that works is not
    /// given up for one without its model: the installers stop.
    fn first_model(&self, u: &mut Update, image: &str) -> Result<(), String> {
        self.say(u, "Local extractor: making sure that its image and its model are here (5.3 GB, downloaded once; a download that stops goes on where it was)");
        let missing = if !self.pull(u, image) {
            "image"
        } else if self.model_step(u, None, "fetch", true).0 != 0 {
            "model"
        } else {
            return Ok(());
        };
        let works = match self.container(u) {
            Ok(Some(id)) => self.healthy(u, &id),
            Ok(None) => false,
            Err(()) => return self.unknown(u).map(|_| ()),
        };
        if works {
            return Err(format!(
                "The local extractor's {missing} could not be downloaded, so the extractor that runs now was left as it is, and nothing was started or replaced. If you named another model in ops/.env, check PSEUDOLIFE_EXTRACTOR_MODEL_URL and PSEUDOLIFE_EXTRACTOR_MODEL_SHA256, or put back what was there before. Then rerun the installer."
            ));
        }
        self.warn(u, "the local extractor's model is not here yet. The extractor tries again by itself while it runs (docker logs pseudolife-mcp-extractor); notes are kept, and dreams start once it has the model");
        Ok(())
    }

    /// Whether the server in this container has its model loaded.
    fn healthy(&self, u: &Update, id: &str) -> bool {
        u.docker_call(&["exec", id, "curl", "-fs", "http://localhost:8081/health"])
            .0
            == 0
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
            if self.healthy(u, &id) {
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

    /// The old image goes: the model in it was one of ours, and the new
    /// extractor has answered.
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
        self.say(u, "Local extractor: its old image is gone. Docker's build cache may still hold 10 GB or more from building it. To clear it: docker builder prune -a. That clears this computer's whole unused build cache, also what other projects left there");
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

#[cfg(test)]
#[path = "extractor_model_tests.rs"]
mod tests;
