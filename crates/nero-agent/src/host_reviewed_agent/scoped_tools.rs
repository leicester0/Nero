//! One scoped multi-step turn in the same native AgentLoop/claim lifecycle.
//! Only selected portable skills and a single bounded immediate project file.
//! Initial owner scope review is NOT permission to relay their content.
use super::{
    history::{ApprovedHistory, HistoryReview},
    memory_context::{ApprovedMemoryContext, MemoryContextReview},
    refused, reviewed_agent_config,
    selected_skill::selected_profile,
    ReviewedProjectAgent, ReviewedRequestBudget, Scope, MAX_QUESTION, MAX_REPLY,
};
use crate::{
    agent_loop::ToolRegistry,
    approval_broker::{
        ApprovalBroker, ReviewDecision, ScopedMemoryWriteReview, ScopedReadReview, ScopedReview, ScopedSkillCreateReview, ScopedSkillPatchReview,
    },
    approval_policy::{ApprovalCallback, ApprovalRequest},
    AgentLoop, InterruptController,
};
use futures::stream::BoxStream;
use nero_config::{
    curated_memory::{
        CommittedMemoryAddition, CuratedMemory, MemoryAddBaseline, MemoryAdditionOutcome,
        ReviewedMemoryAddition, Target,
    },
    project_registry::{
        safe_reviewed_conversation_text, ProjectInventory, ProjectInventoryReview, ProjectStore,
        ReviewedProjectText,ProjectFileSelectionReview,ProjectFileSelection,ReviewedSelectedProjectText,SelectedProjectFileMetadata,
    },
    SkillsSettings,
};
use nero_core::{
    AgentError, AgentResult, JsonSchema, LlmProvider, LlmResponse, Message, MessageRole,
    StreamChunk, ToolCall, ToolError, ToolSchema,
};
use nero_skills::{FileSkillStore, ReviewedPromptSkill, PortableSkillCreateTarget, ReviewedPortableSkillCreate, PortableSkillCreateOutcome, PortableSkillCreateReceipt,PortableSkillPatchTarget,ReviewedPortableSkillPatch,PortableSkillPatchOutcome};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

const TTL: Duration = Duration::from_secs(120);
const MAX_BODY: usize = 32 * 1024;
const MAX_SKILLS: usize = 4;
const MAX_TOOL_READS: usize = 2;

