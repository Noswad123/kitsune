//! Importer-only routing, frozen before any configuration or persistence access.
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HandoffRouting {
    pub api_socket_path: PathBuf,
    pub client_socket_path: PathBuf,
    pub data_dir: PathBuf,
    pub normalized_session_name: String,
    pub config_path: PathBuf,
}

static IMPORT_ROUTING: OnceLock<HandoffRouting> = OnceLock::new();

pub(crate) fn imported() -> Option<&'static HandoffRouting> {
    IMPORT_ROUTING.get()
}

pub(crate) fn install(routing: HandoffRouting) -> io::Result<()> {
    IMPORT_ROUTING
        .set(routing)
        .map_err(|_| invalid("import routing was already initialized"))
}

fn invalid(reason: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("handoff routing: {reason}"),
    )
}

fn absolute(path: PathBuf) -> io::Result<PathBuf> {
    let path = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()?.join(path)
    };
    resolve_filesystem_path(&path, 64)
}

// Canonicalize existing ancestors, not lexical components: link/.. must follow
// the link before walking up. Missing config files and not-yet-bound sockets
// retain their final components. A parent traversal through a missing directory
// cannot be resolved faithfully and fails closed.
fn resolve_filesystem_path(path: &Path, budget: usize) -> io::Result<PathBuf> {
    if budget == 0 {
        return Err(invalid(
            "path resolution exceeded its ancestry/symlink budget",
        ));
    }
    match std::fs::canonicalize(path) {
        Ok(path) => Ok(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let parent = path
                .parent()
                .ok_or_else(|| invalid("path has no resolvable parent"))?;
            if let Ok(metadata) = std::fs::symlink_metadata(path) {
                if metadata.file_type().is_symlink() {
                    let target = std::fs::read_link(path)?;
                    let target = if target.is_absolute() {
                        target
                    } else {
                        parent.join(target)
                    };
                    return resolve_filesystem_path(&target, budget - 1);
                }
            }
            let name = path.file_name().ok_or_else(|| {
                invalid("cannot resolve parent traversal through a missing directory")
            })?;
            Ok(resolve_filesystem_path(parent, budget - 1)?.join(name))
        }
        Err(error) => Err(io::Error::new(
            error.kind(),
            format!(
                "handoff routing: cannot resolve {}: {error}",
                path.display()
            ),
        )),
    }
}

impl HandoffRouting {
    pub(crate) fn capture() -> io::Result<Self> {
        Ok(Self {
            api_socket_path: absolute(crate::api::socket_path())?,
            client_socket_path: absolute(crate::server::socket_paths::client_socket_path())?,
            data_dir: absolute(crate::session::data_dir())?,
            normalized_session_name: crate::session::active_name()
                .unwrap_or_else(|| crate::session::DEFAULT_SESSION_NAME.into()),
            config_path: absolute(crate::config::config_path())?,
        })
    }

    fn validate(&self, private: &Path) -> io::Result<()> {
        for path in [
            &self.api_socket_path,
            &self.client_socket_path,
            &self.data_dir,
            &self.config_path,
        ] {
            if !path.is_absolute()
                || path.as_os_str().as_encoded_bytes().contains(&0)
                || path
                    .components()
                    .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
            {
                return Err(invalid("paths must be absolute without dot components"));
            }
        }
        if private.parent() != Some(self.data_dir.as_path()) {
            return Err(invalid("data directory does not own the private socket"));
        }
        let named = self
            .data_dir
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            == Some("sessions");
        if named && self.normalized_session_name == crate::session::DEFAULT_SESSION_NAME {
            return Err(invalid(
                "normalized session identity conflicts with data directory",
            ));
        }
        if self.api_socket_path == self.client_socket_path
            || self.config_path == self.data_dir
            || self.config_path == private
            || [&self.api_socket_path, &self.client_socket_path]
                .iter()
                .any(|path| {
                    path.as_path() == private
                        || path.as_path() == self.config_path.as_path()
                        || path.as_path() == self.data_dir.as_path()
                })
        {
            return Err(invalid(
                "public endpoints must be distinct from each other and private/config/data paths",
            ));
        }
        for path in [&self.api_socket_path, &self.client_socket_path] {
            // Darwin has the smaller sockaddr_un path budget.
            if path.as_os_str().as_encoded_bytes().len() >= 104
                || path.as_os_str().as_encoded_bytes().contains(&0)
            {
                return Err(invalid(
                    "public socket path exceeds the portable Unix socket budget",
                ));
            }
        }
        if self.normalized_session_name != crate::session::DEFAULT_SESSION_NAME {
            crate::session::validate_name(&self.normalized_session_name)
                .map_err(|_| invalid("invalid normalized session name"))?;
            if self.data_dir.file_name().and_then(|name| name.to_str())
                != Some(self.normalized_session_name.as_str())
                || !named
            {
                return Err(invalid("named session does not match its data directory"));
            }
        }
        Ok(())
    }
}

