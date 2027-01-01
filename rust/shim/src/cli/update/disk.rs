use super::*;

const MIN_FREE: u64 = 8 * 1024 * 1024 * 1024;

fn require(free: u64, location: &str) -> Result<()> {
    if free < MIN_FREE {
        return Err(UpdateError::usage(format!(
            "less than 8 GiB is free on {location}; free at least 8 GiB there, then retry. Nothing was changed"
        )));
    }
    Ok(())
}

pub(crate) fn host(path: &Path) -> Result<()> {
    host_with(path, crate::runtime::available_space)
}

/// `host` with the free-space probe passed in, so a test checks which
/// filesystem is probed without depending on how full its machine is.
fn host_with<E>(
    path: &Path,
    probe: impl FnOnce(&Path) -> std::result::Result<u64, E>,
) -> Result<()> {
    let absolute = std::path::absolute(path).map_err(|_| UpdateError::usage("cannot resolve the destination filesystem; restore its directory and retry. Nothing was changed"))?;
    let mut target = absolute.as_path();
    while !target.exists() {
        target = target.parent().ok_or_else(|| UpdateError::usage("cannot find the destination filesystem; restore its directory and retry. Nothing was changed"))?;
    }
    let available = probe(target).map_err(|_| UpdateError::usage(format!(
        "cannot check free space for {}; restore access to that filesystem and retry. Nothing was changed", path.display()
    )))?;
    require(available, &path.display().to_string())
}

fn available(output: &str) -> Result<u64> {
    output.lines().last().and_then(|line| line.split_whitespace().nth(3))
        .and_then(|value| value.parse::<u64>().ok()).and_then(|value| value.checked_mul(1024))
        .ok_or_else(|| UpdateError::usage("cannot read Docker free space; make `df -Pk` work in the container and retry. Nothing was changed"))
}

/// Docker's data folder in `docker info`'s answer, when it is a folder of
/// this computer: Docker Desktop keeps its data on a virtual disk, and a
/// Docker elsewhere answers with that computer's name.
fn local_folder(about: &str) -> Option<PathBuf> {
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname").ok()?;
    let mut parts = about.trim().splitn(3, '|');
    let (name, system, folder) = (parts.next()?, parts.next()?, Path::new(parts.next()?));
    (name == host.trim() && !system.contains("Docker Desktop") && folder.is_dir())
        .then(|| folder.to_owned())
}

impl Update {
    pub fn disk_container(&self, name: &str, path: &str) -> Result<()> {
        let (code, output) = self.docker_call(&["exec", name, "df", "-Pk", path]);
        if code != 0 {
            return Err(UpdateError::usage(format!(
                "cannot check free space on {name}:{path}; run `docker exec {name} df -Pk {path}` successfully, then retry. Nothing was changed"
            )));
        }
        require(available(&output)?, &format!("{name}:{path}"))
    }

    pub fn disk_storage(
        &mut self,
        daemon: &str,
        pg: Option<&str>,
        image: Option<&str>,
    ) -> Result<()> {
        for name in pg.into_iter().chain(std::iter::once(daemon)) {
            let (code, output) = self.docker_call(&["exec", name, "df", "-Pk", "/"]);
            if code == 0 {
                return require(available(&output)?, "Docker storage");
            }
        }
        let Some(image) = image else {
            let (code, about) = self.docker_call(&[
                "info",
                "--format",
                "{{.Name}}|{{.OperatingSystem}}|{{.DockerRootDir}}",
            ]);
            if let Some(folder) = local_folder(&about).filter(|_| code == 0)
                && let Ok(free) = crate::runtime::available_space(&folder)
            {
                return require(free, &folder.display().to_string());
            }
            self.warn("Docker storage space could not be checked before this first install; the host filesystem check passed. Keep at least 8 GiB free in Docker's data storage");
            return Ok(());
        };
        let helper = format!("pseudolife-diskcheck-{}", uuid::Uuid::new_v4().simple());
        // Defer cancellation exit until the owned helper has been removed.
        #[cfg(unix)]
        let _signals = signals::Guard::new()?;
        let created =
            self.docker_call(&[
                "create",
                "--name",
                &helper,
                "--read-only",
                "--network",
                "none",
                "--entrypoint",
                "df",
                image,
                "-Pk",
                "/",
            ])
            .0 == 0;
        let (code, output) = if created {
            self.docker_call(&["start", "-a", &helper])
        } else {
            (1, String::new())
        };
        let checked = if !created {
            Err(UpdateError::usage(
                "cannot check Docker storage space; restore Docker's ability to create a container from the current daemon image and retry. Nothing was changed",
            ))
        } else if code == 0 {
            available(&output).and_then(|free| require(free, "Docker storage"))
        } else {
            Err(UpdateError::usage(
                "cannot check Docker storage space; make `df -Pk /` work in the current daemon image and retry. Nothing was changed",
            ))
        };
        let cleanup = {
            #[cfg(unix)]
            let _cleanup_signal = signals::CleanupSignal::new();
            self.docker_call(&["rm", "-f", "-v", &helper]).0
        };
        if created && cleanup != 0 {
            return Err(UpdateError::usage(format!(
                "the disk-check helper could not be removed; run `docker rm -f -v {helper}` and retry. The daemon was not changed"
            )));
        }
        checked
    }

