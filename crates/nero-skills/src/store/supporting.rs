use super::*;
use crate::support_path::*;
use rustix::fs::{self as rfs, AtFlags, FileType, Mode, OFlags};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::os::unix::fs::MetadataExt;
#[cfg(any(target_os="linux",target_os="macos"))]
pub mod reviewed_patch;

// Same stable inode/operation as the private-file helper, but this
// separate crate cannot access its crate-private ProfileLock. One immediate
// nonblocking acquisition (no retry loop), explicit unlock on all exits.
#[cfg(any(target_os="linux",target_os="macos"))]
struct ScopedPrivateLock(File);
#[cfg(any(target_os="linux",target_os="macos"))]
impl Drop for ScopedPrivateLock {
    fn drop(&mut self) {
        let _=rfs::flock(&self.0,rfs::FlockOperation::NonBlockingUnlock);
    }
}
fn refusal() -> SkillError {
    SkillError::GuardViolation("Supporting text scope unavailable, unsafe or changed".into())
}
pub(super) fn directory_ok(d: &File, device: u64) -> Result<(), SkillError> {
    let m = d.metadata()?;
    if !m.is_dir()
        || m.dev() != device
        || m.uid() != rustix::process::geteuid().as_raw()
        || m.mode() & 0o077 != 0
    {
        return Err(refusal());
    }
    Ok(())
}
fn child_dir(parent: &File, name: &str, device: u64) -> Result<Option<File>, SkillError> {
    let fd = match rfs::openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(_) => return Err(refusal()),
    };
    let dir = File::from(fd);
    directory_ok(&dir, device)?;
    Ok(Some(dir))
}
// A cancellation drops this synchronous guard before the profile lock. It
// never traverses or removes an unknown entry, and never uses the final name.
// An abrupt process loss or hostile same-UID mutation can still leave private
// scratch for explicit owner inspection; do not sweep abandoned directories.
#[cfg(any(target_os="linux",target_os="macos"))]
struct ImportStage<'a> {
    parent: &'a File,
    name: String,
    device: u64,
    dir: File,
    document: Option<(u64, u64)>,
    references: Option<File>,
    files: Vec<(String, (u64, u64))>,
    published: bool,
}
#[cfg(any(target_os="linux",target_os="macos"))]
impl ImportStage<'_> {
    fn identical(a: &File, b: &File) -> bool {
        match (a.metadata(), b.metadata()) {
            (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
            _ => false,
        }
    }
    fn unlink_owned(parent: &File, name: &str, identity: (u64, u64)) {
        if let Ok(meta) = rfs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
            #[allow(clippy::unnecessary_cast)]
            if (meta.st_dev as u64, meta.st_ino as u64) == identity
                && FileType::from_raw_mode(meta.st_mode) == FileType::RegularFile
                && meta.st_nlink == 1
            {
                let _ = rfs::unlinkat(parent, name, AtFlags::empty());
            }
        }
    }
}
#[cfg(any(target_os="linux",target_os="macos"))]
impl Drop for ImportStage<'_> {
    fn drop(&mut self) {
        if self.published { return; }
        let Ok(Some(current)) = child_dir(self.parent, &self.name, self.device) else { return; };
        if !Self::identical(&current, &self.dir) { return; }
        if let Some(original) = &self.references {
            if let Ok(Some(refs)) = child_dir(&current, "references", self.device) {
                if Self::identical(original, &refs) {
                    for (name, identity) in &self.files {
                        Self::unlink_owned(&refs, name, *identity);
                    }
                    let _ = rfs::unlinkat(&current, "references", AtFlags::REMOVEDIR);
                }
            }
        }
        if let Some(identity) = self.document {
            Self::unlink_owned(&current, "SKILL.md", identity);
        }
        let _ = rfs::unlinkat(self.parent, self.name.as_str(), AtFlags::REMOVEDIR);
    }
}
// Held owner-selected creation uses a stricter, descriptor-only namespace
// absence proof. The filtered portable roster is not an absence oracle:
// disabled, managed and malformed existing leaf names still collide.
#[cfg(any(target_os="linux",target_os="macos"))]
pub(super) struct StrictCreateRoot {
    home:PathBuf,
    profile:(u64,u64),
    root:(u64,u64),
}
#[cfg(any(target_os="linux",target_os="macos"))]
impl StrictCreateRoot {
    fn open(home:&Path)->Result<(File,File),SkillError>{
        use std::path::Component;
        if !home.is_absolute()||home.parent().is_none()
            ||home.as_os_str()!=home.components().collect::<PathBuf>().as_os_str(){return Err(refusal());}
        let flags=OFlags::RDONLY|OFlags::DIRECTORY|OFlags::NOFOLLOW|OFlags::CLOEXEC;
        let mut profile=File::from(rfs::open("/",flags,Mode::empty()).map_err(|_|refusal())?);
        for part in home.components(){
            match part{
                Component::RootDir=>{},
                Component::Normal(name)=>profile=File::from(rfs::openat(&profile,name,flags,Mode::empty()).map_err(|_|refusal())?),
                _=>return Err(refusal()),
            }
        }
        let m=profile.metadata()?;
        directory_ok(&profile,m.dev())?;
        if m.mode()&0o777!=0o700{return Err(refusal());}
        let root=child_dir(&profile,"skills",m.dev())?.ok_or_else(refusal)?;
        if root.metadata()?.mode()&0o777!=0o700{return Err(refusal());}
        Ok((profile,root))
    }
    pub(super) fn capture(home:&Path)->Result<Self,SkillError>{
        let (profile,root)=Self::open(home)?;
        let p=profile.metadata()?;let r=root.metadata()?;
        Ok(Self{home:home.to_owned(),profile:(p.dev(),p.ino()),root:(r.dev(),r.ino())})
    }
    pub(super) fn current_root(&self)->Result<File,SkillError>{
        let (profile,root)=Self::open(&self.home)?;
        let p=profile.metadata()?;let r=root.metadata()?;
        if (p.dev(),p.ino())!=self.profile||(r.dev(),r.ino())!=self.root{return Err(refusal());}
        Ok(root)
    }
}
#[cfg(any(target_os="linux",target_os="macos"))]
pub(super) struct StrictPublishedIdentity{dir:(u64,u64),doc:(u64,u64)}
#[cfg(any(target_os="linux",target_os="macos"))]
impl StrictPublishedIdentity{
    pub(super) fn current(&self,scope:&StrictCreateRoot,name:&str)->bool{
        let result:Result<bool,SkillError>=(||{
            let root=scope.current_root()?;
            let child=child_dir(&root,name,root.metadata()?.dev())?.ok_or_else(refusal)?;
            let m=child.metadata()?;
            let f=rfs::statat(&child,"SKILL.md",AtFlags::SYMLINK_NOFOLLOW).map_err(|_|refusal())?;
            Ok((m.dev(),m.ino())==self.dir&&(f.st_dev as u64,f.st_ino as u64)==self.doc
                &&FileType::from_raw_mode(f.st_mode)==FileType::RegularFile&&f.st_nlink==1)
        })();
        result.unwrap_or(false)
    }
}
#[cfg(any(target_os="linux",target_os="macos"))]
fn directory_stamp(dir:&File)->Result<(u64,u64,i64,i64,i64,i64,u64),SkillError>{
    let m=dir.metadata()?;
    Ok((m.dev(),m.ino(),m.mtime(),m.mtime_nsec(),m.ctime(),m.ctime_nsec(),m.len()))
}
#[cfg(any(target_os="linux",target_os="macos"))]
fn strict_absence(root:&File,name:&str,device:u64,excluded:Option<(&str,&File)>)->Result<String,SkillError>{
    strict_namespace(root,name,device,excluded,None)
}
#[cfg(any(target_os="linux",target_os="macos"))]
fn strict_namespace(root:&File,name:&str,device:u64,excluded:Option<(&str,&File)>,selected_root:Option<(u64,u64)>)->Result<String,SkillError>{
    struct Walk<'a>{selected_root:Option<(u64,u64)>,name:&'a str,device:u64,entries:usize,dirs:usize,hash:Sha256}
    impl Walk<'_>{
        fn scan(&mut self,dir:&File,id:&str,depth:usize,excluded:Option<(&str,&File)>)->Result<(),SkillError>{
            self.dirs+=1;
            if self.dirs>256||depth>16{return Err(refusal());}
            directory_ok(dir,self.device)?;
            let before=directory_stamp(dir)?;
            // Any skill marker, even a symlink or malformed file, makes
            // that candidate a terminal leaf. Never descend into support.
            if depth!=0{
                match rfs::statat(dir,"SKILL.md",AtFlags::SYMLINK_NOFOLLOW){
                    Ok(_)=>{
                        if directory_stamp(dir)?!=before{return Err(refusal());}
                        self.hash.update(format!("{id}:{before:?}:leaf").as_bytes());return Ok(());
                    },
                    Err(rustix::io::Errno::NOENT)=>{},
                    Err(_)=>return Err(refusal()),
                }
            }
            let mut rows=rfs::Dir::read_from(dir).map_err(|_|refusal())?;
            let mut children=Vec::new();
            let mut entries=Vec::new();
            while let Some(row)=rows.read(){
                self.entries+=1;
                if self.entries>2048{return Err(refusal());}
                let row=row.map_err(|_|refusal())?;
                let n=row.file_name().to_str().map_err(|_|refusal())?;
                if n=="."||n==".."{continue;}
                if n.eq_ignore_ascii_case(self.name){
                    if depth!=0||n!=self.name{return Err(refusal());}
                    let Some(expected)=self.selected_root else{return Err(refusal());};
                    let child=child_dir(dir,n,self.device)?.ok_or_else(refusal)?;
                    let m=child.metadata()?;
                    if (m.dev(),m.ino())!=expected{return Err(refusal());}
                    // The exact selected root skill is the sole permitted
                    // name match. Never descend into supporting material.
                    continue;
                }
                if n.starts_with('.'){
                    // Hidden names cannot resolve as portable skill paths.
                    // Do not traverse them, and refuse abandoned/foreign
                    // import staging rather than making an absence claim.
                    if n.starts_with(".text-import-"){
                        let Some((expected,held))=excluded.filter(|(e,_)|*e==n)else{return Err(refusal());};
                        let observed=child_dir(dir,expected,self.device)?.ok_or_else(refusal)?;
                        if !ImportStage::identical(&observed,held){return Err(refusal());}
                    }
                    continue;
                }
                // Refuse ambiguous non-ASCII namespaces, not just ASCII
                // case aliases: filesystem normalization can differ by OS.
                if !n.is_ascii(){return Err(refusal());}
                let m=rfs::statat(dir,n,AtFlags::SYMLINK_NOFOLLOW).map_err(|_|refusal())?;
                let ty=FileType::from_raw_mode(m.st_mode);
                let identity=(m.st_dev as u64,m.st_ino as u64);
                entries.push(format!("{n}:{identity:?}:{:?}",m.st_mode));
                match ty{
                    FileType::Directory=>{
                        if !safe_component(n)||depth==16{return Err(refusal());}
                        children.push((n.to_owned(),identity));
                    },
                    FileType::RegularFile=>{},
                    // An unsafe category or symlink is not proof that an
                    // alias is absent. No following foreign directories.
                    _=>return Err(refusal()),
                }
            }
            drop(rows);
            entries.sort();
            self.hash.update(format!("{id}:{before:?}").as_bytes());
            for item in entries{self.hash.update((item.len() as u64).to_be_bytes());self.hash.update(item.as_bytes());}
            children.sort();
            for (n,expected) in children{
                let child=child_dir(dir,&n,self.device)?.ok_or_else(refusal)?;
                let m=child.metadata()?;
                if (m.dev(),m.ino())!=expected{return Err(refusal());}
                let next=if id.is_empty(){n.clone()}else{format!("{id}/{n}")};
                self.scan(&child,&next,depth+1,None)?;
                let current=child_dir(dir,&n,self.device)?.ok_or_else(refusal)?;
                if !ImportStage::identical(&child,&current){return Err(refusal());}
            }
            if directory_stamp(dir)?!=before{return Err(refusal());}
            Ok(())
        }
    }
    let mut walk=Walk{selected_root,name,device,entries:0,dirs:0,hash:Sha256::new()};
    walk.hash.update(b"nero-strict-skill-namespace-v1");
    walk.scan(root,"",0,excluded)?;
    Ok(format!("sha256:{:x}",walk.hash.finalize()))
}
/// Internal held-storage outcome. The installed public import API remains
/// Result<(), SkillError> and must never report success after an ambiguous
/// rename or durability/identity check failure. No retry or rollback grant.
#[cfg(any(target_os="linux",target_os="macos"))]
pub(super) enum TextImportPublication{
    NotPublished(SkillError),
    PublishedUncertain,
    Saved,
}
#[cfg(any(target_os="linux",target_os="macos"))]
impl TextImportPublication{
    fn into_legacy_result(self)->Result<(),SkillError>{
        match self{
            Self::NotPublished(e)=>Err(e),
            Self::PublishedUncertain=>Err(SkillError::GuardViolation("Skill publication could not be confirmed; inspect the selected profile before any further import".into())),
            Self::Saved=>Ok(()),
        }
    }
}

