//! Local skill storage: the `SkillStore` trait and `FileSkillStore` implementation.

use std::io::Read;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::fs;
use tracing::{debug, instrument};

use nero_core::types::{Skill, SkillMeta};

use crate::skill::SkillError;

// ---------------------------------------------------------------------------
// SkillStore trait
// ---------------------------------------------------------------------------

/// Abstraction over skill persistence backends.
#[async_trait]
pub trait SkillStore: Send + Sync {
    /// Persist a skill. Creates or overwrites.
    async fn save(&self, skill: &Skill) -> Result<(), SkillError>;

    /// Load a skill by name. Returns `None` if not found.
    async fn load(&self, name: &str) -> Result<Option<Skill>, SkillError>;

    /// List metadata for all stored skills.
    async fn list(&self) -> Result<Vec<SkillMeta>, SkillError>;

    /// Delete a skill by name. Succeeds even if the skill didn't exist.
    async fn delete(&self, name: &str) -> Result<(), SkillError>;
}

// ---------------------------------------------------------------------------
// YAML frontmatter
// ---------------------------------------------------------------------------

/// The frontmatter we write into / parse from `SKILL.md`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct SkillFrontmatter {
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version: Option<String>,
}

// ---------------------------------------------------------------------------
// FileSkillStore
// ---------------------------------------------------------------------------

/// File-system backed skill store.
///
/// Skills are stored as `<skills_dir>/<category>/<name>/SKILL.md`.
/// Each file contains a YAML frontmatter block followed by the skill
/// content in Markdown.
pub struct FileSkillStore {
    skills_dir: PathBuf,
}

impl FileSkillStore {
    /// Create a new store rooted at `skills_dir`.
    pub fn new(skills_dir: PathBuf) -> Self {
        Self { skills_dir }
    }

    /// Return the default skills directory: `~/.nero/skills/`.
    pub fn default_dir() -> PathBuf {
        nero_config::skills_dir()
    }

    /// Local skill IDs are bare directory names or explicitly qualified
    /// category/name paths. Only ordinary portable path components are allowed.
    fn relative_id(name: &str) -> Result<PathBuf, SkillError> {
        let pieces: Vec<_> = name.split('/').collect();
        if pieces.is_empty()
            || pieces.len() > 16
            || pieces.iter().any(|p| {
                p.is_empty()
                    || p.starts_with('.')
                    || p.contains(['\\', ':'])
                    || p.chars().any(char::is_control)
            })
        {
            return Err(SkillError::GuardViolation(
                "Invalid local skill identifier".into(),
            ));
        }
        Ok(pieces.into_iter().collect())
    }

    fn skill_dir(&self, name: &str, category: Option<&str>) -> Result<PathBuf, SkillError> {
        let name = Self::relative_id(name)?;
        if name.components().count() != 1 {
            return Err(SkillError::GuardViolation(
                "Skill name must be a bare identifier".into(),
            ));
        }
        let category = category
            .map(Self::relative_id)
            .transpose()?
            .unwrap_or_default();
        Ok(category.join(name))
    }

    /// Canonical category derives from the actual selected directory, NEVER
    /// spoofable frontmatter. Mismatched declared identity is not loaded.
    fn resolved_category(relative: &Path, declared: &str) -> Result<Option<String>, SkillError> {
        let name = relative
            .file_name()
            .and_then(|p| p.to_str())
            .ok_or_else(|| SkillError::GuardViolation("Invalid skill path".into()))?;
        if name != declared {
            return Err(SkillError::GuardViolation(
                "Skill identity does not match its selected directory".into(),
            ));
        }
        Ok(relative
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| {
                p.components()
                    .map(|c| c.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/")
            }))
    }

    // The selected root is host-owned. Unix opens every untrusted descendant
    // relative to its parent directory descriptor and forbids symlinks.
    #[cfg(unix)]
    fn open_relative_directory(
        &self,
        relative: &Path,
        create: bool,
    ) -> Result<rustix::fd::OwnedFd, SkillError> {
        use rustix::fs::{mkdirat, open, openat, Mode, OFlags};
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let failed = |_| SkillError::GuardViolation("Skill directory unavailable or unsafe".into());
        let mut dir = open(&self.skills_dir, flags, Mode::empty()).map_err(failed)?;
        for piece in relative.components() {
            let std::path::Component::Normal(name) = piece else {
                return Err(SkillError::GuardViolation("Invalid skill path".into()));
            };
            if create {
                match mkdirat(&dir, name, Mode::RUSR | Mode::WUSR | Mode::XUSR) {
                    Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                    Err(_) => {
                        return Err(SkillError::GuardViolation(
                            "Skill directory cannot be created safely".into(),
                        ))
                    }
                }
            }
            dir = openat(&dir, name, flags, Mode::empty()).map_err(failed)?;
        }
        Ok(dir)
    }

