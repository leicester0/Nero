//! Explicit named profile selection for the scoped owner-local CLI.
//! No ambient env lookup, default fallback, creation, migration, or raw config
//! output. This is an existing profile directory, not the legacy YAML alias.
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionError {
    InvalidName,
    Unavailable,
    Config,
    Unsupported,
}

impl std::fmt::Display for SelectionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidName => "Invalid profile name; use a lowercase profile identifier.",
            Self::Unavailable => "Selected existing owner-private profile is unavailable or changed.",
            Self::Config => "Selected profile configuration is missing, invalid, or not safely displayable.",
            Self::Unsupported => "Selected profile command is not supported yet; no default profile was used.",
        })
    }
}
impl std::error::Error for SelectionError {}

pub fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}
#[cfg(unix)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Identity {
    dev: u64,
    ino: u64,
    uid: u32,
}
#[cfg(unix)]
fn private_directory(path: &Path) -> Result<std::fs::File, SelectionError> {
    use rustix::fs::{self, Mode, OFlags};
    use std::os::unix::fs::MetadataExt;
    use std::path::Component;
    if !path.is_absolute()
        || path.parent().is_none()
        || path.as_os_str() != path.components().collect::<PathBuf>().as_os_str()
        || !path
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
    {
        return Err(SelectionError::Unavailable);
    }
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut dir = fs::open("/", flags, Mode::empty()).map_err(|_| SelectionError::Unavailable)?;
    for component in path.components() {
        if let Component::Normal(name) = component {
            dir = fs::openat(&dir, name, flags, Mode::empty())
                .map_err(|_| SelectionError::Unavailable)?;
        }
    }
    let dir = std::fs::File::from(dir);
    let m = dir.metadata().map_err(|_| SelectionError::Unavailable)?;
    if !m.is_dir() || m.uid() != rustix::process::geteuid().as_raw() || m.mode() & 0o7777 != 0o700 {
        return Err(SelectionError::Unavailable);
    }
    Ok(dir)
}
#[cfg(unix)]
fn private_identity(path: &Path) -> Result<Identity, SelectionError> {
    use std::os::unix::fs::MetadataExt;
    let m = private_directory(path)?.metadata().map_err(|_| SelectionError::Unavailable)?;
    Ok(Identity {
        dev: m.dev(),
        ino: m.ino(),
        uid: m.uid(),
    })
}