// Inputs come from the source-spawned importer's environment, never the CLI
// requesting the handoff. Keeping resolution pure also avoids global-env tests.
struct LegacyEnvironment {
    config_home: PathBuf,
    session: Option<String>,
    api: Option<PathBuf>,
    client: Option<PathBuf>,
    config: PathBuf,
}

fn legacy(private: &Path, env: LegacyEnvironment) -> io::Result<HandoffRouting> {
    let data_dir = private
        .parent()
        .ok_or_else(|| invalid("missing source data directory"))?
        .to_path_buf();
    let mut source = None;
    for profile in [
        crate::product::CONFIG_DIR_NAME,
        crate::product::DEV_CONFIG_DIR_NAME,
    ] {
        let root = absolute(env.config_home.join(profile))?;
        if data_dir == root {
            source = Some(crate::session::DEFAULT_SESSION_NAME.to_string());
        } else if data_dir.parent() == Some(root.join("sessions").as_path()) {
            source = data_dir
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_string);
        }
    }
    let name = source.ok_or_else(|| {
        invalid("legacy private socket is not in an inherited stable/dev session directory")
    })?;
    if name != crate::session::DEFAULT_SESSION_NAME {
        crate::session::validate_name(&name).map_err(|_| invalid("invalid legacy session name"))?;
    }
    let inherited_name = env
        .session
        .as_deref()
        .unwrap_or(crate::session::DEFAULT_SESSION_NAME);
    if inherited_name != name {
        return Err(invalid("legacy session identity conflicts with inherited KITSUNE_SESSION; cannot reconstruct lost explicit-session routing"));
    }
    let api_socket_path = env
        .api
        .clone()
        .unwrap_or_else(|| data_dir.join(crate::product::API_SOCKET_FILE_NAME));
    let client_socket_path = if env.api.is_some() {
        // Historical API overrides always won over client-only overrides.
        crate::server::socket_paths::derive_client_socket_from_api_socket(&api_socket_path)
    } else {
        env.client
            .unwrap_or_else(|| data_dir.join(crate::product::CLIENT_SOCKET_FILE_NAME))
    };
    let routing = HandoffRouting {
        api_socket_path,
        client_socket_path,
        data_dir,
        normalized_session_name: name,
        config_path: env.config,
    };
    routing.validate(private)?;
    Ok(routing)
}