#[cfg(any(target_os="linux",target_os="macos"))]
fn exact_import_names(dir:&File,expected:&[&str])->Result<(),SkillError>{
    let mut rows=rfs::Dir::read_from(dir).map_err(|_|refusal())?;
    let mut known=std::collections::HashSet::new();
    while let Some(row)=rows.read(){
        let row=row.map_err(|_|refusal())?;
        let name=row.file_name().to_str().map_err(|_|refusal())?;
        if name=="."||name==".."{continue;}
        if !expected.contains(&name)||!known.insert(name.to_owned())||known.len()>expected.len(){return Err(refusal());}
    }
    if known.len()!=expected.len(){return Err(refusal());}
    Ok(())
}

#[cfg(any(target_os="linux",target_os="macos"))]
#[allow(clippy::unnecessary_cast)]
fn exact_import_file(dir:&File,name:&str,device:u64,identity:(u64,u64),bytes:&[u8])->Result<(),SkillError>{
    let matches=|s:&rustix::fs::Stat|
        FileType::from_raw_mode(s.st_mode)==FileType::RegularFile&&s.st_nlink==1&&s.st_uid==rustix::process::geteuid().as_raw()
        &&s.st_mode&0o7777==0o600&&(s.st_dev as u64,s.st_ino as u64)==identity;
    let before=rfs::statat(dir,name,AtFlags::SYMLINK_NOFOLLOW).map_err(|_|refusal())?;
    if !matches(&before)||read_text(dir,name,device)?!=bytes{return Err(refusal());}
    let after=rfs::statat(dir,name,AtFlags::SYMLINK_NOFOLLOW).map_err(|_|refusal())?;
    if !matches(&after)||before.st_size!=after.st_size||before.st_mtime!=after.st_mtime||
        before.st_mtime_nsec!=after.st_mtime_nsec||before.st_ctime!=after.st_ctime||before.st_ctime_nsec!=after.st_ctime_nsec{return Err(refusal());}
    Ok(())
}