fn safe_part(input: &str) -> bool {
    !input.is_empty()
        && input.len() <= 128
        && !input.starts_with('.')
        && input
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))
        && safe_reviewed_conversation_text(input)
}
fn skill_name(input: &str) -> bool {
    input.len() <= 256 && input.split('/').count() <= 4 && input.split('/').all(safe_part)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillArgs {
    name: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileArgs {
    path: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryArgs {
    action: String,
    target: String,
    content: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillCreateArgs {
    action:String,
    name:String,
    content:String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillPatchArgs{action:String,name:String,expected_revision:String,old_string:String,new_string:String}
#[derive(Clone, PartialEq, Eq)]
enum Selection {
    Skill(String),
    File(String),
    Memory(Target, String),
    SkillCreate(String,String),
    SkillPatch(String,String,String,String),
}
impl Selection {
    fn tool(&self) -> &'static str {
        match self {
            Self::Skill(_) => "skill_view",
            Self::File(_) => "read_file",
            Self::Memory(..) => "memory",
            Self::SkillCreate(..)|Self::SkillPatch(..) => "skill_manage",
        }
    }
    fn name(&self) -> &str {
        match self {
            Self::Skill(s) | Self::File(s) => s,
            Self::Memory(target, _) => target.as_str(),
            Self::SkillCreate(name,_)|Self::SkillPatch(name,..)=>name,
        }
    }
    fn from_call(call: &ToolCall, selected:Option<&[String]>) -> Option<Self> {
        if call.id.is_empty()
            || call.id.len() > 128
            || !call
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            || call.function.arguments.len()
                > match call.function.name.as_str(){
                    "memory"=>8192,
                    "skill_manage"=>64*1024,
                    _=>1024,
                }
        {
            return None;
        }
        match call.function.name.as_str() {
            "skill_view" => serde_json::from_str::<SkillArgs>(&call.function.arguments)
                .ok()
                .filter(|a| skill_name(&a.name))
                .map(|a| Self::Skill(a.name)),
            "read_file" => serde_json::from_str::<FileArgs>(&call.function.arguments)
                .ok()
                .filter(|a| selected.map_or_else(||safe_part(&a.path),|paths|paths.contains(&a.path)))
                .map(|a| Self::File(a.path)),
            "memory" => serde_json::from_str::<MemoryArgs>(&call.function.arguments)
                .ok()
                .filter(|a| {
                    a.action == "add"
                        && !a.content.trim().is_empty()
                        && a.content.len() <= 1024
                        && safe_reviewed_conversation_text(&a.content)
                })
                .and_then(|a| {
                    Target::parse(&a.target)
                        .filter(|t| t.as_str() == a.target)
                        .map(|target| Self::Memory(target, a.content))
                }),
            "skill_manage"=>serde_json::from_str::<SkillCreateArgs>(&call.function.arguments).ok()
                .filter(|a|a.action=="create"&&safe_part(&a.name)&&a.name.len()<=64
                    &&!a.content.trim().is_empty()&&a.content.len()<=2*nero_skills::MAX_REVIEWED_PROMPT_SKILL_BYTES
                    &&safe_reviewed_conversation_text(&a.content))
                .map(|a|Self::SkillCreate(a.name,a.content)).or_else(||serde_json::from_str::<SkillPatchArgs>(&call.function.arguments).ok()
                    .filter(|a|a.action=="patch"&&safe_part(&a.name)&&a.name.len()<=64&&a.expected_revision.len()==71&&a.expected_revision.starts_with("sha256:")
                        &&a.old_string.len()<=nero_skills::MAX_REVIEWED_PROMPT_SKILL_BYTES&&a.new_string.len()<=nero_skills::MAX_REVIEWED_PROMPT_SKILL_BYTES)
                    .map(|a|Self::SkillPatch(a.name,a.expected_revision,a.old_string,a.new_string))),
            _ => None,
        }
    }
    fn arguments(&self) -> Value {
        match self {
            Self::Skill(s) => json!({"name":s}),
            Self::File(s) => json!({"path":s}),
            Self::Memory(target, entry) => {
                json!({"action":"add","target":target.as_str(),"content":entry})
            }
            Self::SkillCreate(name,document)=>json!({"action":"create","name":name,"content":document}),
            Self::SkillPatch(name,revision,old,new)=>json!({"action":"patch","name":name,"expected_revision":revision,"old_string":old,"new_string":new}),
        }
    }
}
struct Binding {
    scope: Scope,
    hash: [u8; 32],
    route: String,
    model: String,
    destination: String,
    skills: Vec<String>,
    selected_paths:Option<Vec<String>>,
    policy: SkillsSettings,
    question: String,
    write_target: Option<Target>,
    create_skill: Option<String>,
    patch_skill:Option<String>,
    expires: Instant,
}
impl Binding {
    fn current(&self) -> bool {
        self.expires > Instant::now()
            && self.scope.current()
            && selected_profile(&self.scope.home).is_ok_and(|p| {
                p.hash == self.hash
                    && p.route == self.route
                    && p.model == self.model
                    && p.destination == self.destination
            })
            && self.scope.current()
            && self.expires > Instant::now()
    }
    fn matches(&self, scope: &Scope, model: &str, p: &dyn LlmProvider) -> bool {
        self.scope.home == scope.home
            && self.scope.session == scope.session
            && self.scope.identity == scope.identity
            && self.scope.revision == scope.revision
            && self.model == model
            && p.reviewed_local_destination().is_some_and(|(r, e)| {
                r == self.route && e == format!("{}/chat/completions", self.destination)
            })
            && self.current()
    }
}
enum ProjectScopeReview{Inventory(ProjectInventoryReview),Selected(ProjectFileSelectionReview)}
impl ProjectScopeReview{
    fn project_id(&self)->&str{match self{Self::Inventory(r)=>r.project_id(),Self::Selected(r)=>r.project_id()}}
    fn folder(&self)->&Path{match self{Self::Inventory(r)=>r.path(),Self::Selected(r)=>r.folder()}}
    fn current(&self,store:&ProjectStore)->bool{match self{Self::Inventory(r)=>store.inventory_review_current(r),Self::Selected(r)=>store.selected_project_files_review_current(r)}}
}
pub struct ScopedTurnReview {
    binding: Binding,
    project: ProjectScopeReview,
    history: Option<HistoryReview>,
    memory: Option<MemoryContextReview>,
    write_baseline: Option<MemoryAddBaseline>,
    create_baseline:Option<PortableSkillCreateTarget>,
    patch_baseline:Option<PortableSkillPatchTarget>,
}
impl ScopedTurnReview {
    pub fn prepare(
        home: PathBuf,
        session: String,
        project: &str,
        skills: Vec<String>,
        question: String,
        include_history: bool,
        memory_target: Option<Target>,
        write_target: Option<Target>,
    ) -> Result<Self, AgentError> {
        Self::prepare_inner(home,session,project,skills,question,include_history,memory_target,write_target,None,None,None)
    }
    /// Held explicit scope: proposes one exact new bare skill only. No
    /// overwrite, memory write or automatic skill use.
    pub fn prepare_skill_create(home:PathBuf,session:String,project:&str,skills:Vec<String>,question:String,
        include_history:bool,memory_target:Option<Target>,create_skill:String)->Result<Self,AgentError>{
        Self::prepare_inner(home,session,project,skills,question,include_history,memory_target,None,Some(create_skill),None,None)
    }
    pub fn prepare_skill_patch(home:PathBuf,session:String,project:&str,skills:Vec<String>,question:String,
        include_history:bool,memory_target:Option<Target>,patch_skill:String)->Result<Self,AgentError>{
        Self::prepare_inner(home,session,project,skills,question,include_history,memory_target,None,None,Some(patch_skill),None)
    }
    /// Held read-only scope: explicit ordered names, metadata only. No
    /// legacy inventory or mutation capability enters this variant.
    pub fn prepare_selected_files(home:PathBuf,session:String,project:&str,skills:Vec<String>,question:String,
        include_history:bool,memory_target:Option<Target>,paths:Vec<String>)->Result<Self,AgentError>{
        Self::prepare_inner(home,session,project,skills,question,include_history,memory_target,None,None,None,Some(paths))
    }
    #[allow(clippy::too_many_arguments)]
    fn prepare_inner(home:PathBuf,session:String,project:&str,skills:Vec<String>,question:String,
        include_history:bool,memory_target:Option<Target>,write_target:Option<Target>,create_skill:Option<String>,patch_skill:Option<String>,selected_paths:Option<Vec<String>>)->Result<Self,AgentError>{
        if question.trim().is_empty()
            || question.len() > MAX_QUESTION
            || question.contains('\0')
            || write_target.is_some_and(|t| Some(t) == memory_target)
            || selected_paths.is_some()&&(write_target.is_some()||create_skill.is_some()||patch_skill.is_some()||skills.len()!=1)
            || (write_target.is_some()&&create_skill.is_some())
            || patch_skill.as_ref().is_some_and(|name|write_target.is_some()||create_skill.is_some()||skills.len()!=1||skills.first()!=Some(name))
            || create_skill.as_ref().is_some_and(|name|skills.iter().any(|id|
                id.rsplit('/').next().is_some_and(|leaf|leaf.eq_ignore_ascii_case(name))))
            || skills.is_empty()
            || skills.len() > MAX_SKILLS
            || skills.iter().any(|s| !skill_name(s))
            || skills
                .iter()
                .enumerate()
                .any(|(i, s)| skills[..i].contains(s))
        {
            return Err(refused());
        }
        let scope = Scope::new(home, session)?;
        let profile = selected_profile(&scope.home)?;
        let project = ProjectStore::open(&scope.home)
            .and_then(|s|match selected_paths.as_ref(){
                Some(paths)=>s.review_selected_project_files(project,paths.clone()).map(ProjectScopeReview::Selected),
                None=>s.review_inventory(project).map(ProjectScopeReview::Inventory),
            }).map_err(|_|refused())?;
        let history = if include_history {
            Some(HistoryReview::prepare(
                scope.home.clone(),
                scope.session.clone(),
                question.clone(),
            )?)
        } else {
            None
        };
        let memory = memory_target
            .map(|target| {
                MemoryContextReview::prepare(
                    scope.home.clone(),
                    scope.session.clone(),
                    target,
                    question.clone(),
                )
            })
            .transpose()?;
        if memory.as_ref().is_some_and(|m| !m.matches_scope(&scope)) {
            return Err(refused());
        }
        let write_baseline = write_target
            .map(|target| CuratedMemory::new(scope.home.clone()).memory_add_baseline(target))
            .transpose()
            .map_err(|_| refused())?;
        if let Some(target) = write_target {
            let mut approval = profile.config.approval.clone();
            approval.require_approval = true;
            if crate::approval_policy::decide(
                Some(&approval),
                "memory",
                &json!({"action":"add","target":target.as_str(),"content":"proposal"}),
            ) != Ok(crate::approval_policy::PolicyVerb::Ask)
            {
                return Err(refused());
            }
        }
        let create_baseline=create_skill.as_ref().map(|name|{
            let mut approval=profile.config.approval.clone();approval.require_approval=true;
            if crate::approval_policy::decide(Some(&approval),"skill_manage",&json!({"action":"create","name":name,"content":"proposal"}))
                !=Ok(crate::approval_policy::PolicyVerb::Ask){return Err(refused());}
            PortableSkillCreateTarget::prepare(&scope.home,&profile.config.skills,name).map_err(|_|refused())
        }).transpose()?;
        let patch_baseline=patch_skill.as_ref().map(|name|{
            let mut approval=profile.config.approval.clone();approval.require_approval=true;
            if crate::approval_policy::decide(Some(&approval),"skill_manage",&json!({"action":"patch","name":name,"expected_revision":"fixture","old_string":"old","new_string":"new"}))
                !=Ok(crate::approval_policy::PolicyVerb::Ask){return Err(refused());}
            PortableSkillPatchTarget::prepare(&scope.home,&profile.config.skills,name).map_err(|_|refused())
        }).transpose()?;
        let binding = Binding {
            scope,
            hash: profile.hash,
            route: profile.route,
            model: profile.model,
            destination: profile.destination,
            skills,
            selected_paths,
            policy: profile.config.skills,
            question,
            write_target,create_skill,patch_skill,
            expires: Instant::now() + TTL,
        };
        let result = Self {
            binding,
            project,
            history,
            memory,
            write_baseline,create_baseline,patch_baseline,
        };
        if !result.still_current() {
            return Err(refused());
        }
        Ok(result)
    }
    pub fn project_id(&self) -> &str {
        self.project.project_id()
    }
    pub fn folder(&self) -> &Path {
        self.project.folder()
    }
    pub fn selected_files(&self)->Option<&[SelectedProjectFileMetadata]>{
        match &self.project{ProjectScopeReview::Selected(r)=>Some(r.files()),_=>None}
    }
    pub fn skills(&self) -> &[String] {
        &self.binding.skills
    }
    pub fn question(&self) -> &str {
        &self.binding.question
    }
    pub fn history(&self) -> Option<&[Message]> {
        self.history.as_ref().map(HistoryReview::history)
    }
    pub fn memory(&self) -> Option<&MemoryContextReview> {
        self.memory.as_ref()
    }
    pub fn write_target(&self) -> Option<Target> {
        self.binding.write_target
    }
    pub fn create_skill(&self)->Option<&str>{self.binding.create_skill.as_deref()}
    pub fn patch_skill(&self)->Option<&str>{self.binding.patch_skill.as_deref()}
    pub fn patch_revision(&self)->Option<&str>{self.patch_baseline.as_ref().map(PortableSkillPatchTarget::revision)}
    pub fn create_revision(&self)->Option<&str>{self.create_baseline.as_ref().map(PortableSkillCreateTarget::revision)}
    pub fn write_revision(&self) -> Option<&str> {
        self.write_baseline
            .as_ref()
            .map(MemoryAddBaseline::revision)
    }
    pub fn route(&self) -> &str {
        &self.binding.route
    }
    pub fn destination(&self) -> &str {
        &self.binding.destination
    }
    pub fn revision(&self) -> [u8; 32] {
        self.binding.scope.revision
    }
    pub fn still_current(&self) -> bool {
        self.binding.current()
            && self
                .history
                .as_ref()
                .is_none_or(|h| h.revision() == self.revision() && h.still_current())
            && self
                .memory
                .as_ref()
                .is_none_or(|m| m.matches_scope(&self.binding.scope) && m.still_current())
            && self
                .write_baseline
                .as_ref()
                .is_none_or(MemoryAddBaseline::still_current)
            &&self.create_baseline.as_ref().is_none_or(PortableSkillCreateTarget::still_current)
            &&self.patch_baseline.as_ref().is_none_or(|p|p.still_current(&self.binding.scope.home,&self.binding.policy))
            && ProjectStore::open(&self.binding.scope.home)
                .is_ok_and(|s| self.project.current(&s))
            && self.binding.current()
    }
    /// Explicit owner selected root permits a bounded local metadata inventory;
    /// no file body or skill is relayed without its own subsequent review.
    pub fn approve(self) -> Result<ApprovedScopedTurn, AgentError> {
        if !self.still_current() {
            return Err(refused());
        }
        let (inventory,selected)=ProjectStore::open(&self.binding.scope.home)
            .and_then(|s|match self.project{
                ProjectScopeReview::Inventory(r)=>s.inventory_reviewed(r).map(|r|(Some(r),None)),
                ProjectScopeReview::Selected(r)=>s.approve_selected_project_files(r).map(|r|(None,Some(r))),
            }).map_err(|_|refused())?;
        let history = self.history.map(HistoryReview::approve).transpose()?;
        let memory = self.memory.map(MemoryContextReview::approve).transpose()?;
        if !self.binding.current() {
            return Err(refused());
        }
        Ok(ApprovedScopedTurn {
            binding: self.binding,
            inventory,selected,
            history,
            memory,
            write_baseline: self.write_baseline,create_baseline:self.create_baseline,patch_baseline:self.patch_baseline,
        })
    }
}
pub struct ApprovedScopedTurn {
    binding: Binding,
    inventory: Option<ProjectInventory>,
    selected:Option<ProjectFileSelection>,
    history: Option<ApprovedHistory>,
    memory: Option<ApprovedMemoryContext>,
    write_baseline: Option<MemoryAddBaseline>,
    create_baseline:Option<PortableSkillCreateTarget>,
    patch_baseline:Option<PortableSkillPatchTarget>,
}
impl ApprovedScopedTurn{
    pub fn write_target(&self)->Option<Target>{self.binding.write_target}
    pub fn create_skill(&self)->Option<&str>{self.binding.create_skill.as_deref()}
    pub fn patch_skill(&self)->Option<&str>{self.binding.patch_skill.as_deref()}
    pub fn selected_paths(&self)->Option<&[String]>{self.binding.selected_paths.as_deref()}
}
enum Artifact {
    Skill(ReviewedPromptSkill),
    File(ReviewedProjectText),
    SelectedFile(ReviewedSelectedProjectText),
    MemoryProposal(ReviewedMemoryAddition),
    MemorySaved(CommittedMemoryAddition),
    SkillProposal(ReviewedPortableSkillCreate),
    SkillSaved(PortableSkillCreateReceipt),
    SkillPatch(ReviewedPortableSkillPatch),
}
impl Artifact {
    fn body(&self) -> &str {
        match self {
            Self::Skill(s) => s.body(),
            Self::File(f) => f.text(),
            Self::SelectedFile(f)=>f.text(),
            Self::MemoryProposal(m) => m.entry(),
            Self::MemorySaved(_) => "",
            Self::SkillProposal(candidate)=>candidate.document(),
            Self::SkillSaved(_)=>"",
            Self::SkillPatch(p)=>p.candidate_document(),
        }
    }
    fn revision(&self) -> String {
        match self {
            Self::Skill(s) => s.revision().to_owned(),
            Self::File(f) => format!("{:x}", Sha256::digest(f.text().as_bytes())),
            Self::SelectedFile(f)=>f.revision().into(),
            Self::MemoryProposal(m) => m.revision().to_owned(),
            Self::MemorySaved(_) => String::new(),
            Self::SkillProposal(candidate)=>candidate.candidate_revision().into(),
            Self::SkillSaved(receipt)=>receipt.candidate_revision().into(),
            Self::SkillPatch(p)=>p.candidate_revision().into(),
        }
    }
    fn current(&self, b: &Binding) -> bool {
        match self {
            Self::Skill(s) => FileSkillStore::new(b.scope.home.join("skills"))
                .reviewed_prompt_at(s.id(), &b.policy)
                .is_ok_and(|now| now == *s),
            Self::File(f) => {
                ProjectStore::open(&b.scope.home).is_ok_and(|store| store.artifact_exact_current(f))
            }
            Self::SelectedFile(f)=>ProjectStore::open(&b.scope.home).is_ok_and(|store|store.selected_project_artifact_exact_current(f)),
            Self::MemoryProposal(m) => m.still_current(),
            Self::MemorySaved(m) => m.still_current(),
            Self::SkillProposal(candidate)=>candidate.still_current(&b.scope.home,&b.policy),
            Self::SkillSaved(receipt)=>receipt.still_current(&b.scope.home,&b.policy),
            Self::SkillPatch(p)=>p.still_current(&b.scope.home,&b.policy),
        }
    }
}
struct Captured {
    call: ToolCall,
    selection: Selection,
    artifact: Artifact,
    result: String,
    approved: bool,
}
struct TurnState {
    inventory: Option<ProjectInventory>,
    selected:Option<ProjectFileSelection>,
    write_baseline: Option<MemoryAddBaseline>,
    create_baseline:Option<PortableSkillCreateTarget>,
    patch_baseline:Option<PortableSkillPatchTarget>,
    pending: Option<ToolCall>,
    prepared: Option<Captured>,
    completed: Vec<Captured>,
    failed: bool,
}
/// Trusted host serializes the publication with its cancellation/terminal
/// commit state, records durable/uncertain outcome, and returns the receipt.
pub type ScopedMemoryCommit =
    Arc<dyn Fn(ReviewedMemoryAddition, &dyn Fn() -> bool) -> MemoryAdditionOutcome + Send + Sync>;
pub type ScopedSkillPatchCommit=Arc<dyn Fn(ReviewedPortableSkillPatch,&(dyn Fn()->bool+Send+Sync))->PortableSkillPatchOutcome+Send+Sync>;
pub type ScopedSkillCreateCommit=Arc<dyn Fn(ReviewedPortableSkillCreate,&(dyn Fn()->bool+Send+Sync))->PortableSkillCreateOutcome+Send+Sync>;
struct Runtime {
    binding: Binding,
    history: Option<ApprovedHistory>,
    memory: Option<ApprovedMemoryContext>,
    state: Mutex<TurnState>,
    broker: Arc<ApprovalBroker>,
    external_current: Arc<dyn Fn() -> bool + Send + Sync>,
    memory_commit: ScopedMemoryCommit,
    skill_commit:ScopedSkillCreateCommit,
    patch_commit:ScopedSkillPatchCommit,
    interrupt: InterruptController,
    started: AtomicBool,
}
impl Runtime {
    fn scope_current(&self) -> bool {
        !self.interrupt.is_interrupted()
            && (self.external_current)()
            && self.binding.current()
            && self.history.as_ref().is_none_or(ApprovedHistory::current)
            && self
                .memory
                .as_ref()
                .is_none_or(ApprovedMemoryContext::current)
    }
    fn state_current(&self, s: &TurnState) -> bool {
        !s.failed
            && s.write_baseline
                .as_ref()
                .is_none_or(MemoryAddBaseline::still_current)
            &&s.create_baseline.as_ref().is_none_or(PortableSkillCreateTarget::still_current)
            &&s.patch_baseline.as_ref().is_none_or(|p|p.still_current(&self.binding.scope.home,&self.binding.policy))
            && s.inventory.as_ref().is_none_or(|i| {
                ProjectStore::open(&self.binding.scope.home)
                    .is_ok_and(|store| store.inventory_entries(i).is_ok())
            })
            && s.selected.as_ref().is_none_or(|pick|ProjectStore::open(&self.binding.scope.home).is_ok_and(|store|store.selected_project_files_current(pick)))
            && s.prepared
                .as_ref()
                .is_none_or(|p| p.artifact.current(&self.binding))
            && s.completed
                .iter()
                .all(|p| p.artifact.current(&self.binding))
    }
    fn current(&self) -> bool {
        self.scope_current()
            && self.state.lock().is_ok_and(|s| self.state_current(&s))
            && self.scope_current()
    }
    fn all_selected_observed(&self,s:&TurnState)->bool{
        self.binding.selected_paths.as_ref().is_none_or(|paths|{
            s.selected.as_ref().is_some_and(|selected|selected.remaining()==0)
                &&paths.iter().all(|path|s.completed.iter().filter(|c|c.approved&&matches!(&c.artifact,Artifact::SelectedFile(f) if f.path()==path)).count()==1)
        })
    }
    fn fail(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.failed = true;
            s.prepared = None;
        }
    }
    fn prepare(&self, request: &ApprovalRequest) -> Option<ScopedReview> {
        if !self.scope_current() {
            return None;
        }
        let mut s = self.state.lock().ok()?;
        if !self.state_current(&s) || s.prepared.is_some() {
            return None;
        }
        let call = s.pending.take()?;
        let selection = Selection::from_call(&call,self.binding.selected_paths.as_deref())?;
        if request.session_id != self.binding.scope.session
            || request.call_id != call.id
            || request.tool_name != selection.tool()
            || request.arguments != selection.arguments()
        {
            return None;
        }
        let artifact = match &selection {
            Selection::Skill(name) => {
                if !self.binding.skills.contains(name)
                    || s.completed
                        .iter()
                        .any(|c| matches!(c.selection, Selection::Skill(_)))
                {
                    return None;
                }
                Artifact::Skill(
                    FileSkillStore::new(self.binding.scope.home.join("skills"))
                        .reviewed_prompt_at(name, &self.binding.policy)
                        .ok()?,
                )
            }
            Selection::File(name) => {
                let store = ProjectStore::open(&self.binding.scope.home).ok()?;
                if self.binding.selected_paths.is_some(){
                    let review=store.review_selected_project_file(s.selected.as_mut()?,name).ok()?;
                    Artifact::SelectedFile(store.read_selected_project_artifact(review).ok()?)
                }else{
                    let review = store.review_text(s.inventory.take()?, name).ok()?;
                    Artifact::File(store.read_reviewed_artifact(review).ok()?)
                }
            }
            Selection::Memory(target, entry) => {
                if self.binding.write_target != Some(*target) {
                    return None;
                }
                let baseline = s.write_baseline.take()?;
                if baseline.target() != *target {
                    return None;
                }
                Artifact::MemoryProposal(baseline.review(entry.clone()).ok()?)
            }
            Selection::SkillPatch(name,revision,old,new)=>{
                if self.binding.patch_skill.as_ref()!=Some(name)||!s.completed.iter().any(|c|
                    c.approved&&matches!(&c.artifact,Artifact::Skill(skill) if skill.id()==name&&skill.revision()==revision)){
                    return None;
                }
                let mut approval=selected_profile(&self.binding.scope.home).ok()?.config.approval;
                approval.require_approval=true;
                if crate::approval_policy::decide(Some(&approval),"skill_manage",&selection.arguments())!=Ok(crate::approval_policy::PolicyVerb::Ask){return None;}
                let baseline=s.patch_baseline.take()?;
                if baseline.name()!=name||baseline.revision()!=revision{return None;}
                Artifact::SkillPatch(baseline.propose(revision,old,new).ok()?)
            }
            Selection::SkillCreate(name,doc)=>{
                if self.binding.create_skill.as_ref()!=Some(name){return None;}
                let mut approval=selected_profile(&self.binding.scope.home).ok()?.config.approval;
                approval.require_approval=true;
                if crate::approval_policy::decide(Some(&approval),"skill_manage",&selection.arguments())
                    !=Ok(crate::approval_policy::PolicyVerb::Ask){return None;}
                let baseline=s.create_baseline.take()?;
                if baseline.name()!=name{return None;}
                Artifact::SkillProposal(baseline.propose(doc).ok()?)
            }
        };
        if artifact.body().len() > MAX_BODY
            || !safe_reviewed_conversation_text(artifact.body())
            || !artifact.current(&self.binding)
            || !self.scope_current()
        {
            return None;
        }
        let revision = artifact.revision();
        let body = artifact.body().to_owned();
        let (projection, result) = if let Selection::Memory(target, _) = &selection {
            (
                ScopedReview::Memory(ScopedMemoryWriteReview {
                    id: String::new(),
                    target: *target,
                    revision,
                    entry: body,
                    question: self.binding.question.clone(),
                    destination: self.binding.destination.clone(),
                }),
                String::new(),
            )
        } else if let Artifact::SkillPatch(candidate)=&artifact{
            (ScopedReview::SkillPatch(ScopedSkillPatchReview{id:String::new(),name:candidate.name().into(),
                baseline_revision:candidate.revision().into(),candidate_revision:candidate.candidate_revision().into(),
                before:candidate.original_document().into(),after:candidate.candidate_document().into(),
                old_literal:candidate.old_literal().into(),new_literal:candidate.new_literal().into(),
                question:self.binding.question.clone(),destination:self.binding.destination.clone()}),String::new())
        } else if let Selection::SkillCreate(name,_) = &selection{
            (ScopedReview::SkillCreate(ScopedSkillCreateReview{id:String::new(),name:name.clone(),revision,
                document:body,question:self.binding.question.clone(),destination:self.binding.destination.clone()}),String::new())
        } else {
            let result =
                json!({"name":selection.name(),"revision":revision,"content":body}).to_string();
            if result.len() > 64 * 1024 {
                return None;
            }
            (
                ScopedReview::Read(ScopedReadReview {
                    id: String::new(),
                    tool: selection.tool(),
                    name: selection.name().into(),
                    revision,
                    body,
                    destination: self.binding.destination.clone(),
                }),
                result,
            )
        };
        s.prepared = Some(Captured {
            call,
            selection,
            artifact,
            result,
            approved: false,
        });
        Some(projection)
    }
    fn dispatch(&self, tool: &str, args: Value) -> Result<String, ToolError> {
        let err = || ToolError::ExecutionFailed("Reviewed scoped read unavailable.".into());
        if !self.scope_current() {
            return Err(err());
        }
        let mut s = self.state.lock().map_err(|_| err())?;
        if !self.state_current(&s) {
            return Err(err());
        }
        let mut p = s.prepared.take().ok_or_else(err)?;
        if !p.approved
            || p.selection.tool() != tool
            || p.selection.arguments() != args
            || !self.scope_current()
        {
            s.failed = true;
            return Err(err());
        }
        p.artifact = match p.artifact {
            Artifact::MemoryProposal(addition) => {
                let target = addition.target();
                // Same worker and exact external host claim, publication guard
                // rechecks remaining retained artifacts without locking twice.
                let guard = || self.scope_current() && self.state_current(&s);
                match (self.memory_commit)(addition, &guard) {
                    MemoryAdditionOutcome::Saved(receipt) => {
                        if !receipt.still_current() {
                            s.failed = true;
                            return Err(err());
                        }
                        p.result = json!({"status":"saved","target":target.as_str()}).to_string();
                        Artifact::MemorySaved(receipt)
                    }
                    _ => {
                        s.failed = true;
                        return Err(err());
                    }
                }
            }
            Artifact::SkillPatch(candidate)=>{
                // The already-relayed old skill is still pinned. The host
                // serializes this exact CAS with cancellation and records the
                // opaque outcome. Stop afterward rather than silently rebind
                // a stale prior artifact or continue inference.
                let guard=||self.scope_current()&&self.state_current(&s);
                let _outcome=(self.patch_commit)(candidate,&guard);
                s.failed=true;
                return Err(err());
            }
            Artifact::SkillProposal(candidate)=>{
                let name=candidate.name().to_owned();
                let guard=||self.scope_current()&&self.state_current(&s);
                match (self.skill_commit)(candidate,&guard){
                    PortableSkillCreateOutcome::Saved(receipt)=>{
                        if !receipt.still_current(&self.binding.scope.home,&self.binding.policy){
                            s.failed=true;return Err(err());
                        }
                        p.result=json!({"status":"saved","name":name}).to_string();
                        Artifact::SkillSaved(receipt)
                    },
                    _=>{s.failed=true;return Err(err());},
                }
            },
            other => other,
        };
        let result = p.result.clone();
        s.completed.push(p);
        Ok(result)
    }
}
/// Opaque controller retained by the SAME native host worker and claim.
/// Separate scoped review methods are unavailable to generic tool approval.
#[derive(Clone)]
pub struct ScopedToolController(Arc<Runtime>);
impl ScopedToolController {
    pub fn new(
        approved: ApprovedScopedTurn,
        broker: Arc<ApprovalBroker>,
        interrupt: InterruptController,
        external_current: Arc<dyn Fn() -> bool + Send + Sync>,
        memory_commit: ScopedMemoryCommit,
    ) -> Result<Self, AgentError> {
        if approved.create_skill().is_some()||approved.patch_skill().is_some(){return Err(refused());}
        Self::new_with_skill_create(approved,broker,interrupt,external_current,memory_commit,
            Arc::new(|_,_|PortableSkillCreateOutcome::NotPublished))
    }
    pub fn new_with_skill_create(approved:ApprovedScopedTurn,broker:Arc<ApprovalBroker>,interrupt:InterruptController,
        external_current:Arc<dyn Fn()->bool+Send+Sync>,memory_commit:ScopedMemoryCommit,skill_commit:ScopedSkillCreateCommit)->Result<Self,AgentError>{
        if approved.patch_skill().is_some(){return Err(refused());}
        Self::build(approved,broker,interrupt,external_current,memory_commit,skill_commit,Arc::new(|_,_|PortableSkillPatchOutcome::NotPublished))
    }
    pub fn new_with_skill_patch(approved:ApprovedScopedTurn,broker:Arc<ApprovalBroker>,interrupt:InterruptController,
        external_current:Arc<dyn Fn()->bool+Send+Sync>,patch_commit:ScopedSkillPatchCommit)->Result<Self,AgentError>{
        if approved.patch_skill().is_none()||approved.create_skill().is_some()||approved.write_target().is_some(){return Err(refused());}
        Self::build(approved,broker,interrupt,external_current,Arc::new(|_,_|MemoryAdditionOutcome::Refused),Arc::new(|_,_|PortableSkillCreateOutcome::NotPublished),patch_commit)
    }
    fn build(approved:ApprovedScopedTurn,broker:Arc<ApprovalBroker>,interrupt:InterruptController,
        external_current:Arc<dyn Fn()->bool+Send+Sync>,memory_commit:ScopedMemoryCommit,skill_commit:ScopedSkillCreateCommit,
        patch_commit:ScopedSkillPatchCommit)->Result<Self,AgentError>{

        let runtime = Arc::new(Runtime {
            binding: approved.binding,
            history: approved.history,
            memory: approved.memory,
            state: Mutex::new(TurnState {
                inventory: approved.inventory,selected:approved.selected,
                write_baseline: approved.write_baseline,
                create_baseline:approved.create_baseline,patch_baseline:approved.patch_baseline,
                pending: None,
                prepared: None,
                completed: Vec::new(),
                failed: false,
            }),
            broker,
            external_current,
            memory_commit,skill_commit,patch_commit,
            interrupt,
            started: AtomicBool::new(false),
        });
        if !runtime.current() {
            return Err(refused());
        }
        Ok(Self(runtime))
    }
    pub fn still_current(&self) -> bool {
        self.0.current()
    }
    pub fn review(&self) -> Option<ScopedReadReview> {
        if !self.0.current() {
            return None;
        }
        let review = self
            .0
            .broker
            .scoped_review(&self.0.binding.scope.home, &self.0.binding.scope.session)?;
        self.0.current().then_some(review)
    }
    /// Bind a literal pending projection to the exact conversation snapshot
    /// the owner UI will display. No new data read or grant is issued here.
    pub fn review_matches(
        &self,
        id: &str,
        snapshot: Option<&crate::session_scope::HttpSessionSnapshot>,
    ) -> bool {
        let scope = &self.0.binding.scope;
        if snapshot.is_some_and(|s| s.identity != scope.identity || s.revision != scope.revision) {
            return false;
        }
        self.review().is_some_and(|r| r.id == id)
    }
    pub fn decide(&self, id: &str, decision: ReviewDecision) -> bool {
        if !self.0.current() {
            self.0.interrupt.interrupt(None);
            self.0.broker.cancel_all();
            return false;
        }
        self.0.broker.decide_scoped(
            &self.0.binding.scope.home,
            &self.0.binding.scope.session,
            id,
            decision,
        )
    }
    pub fn memory_write_review(&self) -> Option<ScopedMemoryWriteReview> {
        if !self.0.current() {
            return None;
        }
        let review = self
            .0
            .broker
            .memory_write_review(&self.0.binding.scope.home, &self.0.binding.scope.session)?;
        self.0.current().then_some(review)
    }
    /// Bind only the exact private pending write projection, never a stale
    /// review ID or a different conversation's physical snapshot.
    pub fn memory_write_review_matches(&self,id:&str,snapshot:Option<&crate::session_scope::HttpSessionSnapshot>)->bool{
        let scope=&self.0.binding.scope;
        if snapshot.is_some_and(|s|s.identity!=scope.identity||s.revision!=scope.revision){return false;}
        self.memory_write_review().is_some_and(|r|r.id==id)
    }
    pub fn decide_memory_write(&self, id: &str, decision: ReviewDecision) -> bool {
        if !self.0.current() {
            self.0.interrupt.interrupt(None);
            self.0.broker.cancel_all();
            return false;
        }
        self.0.broker.decide_memory_write(
            &self.0.binding.scope.home,
            &self.0.binding.scope.session,
            id,
            decision,
        )
    }
    pub fn skill_create_review(&self)->Option<ScopedSkillCreateReview>{
        if !self.0.current(){return None;}
        let review=self.0.broker.skill_create_review(&self.0.binding.scope.home,&self.0.binding.scope.session)?;
        self.0.current().then_some(review)
    }
    pub fn skill_create_review_matches(&self,id:&str,snapshot:Option<&crate::session_scope::HttpSessionSnapshot>)->bool{
        let scope=&self.0.binding.scope;
        if snapshot.is_some_and(|s|s.identity!=scope.identity||s.revision!=scope.revision){return false;}
        self.skill_create_review().is_some_and(|r|r.id==id)
    }
    pub fn decide_skill_create(&self,id:&str,decision:ReviewDecision)->bool{
        if !self.0.current(){
            self.0.interrupt.interrupt(None);self.0.broker.cancel_all();return false;
        }
        self.0.broker.decide_skill_create(&self.0.binding.scope.home,&self.0.binding.scope.session,id,decision)
    }
    pub fn skill_patch_review(&self)->Option<ScopedSkillPatchReview>{
        if !self.0.current(){return None;}
        let review=self.0.broker.skill_patch_review(&self.0.binding.scope.home,&self.0.binding.scope.session)?;
        self.0.current().then_some(review)
    }
    pub fn skill_patch_review_matches(&self,id:&str,snapshot:Option<&crate::session_scope::HttpSessionSnapshot>)->bool{
        let scope=&self.0.binding.scope;
        if snapshot.is_some_and(|s|s.identity!=scope.identity||s.revision!=scope.revision){return false;}
        self.skill_patch_review().is_some_and(|r|r.id==id)
    }
    pub fn decide_skill_patch(&self,id:&str,decision:ReviewDecision)->bool{
        if !self.0.current(){self.0.interrupt.interrupt(None);self.0.broker.cancel_all();return false;}
        self.0.broker.decide_skill_patch(&self.0.binding.scope.home,&self.0.binding.scope.session,id,decision)
    }
    /// Trusted worker lifecycle cleanup after terminal commit/failure. The
    /// owner projection cannot retain content or keep the claim alive.
    pub fn close_receipts(&self) {
        if let Ok(mut state) = self.0.state.lock() {
            state.failed = true;
            state.inventory = None;state.selected=None;
            state.write_baseline = None;
            state.create_baseline=None;state.patch_baseline=None;
            state.pending = None;
            state.prepared = None;
            state.completed.clear();
        }
        self.0.broker.cancel_all();
    }
    fn callback(&self) -> ApprovalCallback {
        let runtime = self.0.clone();
        Arc::new(move |request| {
            let outcome = (|| {
                let projection = runtime.prepare(request)?;
                let wait = runtime
                    .broker
                    .scoped_callback(
                        runtime.binding.scope.home.clone(),
                        runtime.binding.scope.session.clone(),
                        request,
                        projection,
                    )
                    .ok()?;
                if !runtime.current() {
                    return None;
                }
                let grant = wait()?;
                if !runtime.current() {
                    return None;
                }
                let mut state = runtime.state.lock().ok()?;
                let prepared = state.prepared.as_mut()?;
                if prepared.call.id != request.call_id
                    || prepared.selection.arguments() != request.arguments
                {
                    return None;
                }
                prepared.approved = true;
                Some(grant)
            })();
            if outcome.is_none() {
                runtime.fail();
            }
            outcome
        })
    }
}
struct ScopedProvider {
    runtime: Arc<Runtime>,
    inner: Arc<dyn LlmProvider>,
    schemas: Vec<ToolSchema>,
    prompt: String,
    prior: Vec<Message>,
    request_budget:ReviewedRequestBudget,
}
#[async_trait::async_trait]
impl LlmProvider for ScopedProvider {
    async fn chat_completion(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
        _: Option<f64>,
        model: Option<&str>,
        extra: Option<&Value>,
    ) -> Result<LlmResponse, AgentError> {
        let b = &self.runtime.binding;
        if !self.runtime.current()
            || model != Some(b.model.as_str())
            || max_tokens != Some(1024)
            || extra.is_some()
            || tools != self.schemas.as_slice()
            || !b.matches(&b.scope, &b.model, self.inner.as_ref())
        {
            return Err(refused());
        }
        let index = 1 + self.prior.len();
        if messages.len() <= index
            || messages[0] != Message::system(&self.prompt)
            || messages[1..index] != self.prior[..]
            || messages[index] != Message::user(&b.question)
        {
            return Err(refused());
        }
        let count = {
            let state = self.runtime.state.lock().map_err(|_| refused())?;
            if state.pending.is_some()
                || state.prepared.is_some()
                || messages.len() != index + 1 + state.completed.len() * 2
            {
                return Err(refused());
            }
            for (i, c) in state.completed.iter().enumerate() {
                if messages[index + 1 + i * 2]
                    != Message::assistant_with_tool_calls(None, vec![c.call.clone()])
                    || messages[index + 2 + i * 2] != Message::tool_result(&c.call.id, &c.result)
                {
                    return Err(refused());
                }
            }
            state.completed.len()
        };
        let deadline=self.request_budget.deadline().ok_or_else(refused)?;
        let response = tokio::select! {biased;
            _=async{while !self.runtime.interrupt.is_interrupted(){tokio::time::sleep(Duration::from_millis(10)).await;}}=>return Err(refused()),
            result=tokio::time::timeout_at(tokio::time::Instant::from_std(deadline),self.inner.chat_completion(messages,tools,max_tokens,None,Some(&b.model),None))=>result.map_err(|_|refused())?.map_err(|_|refused())?,
        };
        if !self.runtime.current()
            || response.message.role != MessageRole::Assistant
            || response.message.reasoning_content.is_some()
        {
            return Err(refused());
        }
        match response.message.tool_calls.as_deref().unwrap_or_default() {
            [] if self.runtime.state.lock().is_ok_and(|state|self.runtime.all_selected_observed(&state))
                && response.finish_reason.as_deref() == Some("stop")
                && response
                    .message
                    .content
                    .as_ref()
                    .is_some_and(|s| !s.trim().is_empty() && s.len() <= MAX_REPLY) =>
            {
                Ok(response)
            }
            [call]
                if count < b.selected_paths.as_ref().map_or(MAX_TOOL_READS+usize::from(b.write_target.is_some()||b.create_skill.is_some()||b.patch_skill.is_some()),|paths|paths.len()+1)
                    && response.finish_reason.as_deref() == Some("tool_calls")
                    && response
                        .message
                        .content
                        .as_deref()
                        .is_none_or(str::is_empty) =>
            {
                let selection = Selection::from_call(call,b.selected_paths.as_deref()).ok_or_else(refused)?;
                let mut state = self.runtime.state.lock().map_err(|_| refused())?;
                if state
                    .completed
                    .iter()
                    .any(|c| c.call.id==call.id || (c.selection.tool()==selection.tool()
                        &&!(b.selected_paths.is_some()&&matches!((&c.selection,&selection),(Selection::File(a),Selection::File(b)) if a!=b))))
                    || matches!(&selection,Selection::Skill(name) if !b.skills.contains(name))
                    || matches!(&selection,Selection::Memory(target,_) if b.write_target!=Some(*target))
                    || matches!(&selection,Selection::SkillCreate(name,_) if b.create_skill.as_ref()!=Some(name))
                    || matches!(&selection,Selection::SkillPatch(name,revision,..) if b.patch_skill.as_ref()!=Some(name)||!state.completed.iter().any(|c|c.approved&&matches!(&c.artifact,Artifact::Skill(skill) if skill.id()==name&&skill.revision()==revision)))
                {
                    return Err(refused());
                }
                state.pending = Some(call.clone());
                Ok(response)
            }
            _ => Err(refused()),
        }
    }
    fn chat_completion_stream(
        &self,
        _: &[Message],
        _: &[ToolSchema],
        _: Option<u32>,
        _: Option<f64>,
        _: Option<&str>,
        _: Option<&Value>,
    ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
        Box::pin(futures::stream::once(async { Err(refused()) }))
    }
}
impl ReviewedProjectAgent {
    /// Same AgentLoop, selected profile, provider and existing owner claim.
    /// Result omits raw tool bodies before the ordinary exact receipt append.
    pub async fn run_scoped(
        self,
        controller: ScopedToolController,
    ) -> Result<(AgentResult, ScopedToolController), AgentError> {
        let runtime = controller.0.clone();
        let b = &runtime.binding;
        if runtime.started.swap(true, Ordering::AcqRel)
            || !runtime.current()
            || !b.matches(&self.scope, &self.model, self.provider.as_ref())
            || runtime
                .history
                .as_ref()
                .is_some_and(|h| !h.matches(&self.scope, &self.model, self.provider.as_ref()))
            || runtime
                .memory
                .as_ref()
                .is_some_and(|m| !m.matches(&self.scope, &self.model, self.provider.as_ref()))
        {
            return Err(refused());
        }
        let mut registry = ToolRegistry::new();
        for (tool,key,description) in [
            ("skill_view","name","Load one selected portable skill by exact qualified name. Requires owner content review."),
            ("read_file","path","Read one safe immediate registered project root text file. Requires owner content review. No pagination or alternate paths."),
        ]{
            let (description,value)=if tool=="read_file"{
                match b.selected_paths.as_ref(){Some(paths)=>("Read a distinct exact selected project text path (one separate literal owner review per file). No discovery or pagination.",json!({"type":"string","enum":paths})),None=>(description,json!({"type":"string"}))}
            }else{(description,json!({"type":"string"}))};
            let schema=ToolSchema::new(tool,description,JsonSchema::object([(key.to_owned(),value)].into_iter().collect(),vec![key.to_owned()]));
            let state=runtime.clone();
            registry.register(tool,schema,Arc::new(move|args|state.dispatch(tool,args)));
        }
        if let Some(target) = b.write_target {
            let schema=ToolSchema::new("memory","Propose one exact memory addition for separate owner approval; no write before approval.",
                JsonSchema::object([
                    ("action".into(),json!({"type":"string","enum":["add"]})),
                    ("target".into(),json!({"type":"string","enum":[target.as_str()]})),
                    ("content".into(),json!({"type":"string","maxLength":1024}))
                ].into_iter().collect(),vec!["action".into(),"target".into(),"content".into()]));
            let state = runtime.clone();
            registry.register(
                "memory",
                schema,
                Arc::new(move |args| state.dispatch("memory", args)),
            );
        }
        if let Some(name)=b.create_skill.as_ref(){
            let schema=ToolSchema::new("skill_manage","Propose one new portable text SKILL.md. Separate exact owner approval required; no overwrite or automatic use.",
                JsonSchema::object([
                    ("action".into(),json!({"type":"string","enum":["create"]})),
                    ("name".into(),json!({"type":"string","enum":[name]})),
                    ("content".into(),json!({"type":"string","maxLength":2*nero_skills::MAX_REVIEWED_PROMPT_SKILL_BYTES})),
                ].into_iter().collect(),vec!["action".into(),"name".into(),"content".into()]));
            let state=runtime.clone();
            registry.register("skill_manage",schema,Arc::new(move|args|state.dispatch("skill_manage",args)));
        }
        if let Some(name)=b.patch_skill.as_ref(){
            let schema=ToolSchema::new("skill_manage","After separately approved skill_view of the exact selected skill, propose one literal body patch. Separate full owner approval. No other mutation.",
                JsonSchema::object([
                    ("action".into(),json!({"type":"string","enum":["patch"]})),
                    ("name".into(),json!({"type":"string","enum":[name]})),
                    ("expected_revision".into(),json!({"type":"string"})),
                    ("old_string".into(),json!({"type":"string","maxLength":nero_skills::MAX_REVIEWED_PROMPT_SKILL_BYTES})),
                    ("new_string".into(),json!({"type":"string","maxLength":nero_skills::MAX_REVIEWED_PROMPT_SKILL_BYTES})),
                ].into_iter().collect(),vec!["action".into(),"name".into(),"expected_revision".into(),"old_string".into(),"new_string".into()]));
            let state=runtime.clone();registry.register("skill_manage",schema,Arc::new(move|args|state.dispatch("skill_manage",args)));
        }
        let schemas = registry.schemas();
        let mut prompt=if let Some(paths)=b.selected_paths.as_ref(){
            format!("You are Nero. Answer the owner's request from observed evidence. Selected portable skill IDs: {}. Use skill_view for an applicable selected skill. Read every exact selected path once via read_file, separately approved: {}. Each content read requires separate owner approval. No other file, search, retry, discovery or pagination. Do not answer before all selected file contents are received. No commands, project file modifications, tests or other tools; never claim executed work.",b.skills.join(", "),paths.join(", "))
        }else{
            format!("You are Nero. Answer the owner's request from observed evidence. Selected portable skill IDs: {}. Use skill_view for an applicable selected skill, and read_file for one immediate file in the selected registered project. Each content read requires separate owner approval. No commands, project file modifications, tests or other tools; never claim executed work.",b.skills.join(", "))
        };
        if let Some(target) = b.write_target {
            prompt.push_str(&format!(" You may additionally propose one literal memory addition to target {} with memory(action=add,target,content). Owner approval of the exact addition is required; claim saved only when tool result confirms it.",target.as_str()));
        }
        if let Some(name)=b.create_skill.as_ref(){
            prompt.push_str(&format!(" You may propose one new local portable reusable method with skill_manage(action=create,name={},content=literal SKILL.md). The owner must separately approve the exact document; no overwrite, edits, attachments or automatic use. Claim saved only after the tool confirms. Never request another write.",name));
        }
        if let Some(name)=b.patch_skill.as_ref(){
            prompt.push_str(&format!(" After an approved skill_view of {}, you may propose a single exact body replacement via skill_manage(action=patch,name,expected_revision,old_string,new_string). Never propose before the approved read. Do not change metadata or use the new version automatically. The owner sees the full candidate and separately decides; the turn ends after publication.",name));
        }
        let mut prior = runtime
            .history
            .as_ref()
            .map(|h| h.messages().to_vec())
            .unwrap_or_default();
        if let Some(memory) = runtime.memory.as_ref() {
            prior.push(Message::user(memory.context_message()));
        }
        let provider = Arc::new(ScopedProvider {
            runtime: runtime.clone(),
            inner: self.provider,
            schemas,
            prompt: prompt.clone(),
            prior: prior.clone(),
            request_budget:self.request_budget.for_read_only(b.write_target.is_none()&&b.create_skill.is_none()&&b.patch_skill.is_none()),
        });
        let mut config = reviewed_agent_config(
            &self.scope,
            self.model,
            self.approval,
            b.selected_paths.as_ref().map_or(if b.write_target.is_some()||b.create_skill.is_some()||b.patch_skill.is_some(){4}else{3},|p|p.len() as u32+2),
        );
        config.skill_settings = b.policy.clone();
        let agent = AgentLoop::with_interrupt(config, Arc::new(registry), provider, self.interrupt)
            .with_host_reviewed_prompt(prompt)
            .with_approval_callback(controller.callback());
        let mut messages = prior;
        messages.push(Message::user(&b.question));
        let mut result = agent.run(messages, None).await?;
        if !result.finished_naturally || result.interrupted || !runtime.current()||!runtime.state.lock().is_ok_and(|s|runtime.all_selected_observed(&s)) {
            return Err(refused());
        }
        // Preserve structural correlation but never write the read body,
        // approved artifact name or revision directly to session history.
        let start = result
            .messages
            .iter()
            .rposition(|m| {
                m.role == MessageRole::User && m.content.as_deref() == Some(b.question.as_str())
            })
            .ok_or_else(refused)?;
        let mut correlation = std::collections::HashMap::new();
        for message in result.messages.iter_mut().skip(start + 1) {
            if let Some(calls) = message.tool_calls.as_mut() {
                for call in calls {
                    let fresh = uuid::Uuid::new_v4().to_string();
                    if correlation.insert(call.id.clone(), fresh.clone()).is_some() {
                        return Err(refused());
                    }
                    call.id = fresh;
                    call.function.arguments = "{}".into();
                }
            }
            if message.role == MessageRole::Tool {
                let id = message
                    .tool_call_id
                    .as_ref()
                    .and_then(|id| correlation.remove(id))
                    .ok_or_else(refused)?;
                message.tool_call_id = Some(id);
                message.content = Some("Reviewed tool result omitted from saved history.".into());
            }
        }
        if !correlation.is_empty() {
            return Err(refused());
        }
        Ok((result, controller))
    }
}