pub(crate) fn resolve(
    private: &Path,
    routing: Option<HandoffRouting>,
) -> io::Result<HandoffRouting> {
    let mut routing = match routing {
        Some(routing) => routing,
        None => {
            let config_home = match std::env::var_os("XDG_CONFIG_HOME") {
                Some(home) => PathBuf::from(home),
                None => PathBuf::from(
                    std::env::var_os("HOME")
                        .ok_or_else(|| invalid("legacy source has no HOME/XDG_CONFIG_HOME"))?,
                )
                .join(".config"),
            };
            legacy(
                private,
                LegacyEnvironment {
                    config_home: absolute(config_home)?,
                    session: std::env::var(crate::session::SESSION_ENV_VAR).ok(),
                    api: std::env::var_os(crate::api::SOCKET_PATH_ENV_VAR)
                        .map(PathBuf::from)
                        .map(absolute)
                        .transpose()?,
                    client: std::env::var_os(
                        crate::server::socket_paths::CLIENT_SOCKET_PATH_ENV_VAR,
                    )
                    .map(PathBuf::from)
                    .map(absolute)
                    .transpose()?,
                    config: absolute(crate::config::config_path())?,
                },
            )?
        }
    };
    for path in [
        &mut routing.api_socket_path,
        &mut routing.client_socket_path,
        &mut routing.data_dir,
        &mut routing.config_path,
    ] {
        if !path.is_absolute() {
            return Err(invalid("explicit routes must be absolute"));
        }
        *path = absolute(path.clone())?;
    }
    routing.validate(private)?;
    Ok(routing)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filesystem_routes_follow_symlinks_before_parent_traversal_and_allow_missing_config() {
        use std::os::unix::fs::symlink;
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if let Err(error) = std::fs::remove_dir_all(&self.0) {
                    eprintln!(
                        "routing fixture cleanup failed at {}: {error}",
                        self.0.display()
                    );
                    assert!(std::thread::panicking(), "routing fixture cleanup failed");
                }
            }
        }
        assert!(
            std::env::var_os("TMPDIR").is_some(),
            "runner must supply disk-backed TMPDIR"
        );
        let root = std::env::temp_dir().join(format!("route-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir(&root).unwrap();
        let _cleanup = Cleanup(root.clone());
        std::fs::create_dir_all(root.join("target/inner")).unwrap();
        symlink(root.join("target/inner"), root.join("link")).unwrap();
        std::fs::write(root.join("config.toml"), "wrong-parent").unwrap();
        std::fs::write(root.join("target/config.toml"), "right-parent").unwrap();
        let target = std::fs::canonicalize(root.join("target")).unwrap();
        assert_eq!(
            absolute(root.join("link/../config.toml")).unwrap(),
            target.join("config.toml")
        );
        assert_eq!(
            absolute(root.join("link/../missing.toml")).unwrap(),
            target.join("missing.toml")
        );
        assert_eq!(
            absolute(root.join("link/../missing/api.sock")).unwrap(),
            target.join("missing/api.sock")
        );
        symlink("target/not-created.toml", root.join("dangling")).unwrap();
        assert_eq!(
            absolute(root.join("dangling")).unwrap(),
            target.join("not-created.toml")
        );
        assert!(absolute(root.join("missing/../config.toml")).is_err());
    }

    fn environment(session: Option<&str>) -> LegacyEnvironment {
        LegacyEnvironment {
            config_home: "/fixture/c".into(),
            session: session.map(str::to_owned),
            api: None,
            client: None,
            config: "/fixture/c/kitsune/config.toml".into(),
        }
    }

    #[test]
    fn legacy_stable_and_dev_default_and_named_routes_are_source_owned() {
        for profile in ["kitsune", "kitsune-dev"] {
            for name in [None, Some("work")] {
                let root = PathBuf::from("/fixture/c").join(profile);
                let data = name.map_or(root.clone(), |name| root.join("sessions").join(name));
                let private = data.join("kitsune-handoff-123.sock");
                let routing = legacy(&private, environment(name)).unwrap();
                assert_eq!(routing.data_dir, data);
                assert_eq!(routing.api_socket_path, data.join("kitsune.sock"));
                assert_eq!(routing.client_socket_path, data.join("kitsune-client.sock"));
                assert_eq!(routing.normalized_session_name, name.unwrap_or("default"));
                assert_eq!(
                    routing.config_path,
                    Path::new("/fixture/c/kitsune/config.toml")
                );
            }
        }
    }

    #[test]
    fn legacy_custom_api_derives_client_and_client_only_keeps_source_api() {
        let private = Path::new("/fixture/c/kitsune/kitsune-handoff-123.sock");
        let mut env = environment(None);
        env.api = Some("/fixture/custom-api".into());
        env.client = Some("/fixture/ignored-client.sock".into());
        env.config = "/fixture/custom.toml".into();
        let routing = legacy(private, env).unwrap();
        assert_eq!(routing.api_socket_path, Path::new("/fixture/custom-api"));
        assert_eq!(
            routing.client_socket_path,
            Path::new("/fixture/custom-api-client.sock")
        );
        assert_eq!(routing.config_path, Path::new("/fixture/custom.toml"));
        let mut env = environment(None);
        env.client = Some("/fixture/client-only.sock".into());
        let routing = legacy(private, env).unwrap();
        assert_eq!(
            routing.api_socket_path,
            Path::new("/fixture/c/kitsune/kitsune.sock")
        );
        assert_eq!(
            routing.client_socket_path,
            Path::new("/fixture/client-only.sock")
        );
    }

    #[test]
    fn legacy_lost_or_conflicting_identity_and_unknown_ancestry_fail_closed() {
        for (path, name) in [
            (
                "/fixture/c/kitsune/sessions/work/kitsune-handoff-123.sock",
                None,
            ),
            ("/fixture/c/kitsune/kitsune-handoff-123.sock", Some("work")),
            (
                "/fixture/c/kitsune/sessions/work/kitsune-handoff-123.sock",
                Some("other"),
            ),
            ("/unrelated/kitsune/kitsune-handoff-123.sock", None),
            (
                "/fixture/c/kitsune/sessions/default/kitsune-handoff-123.sock",
                None,
            ),
        ] {
            assert!(
                legacy(Path::new(path), environment(name)).is_err(),
                "{path}: {name:?}"
            );
        }
    }

    #[test]
    fn explicit_routes_preserve_actual_custom_choices_but_reject_invalid_paths() {
        let private = Path::new("/fixture/c/kitsune/kitsune-handoff-123.sock");
        let routing = legacy(private, environment(None)).unwrap();
        let mut explicit = routing.clone();
        explicit.client_socket_path = "/fixture/explicit-client.sock".into();
        assert_eq!(resolve(private, Some(explicit.clone())).unwrap(), explicit);
        explicit.client_socket_path = "/../fixture/explicit-client.sock".into();
        assert_eq!(
            resolve(private, Some(explicit)).unwrap().client_socket_path,
            Path::new("/fixture/explicit-client.sock")
        );
        for bad in [
            "relative.sock",
            "/fixture/c/kitsune/kitsune.sock",
            "/fixture/c/kitsune/config.toml",
            "/fixture/c/kitsune/kitsune-handoff-123.sock",
        ] {
            let mut routing = routing.clone();
            routing.client_socket_path = bad.into();
            assert!(resolve(private, Some(routing)).is_err(), "{bad}");
        }
        let mut wrong_data = routing.clone();
        wrong_data.data_dir = "/fixture/c/kitsune-dev".into();
        assert!(resolve(private, Some(wrong_data)).is_err());
        let mut wrong_identity = routing;
        wrong_identity.normalized_session_name = "work".into();
        assert!(resolve(private, Some(wrong_identity)).is_err());
    }
}