#[cfg(any(target_os="linux",target_os="macos"))]
fn exact_import_stage(stage:&ImportStage<'_>,check:&File,raw:&str,refs:&[(String,String)])->Result<(),SkillError>{
    let m=check.metadata()?;
    let original=stage.dir.metadata()?;
    if (m.dev(),m.ino())!=(original.dev(),original.ino())||m.mode()&0o7777!=0o700{return Err(refusal());}
    exact_import_file(check,"SKILL.md",stage.device,stage.document.ok_or_else(refusal)?,raw.as_bytes())?;
    if let Some(original_refs)=&stage.references{
        let fresh_refs=child_dir(check,"references",stage.device)?.ok_or_else(refusal)?;
        let a=original_refs.metadata()?;let b=fresh_refs.metadata()?;
        if (a.dev(),a.ino())!=(b.dev(),b.ino())||b.mode()&0o7777!=0o700{return Err(refusal());}
        let mut expected=Vec::with_capacity(refs.len());
        for (path,text) in refs{
            let name=path.strip_prefix("references/").ok_or_else(refusal)?;
            let identity=stage.files.iter().find(|(n,_)|n==name).map(|(_,id)|*id).ok_or_else(refusal)?;
            exact_import_file(&fresh_refs,name,stage.device,identity,text.as_bytes())?;
            expected.push(name);
        }
        exact_import_names(&fresh_refs,&expected)?;
        exact_import_names(check,&["SKILL.md","references"])?;
    }else{
        if !refs.is_empty()||!stage.files.is_empty(){return Err(refusal());}
        exact_import_names(check,&["SKILL.md"])?;
    }
    Ok(())
}
pub(super) fn read_text(parent: &File, name: &str, device: u64) -> Result<Vec<u8>, SkillError> {
    let before = rfs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| refusal())?;
    if FileType::from_raw_mode(before.st_mode) != FileType::RegularFile || before.st_nlink != 1 {
        return Err(refusal());
    }
    let fd = rfs::openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| refusal())?;
    let mut file = File::from(fd);
    let meta = file.metadata()?;
    #[allow(clippy::unnecessary_cast)]
    if before.st_ino as u64 != meta.ino() || before.st_dev as u64 != meta.dev() {
        return Err(refusal());
    }
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.dev() != device
        || meta.uid() != rustix::process::geteuid().as_raw()
        || meta.mode() & 0o077 != 0
        || meta.len() > MAX_TEXT as u64
    {
        return Err(refusal());
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(MAX_TEXT as u64 + 1)
        .read_to_end(&mut bytes)?;
    let after = file.metadata()?;
    if bytes.len() > MAX_TEXT
        || after.ino() != meta.ino()
        || after.len() != meta.len()
        || after.mtime() != meta.mtime()
        || after.mtime_nsec() != meta.mtime_nsec()
        || after.ctime() != meta.ctime()
        || after.ctime_nsec() != meta.ctime_nsec()
        || after.nlink() != 1
    {
        return Err(refusal());
    }
    Ok(bytes)
}
fn content_ok(s: &str) -> bool {
    // Supplement the supporting-file syntax/assignment guard with the same
    // bounded credential and injection predicate used by curated memory.
    // Both reads and proposed replacements must pass; never echo the text
    // on refusal. This remains conservative, not a full secret classifier.
    safe_text(s) && nero_config::curated_memory::safe_prompt_entry(s)
}
fn revision(skill_revision: &str, path: &str, bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    for part in [skill_revision.as_bytes(), path.as_bytes(), bytes] {
        h.update((part.len() as u64).to_be_bytes());
        h.update(part);
    }
    format!("sha256:{:x}", h.finalize())
}
pub(super) fn refuse_catalog(dir: &File) -> Result<(), SkillError> {
    // Catalog/provider-owned metadata is not a local editable skill.
    // Refuse generic catalog/provenance markers without reading them.
    let mut entries = rfs::Dir::read_from(dir).map_err(|_| refusal())?;
    let mut count = 0;
    while let Some(entry) = entries.read() {
        count += 1;
        if count > MAX_VISITS {
            return Err(refusal());
        }
        let entry = entry.map_err(|_| refusal())?;
        if let Ok(name) = entry.file_name().to_str() {
            let name = name.to_ascii_lowercase();
            if name.starts_with('.') && (name.contains("catalog") || name.contains("provenance")) {
                return Err(refusal());
            }
        }
    }
    Ok(())
}
impl FileSkillStore {
    fn verify_support_skill(
        &self,
        relative: &Path,
        skill_revision: &str,
    ) -> Result<(), SkillError> {
        self.private_review_root()?;
        let raw = nero_config::private_file::read_private_file(
            &self.skills_dir.join(relative).join("SKILL.md"),
        )
        .map_err(|_| refusal())?
        .ok_or_else(refusal)?;
        if raw.len() > crate::patch::MAX_SKILL_BYTES
            || self.reviewed_revision(relative, &raw)? != skill_revision
        {
            return Err(refusal());
        }
        Ok(())
    }
    async fn support_root(
        &self,
        skill: &Skill,
        skill_revision: &str,
    ) -> Result<(PathBuf, File, u64), SkillError> {
        let relative = self.skill_dir(&skill.name, skill.category.as_deref())?;
        let id = relative.to_str().ok_or_else(refusal)?;
        if self.resolve_dir(id).await?.as_ref() != Some(&relative) {
            return Err(refusal());
        }
        self.verify_support_skill(&relative, skill_revision)?;
        let dir = File::from(self.open_relative_directory(&relative, false)?);
        let device = dir.metadata()?.dev();
        directory_ok(&dir, device)?;
        refuse_catalog(&dir)?;
        Ok((relative, dir, device))
    }
    fn support_parent(
        &self,
        root: File,
        path: &str,
        device: u64,
    ) -> Result<(File, String), SkillError> {
        if !safe_path(path) {
            return Err(refusal());
        }
        let mut parts: Vec<_> = path.split('/').collect();
        let name = parts.pop().ok_or_else(refusal)?;
        let mut parent = root;
        for p in parts {
            parent = child_dir(&parent, p, device)?.ok_or_else(refusal)?;
        }
        Ok((parent, name.to_owned()))
    }
    #[cfg(any(target_os="linux",target_os="macos"))]
    fn strict_import_destination(&self,scope:&StrictCreateRoot,skill:&Skill,raw:&str,
        excluded:Option<(&str,&File)>)->Result<(PathBuf,File,File,u64,String),SkillError>{
        if self.skills_dir!=scope.home.join("skills")||skill.category.is_some()
            ||crate::text_import::candidate(&skill.name,raw).as_ref()!=Some(skill){return Err(refusal());}
        let root=scope.current_root()?;
        let device=root.metadata()?.dev();
        refuse_catalog(&root)?;
        if !matches!(rfs::statat(&root,"SKILL.md",AtFlags::SYMLINK_NOFOLLOW),Err(rustix::io::Errno::NOENT)){return Err(refusal());}
        let namespace=strict_absence(&root,&skill.name,device,excluded)?;
        if !ImportStage::identical(&root,&scope.current_root()?){return Err(refusal());}
        let relative=PathBuf::from(&skill.name);
        let bind=self.reviewed_revision(&relative,raw.as_bytes())?;
        let stamp=format!("held-create-v1/{:?}/{:?}/{namespace}",scope.profile,scope.root);
        let proof=revision(&bind,"new-skill",stamp.as_bytes());
        let parent=root.try_clone()?;
        Ok((relative,root,parent,device,proof))
    }
    #[cfg(any(target_os="linux",target_os="macos"))]
    pub(super) fn strict_target_revision(&self,scope:&StrictCreateRoot,name:&str)->Result<String,SkillError>{
        if self.skills_dir!=scope.home.join("skills")||!crate::text_import::identifier(name){return Err(refusal());}
        let root=scope.current_root()?;
        refuse_catalog(&root)?;
        if !matches!(rfs::statat(&root,"SKILL.md",AtFlags::SYMLINK_NOFOLLOW),Err(rustix::io::Errno::NOENT)){return Err(refusal());}
        let namespace=strict_absence(&root,name,root.metadata()?.dev(),None)?;
        if !ImportStage::identical(&root,&scope.current_root()?){return Err(refusal());}
        let stamp=format!("held-create-target-v1/{:?}/{:?}/{namespace}",scope.profile,scope.root);
        Ok(revision(&stamp,name,b""))
    }
    #[cfg(any(target_os="linux",target_os="macos"))]
    pub(super) fn review_strict_create(&self,scope:&StrictCreateRoot,skill:&Skill,raw:&str)->Result<String,SkillError>{
        self.strict_import_destination(scope,skill,raw,None).map(|(_,_,_,_,proof)|proof)
    }
    #[cfg(any(target_os="linux",target_os="macos"))]
    pub(super) async fn publish_strict_create(&self,scope:&StrictCreateRoot,skill:&Skill,raw:&str,snapshot:&str,
        current:impl Fn()->bool+Send+Sync)->(TextImportPublication,Option<StrictPublishedIdentity>){
        let mut identity=None;
        let outcome=self.publish_import_guarded_inner(skill,raw,&[],snapshot,|_|Ok(()),std::future::ready(()),current,
            |parent|parent.sync_all().map_err(Into::into),Some(scope),Some(&mut identity)).await;
        (outcome,identity)
    }
    #[cfg(any(target_os="linux",target_os="macos"))]
    async fn import_destination(
        &self,skill:&Skill,raw:&str,refs:&[(String,String)],
    )->Result<(PathBuf,File,File,u64,String),SkillError>{
        let validated=if refs.is_empty(){crate::text_import::candidate(&skill.name,raw)}
            else{crate::text_import::bundle_candidate(&skill.name,raw,refs)};
        if validated.as_ref()!=Some(skill){return Err(refusal());}
        self.private_review_root()?;
        let relative=self.skill_dir(&skill.name,skill.category.as_deref())?;
        // Never adopt an existing name, even under another category.
        if self.resolve_dir(&skill.name).await?.is_some(){return Err(refusal());}
        let root=File::from(self.open_relative_directory(Path::new(""),false)?);
        let device=root.metadata()?.dev();
        directory_ok(&root,device)?;
        let parent=match &skill.category{
            Some(category)=>child_dir(&root,category,device)?.ok_or_else(refusal)?,
            None=>root.try_clone()?,
        };
        // A skill directory isn't a category. No new category directories.
        if !matches!(rfs::statat(&parent,"SKILL.md",AtFlags::SYMLINK_NOFOLLOW),Err(rustix::io::Errno::NOENT)){
            return Err(refusal());
        }
        refuse_catalog(&parent)?;
        if !matches!(rfs::statat(&parent,skill.name.as_str(),AtFlags::SYMLINK_NOFOLLOW),Err(rustix::io::Errno::NOENT)){
            return Err(refusal());
        }
        let a=root.metadata()?;let b=parent.metadata()?;
        let mut bind=self.reviewed_revision(&relative,raw.as_bytes())?;
        if !refs.is_empty(){
            // Domain-separate bundle and single-text proofs. Length-prefix
            // every ordered supplied path and byte sequence.
            let mut hash=Sha256::new();
            hash.update(b"nero-text-bundle-v1");
            hash.update(bind.as_bytes());
            for (path,text) in refs{
                for part in [path.as_bytes(),text.as_bytes()]{
                    hash.update((part.len() as u64).to_be_bytes());hash.update(part);
                }
            }
            bind=format!("sha256:{:x}",hash.finalize());
        }
        let stamp=format!("import-v1/{}/{}/{}/{}/{}/{}",a.dev(),a.ino(),b.dev(),b.ino(),b.ctime(),b.ctime_nsec());
        let proof=revision(&bind,"new-skill",stamp.as_bytes());
        Ok((relative,root,parent,device,proof))
    }
    #[cfg(any(target_os="linux",target_os="macos"))]
    pub(super) async fn review_import_destination(&self,skill:&Skill,raw:&str)->Result<String,SkillError>{
        let (_,_,_,_,proof)=self.import_destination(skill,raw,&[]).await?;
        Ok(proof)
    }
    #[cfg(any(target_os="linux",target_os="macos"))]
    pub(super) async fn review_bundle_destination(&self,skill:&Skill,raw:&str,refs:&[(String,String)])->Result<String,SkillError>{
        if refs.is_empty(){return Err(refusal());}
        let (_,_,_,_,proof)=self.import_destination(skill,raw,refs).await?;
        Ok(proof)
    }
    #[cfg(any(target_os="linux",target_os="macos"))]
    pub(super) async fn publish_text_import(&self,skill:&Skill,raw:&str,snapshot:&str)->Result<(),SkillError>{
        self.publish_text_import_guarded(skill,raw,snapshot,||true).await.into_legacy_result()
    }
    /// Held internal primitive for a future explicit host-reviewed skill
    /// create. Caller supplies a trusted synchronous current-authority
    /// predicate, checked again immediately before no-clobber publication.
    /// No generic model or public API may supply this predicate.
    #[cfg(any(target_os="linux",target_os="macos"))]
    pub(super) async fn publish_text_import_guarded(&self,skill:&Skill,raw:&str,snapshot:&str,current:impl Fn()->bool+Send+Sync)->TextImportPublication{
        self.publish_import_guarded(skill,raw,&[],snapshot,|_|Ok(()),std::future::ready(()),current,|parent|parent.sync_all().map_err(Into::into)).await
    }
    #[cfg(any(target_os="linux",target_os="macos"))]
    pub(super) async fn publish_bundle_import(&self,skill:&Skill,raw:&str,refs:&[(String,String)],snapshot:&str)->Result<(),SkillError>{
        if refs.is_empty(){return Err(refusal());}
        self.publish_import(skill,raw,refs,snapshot,|_|Ok(()),std::future::ready(())).await
    }
    #[cfg(any(target_os="linux",target_os="macos"))]
    async fn publish_import(
        &self,skill:&Skill,raw:&str,refs:&[(String,String)],snapshot:&str,
        after_reference:impl Fn(usize)->Result<(),SkillError>+Send+Sync,
        before_publish:impl std::future::Future<Output=()>+Send,
    )->Result<(),SkillError>{
        self.publish_import_guarded(skill,raw,refs,snapshot,after_reference,before_publish,||true,|parent|parent.sync_all().map_err(Into::into)).await.into_legacy_result()
    }
    #[cfg(any(target_os="linux",target_os="macos"))]
    #[allow(clippy::too_many_arguments)]
    async fn publish_import_guarded(
        &self,skill:&Skill,raw:&str,refs:&[(String,String)],snapshot:&str,
        after_reference:impl Fn(usize)->Result<(),SkillError>+Send+Sync,
        before_publish:impl std::future::Future<Output=()>+Send,
        current:impl Fn()->bool+Send+Sync,
        sync_parent:impl FnOnce(&File)->Result<(),SkillError>+Send,
    )->TextImportPublication{
        self.publish_import_guarded_inner(skill,raw,refs,snapshot,after_reference,before_publish,current,sync_parent,None,None).await
    }
    #[cfg(any(target_os="linux",target_os="macos"))]
    #[allow(clippy::too_many_arguments)]
    async fn publish_import_guarded_inner(
        &self,skill:&Skill,raw:&str,refs:&[(String,String)],snapshot:&str,
        after_reference:impl Fn(usize)->Result<(),SkillError>+Send+Sync,
        before_publish:impl std::future::Future<Output=()>+Send,
        current:impl Fn()->bool+Send+Sync,
        sync_parent:impl FnOnce(&File)->Result<(),SkillError>+Send,
        strict:Option<&StrictCreateRoot>,
        strict_identity:Option<&mut Option<StrictPublishedIdentity>>,
    )->TextImportPublication{
        use std::io::Write;
        let mut may_have_published=false;
        let result:Result<(),SkillError>=async{
        if !current(){return Err(refusal());}
        let (relative,root,parent,device,proof)=match strict{
            Some(scope)=>self.strict_import_destination(scope,skill,raw,None)?,
            None=>self.import_destination(skill,raw,refs).await?,
        };
        if proof!=snapshot{return Err(refusal());}
        let a=root.metadata()?;let b=parent.metadata()?;
        // Serialize cooperating imports across categories. The distinct
        // profile-root lock may change root ctime when first created, so
        // verify the reviewed absent-path snapshot before lock creation and
        // then recheck namespace/root/parent identities under the lock.
        let lock=File::from(rfs::openat(&root,".text-import.lock",
            OFlags::RDWR|OFlags::CREATE|OFlags::NOFOLLOW|OFlags::NONBLOCK|OFlags::CLOEXEC,
            Mode::RUSR|Mode::WUSR).map_err(|_|refusal())?);
        let m=lock.metadata()?;
        if !m.is_file() || m.nlink()!=1 || m.uid()!=rustix::process::geteuid().as_raw() ||
            m.dev()!=device || m.mode()&0o077!=0{return Err(refusal());}
        rfs::flock(&lock,rfs::FlockOperation::NonBlockingLockExclusive).map_err(|_|refusal())?;
        let _lock=ScopedPrivateLock(lock);
        let (_,current_root,current_parent,_,_)=match strict{
            Some(scope)=>self.strict_import_destination(scope,skill,raw,None)?,
            None=>self.import_destination(skill,raw,refs).await?,
        };
        let c=current_root.metadata()?;let d=current_parent.metadata()?;
        if (a.dev(),a.ino(),b.dev(),b.ino())!=(c.dev(),c.ino(),d.dev(),d.ino()){return Err(refusal());}
        let temp=format!(".text-import-{}",uuid::Uuid::new_v4());
        // New sibling staging dir; never create/adopt the destination until
        // atomic publication. No open with truncation or overwrite.
        rfs::mkdirat(&parent,temp.as_str(),Mode::RUSR|Mode::WUSR|Mode::XUSR).map_err(|_|refusal())?;
        let stage=child_dir(&parent,&temp,device)?.ok_or_else(refusal)?;
        let mut stage=ImportStage{parent:&parent,name:temp.clone(),device,dir:stage,document:None,references:None,files:Vec::new(),published:false};
        {
            let mut file=File::from(rfs::openat(&stage.dir,"SKILL.md",
                OFlags::WRONLY|OFlags::CREATE|OFlags::EXCL|OFlags::NOFOLLOW|OFlags::CLOEXEC,
                Mode::RUSR|Mode::WUSR).map_err(|_|refusal())?);
            let m=file.metadata()?;
            stage.document=Some((m.dev(),m.ino()));
            if !m.is_file() || m.nlink()!=1 || m.mode()&0o777!=0o600{return Err(refusal());}
            file.write_all(raw.as_bytes())?;
            file.sync_all()?;
            if !refs.is_empty(){
                rfs::mkdirat(&stage.dir,"references",Mode::RUSR|Mode::WUSR|Mode::XUSR).map_err(|_|refusal())?;
                stage.references=Some(child_dir(&stage.dir,"references",device)?.ok_or_else(refusal)?);
                let rdir=stage.references.as_ref().ok_or_else(refusal)?;
                for (index,(path,text)) in refs.iter().enumerate(){
                    let name=path.strip_prefix("references/").ok_or_else(refusal)?;
                    let mut f=File::from(rfs::openat(rdir,name,
                        OFlags::WRONLY|OFlags::CREATE|OFlags::EXCL|OFlags::NOFOLLOW|OFlags::CLOEXEC,
                        Mode::RUSR|Mode::WUSR).map_err(|_|refusal())?);
                    let m=f.metadata()?;
                    stage.files.push((name.to_owned(),(m.dev(),m.ino())));
                    if !m.is_file()||m.nlink()!=1||m.mode()&0o777!=0o600{return Err(refusal());}
                    f.write_all(text.as_bytes())?;
                    f.sync_all()?;
                    after_reference(index)?;
                }
                rdir.sync_all()?;
            }
            stage.dir.sync_all()?;
            before_publish.await;
            // Recheck selected namespace and identities immediately before
            // moving the complete directory. Staging changed parent ctime
            // itself, so compare identity and actual absence at this step.
            let (_,fresh_root,fresh_parent,_,_)=match strict{
            Some(scope)=>self.strict_import_destination(scope,skill,raw,Some((&temp,&stage.dir)))?,
            None=>self.import_destination(skill,raw,refs).await?,
        };
            let c=fresh_root.metadata()?;let d=fresh_parent.metadata()?;
            if (a.dev(),a.ino(),b.dev(),b.ino())!=(c.dev(),c.ino(),d.dev(),d.ino()){return Err(refusal());}
            let check=child_dir(&fresh_parent,&temp,device)?.ok_or_else(refusal)?;
            exact_import_stage(&stage,&check,raw,refs)?;
            // Last trusted owner check after temporary fsync, final physical
            // CAS and exact entry-set verification. No await or other
            // application action between this predicate and publication.
            if !current(){return Err(refusal());}
            may_have_published=true;
            match rfs::renameat_with(&parent,temp.as_str(),&parent,skill.name.as_str(),rfs::RenameFlags::NOREPLACE){
                Ok(())=>stage.published=true,
                Err(rustix::io::Errno::EXIST)=>{may_have_published=false;return Err(refusal());},
                // Preserve uncertainty for an unexpected filesystem error
                // after attempting publication. Drop only cleans exact
                // known-owned still-temporary entries, never final target.
                Err(_)=>return Err(refusal()),
            }
            sync_parent(&parent)?;
            // After observed publication, verify exact physical current
            // root/parent and document again. No rollback on any failure.
            let (final_root,final_parent)=match strict{
                Some(scope)=>{let root=scope.current_root()?;let parent=root.try_clone()?;(root,parent)},
                None=>{
                    self.private_review_root()?;
                    (File::from(self.open_relative_directory(Path::new(""),false)?),
                    File::from(self.open_relative_directory(relative.parent().ok_or_else(refusal)?,false)?))
                },
            };
            let c=final_root.metadata()?;let d=final_parent.metadata()?;
            if (a.dev(),a.ino(),b.dev(),b.ino())!=(c.dev(),c.ino(),d.dev(),d.ino()){return Err(refusal());}
            let published=child_dir(&final_parent,skill.name.as_str(),device)?.ok_or_else(refusal)?;
            exact_import_stage(&stage,&published,raw,refs)?;
            if let Some(slot)=strict_identity{
                let m=stage.dir.metadata()?;
                *slot=Some(StrictPublishedIdentity{dir:(m.dev(),m.ino()),doc:stage.document.ok_or_else(refusal)?});
            }
            Ok(())
        }
        }.await;
        match result{
            Ok(())=>TextImportPublication::Saved,
            Err(_) if may_have_published=>TextImportPublication::PublishedUncertain,
            Err(e)=>TextImportPublication::NotPublished(e),
        }
    }

