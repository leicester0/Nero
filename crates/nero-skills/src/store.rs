//! Local skill storage: the `SkillStore` trait and `FileSkillStore` implementation.

use std::io::Read;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::fs;
use tracing::{debug, instrument};

use nero_core::types::{Skill, SkillMeta, SupportingText};

use crate::skill::SkillError;
#[cfg(unix)]
mod supporting;
mod reviewed_create;
#[cfg(not(any(target_os="linux",target_os="macos")))]
mod reviewed_patch_unsupported;
#[cfg(not(any(target_os="linux",target_os="macos")))]
pub use reviewed_patch_unsupported::{PortableSkillPatchTarget,ReviewedPortableSkillPatch,PortableSkillPatchOutcome,PortableSkillPatchReceipt};
#[cfg(any(target_os="linux",target_os="macos"))]
pub use supporting::reviewed_patch::{PortableSkillPatchTarget,ReviewedPortableSkillPatch,PortableSkillPatchOutcome,PortableSkillPatchReceipt};
pub use reviewed_create::{ReviewedPortableSkillCreate,PortableSkillCreateOutcome,PortableSkillCreateReceipt,PortableSkillCreateTarget};

// ---------------------------------------------------------------------------
// SkillStore trait
// ---------------------------------------------------------------------------

/// Abstraction over skill persistence backends.
#[async_trait]
pub trait SkillStore: Send + Sync {
    /// Persist a skill. Creates or overwrites.
    async fn save(&self, skill: &Skill) -> Result<(), SkillError>;

    /// Inspect proposed import destination; no filesystem mutation.
    async fn review_text_import(&self,_skill:&Skill,_raw:&str)->Result<String,SkillError>{
        Err(SkillError::GuardViolation("Reviewed text skill import unavailable".into()))
    }
    /// Publish only a new private skill, no fallback to save/overwrite.
    async fn commit_text_import(&self,_skill:&Skill,_raw:&str,_snapshot:&str)->Result<(),SkillError>{
        Err(SkillError::GuardViolation("Reviewed text skill import unavailable".into()))
    }

    async fn review_bundle_import(&self,_skill:&Skill,_raw:&str,_refs:&[(String,String)])->Result<String,SkillError>{
        Err(SkillError::GuardViolation("Reviewed text bundle unavailable".into()))
    }
    async fn commit_bundle_import(&self,_skill:&Skill,_raw:&str,_refs:&[(String,String)],_snapshot:&str)->Result<(),SkillError>{
        Err(SkillError::GuardViolation("Reviewed text bundle unavailable".into()))
    }

    /// Load a skill by name. Returns `None` if not found.
    async fn load(&self, name: &str) -> Result<Option<Skill>, SkillError>;

    /// Exact revision view and atomic body compare-and-swap. Non-native
    /// stores must implement the transaction or refuse; no unsafe fallback.
    async fn load_with_revision(&self, name: &str) -> Result<Option<(Skill,Option<String>)>,SkillError> {
        Ok(self.load(name).await?.map(|skill|(skill,None)))
    }
    async fn review_description(&self,_skill:&Skill,_revision:&str)->Result<(),SkillError>{
        Err(SkillError::GuardViolation("Reviewed description unavailable".into()))
    }
    async fn preview_description_patch(&self,_skill:&Skill,_revision:&str,_old:&str,_new:&str)->Result<serde_json::Value,SkillError>{
        Err(SkillError::GuardViolation("Reviewed description patch preview unavailable".into()))
    }
    async fn compare_description(&self,_skill:&Skill,_revision:&str,_old:&str,_new:&str)->Result<(),SkillError>{
        Err(SkillError::GuardViolation("Reviewed description patch unavailable".into()))
    }
    async fn compare_patch(&self,_skill:&Skill,_revision:&str,_body:&str)->Result<(),SkillError>{
        Err(SkillError::GuardViolation("Reviewed patch transaction unsupported".into()))
    }

