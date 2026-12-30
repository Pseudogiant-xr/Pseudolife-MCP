//! The release marker names OCI indexes. Docker chooses a child manifest,
//! so check the repository digest and the local image's OS/architecture
//! separately, before running even the image's preflight command.
use super::{Result, Update, UpdateError, Value, json, release::RUST_IMAGE, seams};

const PG_IMAGE: &str = "ghcr.io/pseudogiant-xr/pseudolife-pg";

pub(crate) fn asset_base(target: &str) -> Result<String> {
    let base = std::env::var("PSEUDOLIFE_RELEASE_BASE_URL").unwrap_or_else(|_| {
        "https://github.com/Pseudogiant-xr/Pseudolife-MCP/releases/download".into()
    });
    let parsed =
        reqwest::Url::parse(&base).map_err(|_| UpdateError::usage("invalid release asset URL"))?;
    if parsed.scheme() != "https"
        && !(parsed.scheme() == "http"
            && matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "::1")))
    {
        return Err(UpdateError::usage(
            "release assets require HTTPS (or a loopback fixture endpoint)",
        ));
    }
    Ok(format!("{}/v{target}", base.trim_end_matches('/')))
}

pub(crate) struct ArmImages {
    pub daemon: String,
    pub postgres: String,
    daemon_digest: String,
    pg_digest: String,
}

impl ArmImages {
    pub(crate) fn download(target: &str) -> Result<Option<Self>> {
        let url = format!("{}/RELEASE-READY.json", asset_base(target)?);
        let marker = seams::download(&url)?;
        Self::parse(target, marker.as_deref())
    }

    /// Missing markers and markers without a platform list predate the
    /// two-platform release. Keep the old client-only advice for those.
    pub(super) fn parse(target: &str, bytes: Option<&[u8]>) -> Result<Option<Self>> {
        let Some(bytes) = bytes else { return Ok(None) };
        let invalid = || {
            UpdateError::new(format!(
                "RELEASE-READY.json for {target} does not identify both native server images. Choose a release listing both Linux platforms and retry. Nothing was deployed"
            ))
        };
        let marker: Value = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        let images = &marker["images"];
        let hex = |s: &str, n| {
            s.len() == n
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        };
        if marker["version"] != target || !marker["commit"].as_str().is_some_and(|s| hex(s, 40)) {
            return Err(invalid());
        }
        let Some(platforms) = marker.get("platforms") else {
            return Ok(None);
        };
        let digest = |name: &str| {
            images[name]
                .as_str()
                .filter(|s| s.strip_prefix("sha256:").is_some_and(|h| hex(h, 64)))
                .map(str::to_owned)
                .ok_or_else(invalid)
        };
        let daemon_digest = digest("pseudolife-daemon-rust")?;
        let pg_digest = digest("pseudolife-pg")?;
        if *platforms != json!(["linux/amd64", "linux/arm64"])
            || images.as_object().is_none_or(|m| m.len() != 2)
            || daemon_digest == pg_digest
        {
            return Err(invalid());
        }
        Ok(Some(Self {
            daemon: format!("{RUST_IMAGE}:{target}"),
            postgres: format!("{PG_IMAGE}:18-{target}"),
            daemon_digest,
            pg_digest,
        }))
    }

    pub(crate) fn daemon_ref(&self) -> String {
        format!("{RUST_IMAGE}@{}", self.daemon_digest)
    }

    pub(crate) fn postgres_ref(&self) -> String {
        format!("{PG_IMAGE}@{}", self.pg_digest)
    }

    /// Compose records this path on the PostgreSQL container. Keep each
    /// digest's definition available for rollback and the next hash check.
    pub(super) fn postgres_overlay(
        &self,
        directory: &std::path::Path,
    ) -> Result<std::path::PathBuf> {
        let digest = self.pg_digest.trim_start_matches("sha256:");
        let path = directory.join(format!("docker-compose.engine-pg-{digest}.json"));
        let overlay = json!({"services":{(super::postgres::PG_SERVICE):{
            "image": self.postgres_ref(), "platform": "linux/arm64"
        }}});
        seams::write_atomic(&path, overlay.to_string().as_bytes())?;
        Ok(path)
    }