/// Private root and selected named directory bound to exact filesystem identity.
/// The caller must revalidate after operations; no serialization or arbitrary
/// file access is provided.
pub struct NamedProfile {
    name: String,
    root: PathBuf,
    home: PathBuf,
    #[cfg(unix)]
    root_identity: Identity,
    #[cfg(unix)]
    profiles_identity: Option<Identity>,
    #[cfg(unix)]
    home_identity: Identity,
}
impl NamedProfile {
    pub fn select(root: &Path, name: &str) -> Result<Self, SelectionError> {
        if !valid_name(name) {
            return Err(SelectionError::InvalidName);
        }
        #[cfg(unix)]
        {
            let root_identity = private_identity(root)?;
            let (home, profiles_identity) = if name == "default" {
                (root.to_path_buf(), None)
            } else {
                let profiles = root.join("profiles");
                let id = private_identity(&profiles)?;
                (profiles.join(name), Some(id))
            };
            let home_identity = private_identity(&home)?;
            // In the same selected profile tree; do not adopt a foreign
            // mounted filesystem as an implicitly equivalent profile.
            if home_identity.dev != root_identity.dev
                || profiles_identity.is_some_and(|id| id.dev != root_identity.dev)
            {
                return Err(SelectionError::Unavailable);
            }
            let selected = Self {
                name: name.into(),
                root: root.into(),
                home,
                root_identity,
                profiles_identity,
                home_identity,
            };
            selected.revalidate()?;
            // Require a real existing private config, not an empty path or
            // a legacy profile-name YAML file. No default substitution.
            let (bytes, _) = crate::private_file::read_reviewed_profile_config(&selected.home)
                .map_err(|_| SelectionError::Unavailable)?;
            let bytes = bytes.ok_or(SelectionError::Config)?;
            let value: serde_yaml::Value =
                serde_yaml::from_slice(&bytes).map_err(|_| SelectionError::Config)?;
            if !value.is_mapping() {
                return Err(SelectionError::Config);
            }
            selected.revalidate()?;
            Ok(selected)
        }
        #[cfg(not(unix))]
        {
            let _ = (root, name);
            Err(SelectionError::Unavailable)
        }
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn home(&self) -> &Path {
        &self.home
    }
    pub fn revalidate(&self) -> Result<(), SelectionError> {
        #[cfg(unix)]
        {
            if private_identity(&self.root)? != self.root_identity
                || private_identity(&self.home)? != self.home_identity
                || self
                    .profiles_identity
                    .map(|expected| {
                        private_identity(&self.root.join("profiles"))
                            .map(|current| current == expected)
                    })
                    .transpose()?
                    .is_some_and(|same| !same)
            {
                return Err(SelectionError::Unavailable);
            }
            Ok(())
        }
        #[cfg(not(unix))]
        {
            Err(SelectionError::Unavailable)
        }
    }
    /// Only fixed safe scalar fields in the exact selected private config.
    /// No env/overlay/default merge, secret fields, URL or arbitrary key read.
    pub fn safe_config_value(&self, key: &str) -> Result<String, SelectionError> {
        if !matches!(key, "model" | "personality" | "max_turns") {
            return Err(SelectionError::Unsupported);
        }
        #[cfg(unix)]
        {
            self.revalidate()?;
            let (bytes, revision) = crate::private_file::read_reviewed_profile_config(&self.home)
                .map_err(|_| SelectionError::Unavailable)?;
            let raw = bytes.ok_or(SelectionError::Config)?;
            let value: serde_yaml::Value =
                serde_yaml::from_slice(&raw).map_err(|_| SelectionError::Config)?;
            let map = value.as_mapping().ok_or(SelectionError::Config)?;
            let result = match map.get(serde_yaml::Value::String(key.into())) {
                None | Some(serde_yaml::Value::Null) => "(not set)".into(),
                Some(v) if key == "max_turns" => v
                    .as_u64()
                    .filter(|n| (1..=4096).contains(n))
                    .ok_or(SelectionError::Config)?
                    .to_string(),
                Some(v) => {
                    let s = v.as_str().ok_or(SelectionError::Config)?;
                    let bound = if key == "model" { 128 } else { 64 };
                    if s.is_empty()
                        || s.len() > bound
                        || !s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                        || !s.as_bytes().last().is_some_and(u8::is_ascii_alphanumeric)
                        || !s.bytes().all(|b| {
                            b.is_ascii_alphanumeric()
                                || matches!(b, b'_' | b'-' | b'.')
                                || (key == "model" && matches!(b, b'/' | b':'))
                        })
                        || s.contains("..")
                        || s.contains("//")
                        || !crate::curated_memory::safe_prompt_entry(s)
                    {
                        return Err(SelectionError::Config);
                    }
                    s.to_owned()
                }
            };
            let (_, again) = crate::private_file::read_reviewed_profile_config(&self.home)
                .map_err(|_| SelectionError::Unavailable)?;
            if again != revision {
                return Err(SelectionError::Unavailable);
            }
            self.revalidate()?;
            Ok(result)
        }
        #[cfg(not(unix))]
        {
            let _ = key;
            Err(SelectionError::Unavailable)
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn named_selection_refuses_replaced_profile_and_invalid_names() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap().join("root");
        let home = root.join("profiles/work");
        crate::private_file::ensure_private_directory(&home).unwrap();
        crate::private_file::write_private_file(&home.join("config.yaml"), b"model: fixture-model")
            .unwrap();
        let selected = NamedProfile::select(&root, "work").unwrap();
        assert_eq!(
            selected.safe_config_value("model").unwrap(),
            "fixture-model"
        );
        for name in [
            "../work",
            "/work",
            "Work",
            "",
            ".",
            "work/name",
            "--flag",
            "a.b",
        ] {
            assert!(NamedProfile::select(&root, name).is_err());
        }
        assert!(NamedProfile::select(&root, "missing").is_err());
        assert!(!root.join("profiles/missing").exists());
        std::fs::rename(&home, root.join("profiles/old")).unwrap();
        crate::private_file::ensure_private_directory(&home).unwrap();
        crate::private_file::write_private_file(
            &home.join("config.yaml"),
            b"model: replacement-model",
        )
        .unwrap();
        assert_eq!(
            selected.revalidate().err(),
            Some(SelectionError::Unavailable)
        );
        assert_eq!(
            selected.safe_config_value("model").err(),
            Some(SelectionError::Unavailable)
        );
        std::fs::set_permissions(
            root.join("profiles"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        assert!(NamedProfile::select(&root, "work").is_err());
    }
}

// Held bot creation/catalog is deliberately not a runtime activation path.
#[cfg(target_os = "linux")]
pub mod held_bot;