    /// Reviewed metadata-only local portability assessment. No activation, installation or runtime verification.
    async fn skill_compatibility_summary(&self,_skill:&Skill,_skill_revision:&str)->Result<serde_json::Value,SkillError>{
        Err(SkillError::GuardViolation("Reviewed skill compatibility summary unavailable".into()))
    }
    async fn list_supporting_text(&self,_skill:&Skill,_skill_revision:&str)->Result<Vec<String>,SkillError>{
        Err(SkillError::GuardViolation("Reviewed skill supporting text unavailable".into()))
    }
    async fn read_supporting_text(&self,_skill:&Skill,_skill_revision:&str,_file_path:&str)->Result<SupportingText,SkillError>{
        Err(SkillError::GuardViolation("Reviewed skill supporting text unavailable".into()))
    }
    async fn review_absent_supporting_text(&self,_skill:&Skill,_skill_revision:&str,_file_path:&str)->Result<String,SkillError>{
        Err(SkillError::GuardViolation("Reviewed supporting text creation unavailable".into()))
    }
    async fn create_supporting_text(&self,_skill:&Skill,_skill_revision:&str,_file_path:&str,_snapshot:&str,_content:&str)->Result<(),SkillError>{
        Err(SkillError::GuardViolation("Reviewed supporting text creation unavailable".into()))
    }
    async fn review_supporting_quarantine(&self,_skill:&Skill,_skill_revision:&str,_file_path:&str,_content_revision:&str)->Result<String,SkillError>{
        Err(SkillError::GuardViolation("Reviewed supporting text quarantine unavailable".into()))
    }
    /// Quarantine one exact reviewed text file without deleting its bytes.
    async fn quarantine_supporting_text(&self,_skill:&Skill,_skill_revision:&str,_file_path:&str,_revision:&str,_content_revision:&str)->Result<String,SkillError>{
        Err(SkillError::GuardViolation("Reviewed supporting text quarantine unavailable".into()))
    }
    async fn replace_supporting_text(&self,_skill:&Skill,_skill_revision:&str,_file_path:&str,_revision:&str,_content:&str)->Result<(),SkillError>{
        Err(SkillError::GuardViolation("Reviewed skill supporting text unavailable".into()))
    }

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

/// Exact selected reusable prompt material. Not serializable and not an
/// approval or execution grant. The owner must separately review its body
/// and scope before an agent may receive it.
#[derive(PartialEq, Eq)]
pub struct ReviewedPromptSkill {
    id: String,
    revision: String,
    version: Option<String>,
    body: String,
}
impl ReviewedPromptSkill {
    pub fn id(&self)->&str{&self.id}
    pub fn revision(&self)->&str{&self.revision}
    pub fn version(&self)->Option<&str>{self.version.as_deref()}
    pub fn body(&self)->&str{&self.body}
}
pub const MAX_REVIEWED_PROMPT_SKILL_BYTES:usize=8*1024;

impl FileSkillStore {
    /// Create a new store rooted at `skills_dir`.
    pub fn new(skills_dir: PathBuf) -> Self {
        Self { skills_dir }
    }

