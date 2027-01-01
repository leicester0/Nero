//! Host-local Files panel state. Explicit owner selection and review are
//! required; no inference from conversation text, request-supplied filesystem
//! path, stored cwd, or model tool. Existing HTTP-platform session ownership
//! uses the native selected-profile DB guard. This is a per-view association,
//! not persistent project membership or permission to read/execute files.
use std::path::{Path, PathBuf};

use nero_config::project_registry::{
    ProjectEntry, ProjectError, ProjectInventory, ProjectInventoryReview, ProjectStore, ProjectTextReview, ReviewedProjectText,
};
use rusqlite::{params, OptionalExtension};

use crate::session_scope::{
    open_existing_http_db, valid_http_session_id, SessionDbIdentity, HTTP_PLATFORM,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FilesError {
    #[error("Select an existing native conversation and registered project")]
    InvalidSelection,
    #[error("Project file review or inventory is no longer current")]
    Stale,
    #[error("Reviewed project file inventory is unavailable")]
    Unavailable,
}
impl From<ProjectError> for FilesError {
    fn from(e: ProjectError) -> Self {
        match e {
            ProjectError::NotFound | ProjectError::Invalid => Self::InvalidSelection,
            ProjectError::Conflict => Self::Stale,
            ProjectError::Unavailable => Self::Unavailable,
        }
    }
}

#[derive(PartialEq, Eq)]
struct SessionIdentity {
    db: SessionDbIdentity,
    rowid: i64,
    created_at: String,
}
fn identity(home: &Path, id: &str) -> Result<SessionIdentity, FilesError> {
    if !valid_http_session_id(id) {
        return Err(FilesError::InvalidSelection);
    }
    let (conn, db) = open_existing_http_db(home, false).map_err(|_| FilesError::Unavailable)?;
    // Only row identity metadata. Do not load titles, prompts or messages.
    let row: Option<(i64, String)> = conn.query_row(
        "SELECT rowid,created_at FROM sessions WHERE id=?1 AND platform=?2 AND length(created_at) BETWEEN 1 AND 128",
        params![id, HTTP_PLATFORM], |r| Ok((r.get(0)?, r.get(1)?)),
    ).optional().map_err(|_| FilesError::Unavailable)?;
    let (rowid, created_at) = row.ok_or(FilesError::InvalidSelection)?;
    let (_, current) = open_existing_http_db(home, false).map_err(|_| FilesError::Unavailable)?;
    if current != db {
        return Err(FilesError::Stale);
    }
    Ok(SessionIdentity {
        db,
        rowid,
        created_at,
    })
}

#[derive(PartialEq, Eq)]
struct Selection {
    session_id: String,
    project_id: String,
}

pub struct FilesReview {
    panel_id: uuid::Uuid,
    owner_home: PathBuf,
    selection: Selection,
    selection_epoch: u64,
    session: SessionIdentity,
    project: ProjectInventoryReview,
}
impl FilesReview {
    pub fn session_id(&self) -> &str {
        &self.selection.session_id
    }
    pub fn project_id(&self) -> &str {
        &self.selection.project_id
    }
    pub fn folder(&self) -> &Path {
        self.project.path()
    }
}
/// Exact one-use read proposal from this panel's already approved inventory.
pub struct FilesTextReview {
    panel_id:uuid::Uuid,
    owner_home:PathBuf,
    selection_epoch:u64,
    session_id:String,
    session:SessionIdentity,
    review:ProjectTextReview,
}
impl FilesTextReview {
    pub fn name(&self)->&str{self.review.name()}
    pub fn project_id(&self)->&str{self.review.project_id()}
    pub fn folder(&self)->&Path{self.review.folder()}
    pub fn bytes(&self)->u64{self.review.bytes()}
}
/// One transient dock artifact, independent of the metadata overlay. No
/// persistence, model visibility, automatic reopen or content reread.
pub struct FilesTextArtifact {
    home:PathBuf,
    session_id:String,
    session:SessionIdentity,
    content:ReviewedProjectText,
}
impl FilesTextArtifact {
    pub fn name(&self)->&str{self.content.name()}
    pub fn text(&self)->&str{self.content.text()}
    pub fn current(&self,home:&Path,session:&str)->bool{
        self.home==home&&self.session_id==session&&identity(home,session).is_ok_and(|i|i==self.session)
            &&ProjectStore::open(home).is_ok_and(|store|store.artifact_current(&self.content))
            &&identity(home,session).is_ok_and(|i|i==self.session)
    }
}
struct VisibleInventory {
    session: SessionIdentity,
    inventory: ProjectInventory,
}

/// A private panel controller, bound to a selected host profile. Clear on
/// session/project changes, panel close, failed/revoked/stale review, or refresh.
/// No remote handlers or model tools are installed by this module.
pub struct ProjectFilesPanel {
    panel_id: uuid::Uuid,
    home: PathBuf,
    selection: Option<Selection>,
    selection_epoch: u64,
    visible: Option<VisibleInventory>,
}
impl ProjectFilesPanel {
    pub fn new(home: PathBuf) -> Self {
        Self {
            panel_id: uuid::Uuid::new_v4(),
            home,
            selection: None,
            selection_epoch: 0,
            visible: None,
        }
    }
    /// Host-only selection event. Does not list files or grant access.
    pub fn select(&mut self, session_id: String, project_id: String) {
        self.clear();
        self.selection = Some(Selection {
            session_id,
            project_id,
        });
    }
    /// Close/clear not only the snapshot, but also all outstanding proposals.
    pub fn clear(&mut self) {
        self.visible = None;
        self.selection = None;
        self.selection_epoch = self.selection_epoch.saturating_add(1);
    }
    /// Prepare a new proposal for the explicit host selection. Called only by
    /// the UI's review button, not by rendering or selection refresh.
    pub fn prepare_review(&mut self) -> Result<FilesReview, FilesError> {
        self.visible = None;
        self.selection_epoch = self
            .selection_epoch
            .checked_add(1)
            .ok_or(FilesError::Stale)?;
        let selected = self
            .selection
            .as_ref()
            .ok_or(FilesError::InvalidSelection)?;
        let session = identity(&self.home, &selected.session_id)?;
        let project = ProjectStore::open(&self.home)?.review_inventory(&selected.project_id)?;
        Ok(FilesReview {
            panel_id: self.panel_id,
            owner_home: self.home.clone(),
            selection: Selection {
                session_id: selected.session_id.clone(),
                project_id: selected.project_id.clone(),
            },
            selection_epoch: self.selection_epoch,
            session,
            project,
        })
    }
    /// Trusted host explicitly confirms the exact session, project and folder in
    /// FilesReview. Consuming this value is not a network authorization.
    pub fn show_reviewed(&mut self, review: FilesReview) -> Result<(), FilesError> {
        self.visible = None;
        let result = (|| {
            if review.panel_id != self.panel_id
                || review.owner_home != self.home
                || self.selection.as_ref() != Some(&review.selection)
                || review.selection_epoch != self.selection_epoch
                || identity(&self.home, &review.selection.session_id)? != review.session
            {
                return Err(FilesError::Stale);
            }
            let store = ProjectStore::open(&self.home)?;
            let inventory = store.inventory_reviewed(review.project)?;
            if identity(&self.home, &review.selection.session_id)? != review.session {
                return Err(FilesError::Stale);
            }
            self.visible = Some(VisibleInventory {
                session: review.session,
                inventory,
            });
            Ok(())
        })();
        if result.is_err() {
            self.clear();
        }
        result
    }
    pub fn prepare_text(&mut self,name:&str)->Result<FilesTextReview,FilesError>{
        let selected=self.selection.as_ref().ok_or(FilesError::InvalidSelection)?;
        let visible=self.visible.take().ok_or(FilesError::Stale)?;
        if identity(&self.home,&selected.session_id)?!=visible.session{return Err(FilesError::Stale);}
        let review=ProjectStore::open(&self.home)?.review_text(visible.inventory,name)?;
        if identity(&self.home,&selected.session_id)?!=visible.session{return Err(FilesError::Stale);}
        Ok(FilesTextReview{panel_id:self.panel_id,owner_home:self.home.clone(),selection_epoch:self.selection_epoch,
            session_id:selected.session_id.clone(),session:visible.session,review})
    }
    pub fn confirm_text(&mut self,review:FilesTextReview)->Result<FilesTextArtifact,FilesError>{
        let selected=self.selection.as_ref().ok_or(FilesError::InvalidSelection)?;
        if review.panel_id!=self.panel_id||review.owner_home!=self.home||review.selection_epoch!=self.selection_epoch
            ||selected.session_id!=review.session_id||selected.project_id!=review.review.project_id()
            ||identity(&self.home,&selected.session_id)?!=review.session{return Err(FilesError::Stale);}
        let content=ProjectStore::open(&self.home)?.read_reviewed_artifact(review.review)?;
        let artifact=FilesTextArtifact{home:self.home.clone(),session_id:review.session_id,session:review.session,content};
        if !artifact.current(&self.home,&selected.session_id){return Err(FilesError::Stale);}
        self.clear();
        Ok(artifact)
    }
    /// Explicit host validation event, no directory enumeration. Returns only
    /// immediate entry metadata; callers must not cache it beyond this panel.
    /// A stale or failed check invalidates the panel and outstanding proposals.
    pub fn current_entries(&mut self) -> Result<Vec<ProjectEntry>, FilesError> {
        let checked = (|| {
            let selected = self
                .selection
                .as_ref()
                .ok_or(FilesError::InvalidSelection)?;
            let visible = self.visible.as_ref().ok_or(FilesError::Stale)?;
            if identity(&self.home, &selected.session_id)? != visible.session {
                return Err(FilesError::Stale);
            }
            let result = ProjectStore::open(&self.home)?
                .inventory_entries(&visible.inventory)?
                .to_vec();
            if identity(&self.home, &selected.session_id)? != visible.session {
                return Err(FilesError::Stale);
            }
            Ok(result)
        })();
        if checked.is_err() {
            self.clear();
        }
        checked
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::session_scope::{create_http_session, delete_http_session, initialize_http_db};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    struct Fixture {
        _temp: tempfile::TempDir,
        home: PathBuf,
        project: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let base = temp.path().canonicalize().unwrap();
            let home = base.join("profile");
            let project = base.join("project");
            fs::create_dir(&home).unwrap();
            fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
            fs::create_dir(&project).unwrap();
            fs::write(project.join("README.md"), b"not read").unwrap();
            initialize_http_db(&home).unwrap();
            create_http_session(&home, "session-one", "One", None).unwrap();
            create_http_session(&home, "session-two", "Two", None).unwrap();
            let store = ProjectStore::open(&home).unwrap();
            let review = store.review("project-k", "Project K", &project).unwrap();
            store.register_reviewed(review).unwrap();
            Self {
                _temp: temp,
                home,
                project,
            }
        }
        fn panel(&self) -> ProjectFilesPanel {
            let mut panel = ProjectFilesPanel::new(self.home.clone());
            panel.select("session-one".into(), "project-k".into());
            panel
        }
    }
    #[test]
    fn reviewed_project_files_panel_requires_explicit_selection_review() {
        let f = Fixture::new();
        let mut panel = f.panel();
        assert!(panel.current_entries().is_err());
        panel.select("session-one".into(), "project-k".into());
        let review = panel.prepare_review().unwrap();
        assert_eq!(review.session_id(), "session-one");
        assert_eq!(review.project_id(), "project-k");
        assert_eq!(review.folder(), f.project);
        panel.show_reviewed(review).unwrap();
        let entries = panel.current_entries().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "README.md");
        panel.clear();
        assert!(panel.current_entries().is_err());
    }
    #[test]
    fn reviewed_project_files_rejects_wrong_session_and_stale_review() {
        let f = Fixture::new();
        let mut panel = f.panel();
        let review = panel.prepare_review().unwrap();
        panel.select("session-two".into(), "project-k".into());
        assert!(panel.show_reviewed(review).is_err());
        panel.select("missing".into(), "project-k".into());
        assert!(panel.prepare_review().is_err());
        panel.select("session-one".into(), "project-k".into());
        let old = panel.prepare_review().unwrap();
        let new = panel.prepare_review().unwrap();
        assert!(panel.show_reviewed(old).is_err());
        assert!(panel.show_reviewed(new).is_err());
        let (conn, _) = open_existing_http_db(&f.home, true).unwrap();
        conn.execute(
            "UPDATE sessions SET platform='cli' WHERE id='session-one'",
            [],
        )
        .unwrap();
        panel.select("session-one".into(), "project-k".into());
        assert!(panel.prepare_review().is_err());
    }
    #[test]
    fn reviewed_project_files_rejects_other_panel_and_profile() {
        let f = Fixture::new();
        let foreign = Fixture::new();
        let mut panel = f.panel();
        let mut second = f.panel();
        let review = panel.prepare_review().unwrap();
        assert!(second.show_reviewed(review).is_err());
        let mut foreign_panel = foreign.panel();
        let review = panel.prepare_review().unwrap();
        assert!(foreign_panel.show_reviewed(review).is_err());
    }
    #[test]
    fn reviewed_project_files_discard_on_changed_session_or_directory() {
        let f = Fixture::new();
        let mut panel = f.panel();
        let review = panel.prepare_review().unwrap();
        panel.show_reviewed(review).unwrap();
        delete_http_session(&f.home, "session-one").unwrap();
        create_http_session(&f.home, "session-one", "Replacement", None).unwrap();
        assert!(panel.current_entries().is_err());
        assert!(panel.current_entries().is_err());
        panel.select("session-one".into(), "project-k".into());
        let review = panel.prepare_review().unwrap();
        panel.show_reviewed(review).unwrap();
        fs::write(f.project.join("new"), b"not read").unwrap();
        assert!(panel.current_entries().is_err());
        assert!(panel.prepare_review().is_err());
    }
}