    fn read_skill(&self, relative: &Path) -> Result<String, SkillError> {
        #[cfg(unix)]
        let file = {
            use rustix::fs::{openat, Mode, OFlags};
            let dir = self.open_relative_directory(relative, false)?;
            let fd = openat(
                &dir,
                "SKILL.md",
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
                Mode::empty(),
            )
            .map_err(|_| SkillError::GuardViolation("Skill file unavailable or unsafe".into()))?;
            let file = std::fs::File::from(fd);
            // Refuse hardlink aliasing from another profile as well.
            use std::os::unix::fs::MetadataExt;
            if file.metadata()?.nlink() != 1 {
                return Err(SkillError::GuardViolation(
                    "Skill file has an unsafe identity".into(),
                ));
            }
            file
        };
        #[cfg(not(unix))]
        let file = {
            let mut path = self.skills_dir.clone();
            if !std::fs::symlink_metadata(&path)?.file_type().is_dir() {
                return Err(SkillError::GuardViolation("Unsafe skill root".into()));
            }
            for component in relative.components() {
                path.push(component.as_os_str());
                if !std::fs::symlink_metadata(&path)?.file_type().is_dir() {
                    return Err(SkillError::GuardViolation("Unsafe skill directory".into()));
                }
            }
            let path = path.join("SKILL.md");
            if !std::fs::symlink_metadata(&path)?.file_type().is_file() {
                return Err(SkillError::GuardViolation("Unsafe skill file".into()));
            }
            std::fs::File::open(path)?
        };
        let meta = file.metadata()?;
        const MAX_SKILL_BYTES: u64 = 2 * 1024 * 1024;
        if !meta.is_file() || meta.len() > MAX_SKILL_BYTES {
            return Err(SkillError::GuardViolation(
                "Skill file is not regular or exceeds size limit".into(),
            ));
        }
        let mut body = String::new();
        file.take(MAX_SKILL_BYTES + 1).read_to_string(&mut body)?;
        if body.len() as u64 > MAX_SKILL_BYTES {
            return Err(SkillError::GuardViolation(
                "Skill file exceeds size limit".into(),
            ));
        }
        Ok(body)
    }

    /// Write a `SKILL.md` file with frontmatter + content.
    fn render_skill_file(fm: &SkillFrontmatter, content: &str) -> String {
        let yaml = serde_yaml::to_string(fm).unwrap_or_default();
        // serde_yaml adds a leading "---\n" we need to strip the first line
        // and add our own delimiters.
        let yaml_body = yaml.trim_start_matches("---\n").trim_end();
        format!("---\n{}\n---\n{}", yaml_body, content)
    }

    /// Parse a `SKILL.md` file, extracting frontmatter and body.
    fn parse_skill_file(raw: &str) -> Result<(SkillFrontmatter, String), SkillError> {
        // We expect the file to start with "---\n" and end the frontmatter
        // with another "---\n".
        if !raw.starts_with("---") {
            return Err(SkillError::Parse(
                "Skill file must start with YAML frontmatter".to_string(),
            ));
        }

        let rest = &raw[3..]; // skip first "---"
                              // Find the closing "---"
        let end = rest
            .find("\n---")
            .ok_or_else(|| SkillError::Parse("Missing closing --- in frontmatter".to_string()))?;

        let yaml_str = &rest[..end];
        let body_start = end + 4; // skip "\n---"
        let body = rest[body_start..].trim_start_matches('\n').to_string();

        let fm: SkillFrontmatter =
            serde_yaml::from_str(yaml_str).map_err(|e| SkillError::Parse(e.to_string()))?;

        Ok((fm, body))
    }
}