    pub(super) async fn supporting_description_review(
        &self,skill:&Skill,revision:&str,
    )->Result<(),SkillError>{
        let (relative,_,_)=self.support_root(skill,revision).await?;
        let bytes=nero_config::private_file::read_private_file(&self.skills_dir.join(&relative).join("SKILL.md"))
            .map_err(|_|refusal())?.ok_or_else(refusal)?;
        if bytes.len()>crate::patch::MAX_SKILL_BYTES || self.reviewed_revision(&relative,&bytes)?!=revision{return Err(refusal());}
        let raw=std::str::from_utf8(&bytes).map_err(|_|refusal())?;
        let old=skill.description.as_deref().ok_or_else(refusal)?;
        // Validate the same exact scalar shape without persisting a preview.
        let probe=if old=="Reviewed description."{"Alternate description."}else{"Reviewed description."};
        crate::description_patch::replace_description(raw,old,probe).ok_or_else(refusal)?;
        self.verify_support_skill(&relative,revision)?;
        Ok(())
    }
    /// Read the exact reviewed current private text and evaluate the actual
    /// scalar edit in memory; no locks created or file mutation. The preview
    /// deliberately applies the smaller 64 KiB portable text bound.
    pub(super) async fn supporting_description_preview(
        &self,skill:&Skill,revision:&str,old:&str,new:&str,
    )->Result<serde_json::Value,SkillError>{
        if skill.description.as_deref()!=Some(old) || !crate::description_patch::changed_description_ok(old,new){return Err(refusal());}
        let (relative,root,device)=self.support_root(skill,revision).await?;
        let root_meta=root.metadata()?;
        let before=rfs::statat(&root,"SKILL.md",AtFlags::SYMLINK_NOFOLLOW).map_err(|_|refusal())?;
        let bytes=read_text(&root,"SKILL.md",device)?;
        if self.reviewed_revision(&relative,&bytes)?!=revision{return Err(refusal());}
        let raw=std::str::from_utf8(&bytes).map_err(|_|refusal())?;
        let proposed=crate::description_patch::replace_description(raw,old,new).ok_or_else(refusal)?;
        if proposed.len()>MAX_TEXT{return Err(refusal());}
        let report=crate::skill_lint::description_lint_delta(raw,&proposed).ok_or_else(refusal)?;
        // Revalidate selected namespace, exact current bytes and owner-private
        // directory identity. Still only an advisory snapshot, not a grant.
        let (fresh_relative,fresh,fresh_device)=self.support_root(skill,revision).await?;
        let fresh_meta=fresh.metadata()?;
        if fresh_relative!=relative || fresh_device!=device ||
            (root_meta.dev(),root_meta.ino())!=(fresh_meta.dev(),fresh_meta.ino()) ||
            read_text(&fresh,"SKILL.md",device)?!=bytes{return Err(refusal());}
        let after=rfs::statat(&fresh,"SKILL.md",AtFlags::SYMLINK_NOFOLLOW).map_err(|_|refusal())?;
        if before.st_dev!=after.st_dev || before.st_ino!=after.st_ino || before.st_mode!=after.st_mode ||
            before.st_uid!=after.st_uid || before.st_nlink!=1 || after.st_nlink!=1 ||
            before.st_size!=after.st_size || before.st_ctime!=after.st_ctime || before.st_ctime_nsec!=after.st_ctime_nsec {
            return Err(refusal());
        }
        Ok(report)
    }
    pub(super) async fn supporting_description_patch(
        &self,skill:&Skill,revision:&str,old:&str,new:&str,
    )->Result<(),SkillError>{
        if skill.description.as_deref()!=Some(old) || !crate::description_patch::changed_description_ok(old,new){return Err(refusal());}
        let (relative,root,device)=self.support_root(skill,revision).await?;
        let root_meta=root.metadata()?;
        let path=self.skills_dir.join(&relative).join("SKILL.md");
        nero_config::private_file::update_private_file(&path,|current|{
            let fail=||std::io::Error::new(std::io::ErrorKind::InvalidData,"Reviewed skill description changed or unsafe");
            let bytes=current.ok_or_else(fail)?;
            if bytes.len()>crate::patch::MAX_SKILL_BYTES || self.reviewed_revision(&relative,&bytes).map_err(|_|fail())?!=revision{return Err(fail());}
            self.verify_support_skill(&relative,revision).map_err(|_|fail())?;
            let fresh=File::from(self.open_relative_directory(&relative,false).map_err(|_|fail())?);
            directory_ok(&fresh,device).map_err(|_|fail())?;
            refuse_catalog(&fresh).map_err(|_|fail())?;
            let m=fresh.metadata().map_err(|_|fail())?;
            if (m.dev(),m.ino())!=(root_meta.dev(),root_meta.ino()){return Err(fail());}
            let raw=std::str::from_utf8(&bytes).map_err(|_|fail())?;
            let output=crate::description_patch::replace_description(raw,old,new).ok_or_else(fail)?;
            if output.len()>crate::patch::MAX_SKILL_BYTES{return Err(fail());}
            Ok((Some(output.into_bytes()),()))
        }).map_err(|_|refusal())
    }

