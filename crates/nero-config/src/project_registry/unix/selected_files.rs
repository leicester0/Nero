//! Held exact owner-selected two/three file read scope. Metadata-only
//! preparation and consumption; no inventory, directory enumeration, path
//! discovery, ambient file authority or mutation. One-use local read tokens
//! are distinct from the later literal model-relay approval.
use super::*;
use sha2::{Digest,Sha256};
use std::{collections::{HashMap,HashSet},sync::{Arc,atomic::AtomicBool},time::{Duration,Instant}};
use rustix::fs::{AtFlags,FileType};

pub const MAX_SELECTED_PROJECT_FILE_BYTES:u64=16*1024;
pub const MAX_SELECTED_PROJECT_FILES_BYTES:u64=32*1024;
const TTL:Duration=Duration::from_secs(120);
const ARTIFACT_TTL:Duration=Duration::from_secs(60);

#[derive(Clone,Debug,PartialEq,Eq)]
pub struct SelectedProjectFileMetadata{path:String,bytes:u64}
impl SelectedProjectFileMetadata{
    pub fn path(&self)->&str{&self.path}
    pub fn bytes(&self)->u64{self.bytes}
}
#[derive(Clone,PartialEq,Eq)]
struct Stamp{
    identity:Identity,mode:u32,links:u64,len:u64,mtime:(i64,i64),ctime:(i64,i64),
}
impl Stamp{
    fn from_metadata(m:&std::fs::Metadata)->Self{
        Self{identity:identity(m),mode:m.mode(),links:m.nlink(),len:m.len(),mtime:(m.mtime(),m.mtime_nsec()),ctime:(m.ctime(),m.ctime_nsec())}
    }
    #[allow(clippy::unnecessary_cast)]
    fn from_stat(s:&fs::Stat)->Result<Self,ProjectError>{
        Ok(Self{identity:Identity{device:s.st_dev as u64,inode:s.st_ino as u64,owner:s.st_uid},mode:s.st_mode as u32,
            links:s.st_nlink as u64,len:u64::try_from(s.st_size).map_err(|_|ProjectError::Invalid)?,
            mtime:(s.st_mtime as i64,s.st_mtime_nsec as i64),ctime:(s.st_ctime as i64,s.st_ctime_nsec as i64)})
    }
    fn of(f:&File)->Result<Self,ProjectError>{
        f.metadata().map(|m|Self::from_metadata(&m)).map_err(|_|ProjectError::Unavailable)
    }
}
#[derive(PartialEq,Eq)]
struct ChosenPath{meta:SelectedProjectFileMetadata,ancestors:Vec<Stamp>,leaf:Stamp}
struct Proof{
    home:PathBuf,profile:Identity,registry:Stamp,project:Record,root:Stamp,
    paths:Vec<ChosenPath>,metadata:Vec<SelectedProjectFileMetadata>,expires:Instant,cancelled:AtomicBool,
}
/// Owner sees only exact names, sizes and registered project. This value
/// is not serializable or cloneable and contains no file contents.
pub struct ProjectFileSelectionReview{proof:Arc<Proof>}
/// Consuming scope approval permits preparing at most one local read for
/// each explicit path. It does not authorize a model transfer.
pub struct ProjectFileSelection{proof:Arc<Proof>,remaining:HashSet<usize>}
/// One-use exact local read permit, never cloneable or serializable.
pub struct SelectedProjectFileReview{proof:Arc<Proof>,index:usize,expires:Instant}
/// Captured literal data for separate owner relay review. No other data
/// read, provider request, mutation or execution follows automatically.
pub struct ReviewedSelectedProjectText{
    proof:Arc<Proof>,index:usize,expires:Instant,text:String,revision:String,
}
impl ProjectFileSelectionReview{
    pub fn project_id(&self)->&str{&self.proof.project.id}
    pub fn folder(&self)->&Path{&self.proof.project.path}
    pub fn files(&self)->&[SelectedProjectFileMetadata]{&self.proof.metadata}
    pub fn expires(&self)->Instant{self.proof.expires}
}
impl ProjectFileSelection{
    pub fn files(&self)->&[SelectedProjectFileMetadata]{&self.proof.metadata}
    pub fn remaining(&self)->usize{self.remaining.len()}
    pub fn cancel(&mut self){self.proof.cancelled.store(true,Ordering::Release);self.remaining.clear();}
}
impl Drop for ProjectFileSelection{fn drop(&mut self){self.cancel();}}
impl SelectedProjectFileReview{
    pub fn path(&self)->&str{self.proof.metadata[self.index].path()}
    pub fn bytes(&self)->u64{self.proof.metadata[self.index].bytes()}
}
impl ReviewedSelectedProjectText{
    pub fn path(&self)->&str{self.proof.metadata[self.index].path()}
    pub fn text(&self)->&str{&self.text}
    pub fn revision(&self)->&str{&self.revision}
}
fn path_ok(path:&str)->bool{
    !path.is_empty()&&path.len()<=384&&(1..=3).contains(&path.split('/').count())
        &&path.split('/').all(|c|!c.is_empty()&&c.len()<=128&&!c.starts_with('.')&&!c.ends_with('.')
            &&c.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'_'|b'-'|b'.')))
        &&container_plan::valid_text_path(Path::new(path))
        &&safe_reviewed_conversation_text(path)
}
fn registry_record(store:&ProjectStore,id:&str)->Result<(Record,Stamp),ProjectError>{
    if !valid_id(id){return Err(ProjectError::Invalid);}
    let profile=store.directory()?;
    let pm=profile.metadata().map_err(|_|ProjectError::Unavailable)?;
    if pm.mode()&0o077!=0{return Err(ProjectError::Conflict);}
    let file=open_regular(&profile,FILE,OFlags::RDONLY,store.profile.owner)?.ok_or(ProjectError::NotFound)?;
    let before=Stamp::of(&file)?;
    if before.identity.device!=store.profile.device||before.len>MAX_BYTES{return Err(ProjectError::Conflict);}
    let data=store.read(&profile)?;
    let current_profile=store.directory()?;
    let current=open_regular(&current_profile,FILE,OFlags::RDONLY,store.profile.owner)?.ok_or(ProjectError::Conflict)?;
    if Stamp::of(&file)?!=before||Stamp::of(&current)?!=before{return Err(ProjectError::Conflict);}
    let record=data.projects.into_iter().find(|p|p.id==id).ok_or(ProjectError::NotFound)?;
    if store.validate_project(&record.path)?!=record.identity{return Err(ProjectError::Conflict);}
    Ok((record,before))
}
fn directory_checked(dir:&File,root:Identity)->Result<Stamp,ProjectError>{
    let m=dir.metadata().map_err(|_|ProjectError::Unavailable)?;
    let s=Stamp::from_metadata(&m);
    if !m.is_dir()||s.identity.device!=root.device||s.identity.owner!=root.owner||s.mode&0o022!=0{
        return Err(ProjectError::Conflict);
    }
    Ok(s)
}
fn capture_leaf(root:&File,identity:Identity,path:&str)->Result<(File,ChosenPath),ProjectError>{
    if !path_ok(path){return Err(ProjectError::Invalid);}
    let parts:Vec<_>=path.split('/').collect();
    let mut dir=root.try_clone().map_err(|_|ProjectError::Unavailable)?;
    let mut ancestors=Vec::new();
    let flags=OFlags::RDONLY|OFlags::DIRECTORY|OFlags::NOFOLLOW|OFlags::CLOEXEC;
    for part in &parts[..parts.len()-1]{
        let child=File::from(fs::openat(&dir,*part,flags,Mode::empty()).map_err(|_|ProjectError::Conflict)?);
        let actual=directory_checked(&child,identity)?;
        let named=fs::statat(&dir,*part,AtFlags::SYMLINK_NOFOLLOW).map_err(|_|ProjectError::Conflict)?;
        if actual!=Stamp::from_stat(&named)?{return Err(ProjectError::Conflict);}
        ancestors.push(actual);dir=child;
    }
    let named=fs::statat(&dir,parts[parts.len()-1],AtFlags::SYMLINK_NOFOLLOW).map_err(|_|ProjectError::Conflict)?;
    let leaf=Stamp::from_stat(&named)?;
    if FileType::from_raw_mode(named.st_mode)!=FileType::RegularFile||leaf.identity.device!=identity.device
        ||leaf.identity.owner!=identity.owner||leaf.mode&0o022!=0||leaf.links!=1||leaf.len>MAX_SELECTED_PROJECT_FILE_BYTES{
        return Err(ProjectError::Invalid);
    }
    Ok((dir,ChosenPath{meta:SelectedProjectFileMetadata{path:path.into(),bytes:leaf.len},ancestors,leaf}))
}
fn captures(root:&File,identity:Identity,paths:&[String])->Result<Vec<ChosenPath>,ProjectError>{
    if !(2..=3).contains(&paths.len()){return Err(ProjectError::Invalid);}
    let mut names=HashSet::new();let mut leaves=HashSet::new();
    let mut by_identity=HashMap::new();let mut by_folded=HashMap::new();
    let mut total=0u64;let mut chosen=Vec::new();
    for path in paths{
        if !path_ok(path)||!names.insert(path.to_ascii_lowercase()){return Err(ProjectError::Invalid);}
        let (_,c)=capture_leaf(root,identity,path)?;
        let key=(c.leaf.identity.device,c.leaf.identity.inode);
        if !leaves.insert(key){return Err(ProjectError::Invalid);}
        let mut prefix=String::new();
        for (part,ancestor) in path.split('/').zip(&c.ancestors){
            if !prefix.is_empty(){prefix.push('/');}prefix.push_str(part);
            let k=(ancestor.identity.device,ancestor.identity.inode);
            // Explicit selected paths cannot traverse one physical directory
            // via different aliases or spell one case-folded prefix differently.
            if by_identity.insert(k,prefix.clone()).is_some_and(|previous|previous!=prefix)
                ||by_folded.insert(prefix.to_ascii_lowercase(),prefix.clone()).is_some_and(|previous|previous!=prefix){
                return Err(ProjectError::Invalid);
            }
        }
        total=total.checked_add(c.leaf.len).ok_or(ProjectError::Invalid)?;
        if total>MAX_SELECTED_PROJECT_FILES_BYTES{return Err(ProjectError::Invalid);}
        chosen.push(c);
    }
    Ok(chosen)
}
impl Proof{
    fn current(&self,store:&ProjectStore)->Result<File,ProjectError>{
        if self.cancelled.load(Ordering::Acquire)||self.home!=store.home||self.profile!=store.profile||Instant::now()>=self.expires{return Err(ProjectError::Conflict);}
        let (project,registry)=registry_record(store,&self.project.id)?;
        if project!=self.project||registry!=self.registry{return Err(ProjectError::Conflict);}
        let dir=open_dir(&project.path)?;
        if directory_checked(&dir,project.identity)?!=self.root{return Err(ProjectError::Conflict);}
        let paths=self.metadata.iter().map(|m|m.path.clone()).collect::<Vec<_>>();
        if captures(&dir,project.identity,&paths)?!=self.paths{return Err(ProjectError::Conflict);}
        // Repeat exact named root and selected stamps after the descriptor
        // traversal. A noncooperating same-owner race isn't globally locked.
        let (again,stamp)=registry_record(store,&self.project.id)?;
        let fresh=open_dir(&again.path)?;
        if again!=project||stamp!=registry||directory_checked(&dir,project.identity)?!=self.root
            ||directory_checked(&fresh,project.identity)?!=self.root
            ||captures(&fresh,project.identity,&paths)?!=self.paths||self.cancelled.load(Ordering::Acquire)||Instant::now()>=self.expires{
            return Err(ProjectError::Conflict);
        }
        Ok(fresh)
    }
    fn read_exact(&self,store:&ProjectStore,index:usize,expires:Instant)->Result<String,ProjectError>{
        if Instant::now()>=expires{return Err(ProjectError::Conflict);}
        let chosen=self.paths.get(index).ok_or(ProjectError::Invalid)?;
        let root=self.current(store)?;
        let (dir,actual)=capture_leaf(&root,self.project.identity,chosen.meta.path())?;
        if &actual!=chosen{return Err(ProjectError::Conflict);}
        let name=chosen.meta.path().rsplit('/').next().ok_or(ProjectError::Invalid)?;
        let mut file=File::from(fs::openat(&dir,name,OFlags::RDONLY|OFlags::NOFOLLOW|OFlags::NONBLOCK|OFlags::CLOEXEC,Mode::empty()).map_err(|_|ProjectError::Conflict)?);
        if Stamp::of(&file)?!=chosen.leaf{return Err(ProjectError::Conflict);}
        let mut bytes=Vec::new();
        (&mut file).take(chosen.leaf.len+1).read_to_end(&mut bytes).map_err(|_|ProjectError::Unavailable)?;
        if bytes.len() as u64!=chosen.leaf.len||Stamp::of(&file)?!=chosen.leaf{return Err(ProjectError::Conflict);}
        let fresh=self.current(store)?;
        let (parent,after)=capture_leaf(&fresh,self.project.identity,chosen.meta.path())?;
        let current=File::from(fs::openat(&parent,name,OFlags::RDONLY|OFlags::NOFOLLOW|OFlags::NONBLOCK|OFlags::CLOEXEC,Mode::empty()).map_err(|_|ProjectError::Conflict)?);
        if &after!=chosen||Stamp::of(&current)?!=chosen.leaf||Stamp::of(&file)?!=chosen.leaf||Instant::now()>=expires{return Err(ProjectError::Conflict);}
        container_plan::screen_text(&bytes)?;
        let text=String::from_utf8(bytes).map_err(|_|ProjectError::Invalid)?;
        if !safe_reviewed_conversation_text(&text)||text.chars().any(|c|matches!(c,'\u{200b}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}')){
            return Err(ProjectError::Invalid);
        }
        self.current(store)?;
        if Instant::now()>=expires{return Err(ProjectError::Conflict);}
        Ok(text)
    }
    fn revision(&self,index:usize,text:&str)->String{
        let chosen=&self.paths[index];let mut h=Sha256::new();
        for part in [self.home.as_os_str().as_encoded_bytes(),self.project.id.as_bytes(),self.project.path.as_os_str().as_encoded_bytes(),chosen.meta.path.as_bytes(),text.as_bytes()]{
            h.update((part.len() as u64).to_be_bytes());h.update(part);
        }
        for s in std::iter::once(&self.root).chain(&chosen.ancestors).chain(std::iter::once(&chosen.leaf)){
            for v in [s.identity.device,s.identity.inode,s.identity.owner as u64,s.mode as u64,s.links,s.len,s.mtime.0 as u64,s.mtime.1 as u64,s.ctime.0 as u64,s.ctime.1 as u64]{h.update(v.to_be_bytes());}
        }
        format!("sha256:{:x}",h.finalize())
    }
}
impl ProjectStore{
    /// No enumeration and no opening selected file bodies. Explicit names
    /// and sizes are metadata; exact root and all selected stamps are pinned.
    pub fn review_selected_project_files(&self,id:&str,paths:Vec<String>)->Result<ProjectFileSelectionReview,ProjectError>{
        let(project,registry)=registry_record(self,id)?;
        let dir=open_dir(&project.path)?;
        let root=directory_checked(&dir,project.identity)?;
        if root.identity!=project.identity{return Err(ProjectError::Conflict);}
        let captured=captures(&dir,project.identity,&paths)?;
        let metadata=captured.iter().map(|p|p.meta.clone()).collect();
        let proof=Arc::new(Proof{home:self.home.clone(),profile:self.profile,registry,project,root,paths:captured,metadata,expires:Instant::now()+TTL,cancelled:AtomicBool::new(false)});
        proof.current(self)?;
        Ok(ProjectFileSelectionReview{proof})
    }
    pub fn selected_project_files_review_current(&self,review:&ProjectFileSelectionReview)->bool{review.proof.current(self).is_ok()}
    pub fn approve_selected_project_files(&self,review:ProjectFileSelectionReview)->Result<ProjectFileSelection,ProjectError>{
        review.proof.current(self)?;
        let remaining=(0..review.proof.paths.len()).collect();
        Ok(ProjectFileSelection{proof:review.proof,remaining})
    }
    pub fn selected_project_files_current(&self,scope:&ProjectFileSelection)->bool{scope.proof.current(self).is_ok()}
    pub fn review_selected_project_file(&self,scope:&mut ProjectFileSelection,path:&str)->Result<SelectedProjectFileReview,ProjectError>{
        scope.proof.current(self)?;
        let index=scope.proof.metadata.iter().position(|m|m.path()==path).ok_or(ProjectError::Invalid)?;
        if !scope.remaining.remove(&index){return Err(ProjectError::Conflict);}
        // Never renew the outer scope deadline, even after an owner wait.
        let expires=scope.proof.expires.min(Instant::now()+ARTIFACT_TTL);
        Ok(SelectedProjectFileReview{proof:scope.proof.clone(),index,expires})
    }
    pub fn read_selected_project_artifact(&self,review:SelectedProjectFileReview)->Result<ReviewedSelectedProjectText,ProjectError>{
        let text=review.proof.read_exact(self,review.index,review.expires)?;
        let revision=review.proof.revision(review.index,&text);
        Ok(ReviewedSelectedProjectText{proof:review.proof,index:review.index,expires:review.expires,text,revision})
    }
    pub fn selected_project_artifact_exact_current(&self,artifact:&ReviewedSelectedProjectText)->bool{
        artifact.proof.read_exact(self,artifact.index,artifact.expires).is_ok_and(|text|text==artifact.text)
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    use std::os::unix::fs::{symlink,PermissionsExt};
    fn fixture()->(tempfile::TempDir,ProjectStore,PathBuf){
        let tmp=tempfile::tempdir().unwrap();let base=tmp.path().canonicalize().unwrap();
        let home=base.join("profile");let root=base.join("project");
        std::fs::create_dir(&home).unwrap();std::fs::set_permissions(&home,std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::create_dir(&root).unwrap();std::fs::create_dir(root.join("src")).unwrap();std::fs::create_dir(root.join("src/lib")).unwrap();
        std::fs::write(root.join("README.md"),"Exact readme.").unwrap();
        std::fs::write(root.join("src/main.rs"),"// Selected main.").unwrap();
        std::fs::write(root.join("src/lib/helper.rs"),"// Selected helper.").unwrap();
        std::fs::write(root.join("src/unselected.rs"),"postgres://fixture:syntheticSecret@localhost/example").unwrap();
        let store=ProjectStore::open(&home).unwrap();
        store.register_reviewed(store.review("project-k","Selected project",&root).unwrap()).unwrap();
        (tmp,store,root)
    }
    fn paths()->Vec<String>{["README.md","src/main.rs","src/lib/helper.rs"].iter().map(|p|p.to_string()).collect()}
    #[test]
    fn selected_project_file_set_exact_nested_one_use_no_unselected_artifact(){
        let(_tmp,store,_root)=fixture();let review=store.review_selected_project_files("project-k",paths()).unwrap();
        assert_eq!(review.project_id(),"project-k");assert_eq!(review.files().iter().map(|f|f.path()).collect::<Vec<_>>(),["README.md","src/main.rs","src/lib/helper.rs"]);
        assert_eq!(review.files()[1].bytes(),17);
        let mut scope=store.approve_selected_project_files(review).unwrap();
        assert_eq!(scope.remaining(),3);
        assert!(store.review_selected_project_file(&mut scope,"src/unselected.rs").is_err());
        assert_eq!(scope.remaining(),3);
        let token=store.review_selected_project_file(&mut scope,"src/main.rs").unwrap();
        assert!(store.review_selected_project_file(&mut scope,"src/main.rs").is_err());assert_eq!(scope.remaining(),2);
        let one=store.read_selected_project_artifact(token).unwrap();
        assert_eq!(one.text(),"// Selected main.");assert_eq!(one.path(),"src/main.rs");assert!(one.revision().starts_with("sha256:"));
        let two=store.review_selected_project_file(&mut scope,"README.md").unwrap();let two=store.read_selected_project_artifact(two).unwrap();
        let three=store.review_selected_project_file(&mut scope,"src/lib/helper.rs").unwrap();let three=store.read_selected_project_artifact(three).unwrap();
        assert_eq!(scope.remaining(),0);assert!(store.selected_project_files_current(&scope));
        assert!(store.selected_project_artifact_exact_current(&one)&&store.selected_project_artifact_exact_current(&two)&&store.selected_project_artifact_exact_current(&three));
        scope.cancel();assert!(!store.selected_project_files_current(&scope));assert!(!store.selected_project_artifact_exact_current(&one));
    }
    #[test]
    fn selected_project_file_set_metadata_only_then_sensitive_body_refused(){
        let(_tmp,store,root)=fixture();
        // Scope is metadata-only: unsafe text can be selected by name,
        // but exact literal capture refuses it without exposing contents.
        let review=store.review_selected_project_files("project-k",vec!["README.md".into(),"src/unselected.rs".into()]).unwrap();
        assert!(store.selected_project_files_review_current(&review));
        let mut scope=store.approve_selected_project_files(review).unwrap();
        let token=store.review_selected_project_file(&mut scope,"src/unselected.rs").unwrap();
        assert!(store.read_selected_project_artifact(token).is_err());
        assert!(store.review_selected_project_file(&mut scope,"src/unselected.rs").is_err());
        let token=store.review_selected_project_file(&mut scope,"README.md").unwrap();drop(scope);
        assert!(store.read_selected_project_artifact(token).is_err());
        assert_eq!(std::fs::read_to_string(root.join("README.md")).unwrap(),"Exact readme.");
    }
    #[test]
    fn selected_project_file_set_bounds_aliases_and_unsafe_paths_refused_before_read(){
        let(_tmp,store,root)=fixture();
        for bad in ["/etc/passwd","../README.md","src/../README.md","src//main.rs","src/./main.rs","src/lib/a/b.rs",".env","src/.git/config","src/credentials.json","src/private.key","src\\main.rs","src/a\n.rs","src/"]{
            assert!(store.review_selected_project_files("project-k",vec!["README.md".into(),bad.into()]).is_err(),"bad path {bad}");
        }
        for invalid in [vec!["README.md".into()],vec!["README.md".into(),"README.md".into()],vec!["README.md".into(),"readme.md".into()],vec!["README.md".into(),"src/main.rs".into(),"src/lib/helper.rs".into(),"extra.rs".into()]]{
            assert!(store.review_selected_project_files("project-k",invalid).is_err());
        }
        std::fs::hard_link(root.join("README.md"),root.join("alias.md")).unwrap();
        assert!(store.review_selected_project_files("project-k",vec!["README.md".into(),"alias.md".into()]).is_err());
        std::fs::remove_file(root.join("alias.md")).unwrap();
        symlink(root.join("README.md"),root.join("alias.md")).unwrap();
        assert!(store.review_selected_project_files("project-k",vec!["README.md".into(),"alias.md".into()]).is_err());
        symlink(root.join("src"),root.join("alias")).unwrap();
        assert!(store.review_selected_project_files("project-k",vec!["README.md".into(),"alias/main.rs".into()]).is_err());
        std::fs::write(root.join("large.txt"),"x".repeat(MAX_SELECTED_PROJECT_FILE_BYTES as usize+1)).unwrap();
        assert!(store.review_selected_project_files("project-k",vec!["README.md".into(),"large.txt".into()]).is_err());
        for name in ["a.txt","b.txt","c.txt"]{std::fs::write(root.join(name),"x".repeat(12*1024)).unwrap();}
        assert!(store.review_selected_project_files("project-k",vec!["a.txt".into(),"b.txt".into()]).is_ok());
        assert!(store.review_selected_project_files("project-k",vec!["a.txt".into(),"b.txt".into(),"c.txt".into()]).is_err());
    }
    #[test]
    fn selected_project_file_set_every_selected_leaf_and_ancestor_pinned(){
        for mode in 0..7{
            let(_tmp,store,root)=fixture();
            let review=store.review_selected_project_files("project-k",paths()).unwrap();
            let mut scope=store.approve_selected_project_files(review).unwrap();
            let first=store.review_selected_project_file(&mut scope,"README.md").unwrap();
            let first=store.read_selected_project_artifact(first).unwrap();
            let pending=store.review_selected_project_file(&mut scope,"src/main.rs").unwrap();
            match mode{
                0=>std::fs::write(root.join("src/lib/helper.rs"),"Changed selected later file.").unwrap(),
                1=>{std::fs::rename(root.join("src/main.rs"),root.join("src/old.rs")).unwrap();std::fs::write(root.join("src/main.rs"),"// Selected main.").unwrap();},
                2=>{std::fs::rename(root.join("src"),root.join("old-src")).unwrap();std::fs::create_dir(root.join("src")).unwrap();std::fs::create_dir(root.join("src/lib")).unwrap();std::fs::write(root.join("src/main.rs"),"// Selected main.").unwrap();std::fs::write(root.join("src/lib/helper.rs"),"// Selected helper.").unwrap();},
                3=>{std::fs::rename(&root,root.with_file_name("old-root")).unwrap();std::fs::create_dir(&root).unwrap();},
                4=>{let profile=store.home.clone();let old=profile.with_file_name("previous-profile");std::fs::rename(&profile,old).unwrap();std::fs::create_dir(&profile).unwrap();std::fs::set_permissions(&profile,std::fs::Permissions::from_mode(0o700)).unwrap();},
                5=>{let path=store.home.join(FILE);let bytes=std::fs::read(&path).unwrap();crate::private_file::write_private_file(&path,&bytes).unwrap();},
                _=>std::fs::set_permissions(root.join("src"),std::fs::Permissions::from_mode(0o777)).unwrap(),
            }
            assert!(!store.selected_project_files_current(&scope),"mode {mode}");
            assert!(!store.selected_project_artifact_exact_current(&first));
            assert!(store.read_selected_project_artifact(pending).is_err());
        }
    }
    #[test]
    fn selected_project_file_set_existing_unselected_content_edit_does_not_read_or_revoke(){
        let(_tmp,store,root)=fixture();let review=store.review_selected_project_files("project-k",paths()).unwrap();
        let mut scope=store.approve_selected_project_files(review).unwrap();
        let token=store.review_selected_project_file(&mut scope,"README.md").unwrap();
        let artifact=store.read_selected_project_artifact(token).unwrap();
        std::fs::write(root.join("src/unselected.rs"),[0u8,0xff,0xab]).unwrap();
        assert!(store.selected_project_files_current(&scope));assert!(store.selected_project_artifact_exact_current(&artifact));
        assert!(store.review_selected_project_file(&mut scope,"src/unselected.rs").is_err());
        scope.cancel();assert!(!store.selected_project_artifact_exact_current(&artifact));
    }
}
