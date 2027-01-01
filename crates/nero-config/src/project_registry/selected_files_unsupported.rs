//! Unsupported platforms cannot construct any selected-file read grant.
use super::*;
use std::time::Instant;
use std::convert::Infallible;
pub const MAX_SELECTED_PROJECT_FILE_BYTES:u64=16*1024;
pub const MAX_SELECTED_PROJECT_FILES_BYTES:u64=32*1024;
#[derive(Clone,Debug,PartialEq,Eq)]
pub struct SelectedProjectFileMetadata{_never:Infallible}
pub struct ProjectFileSelectionReview{_never:Infallible}
pub struct ProjectFileSelection{_never:Infallible}
pub struct SelectedProjectFileReview{_never:Infallible}
pub struct ReviewedSelectedProjectText{_never:Infallible}
impl SelectedProjectFileMetadata{
    pub fn path(&self)->&str{match self._never{}}
    pub fn bytes(&self)->u64{match self._never{}}
}
impl ProjectFileSelectionReview{
    pub fn project_id(&self)->&str{match self._never{}}
    pub fn folder(&self)->&Path{match self._never{}}
    pub fn files(&self)->&[SelectedProjectFileMetadata]{match self._never{}}
    pub fn expires(&self)->Instant{match self._never{}}
}
impl ProjectFileSelection{
    pub fn files(&self)->&[SelectedProjectFileMetadata]{match self._never{}}
    pub fn remaining(&self)->usize{match self._never{}}
    pub fn cancel(&mut self){}
}
impl SelectedProjectFileReview{
    pub fn path(&self)->&str{match self._never{}}
    pub fn bytes(&self)->u64{match self._never{}}
}
impl ReviewedSelectedProjectText{
    pub fn path(&self)->&str{match self._never{}}
    pub fn text(&self)->&str{match self._never{}}
    pub fn revision(&self)->&str{match self._never{}}
}
impl ProjectStore{
    pub fn review_selected_project_files(&self,_:&str,_:Vec<String>)->Result<ProjectFileSelectionReview,ProjectError>{Err(ProjectError::Unavailable)}
    pub fn selected_project_files_review_current(&self,_:&ProjectFileSelectionReview)->bool{false}
    pub fn approve_selected_project_files(&self,_:ProjectFileSelectionReview)->Result<ProjectFileSelection,ProjectError>{Err(ProjectError::Unavailable)}
    pub fn selected_project_files_current(&self,_:&ProjectFileSelection)->bool{false}
    pub fn review_selected_project_file(&self,_:&mut ProjectFileSelection,_:&str)->Result<SelectedProjectFileReview,ProjectError>{Err(ProjectError::Unavailable)}
    pub fn read_selected_project_artifact(&self,_:SelectedProjectFileReview)->Result<ReviewedSelectedProjectText,ProjectError>{Err(ProjectError::Unavailable)}
    pub fn selected_project_artifact_exact_current(&self,_:&ReviewedSelectedProjectText)->bool{false}
}