    /// Read only the explicitly selected canonical local SKILL.md. Unlike
    /// ordinary get/list, this never searches categories or inventories skills;
    /// a root bare name selects that root only, qualified names select their
    /// exact directory. No support files, external providers or scripts.
    #[cfg(unix)]
    pub fn reviewed_prompt_at(&self,id:&str,policy:&nero_config::SkillsSettings)->Result<ReviewedPromptSkill,SkillError>{
        let rejected=||SkillError::GuardViolation("Selected prompt skill is unavailable or unsafe".into());
        if id.len()>256||!id.split('/').all(crate::support_path::safe_component)
            || !nero_config::curated_memory::safe_prompt_entry(id){return Err(rejected());}
        let relative=Self::relative_id(id).map_err(|_|rejected())?;
        let name=relative.file_name().and_then(|n|n.to_str()).ok_or_else(rejected)?;
        let category=relative.parent().and_then(|p|p.to_str()).filter(|s|!s.is_empty());
        // Exact selected policy rejects before any content read.
        if !policy.is_skill_enabled_in_category(name,category,Some("http"))
            || !policy.is_skill_enabled_in_category(name,category,Some("local")){return Err(rejected());}
        self.private_review_root().map_err(|_|rejected())?;
        use std::os::unix::fs::MetadataExt;
        let dir=std::fs::File::from(self.open_relative_directory(&relative,false).map_err(|_|rejected())?);
        let meta=dir.metadata().map_err(|_|rejected())?;
        supporting::directory_ok(&dir,meta.dev()).map_err(|_|rejected())?;
        supporting::refuse_catalog(&dir).map_err(|_|rejected())?;
        // Read marker and content via the same held descriptor. No catalog
        // marker content is opened. The existing private regular single-link
        // reader rejects symlinks, unsafe permissions and concurrent edits.
        let bytes=supporting::read_text(&dir,"SKILL.md",meta.dev()).map_err(|_|rejected())?;
        if bytes.len()>2*MAX_REVIEWED_PROMPT_SKILL_BYTES{return Err(rejected());}
        // Also prove the absolute selected path still resolves via the
        // existing private nofollow ancestor traversal to the same content.
        let selected=nero_config::private_file::read_private_file(&self.skills_dir.join(&relative).join("SKILL.md"))
            .map_err(|_|rejected())?.ok_or_else(rejected)?;
        if selected!=bytes{return Err(rejected());}
        let current=std::fs::File::from(self.open_relative_directory(&relative,false).map_err(|_|rejected())?);
        let current_meta=current.metadata().map_err(|_|rejected())?;
        if (meta.dev(),meta.ino())!=(current_meta.dev(),current_meta.ino()){return Err(rejected());}
        supporting::refuse_catalog(&current).map_err(|_|rejected())?;
        let raw=std::str::from_utf8(&bytes).map_err(|_|rejected())?;
        let offset=Self::reviewed_body_offset(raw).map_err(|_|rejected())?;
        let (fm,body)=Self::parse_skill_file(raw).map_err(|_|rejected())?;
        let resolved=Self::resolved_category(&relative,&fm.name).map_err(|_|rejected())?;
        if body!=raw[offset..]||body.len()>MAX_REVIEWED_PROMPT_SKILL_BYTES||body.trim().is_empty()
            ||!crate::support_path::safe_text(&body)||!nero_config::curated_memory::safe_prompt_entry(&body)
            ||!policy.is_skill_enabled_in_category(&fm.name,resolved.as_deref(),Some("http"))
            ||!policy.is_skill_enabled_in_category(&fm.name,resolved.as_deref(),Some("local")){
            return Err(rejected());
        }
        let skill=Skill{name:fm.name,content:body.clone(),category:resolved,description:None};
        crate::SkillGuard::default().validate_skill(&skill).map_err(|_|rejected())?;
        let version=fm.version.filter(|v|v.len()<=32&&!v.is_empty()&&v.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'.'|b'-'|b'_'))
            &&nero_config::curated_memory::safe_prompt_entry(v));
        Ok(ReviewedPromptSkill{id:id.into(),revision:self.reviewed_revision(&relative,&bytes).map_err(|_|rejected())?,version,body})
    }
    #[cfg(not(unix))]
    pub fn reviewed_prompt_at(&self,_:&str,_:&nero_config::SkillsSettings)->Result<ReviewedPromptSkill,SkillError>{
        Err(SkillError::GuardViolation("Selected prompt skill unavailable on this platform".into()))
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

    #[cfg(unix)]
    fn reviewed_revision(&self, relative:&Path,raw:&[u8])->Result<String,SkillError>{
        use sha2::{Digest,Sha256};
        let mut hash=Sha256::new();
        for bytes in [self.skills_dir.as_os_str().as_encoded_bytes(),relative.as_os_str().as_encoded_bytes(),raw] {
            hash.update((bytes.len() as u64).to_be_bytes());
            hash.update(bytes);
        }
        Ok(format!("sha256:{:x}",hash.finalize()))
    }

    fn reviewed_body_offset(raw:&str)->Result<usize,SkillError>{
        // Keep the exact original YAML header, unknown metadata, and blank
        // lines. LF-only frontmatter is the bounded reviewed patch contract.
        if !raw.starts_with("---\n")||raw.contains('\r') {
            return Err(SkillError::GuardViolation("Reviewed patch requires LF skill frontmatter".into()));
        }
        let close=raw[4..].find("\n---\n").ok_or_else(||SkillError::GuardViolation("Invalid skill frontmatter".into()))?+4;
        let offset=close+5;
        Ok(offset+raw[offset..].len()-raw[offset..].trim_start_matches('\n').len())
    }

    fn private_review_root(&self)->Result<(),SkillError>{
        #[cfg(unix)] {
            use std::os::unix::fs::MetadataExt;
            if !self.skills_dir.is_absolute()||self.skills_dir.parent().is_none()
                ||self.skills_dir.as_os_str()!=self.skills_dir.components().collect::<PathBuf>().as_os_str()
                ||!self.skills_dir.components().all(|c|matches!(c,std::path::Component::RootDir|std::path::Component::Normal(_))) {
                return Err(SkillError::GuardViolation("Invalid selected skill root".into()));
            }
            for ancestor in self.skills_dir.ancestors() {
                let m=std::fs::symlink_metadata(ancestor)?;
                if !m.is_dir()||m.file_type().is_symlink(){return Err(SkillError::GuardViolation("Unsafe skill root ancestor".into()));}
            }
            let meta=std::fs::symlink_metadata(&self.skills_dir)?;
            if !meta.is_dir()||meta.uid()!=rustix::process::geteuid().as_raw()||meta.mode()&0o022!=0 {
                return Err(SkillError::GuardViolation("Reviewed patch requires an owner-controlled skill root".into()));
            }
            Ok(())
        }
        #[cfg(not(unix))]
        {Err(SkillError::GuardViolation("Reviewed skill patch unavailable on this platform".into()))}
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
    async fn review_text_import(&self,skill:&Skill,raw:&str)->Result<String,SkillError>{
        #[cfg(any(target_os="linux",target_os="macos"))] {self.review_import_destination(skill,raw).await}
        #[cfg(not(any(target_os="linux",target_os="macos")))] {let _=(skill,raw);Err(SkillError::GuardViolation("Atomic reviewed text import unavailable".into()))}
    }
    async fn commit_text_import(&self,skill:&Skill,raw:&str,snapshot:&str)->Result<(),SkillError>{
        #[cfg(any(target_os="linux",target_os="macos"))] {self.publish_text_import(skill,raw,snapshot).await}
        #[cfg(not(any(target_os="linux",target_os="macos")))] {let _=(skill,raw,snapshot);Err(SkillError::GuardViolation("Atomic reviewed text import unavailable".into()))}
    }

    async fn review_bundle_import(&self,skill:&Skill,raw:&str,refs:&[(String,String)])->Result<String,SkillError>{
        #[cfg(any(target_os="linux",target_os="macos"))] {self.review_bundle_destination(skill,raw,refs).await}
        #[cfg(not(any(target_os="linux",target_os="macos")))] {let _=(skill,raw,refs);Err(SkillError::GuardViolation("Atomic reviewed bundle unavailable".into()))}
    }
    async fn commit_bundle_import(&self,skill:&Skill,raw:&str,refs:&[(String,String)],snapshot:&str)->Result<(),SkillError>{
        #[cfg(any(target_os="linux",target_os="macos"))] {self.publish_bundle_import(skill,raw,refs,snapshot).await}
        #[cfg(not(any(target_os="linux",target_os="macos")))] {let _=(skill,raw,refs,snapshot);Err(SkillError::GuardViolation("Atomic reviewed bundle unavailable".into()))}
    }

    #[instrument(skip(self, skill), fields(name = %skill.name))]
    async fn save(&self, skill: &Skill) -> Result<(), SkillError> {
        let relative = self.skill_dir(&skill.name, skill.category.as_deref())?;
        #[cfg(unix)]
        {
            match std::fs::symlink_metadata(&self.skills_dir) {
                Ok(_) => {},
                Err(e) if e.kind()==std::io::ErrorKind::NotFound => {
                    nero_config::private_file::ensure_private_directory(&self.skills_dir)
                        .map_err(|_|SkillError::GuardViolation("Private skill root unavailable or unsafe".into()))?;
                }
                Err(e)=>return Err(e.into()),
            }
            self.private_review_root()?;
        }
        #[cfg(not(unix))]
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
            self.private_review_root()?;
            // Co-operate with reviewed patch CAS on the same private lock.
            // Existing unsafe files/directories are not chmod'd or truncated.
            let _owned_dir = self.open_relative_directory(&relative, true)?;
            nero_config::private_file::write_private_file(&path,content.as_bytes())
                .map_err(|_|SkillError::GuardViolation("Private skill write unavailable or unsafe".into()))?;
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

    async fn load_with_revision(&self,name:&str)->Result<Option<(Skill,Option<String>)>,SkillError>{
        let Some(relative)=self.resolve_dir(name).await? else{return Ok(None);};
        // Regular skill reads preserve existing behavior. A revision is issued
        // only if the exact selected file satisfies the private patch boundary.
        #[cfg(unix)] {
            if self.private_review_root().is_ok() {
                let path=self.skills_dir.join(&relative).join("SKILL.md");
                if let Ok(Some(bytes))=nero_config::private_file::read_private_file(&path) {
                    if bytes.len()<=crate::patch::MAX_SKILL_BYTES {
                        let raw=std::str::from_utf8(&bytes).map_err(|_|SkillError::Parse("Invalid UTF-8 skill".into()))?;
                        if let Ok(offset)=Self::reviewed_body_offset(raw) {
                            let (fm,body)=Self::parse_skill_file(raw)?;
                            let category=Self::resolved_category(&relative,&fm.name)?;
                            if body==raw[offset..] {
                                let revision=self.reviewed_revision(&relative,&bytes)?;
                                return Ok(Some((Skill{name:fm.name,content:body,category,description:fm.description},Some(revision))));
                            }
                        }
                    }
                }
            }
        }
        Ok(self.load(name).await?.map(|skill|(skill,None)))
    }

    async fn review_description(&self,skill:&Skill,revision:&str)->Result<(),SkillError>{
        #[cfg(unix)] {self.supporting_description_review(skill,revision).await}
        #[cfg(not(unix))] {let _=(skill,revision);Err(SkillError::GuardViolation("Reviewed description unavailable".into()))}
    }
    async fn preview_description_patch(&self,skill:&Skill,revision:&str,old:&str,new:&str)->Result<serde_json::Value,SkillError>{
        #[cfg(unix)] {self.supporting_description_preview(skill,revision,old,new).await}
        #[cfg(not(unix))] {let _=(skill,revision,old,new);Err(SkillError::GuardViolation("Reviewed description patch preview unavailable".into()))}
    }
    async fn compare_description(&self,skill:&Skill,revision:&str,old:&str,new:&str)->Result<(),SkillError>{
        #[cfg(unix)] {self.supporting_description_patch(skill,revision,old,new).await}
        #[cfg(not(unix))] {let _=(skill,revision,old,new);Err(SkillError::GuardViolation("Reviewed description unavailable".into()))}
    }
    async fn compare_patch(&self,skill:&Skill,revision:&str,body:&str)->Result<(),SkillError>{
        self.private_review_root()?;
        let relative=self.skill_dir(&skill.name,skill.category.as_deref())?;
        let qualified=relative.to_str().ok_or_else(||SkillError::GuardViolation("Invalid skill identifier".into()))?;
        if self.resolve_dir(qualified).await?.as_ref()!=Some(&relative) {
            return Err(SkillError::GuardViolation("Reviewed skill identity changed".into()));
        }
        #[cfg(unix)] {
            let path=self.skills_dir.join(&relative).join("SKILL.md");
            nero_config::private_file::update_private_file(&path,|current|{
                let fail=||std::io::Error::new(std::io::ErrorKind::InvalidData,"Reviewed skill changed or unsafe");
                let bytes=current.ok_or_else(fail)?;
                if bytes.len()>crate::patch::MAX_SKILL_BYTES||self.reviewed_revision(&relative,&bytes).map_err(|_|fail())?!=revision {
                    return Err(fail());
                }
                let raw=std::str::from_utf8(&bytes).map_err(|_|fail())?;
                let (fm,original)=Self::parse_skill_file(raw).map_err(|_|fail())?;
                let category=Self::resolved_category(&relative,&fm.name).map_err(|_|fail())?;
                if fm.name!=skill.name||category!=skill.category||fm.description!=skill.description||original!=skill.content {
                    return Err(fail());
                }
                let offset=Self::reviewed_body_offset(raw).map_err(|_|fail())?;
                if original!=raw[offset..]||offset+body.len()>crate::patch::MAX_SKILL_BYTES||body.starts_with('\n')||body.contains('\r')||body.contains('\0')||body.trim().is_empty(){return Err(fail());}
                // Revision is full raw hash; preserve owner-authored YAML bytes
                // (including legacy version metadata) and untouched body bytes.
                let mut output=raw.as_bytes()[..offset].to_vec();output.extend_from_slice(body.as_bytes());
                Ok((Some(output),()))
            }).map_err(|_|SkillError::GuardViolation("Reviewed skill changed or private patch transaction unavailable".into()))?;
            Ok(())
        }
        #[cfg(not(unix))]
        {let _=(revision,body);Err(SkillError::GuardViolation("Reviewed skill patch unavailable on this platform".into()))}
    }

    async fn skill_compatibility_summary(&self,skill:&Skill,revision:&str)->Result<serde_json::Value,SkillError>{
        #[cfg(unix)] {self.supporting_compatibility(skill,revision).await}
        #[cfg(not(unix))] {let _=(skill,revision);Err(SkillError::GuardViolation("Reviewed skill compatibility summary unavailable".into()))}
    }
    async fn list_supporting_text(&self,skill:&Skill,revision:&str)->Result<Vec<String>,SkillError>{
        #[cfg(unix)] {self.supporting_list(skill,revision).await}
        #[cfg(not(unix))] {let _=(skill,revision);Err(SkillError::GuardViolation("Reviewed skill supporting text unavailable".into()))}
    }
    async fn read_supporting_text(&self,skill:&Skill,revision:&str,path:&str)->Result<SupportingText,SkillError>{
        #[cfg(unix)] {self.supporting_read(skill,revision,path).await}
        #[cfg(not(unix))] {let _=(skill,revision,path);Err(SkillError::GuardViolation("Reviewed skill supporting text unavailable".into()))}
    }
    async fn review_absent_supporting_text(&self,skill:&Skill,revision:&str,path:&str)->Result<String,SkillError>{
        #[cfg(unix)] {self.supporting_absence(skill,revision,path).await}
        #[cfg(not(unix))] {let _=(skill,revision,path);Err(SkillError::GuardViolation("Reviewed supporting text creation unavailable".into()))}
    }
    async fn create_supporting_text(&self,skill:&Skill,revision:&str,path:&str,snapshot:&str,content:&str)->Result<(),SkillError>{
        #[cfg(unix)] {self.supporting_create(skill,revision,path,snapshot,content).await}
        #[cfg(not(unix))] {let _=(skill,revision,path,snapshot,content);Err(SkillError::GuardViolation("Reviewed supporting text creation unavailable".into()))}
    }
    async fn review_supporting_quarantine(&self,skill:&Skill,skill_revision:&str,path:&str,content_revision:&str)->Result<String,SkillError>{
        #[cfg(any(target_os="linux",target_os="macos"))] {self.supporting_quarantine_review(skill,skill_revision,path,content_revision).await}
        #[cfg(not(any(target_os="linux",target_os="macos")))] {let _=(skill,skill_revision,path,content_revision);Err(SkillError::GuardViolation("Atomic no-clobber supporting quarantine unavailable".into()))}
    }
    async fn quarantine_supporting_text(&self,skill:&Skill,skill_revision:&str,path:&str,revision:&str,content_revision:&str)->Result<String,SkillError>{
        #[cfg(any(target_os="linux",target_os="macos"))] {self.supporting_quarantine(skill,skill_revision,path,revision,content_revision).await}
        #[cfg(not(any(target_os="linux",target_os="macos")))] {let _=(skill,skill_revision,path,revision,content_revision);Err(SkillError::GuardViolation("Atomic no-clobber supporting quarantine unavailable".into()))}
    }
    async fn replace_supporting_text(&self,skill:&Skill,skill_revision:&str,path:&str,revision:&str,content:&str)->Result<(),SkillError>{
        #[cfg(unix)] {self.supporting_replace(skill,skill_revision,path,revision,content).await}
        #[cfg(not(unix))] {let _=(skill,skill_revision,path,revision,content);Err(SkillError::GuardViolation("Reviewed skill supporting text unavailable".into()))}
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

    #[cfg(unix)]
    #[tokio::test]
    async fn reviewed_skill_patch_store_cas_refuses_stale_and_preserves_raw_metadata() {
        let dir=tempdir().unwrap();
        let root=dir.path().canonicalize().unwrap();
        let store=FileSkillStore::new(root.clone());
        let skill=Skill{name:"note".into(),content:"# Note\n- old".into(),category:Some("ops".into()),description:Some("Owner note".into())};
        store.save(&skill).await.unwrap();
        let file=root.join("ops/note/SKILL.md");
        let raw=std::fs::read_to_string(&file).unwrap();
        let custom=raw.replacen("name: note","name: note\ncustom: owner # preserve",1);
        std::fs::write(&file,&custom).unwrap();
        let (selected,rev)=store.load_with_revision("ops/note").await.unwrap().unwrap();
        let rev=rev.unwrap();
        // Another editor changes an unrelated byte after review; no overwrite.
        let changed=custom.replace("# Note","# Owner edit");
        std::fs::write(&file,&changed).unwrap();
        assert!(store.compare_patch(&selected,&rev,"# Note\n- new").await.is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(),changed);
        let (selected,rev)=store.load_with_revision("ops/note").await.unwrap().unwrap();
        store.compare_patch(&selected,&rev.unwrap(),"# Owner edit\n- new").await.unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(),changed.replace("- old","- new"));
    }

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