    /// Metadata-only portability report. Does not read any linked file or
    /// emit raw metadata values, filenames, environment names, or host paths.
    pub(super) async fn supporting_compatibility(
        &self,skill:&Skill,skill_revision:&str,
    )->Result<serde_json::Value,SkillError>{
        use crate::compatibility::{CompatibilityCounts, requirement_fields, artifact_kind, ArtifactKind};
        let (relative,root,device)=self.support_root(skill,skill_revision).await?;
        let raw=nero_config::private_file::read_private_file(&self.skills_dir.join(&relative).join("SKILL.md"))
            .map_err(|_|refusal())?.ok_or_else(refusal)?;
        if raw.len()>crate::patch::MAX_SKILL_BYTES || self.reviewed_revision(&relative,&raw)?!=skill_revision{
            return Err(refusal());
        }
        let raw=std::str::from_utf8(&raw).map_err(|_|refusal())?;
        let fields=requirement_fields(raw).ok_or_else(refusal)?;
        let lint=crate::skill_lint::lint_report(raw).ok_or_else(refusal)?;
        let mut counts=CompatibilityCounts::default();
        let mut pending=vec![(String::new(),root.try_clone()?,0usize)];
        let mut visits=0;
        while let Some((prefix,dir,depth))=pending.pop(){
            let mut rows=rfs::Dir::read_from(&dir).map_err(|_|refusal())?;
            while let Some(row)=rows.read(){
                visits+=1;
                if visits>MAX_VISITS{return Err(refusal());}
                let row=row.map_err(|_|refusal())?;
                let Ok(name)=row.file_name().to_str() else {counts.unreviewed_entries+=1;continue;};
                if name=="." || name==".." || (prefix.is_empty() && name=="SKILL.md") {continue;}
                // Known internal lock isn't part of a portable skill.
                if name==".credential-write.lock" || name==".text-import.lock"{continue;}
                if !safe_component(name){counts.unreviewed_entries+=1;continue;}
                let path=if prefix.is_empty(){name.to_owned()}else{format!("{prefix}/{name}")};
                if path.len()>256{counts.unreviewed_entries+=1;continue;}
                let meta=rfs::statat(&dir,name,AtFlags::SYMLINK_NOFOLLOW).map_err(|_|refusal())?;
                #[allow(clippy::unnecessary_cast)]
                if meta.st_uid!=rustix::process::geteuid().as_raw() || meta.st_dev as u64!=device || meta.st_mode&0o077!=0{
                    counts.unreviewed_entries+=1;continue;
                }
                match FileType::from_raw_mode(meta.st_mode){
                    FileType::Directory if depth+1<MAX_DEPTH && matches!(path.split('/').next(),Some("references"|"templates"|"scripts"|"assets")) => {
                        if let Ok(Some(child))=child_dir(&dir,name,device){pending.push((path,child,depth+1));}
                        else{counts.unreviewed_entries+=1;}
                    }
                    FileType::RegularFile if meta.st_nlink==1 && meta.st_size>=0=>{
                        match artifact_kind(&path,meta.st_mode&0o111!=0,meta.st_size as u64){
                            ArtifactKind::TextReference=>counts.reference_text_candidates+=1,
                            ArtifactKind::TextTemplate=>counts.template_text_candidates+=1,
                            ArtifactKind::Script=>counts.executable_or_script_artifacts+=1,
                            ArtifactKind::DependencyManifest=>counts.dependency_manifests+=1,
                            ArtifactKind::Asset=>counts.unsupported_assets+=1,
                            ArtifactKind::Other=>counts.other_unsupported_files+=1,
                        }
                    }
                    _=>counts.unreviewed_entries+=1,
                }
            }
        }
        self.verify_support_skill(&relative,skill_revision)?;
        let fresh=File::from(self.open_relative_directory(&relative,false)?);
        refuse_catalog(&fresh)?;
        let a=root.metadata()?;let b=fresh.metadata()?;
        if (a.dev(),a.ino())!=(b.dev(),b.ino()){return Err(refusal());}
        let status=if counts.needs_review() || !fields.is_empty() {"needs_owner_review"}else{"text_candidate_unverified"};
        Ok(serde_json::json!({
            "status":status,"markdown":"local_private_skill_present",
            "declared_requirement_fields":fields,
            "artifact_counts":counts.report(),
            "advisory_lint":lint,
            "limitations":["Metadata snapshot only, not a compatibility verdict",
                "No linked file content, environment, installed commands, plugins or execution inspected",
                "Text candidates require explicit reviewed content checks; unreviewed entries and declarations require owner review"],
        }))
    }