#[async_trait]
impl SkillStore for FileSkillStore {
    #[instrument(skip(self, skill), fields(name = %skill.name))]
    async fn save(&self, skill: &Skill) -> Result<(), SkillError> {
        let relative = self.skill_dir(&skill.name, skill.category.as_deref())?;
        fs::create_dir_all(&self.skills_dir).await?;
        let dir = self.skills_dir.join(&relative);
        #[cfg(not(unix))]
        {
            let mut walked = self.skills_dir.clone();
            if !fs::symlink_metadata(&walked).await?.file_type().is_dir() {
                return Err(SkillError::GuardViolation("Unsafe skill root".into()));
            }
            for piece in relative.components() {
                walked.push(piece.as_os_str());
                match fs::create_dir(&walked).await {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e.into()),
                }
                if !fs::symlink_metadata(&walked).await?.file_type().is_dir() {
                    return Err(SkillError::GuardViolation("Unsafe skill directory".into()));
                }
            }
        }

        let fm = SkillFrontmatter {
            name: skill.name.clone(),
            category: skill.category.clone(),
            description: skill.description.clone(),
            version: Some(crate::version::compute_version(&skill.content)),
        };

        let content = Self::render_skill_file(&fm, &skill.content);
        let path = dir.join("SKILL.md");

        debug!("Writing skill file: {}", path.display());
        #[cfg(unix)]
        {
            use rustix::fs::{openat, Mode, OFlags};
            use std::io::Write;
            use std::os::unix::fs::MetadataExt;
            let owned_dir = self.open_relative_directory(&relative, true)?;
            let fd = openat(
                &owned_dir,
                "SKILL.md",
                OFlags::WRONLY
                    | OFlags::CREATE
                    | OFlags::NOFOLLOW
                    | OFlags::CLOEXEC
                    | OFlags::NONBLOCK,
                Mode::RUSR | Mode::WUSR,
            )
            .map_err(|_| SkillError::GuardViolation("Unsafe skill file".into()))?;
            let mut file = std::fs::File::from(fd);
            let meta = file.metadata()?;
            if !meta.is_file() || meta.nlink() != 1 {
                return Err(SkillError::GuardViolation(
                    "Unsafe skill file identity".into(),
                ));
            }
            file.set_len(0)?;
            file.write_all(content.as_bytes())?;
        }
        #[cfg(not(unix))]
        {
            if let Ok(meta) = fs::symlink_metadata(&path).await {
                if !meta.file_type().is_file() {
                    return Err(SkillError::GuardViolation("Unsafe skill file".into()));
                }
            }
            fs::write(&path, content).await?;
        }

        Ok(())
    }

    #[instrument(skip(self), fields(name = %name))]
    async fn load(&self, name: &str) -> Result<Option<Skill>, SkillError> {
        let Some(relative) = self.resolve_dir(name).await? else {
            return Ok(None);
        };
        let raw = self.read_skill(&relative)?;
        let (fm, content) = Self::parse_skill_file(&raw)?;
        let category = Self::resolved_category(&relative, &fm.name)?;
        Ok(Some(Skill {
            name: fm.name,
            content,
            category,
            description: fm.description,
        }))
    }

    #[instrument(skip(self))]
    async fn list(&self) -> Result<Vec<SkillMeta>, SkillError> {
        let mut metas = Vec::new();
        for relative in self.collect_skill_dirs().await? {
            // Invalid/mismatched metadata must not advertise another identity.
            let Ok(raw) = self.read_skill(&relative) else {
                continue;
            };
            let Ok((fm, _)) = Self::parse_skill_file(&raw) else {
                continue;
            };
            let Ok(category) = Self::resolved_category(&relative, &fm.name) else {
                continue;
            };
            metas.push(SkillMeta {
                name: fm.name,
                category,
                description: fm.description,
            });
        }
        Ok(metas)
    }

    #[instrument(skip(self), fields(name = %name))]
    async fn delete(&self, name: &str) -> Result<(), SkillError> {
        let Some(relative) = self.resolve_dir(name).await? else {
            return Ok(());
        };
        let raw = self.read_skill(&relative)?;
        let (fm, _) = Self::parse_skill_file(&raw)?;
        Self::resolved_category(&relative, &fm.name)?;
        // The selected skill must have a valid, unambiguous local identity.
        // Concurrent rename/delete hardening remains a separate release gate;
        // no symlinked skill directories are selected by resolve_dir.
        fs::remove_dir_all(self.skills_dir.join(relative)).await?;
        Ok(())
    }
}