    pub(crate) fn verify(
        &self,
        image: &str,
        inspect: impl FnOnce(&[&str]) -> (i32, String),
    ) -> Result<()> {
        let expected = if image == self.daemon || image == self.daemon_ref() {
            self.daemon_ref()
        } else if image == self.postgres || image == self.postgres_ref() {
            self.postgres_ref()
        } else {
            return Err(UpdateError::new(
                "the requested image is not one of this release's native ARM images. Select a release with both ARM images and retry. Nothing was deployed",
            ));
        };
        let (code, out) = inspect(&[
            "image",
            "inspect",
            "--format",
            "{{.Os}}/{{.Architecture}} {{json .RepoDigests}}",
            image,
        ]);
        if code == 0
            && out
                .trim()
                .strip_prefix("linux/arm64 ")
                .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
                .is_some_and(|refs| refs.contains(&expected))
        {
            return Ok(());
        }
        Err(UpdateError::new(format!(
            "Docker could not confirm linux/arm64 and {expected} for {image}. Remove any DOCKER_DEFAULT_PLATFORM override and retry with the published release images. Nothing was deployed"
        )))
    }
}

impl Update {
    pub(super) fn verify_arm_image(&self, image: &str) -> Result<()> {
        if let Some(images) = &self.arm_images {
            images.verify(image, |args| self.docker_call(args))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::update::Options;

    fn marker() -> Value {
        json!({
            "version":"1.2.3",
            "commit":"a".repeat(40),
            "platforms":["linux/amd64", "linux/arm64"],
            "images":{
                "pseudolife-daemon-rust":format!("sha256:{}", "1".repeat(64)),
                "pseudolife-pg":format!("sha256:{}", "2".repeat(64))
            }
        })
    }

    #[test]
    fn marker_binds_both_distinct_indexes_to_the_selected_release() {
        let parse = |v: Value| ArmImages::parse("1.2.3", Some(v.to_string().as_bytes()));
        let mut old = marker();
        old.as_object_mut().unwrap().remove("platforms");
        assert!(parse(old).unwrap().is_none());
        assert!(parse(marker()).unwrap().is_some());
        for (path, value) in [
            ("/version", json!("1.2.4")),
            ("/commit", json!("bad")),
            ("/platforms", json!(["linux/amd64"])),
            ("/images/pseudolife-pg", Value::Null),
            ("/images/pseudolife-daemon-rust", json!("sha256:abc")),
            (
                "/images/pseudolife-pg",
                marker()["images"]["pseudolife-daemon-rust"].clone(),
            ),
        ] {
            let mut invalid = marker();
            *invalid.pointer_mut(path).unwrap() = value;
            assert!(parse(invalid).is_err(), "{path}");
        }
    }

    #[test]
    fn postgres_pin_stays_available_to_restore_the_previous_definition() {
        let dir = seams::temp_root()
            .join(format!("pl-arm-{}", uuid::Uuid::new_v4()))
            .join("update-engine");
        let mut marker = marker();
        let previous = ArmImages::parse("1.2.3", Some(marker.to_string().as_bytes()))
            .unwrap()
            .unwrap();
        let old = previous.postgres_overlay(&dir).unwrap();
        marker["images"]["pseudolife-pg"] = json!(format!("sha256:{}", "3".repeat(64)));
        let next = ArmImages::parse("1.2.3", Some(marker.to_string().as_bytes()))
            .unwrap()
            .unwrap();
        assert_ne!(next.postgres_overlay(&dir).unwrap(), old);
        let service: Value = serde_json::from_slice(&std::fs::read(&old).unwrap()).unwrap();
        assert_eq!(
            service["services"]["pseudolife-pg"]["image"],
            previous.postgres_ref()
        );
        assert!(super::super::release::engine_overlay(&old));
        std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn verify_native_child_and_index_for_each_repository() {
        let mut update = Update::new(Options::default());
        update.arm_images =
            ArmImages::parse("1.2.3", Some(marker().to_string().as_bytes())).unwrap();
        let images = update.arm_images.as_ref().unwrap();
        for (tag, repo, digest) in [
            (&images.daemon, RUST_IMAGE, &images.daemon_digest),
            (&images.postgres, PG_IMAGE, &images.pg_digest),
        ] {
            let inspect = |platform: &str, repo: &str, digest: &str| {
                images.verify(tag, |args| {
                    assert_eq!(args.last(), Some(&tag.as_str()));
                    (0, format!(r#"{platform} ["{repo}@{digest}"]"#))
                })
            };
            inspect("linux/arm64", repo, digest).unwrap();
            assert!(inspect("linux/amd64", repo, digest).is_err());
            assert!(inspect("linux/arm64", "other", digest).is_err());
            assert!(inspect("linux/arm64", repo, "sha256:abc").is_err());
        }
    }
}