    pub(super) async fn supporting_list(
        &self,
        skill: &Skill,
        skill_revision: &str,
    ) -> Result<Vec<String>, SkillError> {
        let (relative, root, device) = self.support_root(skill, skill_revision).await?;
        let mut stack = Vec::new();
        for name in ["references", "templates"] {
            // Missing/unsafe branches never expose names.
            if let Ok(Some(dir)) = child_dir(&root, name, device) {
                stack.push((name.to_owned(), dir, 1usize));
            }
        }
        let mut names = Vec::new();
        let mut visited = 0;
        while let Some((prefix, dir, depth)) = stack.pop() {
            let mut iterator = rfs::Dir::read_from(&dir).map_err(|_| refusal())?;
            while let Some(entry) = iterator.read() {
                visited += 1;
                if visited > MAX_VISITS {
                    return Err(refusal());
                }
                let entry = entry.map_err(|_| refusal())?;
                let Ok(name) = entry.file_name().to_str() else {
                    continue;
                };
                if !safe_component(name) {
                    continue;
                }
                let path = format!("{prefix}/{name}");
                let meta =
                    rfs::statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| refusal())?;
                #[allow(clippy::unnecessary_cast)]
                if meta.st_uid != rustix::process::geteuid().as_raw()
                    || meta.st_dev as u64 != device
                    || meta.st_mode & 0o077 != 0
                {
                    continue;
                }
                match FileType::from_raw_mode(meta.st_mode) {
                    FileType::Directory if depth + 1 < MAX_DEPTH => {
                        if let Ok(Some(child)) = child_dir(&dir, name, device) {
                            stack.push((path, child, depth + 1));
                        }
                    }
                    FileType::RegularFile
                        if meta.st_nlink == 1
                            && meta.st_size >= 0
                            && (meta.st_size as u64) <= MAX_TEXT as u64
                            && safe_path(&path) =>
                    {
                        if names.len() >= MAX_FILES {
                            return Err(refusal());
                        }
                        names.push(path);
                    }
                    _ => {}
                }
            }
        }
        self.verify_support_skill(&relative, skill_revision)?;
        names.sort_unstable();
        Ok(names)
    }
    pub(super) async fn supporting_read(
        &self,
        skill: &Skill,
        skill_revision: &str,
        path: &str,
    ) -> Result<SupportingText, SkillError> {
        if !safe_path(path) {
            return Err(refusal());
        }
        let (relative, root, device) = self.support_root(skill, skill_revision).await?;
        let (parent, name) = self.support_parent(root, path, device)?;
        let bytes = read_text(&parent, &name, device)?;
        let content = std::str::from_utf8(&bytes).map_err(|_| refusal())?;
        if !content_ok(content) {
            return Err(refusal());
        }
        self.verify_support_skill(&relative, skill_revision)?;
        Ok(SupportingText {
            path: path.to_owned(),
            content: content.to_owned(),
            revision: revision(skill_revision, path, &bytes),
        })
    }
    fn absent_snapshot(
        root: &File, parent: &File, name: &str, skill_revision: &str, path: &str,
    ) -> Result<String, SkillError> {
        match rfs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
            Err(rustix::io::Errno::NOENT) => (),
            _ => return Err(refusal()),
        }
        let root = root.metadata()?;
        let parent = parent.metadata()?;
        // Parent change (even create/remove) invalidates absence evidence.
        let stamp = format!("{}/{}/{}/{}/{}/{}/{}", root.dev(), root.ino(), parent.dev(),
            parent.ino(), parent.ctime(), parent.ctime_nsec(), parent.mtime_nsec());
        Ok(revision(skill_revision, path, stamp.as_bytes()))
    }
    pub(super) async fn supporting_absence(
        &self, skill: &Skill, skill_revision: &str, path: &str,
    ) -> Result<String, SkillError> {
        if self.supporting_list(skill,skill_revision).await?.len() >= MAX_FILES { return Err(refusal()); }
        let (relative, root, device) = self.support_root(skill, skill_revision).await?;
        let (parent, name) = self.support_parent(root.try_clone()?, path, device)?;
        let snapshot = Self::absent_snapshot(&root,&parent,&name,skill_revision,path)?;
        self.verify_support_skill(&relative, skill_revision)?;
        Ok(snapshot)
    }
    pub(super) async fn supporting_create(
        &self, skill: &Skill, skill_revision: &str, path: &str, snapshot: &str, content: &str,
    ) -> Result<(), SkillError> {
        use std::io::Write;
        if !safe_path(path) || !content_ok(content) { return Err(refusal()); }
        if self.supporting_list(skill,skill_revision).await?.len() >= MAX_FILES { return Err(refusal()); }
        let (relative, root, device) = self.support_root(skill, skill_revision).await?;
        let (parent, name) = self.support_parent(root.try_clone()?, path, device)?;
        if Self::absent_snapshot(&root,&parent,&name,skill_revision,path)? != snapshot {
            return Err(refusal());
        }
        let parent_meta = parent.metadata()?;
        let root_meta = root.metadata()?;
        // No path-based directory creation; hold the reviewed directory fd.
        let temp = format!(".support-create-{}",uuid::Uuid::new_v4());
        let mut file = File::from(rfs::openat(&parent,temp.as_str(),
            OFlags::WRONLY|OFlags::CREATE|OFlags::EXCL|OFlags::NOFOLLOW|OFlags::CLOEXEC,
            Mode::RUSR|Mode::WUSR).map_err(|_|refusal())?);
        let result = (|| -> Result<(), SkillError> {
            let m = file.metadata()?;
            if !m.is_file() || m.nlink()!=1 || m.uid()!=rustix::process::geteuid().as_raw() || m.mode()&0o777 != 0o600 {
                return Err(refusal());
            }
            file.write_all(content.as_bytes())?;
            file.sync_all()?;
            self.verify_support_skill(&relative, skill_revision)?;
            let fresh_root=File::from(self.open_relative_directory(&relative,false)?);
            refuse_catalog(&fresh_root)?;
            let m=fresh_root.metadata()?;
            if (m.dev(),m.ino())!=(root_meta.dev(),root_meta.ino()) {return Err(refusal());}
            let (fresh_parent,fresh_name)=self.support_parent(fresh_root,path,device)?;
            let m=fresh_parent.metadata()?;
            if (m.dev(),m.ino())!=(parent_meta.dev(),parent_meta.ino()) || fresh_name!=name {return Err(refusal());}
            // No-clobber atomic publication from same private directory.
            rfs::linkat(&parent,temp.as_str(),&parent,name.as_str(),AtFlags::empty()).map_err(|_|refusal())?;
            Ok(())
        })();
        // Never unlink the requested destination, including on failure.
        rfs::unlinkat(&parent,temp.as_str(),AtFlags::empty()).map_err(|_|refusal())?;
        result?;
        parent.sync_all()?;
        Ok(())
    }
    #[cfg(any(target_os="linux",target_os="macos"))]
    fn quarantine_snapshot(
        profile:&File, root:&File, parent:&File, source:&rfs::Stat,
        skill_revision:&str,path:&str,bytes:&[u8],
    )->Result<String,SkillError>{
        let profile=profile.metadata()?;let root=root.metadata()?;let parent=parent.metadata()?;
        let stamp=format!("quarantine-v1/{}/{}/{}/{}/{}/{}/{}/{}/{}/{}/{}/{}/{:x}",
            profile.dev(),profile.ino(),root.dev(),root.ino(),parent.dev(),parent.ino(),
            source.st_dev,source.st_ino,source.st_mode,source.st_size,source.st_ctime,source.st_ctime_nsec,Sha256::digest(bytes));
        Ok(revision(skill_revision,path,stamp.as_bytes()))
    }

    #[cfg(any(target_os="linux",target_os="macos"))]
    fn same_source(a:&rfs::Stat,b:&rfs::Stat)->bool{
        a.st_dev==b.st_dev && a.st_ino==b.st_ino && b.st_nlink==1 &&
            a.st_mode==b.st_mode && a.st_uid==b.st_uid && a.st_size==b.st_size &&
            a.st_ctime==b.st_ctime && a.st_ctime_nsec==b.st_ctime_nsec
    }

    #[cfg(any(target_os="linux",target_os="macos"))]
    pub(super) async fn supporting_quarantine_review(
        &self,skill:&Skill,skill_revision:&str,path:&str,content_revision:&str,
    )->Result<String,SkillError>{
        let (relative,root,device)=self.support_root(skill,skill_revision).await?;
        let profile=File::from(self.open_relative_directory(Path::new(""),false)?);
        directory_ok(&profile,device)?;
        let (parent,name)=self.support_parent(root.try_clone()?,path,device)?;
        let source=rfs::statat(&parent,name.as_str(),AtFlags::SYMLINK_NOFOLLOW).map_err(|_|refusal())?;
        let bytes=read_text(&parent,&name,device)?;
        if !content_ok(std::str::from_utf8(&bytes).map_err(|_|refusal())?) || revision(skill_revision,path,&bytes)!=content_revision{return Err(refusal());}
        let current=rfs::statat(&parent,name.as_str(),AtFlags::SYMLINK_NOFOLLOW).map_err(|_|refusal())?;
        if !Self::same_source(&source,&current){return Err(refusal());}
        self.verify_support_skill(&relative,skill_revision)?;
        Self::quarantine_snapshot(&profile,&root,&parent,&source,skill_revision,path,&bytes)
    }

    /// Atomic reversible move, not unlink. Only platforms offering native
    /// no-clobber rename may perform the mutation. Same-UID hostile races
    /// cannot be excluded by path-based filesystem APIs; cooperating
    /// replacement writers hold the same stable lock.
    #[cfg(any(target_os="linux",target_os="macos"))]
    pub(super) async fn supporting_quarantine(
        &self, skill:&Skill, skill_revision:&str, path:&str, expected:&str,content_revision:&str,
    )->Result<String,SkillError>{
        use std::io::Write;
        if !safe_path(path) || expected.len()!=71 || !expected.starts_with("sha256:"){return Err(refusal());}
        let (relative,root,device)=self.support_root(skill,skill_revision).await?;
        let root_meta=root.metadata()?;
        let (parent,name)=self.support_parent(root.try_clone()?,path,device)?;
        let parent_meta=parent.metadata()?;
        // Same stable lock as the private-file CAS helper, no deletion.
        let lock=File::from(rfs::openat(&parent,".credential-write.lock",
            OFlags::RDWR|OFlags::CREATE|OFlags::NOFOLLOW|OFlags::NONBLOCK|OFlags::CLOEXEC,
            Mode::RUSR|Mode::WUSR).map_err(|_|refusal())?);
        let lm=lock.metadata()?;
        if !lm.is_file() || lm.nlink()!=1 || lm.dev()!=device || lm.uid()!=rustix::process::geteuid().as_raw() || lm.mode()&0o077!=0{return Err(refusal());}
        rfs::flock(&lock,rfs::FlockOperation::NonBlockingLockExclusive).map_err(|_|refusal())?;
        let _lock=ScopedPrivateLock(lock);
        // No waiting on locks or external calls; never weaken the lock on retry.
        let source=rfs::statat(&parent,name.as_str(),AtFlags::SYMLINK_NOFOLLOW).map_err(|_|refusal())?;
        let bytes=read_text(&parent,&name,device)?;
        if !content_ok(std::str::from_utf8(&bytes).map_err(|_|refusal())?) || revision(skill_revision,path,&bytes)!=content_revision{return Err(refusal());}
        // The archive is outside every skill body, so normal skill deletion
        // or discovery cannot expose or erase these recovery records.
        let archive_root=File::from(self.open_relative_directory(Path::new(""),false)?);
        directory_ok(&archive_root,device)?;
        let current=rfs::statat(&parent,name.as_str(),AtFlags::SYMLINK_NOFOLLOW).map_err(|_|refusal())?;
        if !Self::same_source(&source,&current) ||
            Self::quarantine_snapshot(&archive_root,&root,&parent,&source,skill_revision,path,&bytes)?!=expected{return Err(refusal());}
        const ARCHIVE:&str=".nero-supporting-quarantine";
        match rfs::mkdirat(&archive_root,ARCHIVE,Mode::RUSR|Mode::WUSR|Mode::XUSR){
            Ok(())|Err(rustix::io::Errno::EXIST)=>{},
            Err(_)=>return Err(refusal()),
        }
        let archive=child_dir(&archive_root,ARCHIVE,device)?.ok_or_else(refusal)?;
        let mut entries=rfs::Dir::read_from(&archive).map_err(|_|refusal())?;
        let mut count=0;
        while let Some(entry)=entries.read(){
            entry.map_err(|_|refusal())?;
            count+=1;
            if count>1024{return Err(refusal());}
        }
        let id=uuid::Uuid::new_v4().to_string();
        rfs::mkdirat(&archive,id.as_str(),Mode::RUSR|Mode::WUSR|Mode::XUSR).map_err(|_|refusal())?;
        let entry=child_dir(&archive,&id,device)?.ok_or_else(refusal)?;
        let relative=relative.to_str().ok_or_else(refusal)?;
        // Persist enough recovery evidence before touching the source. The
        // receipt is a prepared intent; presence of payload proves the move.
        // It never contains the file contents or an absolute host path.
        let receipt=serde_json::to_vec(&serde_json::json!({
            "format":1,"state":"prepared","id":id,"skill":relative,"file_path":path,
            "expected_revision":expected,"skill_revision":skill_revision,
            "content_sha256":format!("{:x}",Sha256::digest(&bytes)),
            "source_device":device,"source_inode":source.st_ino,
            "source_parent_inode":parent_meta.ino(),"created_at":chrono::Utc::now().to_rfc3339(),
        })).map_err(|_|refusal())?;
        let mut receipt_file=File::from(rfs::openat(&entry,"receipt.json",
            OFlags::WRONLY|OFlags::CREATE|OFlags::EXCL|OFlags::NOFOLLOW|OFlags::CLOEXEC,
            Mode::RUSR|Mode::WUSR).map_err(|_|refusal())?);
        if receipt_file.metadata()?.mode()&0o777!=0o600{return Err(refusal());}
        receipt_file.write_all(&receipt)?;
        receipt_file.sync_all()?;
        entry.sync_all()?;
        archive.sync_all()?;
        archive_root.sync_all()?;
        self.verify_support_skill(Path::new(relative),skill_revision)?;
        let fresh=File::from(self.open_relative_directory(Path::new(relative),false)?);
        refuse_catalog(&fresh)?;
        let m=fresh.metadata()?;
        if (m.dev(),m.ino())!=(root_meta.dev(),root_meta.ino()){return Err(refusal());}
        let (fresh_parent,fresh_name)=self.support_parent(fresh,path,device)?;
        let m=fresh_parent.metadata()?;
        if (m.dev(),m.ino())!=(parent_meta.dev(),parent_meta.ino()) || fresh_name!=name{return Err(refusal());}
        if read_text(&fresh_parent,&name,device)?!=bytes{return Err(refusal());}
        let current=rfs::statat(&fresh_parent,name.as_str(),AtFlags::SYMLINK_NOFOLLOW).map_err(|_|refusal())?;
        if !Self::same_source(&source,&current){return Err(refusal());}
        // Do not move into a detached/changed archive path.
        let fresh_archive_root=File::from(self.open_relative_directory(Path::new(""),false)?);
        let fresh_archive=child_dir(&fresh_archive_root,ARCHIVE,device)?.ok_or_else(refusal)?;
        let fresh_entry=child_dir(&fresh_archive,&id,device)?.ok_or_else(refusal)?;
        for (a,b) in [(&archive_root,&fresh_archive_root),(&archive,&fresh_archive),(&entry,&fresh_entry)] {
            let a=a.metadata()?;let b=b.metadata()?;
            if (a.dev(),a.ino())!=(b.dev(),b.ino()){return Err(refusal());}
        }
        rfs::renameat_with(&parent,name.as_str(),&entry,"payload",rfs::RenameFlags::NOREPLACE).map_err(|_|refusal())?;
        // Even a crash/sync error leaves a prepared receipt and owned
        // payload; never delete either automatically. No permanent removal.
        entry.sync_all()?;
        parent.sync_all()?;
        Ok(id)
    }
    pub(super) async fn supporting_replace(
        &self,
        skill: &Skill,
        skill_revision: &str,
        path: &str,
        expected: &str,
        content: &str,
    ) -> Result<(), SkillError> {
        if !safe_path(path)
            || !content_ok(content)
            || expected.len() != 71
            || !expected.starts_with("sha256:")
        {
            return Err(refusal());
        }
        let (relative, root, device) = self.support_root(skill, skill_revision).await?;
        let root_meta = root.metadata()?;
        let root_identity = (root_meta.dev(), root_meta.ino());
        let (parent, name) = self.support_parent(root, path, device)?;
        let parent_meta = parent.metadata()?;
        let parent_identity = (parent_meta.dev(), parent_meta.ino());
        let original = read_text(&parent, &name, device)?;
        if revision(skill_revision, path, &original) != expected || original == content.as_bytes() {
            return Err(refusal());
        }
        let full = self.skills_dir.join(&relative).join(path);
        // Existing file only. The same private-file helper provides lock,
        // nofollow, single-link identity checks and atomic replace; never
        // overwrite unknown/current bytes, create a missing target or execute.
        nero_config::private_file::update_private_file(&full, |current| {
            let fail = || {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "Reviewed supporting text changed",
                )
            };
            let current = current.ok_or_else(fail)?;
            self.verify_support_skill(&relative, skill_revision)
                .map_err(|_| fail())?;
            let root = File::from(
                self.open_relative_directory(&relative, false)
                    .map_err(|_| fail())?,
            );
            refuse_catalog(&root).map_err(|_| fail())?;
            let m = root.metadata().map_err(|_| fail())?;
            if (m.dev(), m.ino()) != root_identity {
                return Err(fail());
            }
            let (current_parent, current_name) = self
                .support_parent(root, path, device)
                .map_err(|_| fail())?;
            let m = current_parent.metadata().map_err(|_| fail())?;
            if (m.dev(), m.ino()) != parent_identity
                || read_text(&current_parent, &current_name, device).map_err(|_| fail())?
                    != original
            {
                return Err(fail());
            }
            if current != original || revision(skill_revision, path, &current) != expected {
                return Err(fail());
            }
            Ok((Some(content.as_bytes().to_vec()), ()))
        })
        .map_err(|_| refusal())?;
        Ok(())
    }
}