    pub fn disk_backup(&mut self, directory: &Path, pg: &str, daemon: &str) -> Result<()> {
        host(directory)?;
        self.disk_container(pg, "/tmp")?;
        self.disk_storage(daemon, Some(pg), None)?;
        // A stopped daemon cannot write its state archive; keep the existing
        // SQL-only recovery path and its explicit missing-state warning.
        let (code, state) = self.docker_call(&["inspect", "-f", "{{.State.Running}}", daemon]);
        if code != 0 || state.trim() != "false" {
            self.disk_container(daemon, "/tmp")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_relative_destination_uses_the_current_filesystem() {
        // The probe stands in for the real one: how much disk a hosted
        // runner has left after its build is not this test's subject (#1449).
        let path = PathBuf::from(format!("missing-backups-{}", uuid::Uuid::new_v4().simple()));
        assert!(!path.exists());
        let mut probed = None;
        host_with(&path, |target| {
            probed = Some(target.to_path_buf());
            Ok::<u64, ()>(MIN_FREE)
        })
        .unwrap();
        assert_eq!(probed, Some(std::env::current_dir().unwrap()));
        assert!(!path.exists());
        // The floor still decides on the probed filesystem's free space.
        assert!(host_with(&path, |_| Ok::<u64, ()>(MIN_FREE - 1)).is_err());
        // The real probe answers for that filesystem, whatever it holds.
        assert!(crate::runtime::available_space(&std::env::current_dir().unwrap()).is_ok());
    }

    /// The first install of a host: there is no container to ask yet.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_first_install_measures_dockers_folder_when_it_is_here() {
        let host = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap();
        let (host, folder) = (host.trim(), std::env::temp_dir());
        let about = |name: &str, system: &str, folder: &str| {
            local_folder(&format!("{name}|{system}|{folder}\n"))
        };
        let here = folder.to_str().unwrap();
        assert_eq!(
            about(host, "Ubuntu 24.04.3 LTS", here),
            Some(folder.clone())
        );
        assert_eq!(about("elsewhere", "Ubuntu 24.04.3 LTS", here), None);
        assert_eq!(about(host, "Docker Desktop", here), None);
        assert_eq!(about(host, "Ubuntu 24.04.3 LTS", "/no/such/folder"), None);
        assert_eq!(local_folder("Cannot connect to the Docker daemon"), None);
    }

    #[test]
    fn disk_floor_and_df_units_fail_closed_at_the_boundary() {
        assert!(require(MIN_FREE - 1, "fixture").is_err());
        require(MIN_FREE, "fixture").unwrap();
        assert_eq!(available("Filesystem 1024-blocks Used Available Capacity Mounted on\noverlay 99999999 1 8388608 1% /\n").unwrap(), MIN_FREE);
        for output in [
            "",
            "not a df response",
            "overlay 1 1 -1 1% /",
            "overlay 1 1 18446744073709551615 1% /",
        ] {
            assert!(available(output).is_err());
        }
    }
}
