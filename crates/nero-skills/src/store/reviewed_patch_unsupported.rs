//! Unsupported hosts cannot construct any portable patch authority.
use super::*;
use nero_config::SkillsSettings;
pub struct PortableSkillPatchTarget{_never:std::convert::Infallible}
pub struct ReviewedPortableSkillPatch{_never:std::convert::Infallible}
pub struct PortableSkillPatchReceipt{_never:std::convert::Infallible}
pub enum PortableSkillPatchOutcome{NotPublished,PublishedUncertain,Saved(PortableSkillPatchReceipt)}
impl PortableSkillPatchTarget{
    pub fn prepare(_: &Path,_:&SkillsSettings,_:&str)->Result<Self,SkillError>{Err(SkillError::GuardViolation("Portable patch unavailable on this platform".into()))}
    pub fn name(&self)->&str{match self._never{}}
    pub fn revision(&self)->&str{match self._never{}}
    pub fn still_current(&self,_:&Path,_:&SkillsSettings)->bool{false}
    pub fn propose(self,_:&str,_:&str,_:&str)->Result<ReviewedPortableSkillPatch,SkillError>{match self._never{}}
}
impl ReviewedPortableSkillPatch{
    pub fn name(&self)->&str{match self._never{}}
    pub fn revision(&self)->&str{match self._never{}}
    pub fn candidate_revision(&self)->&str{match self._never{}}
    pub fn original_document(&self)->&str{match self._never{}}
    pub fn candidate_document(&self)->&str{match self._never{}}
    pub fn old_literal(&self)->&str{match self._never{}}
    pub fn new_literal(&self)->&str{match self._never{}}
    pub fn still_current(&self,_:&Path,_:&SkillsSettings)->bool{false}
    pub fn commit(self,_:&Path,_:&SkillsSettings,_:impl Fn()->bool)->PortableSkillPatchOutcome{match self._never{}}
}
impl PortableSkillPatchReceipt{
    pub fn name(&self)->&str{match self._never{}}
    pub fn candidate_revision(&self)->&str{match self._never{}}
    pub fn still_current(&self,_:&Path,_:&SkillsSettings)->bool{false}
}