#[cfg(all(test,any(target_os="linux",target_os="macos")))]
mod bundle_stage_tests{
    use super::*;
    #[test]
    fn stage_guard_preserves_replaced_names_and_foreign_inodes() {
        let tmp=tempfile::tempdir().unwrap();
        let root=tmp.path().canonicalize().unwrap().join("skills");
        nero_config::private_file::ensure_private_directory(&root).unwrap();
        let parent=File::open(&root).unwrap();
        let device=parent.metadata().unwrap().dev();
        for replace_dir in [false,true]{
            let name=format!(".text-import-{}",uuid::Uuid::new_v4());
            let path=root.join(&name);
            nero_config::private_file::ensure_private_directory(&path).unwrap();
            let file=path.join("SKILL.md");
            nero_config::private_file::write_private_file(&file,b"original").unwrap();
            let meta=std::fs::metadata(&file).unwrap();
            let guard=ImportStage{parent:&parent,name,device,dir:File::open(&path).unwrap(),
                document:Some((meta.dev(),meta.ino())),references:None,files:Vec::new(),published:false};
            if replace_dir{
                std::fs::rename(&path,root.join("detached-original")).unwrap();
                nero_config::private_file::ensure_private_directory(&path).unwrap();
            }else{
                std::fs::rename(&file,path.join("unrelated-preserved")).unwrap();
            }
            nero_config::private_file::write_private_file(&file,b"replacement").unwrap();
            drop(guard);
            assert_eq!(std::fs::read(&file).unwrap(),b"replacement");
            if replace_dir{
                assert_eq!(std::fs::read(root.join("detached-original/SKILL.md")).unwrap(),b"original");
            }else{
                assert_eq!(std::fs::read(path.join("unrelated-preserved")).unwrap(),b"original");
            }
        }
    }

    #[tokio::test]
    async fn dropping_import_future_cleans_only_owned_single_and_bundle_stages() {
        let tmp=tempfile::tempdir().unwrap();
        let root=tmp.path().canonicalize().unwrap().join("skills");
        nero_config::private_file::ensure_private_directory(&root).unwrap();
        let store=FileSkillStore::new(root.clone());
        let unrelated=root.join(".text-import-unrelated");
        nero_config::private_file::ensure_private_directory(&unrelated).unwrap();
        nero_config::private_file::write_private_file(&unrelated.join("SKILL.md"),b"owner sentinel").unwrap();
        for bundle in [false,true]{
            let raw=if bundle{"---\nname: example\ndescription: Local text guide.\n---\nSee `references/one.md`."}else{"---\nname: example\ndescription: Local text guide.\n---\n# Guide"};
            let refs=if bundle{vec![("references/one.md".into(),"# First".into())]}else{vec![]};
            let skill=if bundle{crate::text_import::bundle_candidate("example",raw,&refs).unwrap()}else{crate::text_import::candidate("example",raw).unwrap()};
            let (_,_,_,_,proof)=store.import_destination(&skill,raw,&refs).await.unwrap();
            let (reached,wait)=tokio::sync::oneshot::channel();
            let mut pending=Box::pin(store.publish_import(&skill,raw,&refs,&proof,|_|Ok(()),async{
                reached.send(()).unwrap();
                std::future::pending::<()>().await;
            }));
            tokio::select!{
                result=&mut pending=>panic!("unexpected import result: {result:?}"),
                signal=wait=>signal.unwrap(),
            }
            let staged:Vec<_>=std::fs::read_dir(&root).unwrap().filter_map(|e|{
                let p=e.unwrap().path();
                (p!=unrelated && p.file_name().unwrap().to_string_lossy().starts_with(".text-import-")).then_some(p)
            }).collect();
            assert_eq!(staged.len(),1);
            assert_eq!(std::fs::read(staged[0].join("SKILL.md")).unwrap(),raw.as_bytes());
            if bundle{assert_eq!(std::fs::read(staged[0].join("references/one.md")).unwrap(),b"# First");}
            drop(pending);
            assert!(!staged[0].exists());
            assert!(!root.join("example").exists());
            assert_eq!(std::fs::read(unrelated.join("SKILL.md")).unwrap(),b"owner sentinel");
            let (_,_,_,_,proof)=store.import_destination(&skill,raw,&refs).await.unwrap();
            store.publish_import(&skill,raw,&refs,&proof,|_|Ok(()),std::future::ready(())).await.unwrap();
            assert_eq!(std::fs::read(root.join("example/SKILL.md")).unwrap(),raw.as_bytes());
            // Remove only this test's published fixture to exercise the other variant.
            std::fs::remove_dir_all(root.join("example")).unwrap();
        }
    }

    const SINGLE_RAW:&str="---\nname: example\ndescription: Local text guide.\n---\n# Guide\n- Reviewed step.";
    fn private_fixture()->(tempfile::TempDir,PathBuf,FileSkillStore,Skill){
        use std::os::unix::fs::PermissionsExt;
        let tmp=tempfile::tempdir().unwrap();
        std::fs::set_permissions(tmp.path(),std::fs::Permissions::from_mode(0o700)).unwrap();
        let root=tmp.path().canonicalize().unwrap().join("skills");
        nero_config::private_file::ensure_private_directory(&root).unwrap();
        let store=FileSkillStore::new(root.clone());
        let skill=crate::text_import::candidate("example",SINGLE_RAW).unwrap();
        (tmp,root,store,skill)
    }
    fn pending_dirs(root:&Path)->Vec<PathBuf>{
        std::fs::read_dir(root).unwrap().filter_map(|e|{
            let p=e.unwrap().path();
            p.file_name().unwrap().to_string_lossy().starts_with(".text-import-").then_some(p)
        }).collect()
    }