impl FileSkillStore {
    async fn collect_skill_dirs(&self) -> Result<Vec<PathBuf>, SkillError> {
        const MAX_DIRS: usize = 10_000;
        const MAX_DEPTH: usize = 16;
        match fs::symlink_metadata(&self.skills_dir).await {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(e.into()),
            Ok(meta) if !meta.file_type().is_dir() => {
                return Err(SkillError::GuardViolation("Unsafe skill root".into()))
            }
            Ok(_) => {}
        }
        let mut stack = vec![PathBuf::new()];
        let mut result = Vec::new();
        let mut visited = 0usize;
        while let Some(relative) = stack.pop() {
            visited += 1;
            if visited > MAX_DIRS || relative.components().count() > MAX_DEPTH {
                return Err(SkillError::GuardViolation(
                    "Skill directory inventory exceeds limit".into(),
                ));
            }
            let dir = self.skills_dir.join(&relative);
            // A directory containing a skill is terminal, not a category.
            if !relative.as_os_str().is_empty() {
                match fs::symlink_metadata(dir.join("SKILL.md")).await {
                    Ok(meta) if meta.file_type().is_file() => {
                        result.push(relative);
                        continue;
                    }
                    Ok(_) => continue,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
            let mut entries = fs::read_dir(dir).await?;
            while let Some(entry) = entries.next_entry().await? {
                if !entry.file_type().await?.is_dir() {
                    continue;
                }
                let name = entry.file_name();
                let Some(name) = name.to_str() else {
                    continue;
                };
                if Self::relative_id(name).is_err() {
                    continue;
                }
                if stack.len().saturating_add(visited) >= MAX_DIRS {
                    return Err(SkillError::GuardViolation(
                        "Skill directory inventory exceeds limit".into(),
                    ));
                }
                stack.push(relative.join(name));
            }
        }
        result.sort();
        Ok(result)
    }

    /// Qualified paths select exactly one local skill. A bare name is refused
    /// when multiple categories contain it; no arbitrary first match.
    async fn resolve_dir(&self, name: &str) -> Result<Option<PathBuf>, SkillError> {
        let target = Self::relative_id(name)?;
        let qualified = target.components().count() > 1;
        let mut matches = self
            .collect_skill_dirs()
            .await?
            .into_iter()
            .filter(|candidate| {
                if qualified {
                    candidate == &target
                } else {
                    candidate.file_name() == target.file_name()
                }
            });
        let first = matches.next();
        if matches.next().is_some() {
            return Err(SkillError::GuardViolation(
                "Skill name is ambiguous; use a qualified category/name".into(),
            ));
        }
        Ok(first)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_render_and_parse_frontmatter() {
        let fm = SkillFrontmatter {
            name: "my-skill".to_string(),
            category: Some("general".to_string()),
            description: Some("A test skill".to_string()),
            version: Some("0.1.0".to_string()),
        };
        let content = "# My Skill\nDo the thing.";
        let rendered = FileSkillStore::render_skill_file(&fm, content);

        let (parsed_fm, parsed_body) = FileSkillStore::parse_skill_file(&rendered).unwrap();
        assert_eq!(parsed_fm.name, "my-skill");
        assert_eq!(parsed_fm.category, Some("general".to_string()));
        assert_eq!(parsed_fm.description, Some("A test skill".to_string()));
        assert!(parsed_body.contains("Do the thing"));
    }

    #[tokio::test]
    async fn test_save_and_load_skill() {
        let dir = tempdir().unwrap();
        let store = FileSkillStore::new(dir.path().to_path_buf());

        let skill = Skill {
            name: "greet".to_string(),
            content: "# Greet\nSay hello.".to_string(),
            category: Some("social".to_string()),
            description: Some("Greets people".to_string()),
        };

        store.save(&skill).await.unwrap();
        let loaded = store.load("greet").await.unwrap().unwrap();

        assert_eq!(loaded.name, "greet");
        assert_eq!(loaded.category, Some("social".to_string()));
        assert!(loaded.content.contains("Say hello."));
    }

    #[tokio::test]
    async fn test_list_skills() {
        let dir = tempdir().unwrap();
        let store = FileSkillStore::new(dir.path().to_path_buf());

        let skill_a = Skill {
            name: "skill-a".to_string(),
            content: "Content A".to_string(),
            category: Some("cat1".to_string()),
            description: None,
        };
        let skill_b = Skill {
            name: "skill-b".to_string(),
            content: "Content B".to_string(),
            category: None,
            description: None,
        };

        store.save(&skill_a).await.unwrap();
        store.save(&skill_b).await.unwrap();

        let metas = store.list().await.unwrap();
        assert_eq!(metas.len(), 2);
    }

    #[tokio::test]
    async fn test_delete_skill() {
        let dir = tempdir().unwrap();
        let store = FileSkillStore::new(dir.path().to_path_buf());

        let skill = Skill {
            name: "temp".to_string(),
            content: "Temporary".to_string(),
            category: None,
            description: None,
        };

        store.save(&skill).await.unwrap();
        store.delete("temp").await.unwrap();

        let result = store.load("temp").await.unwrap();
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn test_load_nonexistent() {
        let dir = tempdir().unwrap();
        let store = FileSkillStore::new(dir.path().to_path_buf());
        let result = store.load("nope").await.unwrap();
        assert!(result.is_none());
    }
}

#[cfg(test)]
mod scoped_identity_tests {
    use super::*;

    fn fixture(root: &Path, relative: &str, declared: &str, raw_category: Option<&str>) {
        let dir = root.join(relative);
        std::fs::create_dir_all(&dir).unwrap();
        let category = raw_category
            .map(|c| format!("category: {c}\n"))
            .unwrap_or_default();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {declared}\n{category}---\n# Synthetic skill\n"),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn path_category_is_authoritative_and_ambiguous_bare_name_refuses() {
        let home = tempfile::tempdir().unwrap();
        let store = FileSkillStore::new(home.path().into());
        fixture(home.path(), "ops/foo", "foo", None);
        let loaded = store.load("foo").await.unwrap().unwrap();
        assert_eq!(loaded.category.as_deref(), Some("ops"));
        fixture(home.path(), "nested/other/foo", "foo", Some("forged"));
        assert!(store.load("foo").await.is_err());
        assert_eq!(
            store
                .load("ops/foo")
                .await
                .unwrap()
                .unwrap()
                .category
                .as_deref(),
            Some("ops")
        );
        assert_eq!(
            store
                .load("nested/other/foo")
                .await
                .unwrap()
                .unwrap()
                .category
                .as_deref(),
            Some("nested/other")
        );
        assert!(store.delete("foo").await.is_err());
        assert!(home.path().join("ops/foo/SKILL.md").is_file());
        assert!(home.path().join("nested/other/foo/SKILL.md").is_file());
        fixture(home.path(), "ops/alias", "foo", None);
        assert!(store.load("ops/alias").await.is_err());
        assert!(!store
            .list()
            .await
            .unwrap()
            .iter()
            .any(|m| m.name == "alias"));
        assert!(store.load("../foo").await.is_err());
        assert!(store.load("/foo").await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn no_follow_reads_refuse_symlink_and_hardlink_aliases() {
        use std::os::unix::fs::symlink;
        let fixture_root = tempfile::tempdir().unwrap();
        let root = fixture_root.path().join("profile");
        let foreign = fixture_root.path().join("foreign");
        std::fs::create_dir(&root).unwrap();
        fixture(&foreign, "secret", "secret", None);
        symlink(foreign.join("secret"), root.join("secret")).unwrap();
        let file_dir = root.join("alias-file");
        std::fs::create_dir(&file_dir).unwrap();
        symlink(foreign.join("secret/SKILL.md"), file_dir.join("SKILL.md")).unwrap();
        let hardlink = root.join("hard");
        std::fs::create_dir(&hardlink).unwrap();
        std::fs::hard_link(foreign.join("secret/SKILL.md"), hardlink.join("SKILL.md")).unwrap();
        let store = FileSkillStore::new(root);
        assert!(store.load("secret").await.unwrap().is_none());
        assert!(store.load("alias-file").await.unwrap().is_none());
        assert!(store.load("hard").await.is_err());
        assert!(store.list().await.unwrap().is_empty());
        assert!(store
            .save(&Skill {
                name: "alias-file".into(),
                content: "# owner update".into(),
                category: None,
                description: None
            })
            .await
            .is_err());
        assert!(std::fs::read_to_string(foreign.join("secret/SKILL.md"))
            .unwrap()
            .contains("Synthetic skill"));
    }
}