    #[tokio::test]
    async fn guarded_text_import_final_owner_refusal_does_not_publish(){
        use std::sync::atomic::{AtomicUsize,Ordering};
        let (_tmp,root,store,skill)=private_fixture();
        let proof=store.review_import_destination(&skill,SINGLE_RAW).await.unwrap();
        assert!(!root.join("example").exists());
        assert!(matches!(store.publish_text_import_guarded(&skill,SINGLE_RAW,&proof,||false).await,TextImportPublication::NotPublished(_)));
        assert!(!root.join(".text-import.lock").exists());
        let calls=AtomicUsize::new(0);
        // An initially current owner loses authority at the actual final
        // publication boundary, after stage fsync and final exact checks.
        let result=store.publish_text_import_guarded(&skill,SINGLE_RAW,&proof,||calls.fetch_add(1,Ordering::SeqCst)==0).await;
        assert!(matches!(result,TextImportPublication::NotPublished(_)));
        assert_eq!(calls.load(Ordering::SeqCst),2);
        assert!(!root.join("example").exists());
        assert!(pending_dirs(&root).is_empty());
        let proof=store.review_import_destination(&skill,SINGLE_RAW).await.unwrap();
        assert!(matches!(store.publish_text_import_guarded(&skill,SINGLE_RAW,&proof,||true).await,TextImportPublication::Saved));
        assert_eq!(std::fs::read(root.join("example/SKILL.md")).unwrap(),SINGLE_RAW.as_bytes());
        assert!(matches!(store.publish_text_import_guarded(&skill,SINGLE_RAW,&proof,||true).await,TextImportPublication::NotPublished(_)));
    }

    #[tokio::test]
    async fn strict_create_rechecks_late_category_collision_and_uncertain_sync(){
        let (_tmp,root,store,skill)=private_fixture();
        let scope=StrictCreateRoot::capture(root.parent().unwrap()).unwrap();
        let proof=store.review_strict_create(&scope,&skill,SINGLE_RAW).unwrap();
        let alias=root.join("category/EXAMPLE");
        let outcome=store.publish_import_guarded_inner(&skill,SINGLE_RAW,&[],&proof,|_|Ok(()),async{
            nero_config::private_file::ensure_private_directory(&alias).unwrap();
            nero_config::private_file::write_private_file(&alias.join("SKILL.md"),b"existing fixture").unwrap();
        },||true,|parent|parent.sync_all().map_err(Into::into),Some(&scope),None).await;
        assert!(matches!(outcome,TextImportPublication::NotPublished(_)));
        assert!(!root.join("example").exists());assert!(pending_dirs(&root).is_empty());
        assert_eq!(std::fs::read(alias.join("SKILL.md")).unwrap(),b"existing fixture");
        // Use a separate pristine root for an actual observed rename with
        // synthetic post-rename parent sync refusal. Never roll back.
        let (_tmp,root,store,skill)=private_fixture();
        let scope=StrictCreateRoot::capture(root.parent().unwrap()).unwrap();
        let proof=store.review_strict_create(&scope,&skill,SINGLE_RAW).unwrap();
        let outcome=store.publish_import_guarded_inner(&skill,SINGLE_RAW,&[],&proof,|_|Ok(()),std::future::ready(()),
            ||true,|_|Err(refusal()),Some(&scope),None).await;
        assert!(matches!(outcome,TextImportPublication::PublishedUncertain));
        assert_eq!(std::fs::read(root.join("example/SKILL.md")).unwrap(),SINGLE_RAW.as_bytes());
        assert!(pending_dirs(&root).is_empty());
    }

    #[tokio::test]
    async fn single_text_import_refuses_extra_symlink_or_same_byte_replacement_and_preserves_foreign(){
        use std::os::unix::fs::symlink;
        for mode in 0..3{
            let (_tmp,root,store,skill)=private_fixture();
            let proof=store.review_import_destination(&skill,SINGLE_RAW).await.unwrap();
            let outside=root.join("owner-sentinel.txt");
            nero_config::private_file::write_private_file(&outside,b"owner sentinel").unwrap();
            // Re-review after authoring unrelated fixture metadata.
            assert!(!proof.is_empty());
            let proof=store.review_import_destination(&skill,SINGLE_RAW).await.unwrap();
            let result=store.publish_import_guarded(&skill,SINGLE_RAW,&[],&proof,|_|Ok(()),async{
                let stages=pending_dirs(&root);assert_eq!(stages.len(),1);
                let stage=&stages[0];
                match mode{
                    0=>nero_config::private_file::write_private_file(&stage.join("unexpected"),b"unknown content").unwrap(),
                    1=>symlink(&outside,stage.join("unexpected")).unwrap(),
                    _=>{
                        std::fs::rename(stage.join("SKILL.md"),stage.join("owner-kept-original")).unwrap();
                        nero_config::private_file::write_private_file(&stage.join("SKILL.md"),SINGLE_RAW.as_bytes()).unwrap();
                    }
                }
            },||true,|p|p.sync_all().map_err(Into::into)).await;
            assert!(matches!(result,TextImportPublication::NotPublished(_)));
            assert!(!root.join("example").exists());
            let staged=pending_dirs(&root);assert_eq!(staged.len(),1,"unknown fixture content quarantined");
            assert_eq!(std::fs::read(&outside).unwrap(),b"owner sentinel");
            match mode{
                0=>assert_eq!(std::fs::read(staged[0].join("unexpected")).unwrap(),b"unknown content"),
                1=>assert!(std::fs::symlink_metadata(staged[0].join("unexpected")).unwrap().file_type().is_symlink()),
                _=>{
                    assert_eq!(std::fs::read(staged[0].join("owner-kept-original")).unwrap(),SINGLE_RAW.as_bytes());
                    assert_eq!(std::fs::read(staged[0].join("SKILL.md")).unwrap(),SINGLE_RAW.as_bytes());
                }
            }
        }
    }

    #[tokio::test]
    async fn guarded_text_import_prepublication_collision_is_not_published(){
        let (_tmp,root,store,skill)=private_fixture();
        let proof=store.review_import_destination(&skill,SINGLE_RAW).await.unwrap();
        let result=store.publish_import_guarded(&skill,SINGLE_RAW,&[],&proof,|_|Ok(()),async{
            // Even an empty destination is foreign; do not adopt/replace it.
            nero_config::private_file::ensure_private_directory(&root.join("example")).unwrap();
        },||true,|p|p.sync_all().map_err(Into::into)).await;
        assert!(matches!(result,TextImportPublication::NotPublished(_)));
        assert!(root.join("example").is_dir()&&!root.join("example/SKILL.md").exists());
        assert!(pending_dirs(&root).is_empty());
    }

    #[tokio::test]
    async fn guarded_text_import_observed_rename_then_sync_or_identity_failure_is_uncertain(){
        for replace in [false,true]{
            let (_tmp,root,store,skill)=private_fixture();
            let proof=store.review_import_destination(&skill,SINGLE_RAW).await.unwrap();
            let result=store.publish_import_guarded(&skill,SINGLE_RAW,&[],&proof,|_|Ok(()),std::future::ready(()),||true,|p|{
                let path=root.join("example/SKILL.md");
                // This seam is after actual NOREPLACE rename; prove final
                // file already exists, then fail durability or replace.
                assert_eq!(std::fs::read(&path).unwrap(),SINGLE_RAW.as_bytes());
                if !replace{return Err(refusal());}
                std::fs::rename(&path,root.join("kept-original.md")).unwrap();
                nero_config::private_file::write_private_file(&path,SINGLE_RAW.as_bytes()).unwrap();
                p.sync_all().map_err(Into::into)
            }).await;
            assert!(matches!(result,TextImportPublication::PublishedUncertain));
            assert_eq!(std::fs::read(root.join("example/SKILL.md")).unwrap(),SINGLE_RAW.as_bytes());
            assert!(pending_dirs(&root).is_empty());
            assert!(store.review_import_destination(&skill,SINGLE_RAW).await.is_err());
        }
        assert!(TextImportPublication::PublishedUncertain.into_legacy_result().is_err());
    }

    #[tokio::test]
    async fn bundle_stage_rolls_back_after_first_reference_without_publishing(){
        let tmp=tempfile::tempdir().unwrap();
        let root=tmp.path().canonicalize().unwrap().join("skills");
        nero_config::private_file::ensure_private_directory(&root).unwrap();
        let store=FileSkillStore::new(root.clone());
        let unrelated=root.join("sentinel.txt");
        nero_config::private_file::write_private_file(&unrelated,b"owner sentinel").unwrap();
        let raw="---\nname: bundle\ndescription: Local text guide.\n---\n# Guide\nSee `references/one.md` and `references/two.txt`.";
        let refs=vec![("references/one.md".into(),"# First".into()),("references/two.txt".into(),"Second text".into())];
        let skill=crate::text_import::bundle_candidate("bundle",raw,&refs).unwrap();
        let proof=store.review_bundle_destination(&skill,raw,&refs).await.unwrap();
        let result=store.publish_import(&skill,raw,&refs,&proof,|i|{
            if i==0{Err(refusal())}else{Ok(())}
        },std::future::ready(())).await;
        assert!(result.is_err());
        assert!(!root.join("bundle").exists());
        assert!(!std::fs::read_dir(&root).unwrap().any(|e|e.unwrap().file_name().to_string_lossy().starts_with(".text-import-")));
        assert_eq!(std::fs::read(&unrelated).unwrap(),b"owner sentinel");
        let proof=store.review_bundle_destination(&skill,raw,&refs).await.unwrap();
        store.publish_bundle_import(&skill,raw,&refs,&proof).await.unwrap();
        assert_eq!(std::fs::read(root.join("bundle/SKILL.md")).unwrap(),raw.as_bytes());
        assert_eq!(std::fs::read(root.join("bundle/references/one.md")).unwrap(),b"# First");
        assert_eq!(std::fs::read(root.join("bundle/references/two.txt")).unwrap(),b"Second text");
        assert!(store.publish_bundle_import(&skill,raw,&refs,&proof).await.is_err());
        assert_eq!(std::fs::read(&unrelated).unwrap(),b"owner sentinel");
    }
}
