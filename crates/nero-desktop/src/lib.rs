//! Native Rust desktop recreation of the saved Nero workspace reference.
//! Shared same-conversation PreviewTabs state from the web renderer, real
//! local session store, independent dock and Activity/Files/Customize overlay.
pub mod store;
mod utc_worker;
pub use store::Store;

use eframe::egui::{
    self, Align, Color32, Context, Frame, Layout, Rect, RichText, ScrollArea, Ui, Vec2,
};
use nero_agent::approval_broker::{ApprovalBroker, ReviewDecision};
use nero_agent::project_files::{FilesReview, ProjectFilesPanel, FilesTextReview, FilesTextArtifact};
use nero_config::local_model_setup::{self,ConfiguredModelSelection,LocalModelReview,LocalModelSaved,ConversationMode,AgentTimingMode,AgentTimingChoice};
use nero_config::config::ConversationChoice;
use nero_server::native_chat::reviewed_agent::DefaultAgentComposer;
use nero_config::project_registry::{ProjectEntry, ProjectEntryKind, ProjectStatus, ProjectStore, ProjectSummary};
use nero_server::native_settings::NativeSettings;
use nero_server::reviewed_agent_ui::{ReviewedAgentUi,SkillCreateReceiptInbox,AgentView,DISCLOSURE,SKILL_DISCLOSURE,PROJECT_CONTEXT_DISCLOSURE,MEMORY_CONTEXT_DISCLOSURE,HISTORY_DISCLOSURE,SCOPED_SCOPE_DISCLOSURE,SCOPED_TOOL_DISCLOSURE,SCOPED_MEMORY_WRITE_SCOPE_DISCLOSURE,SCOPED_MEMORY_WRITE_DISCLOSURE,MEMORY_RECEIPT_LIFETIME,MEMORY_RECEIPT_PARTIAL,SCOPED_SKILL_CREATE_SCOPE_DISCLOSURE,SCOPED_SKILL_CREATE_DISCLOSURE,SKILL_RECEIPT_LIFETIME,SKILL_RECEIPT_PARTIAL,SCOPED_SKILL_PATCH_SCOPE_DISCLOSURE,SCOPED_SKILL_PATCH_DISCLOSURE,SKILL_PATCH_RECEIPT_PARTIAL,SELECTED_FILES_SCOPE_DISCLOSURE};
use nero_server::native_chat::reviewed_agent::{ScopedMemoryTerminalReceipt,MemoryTerminalPublication,SkillTerminalPublication};
use nero_server::desktop_utc::{DesktopUtcDecision,DesktopUtcOutcome,DesktopUtcPilot,DesktopUtcReview,DesktopUtcReplyReadDecision,DesktopUtcForwardReview,DesktopUtcForwardDecision,DesktopUtcReplyOutcome};
use nero_server::native_skill_compat::{DescriptionReport,DescriptionSelection,SkillSelection,SkillReport,SkillReview};
use nero_server::native_rename::{self,RenameReview,MAX_TITLE_CHARS};
use nero_server::native_search::{self,SearchHit,MAX_QUERY_CHARS};
use nero_server::native_tasks::{TaskSelection,TaskSnapshot,SNAPSHOT_TTL};
use nero_server::native_chat::{self, NativeTextContext, SendForm, MAX_PROMPT_BYTES};
use nero_server::native_workspace::{title, ChatComposer, NavigationPage, PreviewTabs, ResponseMode, Session, VisibleMessage};
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, TryRecvError},
    Arc,
};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OverlayTab {
    Activity,
    Files,
    Customize,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
enum AgentContextChoice {
    #[default]
    None,
    History,
    Skill(String),
    Project(String),
    ScopedProject{project:String,skill:String,history:bool,memory:Option<nero_config::curated_memory::Target>,write:Option<nero_config::curated_memory::Target>,create_skill:Option<String>,patch_skill:bool,selected_files:Option<[String;3]>},
    Memory(nero_config::curated_memory::Target),
}
// Preserve exact typed relative names. This is a lexical UI filter only;
// the reviewed registry/host performs authoritative metadata and identity
// checks. No filesystem read, normalization, glob or discovery here.
fn selected_file_paths(fields:&[String;3])->Option<Vec<String>>{
    if fields[0].is_empty()||fields[1].is_empty(){return None;}
    let paths=fields.iter().filter(|p|!p.is_empty()).collect::<Vec<_>>();
    if paths.iter().enumerate().any(|(i,path)|path.len()>384||!(1..=3).contains(&path.split('/').count())
        ||paths[..i].contains(path)
        ||!path.split('/').all(|c|!c.is_empty()&&c.len()<=128&&!c.starts_with('.')&&!c.ends_with('.')
            &&c.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'_'|b'-'|b'.')))){return None;}
    Some(paths.into_iter().cloned().collect())
}
fn patch_skill_id_candidate(id:&str)->bool{
    !id.is_empty()&&id.len()<=64&&id!="nero-agent"
        &&id.as_bytes().first().is_some_and(|b|b.is_ascii_lowercase()||b.is_ascii_digit())
        &&id.bytes().all(|b|b.is_ascii_lowercase()||b.is_ascii_digit()||matches!(b,b'.'|b'-'|b'_'))
}
impl AgentContextChoice {
    fn none(&self)->bool{matches!(self,Self::None)}
    fn label(&self)->String{
        use nero_config::curated_memory::Target;
        match self{
            Self::None=>"+ Add context".into(),
            Self::History=>"Conversation history".into(),
            Self::Skill(_)=>"Reusable skill".into(),
            Self::Project(id)=>format!("Project: {id}"),
            Self::ScopedProject{project,history,..}=>if *history{format!("Review {project} + history")}else{format!("Review project: {project}")},
            Self::Memory(Target::Memory)=>"Memory notes".into(),
            Self::Memory(Target::User)=>"User notes".into(),
        }
    }
}

/// Local layout preferences only; no profile data or authority.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum PanelWidth { Compact, Default, Wide }
impl PanelWidth {
    fn label(self)->&'static str {match self{Self::Compact=>"Compact",Self::Default=>"Default",Self::Wide=>"Wide"}}
    fn sidebar(self,width:f32)->f32 {match self{Self::Compact=>206.,Self::Default=>(width*0.18).clamp(206.,276.),Self::Wide=>276.}}
    fn preview(self,width:f32)->f32 {match self{Self::Compact=>320.,Self::Default=>(width*0.375).clamp(280.,580.),Self::Wide=>580.}}
}
const SIDEBAR_MIN:f32=206.;
const SIDEBAR_MAX:f32=320.;
const PREVIEW_MIN:f32=280.;
const PREVIEW_MAX:f32=580.;
// Preserve at least 320 logical points inside the chat's 14pt margins,
// including a small separator/rounding allowance.
const CHAT_OUTER_MIN:f32=352.;
const WIDE_DOCK_BREAK:f32=1100.;
const SIDEBAR_BREAK:f32=760.;

#[derive(Clone, Debug, Default)]
pub struct LayoutProof {
    pub workspace_header:Option<Rect>,
    pub header_sidebar_toggle:Option<Rect>,
    pub header_layout_menu:Option<Rect>,
    pub sidebar_width_options:Vec<(PanelWidth,Rect)>,
    pub preview_width_options:Vec<(PanelWidth,Rect)>,
    pub header_title:Option<Rect>,
    pub header_workspace_toggle:Option<Rect>,
    pub tab_scroll_viewport:Option<Rect>,
    pub preview_add:Option<Rect>,
    pub sidebar: Option<Rect>,
    pub sidebar_current: Option<String>,
    pub sidebar_current_count: usize,
    pub sidebar_current_rect: Option<Rect>,
    pub sidebar_row_widths: Vec<f32>,
    pub search_visible: bool,
    pub search_button: Option<Rect>,
    pub search_results: Vec<Rect>,
    pub rename_button: Option<Rect>,
    pub rename_visible:bool,
    pub rename_input:Option<Rect>,
    pub rename_save:Option<Rect>,
    pub chat: Option<Rect>,
    pub dock: Option<Rect>,
    pub overlay: Option<Rect>,
    pub overlay_close: Option<Rect>,
    pub tab_rects: Vec<Rect>,
    pub visible_tab_titles: Vec<String>,
    pub composer_enabled: bool,
    pub conversation_column: Option<Rect>,
    pub composer_rect: Option<Rect>,
    pub composer_editor:Option<Rect>,
    pub composer_model_pill:Option<Rect>,
    pub composer_model_label:Option<String>,
    pub model_menu_visible:bool,
    pub model_menu_rows:Vec<(String,bool,Rect)>,
    pub model_menu_manual:Option<Rect>,
    pub composer_details: Option<Rect>,
    pub agent_mode_button:Option<Rect>,
    pub default_agent_context_review:Option<Rect>,
    pub conversation_mode_choices:Vec<(ConversationChoice,Rect)>,
    pub timing_setting_choices:Vec<(AgentTimingChoice,Rect)>,
    pub timing_setting_status:Option<AgentTimingMode>,
    pub timing_setting_review_visible:bool,
    pub timing_setting_cancel:Option<Rect>,
    pub default_agent_composer:bool,
    pub agent_start_button:Option<Rect>,
    pub agent_context_picker:Option<Rect>,
    pub agent_context_options:Vec<(String,Rect)>,
    pub agent_context_menu_clip:Option<Rect>,
    pub agent_context_skill_input:Option<Rect>,
    pub agent_question_rect:Option<Rect>,
    pub agent_ready_footer:Option<Rect>,

    pub agent_skill_review_button:Option<Rect>,
    pub agent_skill_approve_button:Option<Rect>,
    pub agent_skill_deny_button:Option<Rect>,
    pub agent_skill_review_visible:bool,
    pub agent_project_review_button:Option<Rect>,
    pub agent_project_approve_button:Option<Rect>,
    pub agent_project_deny_button:Option<Rect>,
    pub agent_project_review_visible:bool,
    pub agent_memory_review_button:Option<Rect>,
    pub agent_memory_approve_button:Option<Rect>,
    pub agent_memory_deny_button:Option<Rect>,
    pub agent_memory_review_visible:bool,
    pub history_setting_review_button:Option<Rect>,
    pub agent_history_review_button:Option<Rect>,
    pub agent_history_approve_button:Option<Rect>,
    pub agent_history_deny_button:Option<Rect>,
    pub agent_history_review_visible:bool,
    pub agent_scoped_skill_input:Option<Rect>,
    pub agent_scoped_roster_find:Option<Rect>,
    pub agent_scoped_roster_picker:Option<Rect>,
    pub agent_scoped_roster_close:Option<Rect>,
    pub agent_scoped_roster_options:Vec<(String,Rect)>,
    pub agent_scoped_roster_visible:bool,
    pub agent_scoped_memory_picker:Option<Rect>,
    pub agent_scoped_memory_options:Vec<(Option<nero_config::curated_memory::Target>,Rect)>,
    pub agent_scoped_memory_review_visible:bool,
    pub agent_scoped_write_picker:Option<Rect>,
    pub agent_scoped_write_options:Vec<(Option<nero_config::curated_memory::Target>,Rect)>,
    pub agent_scoped_write_scope_visible:bool,
    pub agent_scoped_write_review_visible:bool,
    pub agent_scoped_write_approve:Option<Rect>,
    pub agent_scoped_write_deny:Option<Rect>,
    pub memory_receipt_visible:bool,
    pub memory_receipt_ack:Option<Rect>,
    pub memory_receipt_status:Option<&'static str>,
    pub memory_receipt_chat_saved:Option<bool>,
    pub memory_close_blocked:bool,
    pub agent_scoped_create_option:Option<Rect>,
    pub agent_scoped_create_name:Option<Rect>,
    pub agent_scoped_create_scope_visible:bool,
    pub agent_scoped_create_review_body:Option<Rect>,
    pub agent_scoped_create_review_extent:f32,
    pub agent_scoped_create_review_offset:f32,
    pub agent_scoped_create_review_visible:bool,
    pub agent_scoped_create_approve:Option<Rect>,
    pub agent_scoped_create_deny:Option<Rect>,
    pub skill_receipt_status:Option<&'static str>,
    pub skill_receipt_chat_saved:Option<bool>,
    pub agent_selected_files_option:Option<Rect>,
    pub agent_selected_files_inputs:Vec<Rect>,
    pub agent_selected_files_scope_visible:bool,
    pub agent_selected_files_tool_visible:bool,
    pub agent_selected_files_tool_approve:Option<Rect>,
    pub agent_selected_files_tool_deny:Option<Rect>,
    pub agent_scoped_patch_option:Option<Rect>,
    pub agent_scoped_patch_scope_visible:bool,
    pub agent_scoped_patch_review_visible:bool,
    pub agent_scoped_patch_approve:Option<Rect>,
    pub agent_scoped_patch_deny:Option<Rect>,
    pub skill_patch_receipt_visible:bool,
    pub skill_receipt_visible:bool,
    pub skill_receipt_ack:Option<Rect>,
    pub skill_close_blocked:bool,
    pub agent_scoped_review_button:Option<Rect>,
    pub agent_scoped_scope_visible:bool,
    pub agent_scoped_scope_approve:Option<Rect>,
    pub agent_scoped_scope_deny:Option<Rect>,
    pub agent_scoped_tool_visible:bool,
    pub agent_scoped_tool_approve:Option<Rect>,
    pub agent_scoped_tool_deny:Option<Rect>,
    pub agent_approve_button:Option<Rect>,
    pub agent_deny_button:Option<Rect>,
    pub agent_exit_button:Option<Rect>,
    pub agent_review_pending:bool,
    pub agent_saved:bool,
    pub configure_model: Option<Rect>,
    pub model_review_button: Option<Rect>,
    pub agent_setting_review_button: Option<Rect>,
    pub model_save_button: Option<Rect>,
    pub model_reload_button: Option<Rect>,
    pub model_review_visible: bool,
    pub empty_prompt: Option<Rect>,
    pub response_mode: Option<ResponseMode>,
    pub utc_visible: bool,
    pub utc_start: Option<Rect>,
    pub utc_approve: Option<Rect>,
    pub utc_deny: Option<Rect>,
    pub utc_cancel: Option<Rect>,
    pub utc_review_pending: bool,
    pub utc_captured: bool,
    pub utc_reply_start: Option<Rect>,
    pub utc_forward_pending: bool,
    pub utc_forward_approve: Option<Rect>,
    pub utc_forward_deny: Option<Rect>,
    pub utc_reply_answer: bool,
    pub send_button: Option<Rect>,
    pub sending: bool,
    pub pending_message_rect:Option<Rect>,
    pub pending_status_rect:Option<Rect>,
    pub latest_assistant_rect:Option<Rect>,
    pub transcript_viewport:Option<Rect>,
    pub transcript_at_bottom:bool,
    pub transcript_offset:f32,
    pub jump_latest_button:Option<Rect>,
    pub review_visible: bool,
    pub review_pending: bool,
    pub files_review_pending: bool,
    pub files_entries_count: usize,
    pub file_text_review_visible:bool,
    pub file_text_approve:Option<Rect>,
    pub file_text_choices:Vec<(String,Rect)>,
    pub file_artifact_visible:bool,
    pub file_artifact_blocks:usize,
    pub file_artifact_close:Option<Rect>,
    pub file_artifact_raw:Option<Rect>,
    pub tasks_count: usize,
    pub tasks_evidence_count: usize,
    pub tasks_evidence_recorded_count: usize,
    pub tasks_project: Option<String>,
    pub settings_displayed: bool,
    pub settings_enabled_count: usize,
    pub settings_disabled_count: usize,
    pub skill_compat_visible:bool,
    pub skill_compat_choices:usize,
    pub skill_compat_report:bool,
    pub skill_lint_count:Option<usize>,
    pub skill_description_characters:Option<usize>,
    pub skill_description_button:Option<Rect>,
    pub skill_compat_load:Option<Rect>,
    pub skill_compat_select:Option<Rect>,
}

#[derive(Clone, Copy)]
struct Palette {
    canvas: Color32,
    sidebar: Color32,
    panel: Color32,
    text: Color32,
    muted: Color32,
    line: Color32,
    selection: Color32,
    user: Color32,
    assistant: Color32,
    composer: Color32,
}
impl Palette {
    fn new(dark: bool) -> Self {
        if dark {
            Self {
                canvas: Color32::from_rgb(24, 24, 24),
                sidebar: Color32::from_rgb(32, 32, 32),
                panel: Color32::from_rgb(36, 36, 36),
                text: Color32::from_rgb(244, 244, 245),
                muted: Color32::from_rgb(180, 180, 183),
                line: Color32::from_rgb(69, 69, 72),
                selection: Color32::from_rgb(48, 48, 50),
                user: Color32::from_rgb(48, 48, 50),
                assistant: Color32::from_rgb(24, 24, 24),
                composer: Color32::from_rgb(54, 54, 54),
            }
        } else {
            Self {
                canvas: Color32::WHITE,
                sidebar: Color32::from_rgb(247, 247, 248),
                panel: Color32::WHITE,
                text: Color32::from_rgb(32, 33, 35),
                muted: Color32::from_rgb(95, 99, 104),
                line: Color32::from_rgb(217, 218, 221),
                selection: Color32::from_rgb(231, 232, 233),
                user: Color32::from_rgb(240, 240, 241),
                assistant: Color32::WHITE,
                composer: Color32::from_rgb(247, 247, 248),
            }
        }
    }
}

struct PendingTurn {
    session: String,
    profile_generation: u64,
    view_generation: u64,
    text: String,
    started:std::time::Instant,
    cancel: Arc<AtomicBool>,
    result: Receiver<Result<native_chat::CommittedNativeTextTurn, &'static str>>,
}

struct UtcTurn {
    session: String,
    identity: nero_agent::session_scope::SessionDbIdentity,
    revision: [u8;32],
    profile_generation: u64,
    view_generation: u64,
    worker: utc_worker::Worker,
    review: Option<DesktopUtcReview>,
    mode: utc_worker::Mode,
    forward: Option<DesktopUtcForwardReview>,
    forward_approved: bool,
    decision_sent: bool,
    cancelling: bool,
    terminal: Option<utc_worker::Terminal>,
}
impl UtcTurn {
    fn cancel(&mut self) {
        if !self.cancelling {
            self.cancelling=true;
            self.review=None;self.forward=None;
            self.worker.cancel();
        }
    }
}

struct UtcReplyReceipt {
    session: String,
    identity: nero_agent::session_scope::SessionDbIdentity,
    revision: [u8;32],
    timestamp: String,
    destination: String,
    outcome: DesktopUtcReplyOutcome,
}

enum SkillWorkerResult {
    Compatibility(SkillReview),
    Description(DescriptionReport),
}

/// Ephemeral local metadata popover, bound to the exact selected
/// conversation even though choosing only opens a reviewed settings change.
struct ModelMenuScope{
    session:String,
    identity:nero_agent::session_scope::SessionDbIdentity,
    revision:[u8;32],
    profile:u64,
    view:u64,
}
struct ModelMenu{
    scope:ModelMenuScope,
    selection:Option<ConfiguredModelSelection>,
}

pub struct Desktop {
    store: Option<Store>,
    sessions: Vec<Session>,
    selected: Option<Session>,
    messages: Vec<VisibleMessage>,
    tabs: PreviewTabs,
    overlay_open: bool,
    overlay_tab: OverlayTab,
    picker_open: bool,
    sidebar_collapsed: bool,
    show_settings: bool,
    settings_summary: Option<NativeSettings>,
    skill_selection:Option<SkillSelection>,
    skill_name:String,
    skill_report:Option<SkillReport>,
    skill_description_selection:Option<DescriptionSelection>,
    skill_description:Option<DescriptionReport>,
    skill_until:Option<std::time::Instant>,
    skill_notice:Option<String>,
    skill_pending:Option<(Arc<AtomicBool>,Receiver<Result<SkillWorkerResult,nero_agent::session_scope::ScopeError>>)>,
    rename_review:Option<RenameReview>,
    rename_draft:String,
    rename_notice:Option<String>,
    rename_focus:bool,
    search_open: bool,
    search: String,
    search_hits: Vec<SearchHit>,
    search_submitted: bool,
    search_error: Option<String>,
    dark: Option<bool>,
    notice: Option<String>,
    background_notice: Option<String>,
    text_context: Option<NativeTextContext>,
    conversation_mode:Option<ConversationMode>,
    conversation_setting_status:Option<ConversationMode>,
    default_composer:Option<DefaultAgentComposer>,
    default_context_entry:Option<String>,
    // Ephemeral question display is scoped to the exact pre-dispatch row.
    default_pending_scope:Option<(nero_agent::session_scope::SessionDbIdentity,[u8;32],u64,u64)>,
    reviewed_agent:Option<ReviewedAgentUi>,
    retired_agents:Vec<ReviewedAgentUi>,
    // Process-lifetime opaque receipts; no profile path, note body or
    // historical result is displayed outside its original physical owner.
    memory_receipts:Vec<ScopedMemoryTerminalReceipt>,
    // One process-lifetime owner across all selected/retired profiles.
    // The production constructor deliberately remains legacy while the
    // separate typed skill-create UI is held.
    skill_receipts:SkillCreateReceiptInbox,
    agent_skill_create_scope:bool,
    agent_skill_patch_scope:bool,
    agent_write_scope:bool,
    agent_view:Option<AgentView>,
    agent_sent_draft:Option<String>,
    agent_context:AgentContextChoice,
    scoped_roster_open:bool,
    scoped_roster_generation:u64,
    scoped_roster_selected:Option<String>,
    model_name:String,
    model_port:String,
    model_review:Option<(u64,u64,LocalModelReview)>,
    model_menu:Option<ModelMenu>,
    configured_review_scope:Option<ModelMenuScope>,
    model_saved:Option<LocalModelSaved>,
    model_reload_required:bool,
    model_notice:Option<&'static str>,
    agent_setting_status:Option<bool>,
    history_setting_status:Option<bool>,
    composer: Option<ChatComposer>,
    draft: String,
    drafts: HashMap<String, String>,
    profile_generation: u64,
    view_generation: u64,
    pending: Option<PendingTurn>,
    chat_at_bottom:bool,
    chat_offset:f32,
    text_composer_height:f32,
    chat_bottom_offset:f32,
    jump_latest:bool,
    utc_pilot: Option<Arc<DesktopUtcPilot>>,
    utc_turn: Option<UtcTurn>,
    utc_outcome: Option<DesktopUtcOutcome>,
    utc_reply_receipt: Option<UtcReplyReceipt>,
    utc_notice: Option<&'static str>,
    approvals: Arc<ApprovalBroker>,
    review_open: bool,
    task_selection: Option<TaskSelection>,
    task_snapshot: Option<TaskSnapshot>,
    task_until: Option<std::time::Instant>,
    task_notice: Option<String>,
    files_panel: Option<ProjectFilesPanel>,
    files_choices: Vec<ProjectSummary>,
    files_review: Option<FilesReview>,
    file_text_review:Option<FilesTextReview>,
    file_artifact:Option<FilesTextArtifact>,
    file_artifact_raw:bool,
    files_entries: Vec<ProjectEntry>,
    files_until: Option<std::time::Instant>,
    files_notice: Option<String>,
    pub last_layout: LayoutProof,
}

impl Desktop {
    pub fn from_store(store: Store) -> Self {
        let mut app = Self::empty();
        app.set_store(store);
        app
    }
    fn empty() -> Self {
        Self {
            store: None,
            sessions: vec![],
            selected: None,
            messages: vec![],
            tabs: PreviewTabs::default(),
            overlay_open: false,
            overlay_tab: OverlayTab::Activity,
            picker_open: false,
            sidebar_collapsed: false,
            show_settings: false,
            settings_summary: None,
            skill_selection:None,
            skill_name:String::new(),
            skill_report:None,
            skill_description_selection:None,
            skill_description:None,
            skill_until:None,
            skill_notice:None,
            skill_pending:None,
            rename_review:None,
            rename_draft:String::new(),
            rename_notice:None,
            rename_focus:false,
            search_open: false,
            search: String::new(),
            search_hits: vec![],
            search_submitted:false,
            search_error:None,
            dark: None,
            notice: None,
            background_notice: None,
            text_context: None,
            conversation_mode:None,conversation_setting_status:None,default_composer:None,default_context_entry:None,default_pending_scope:None,
            reviewed_agent:None,
            retired_agents:vec![],
            memory_receipts:vec![],
            skill_receipts:SkillCreateReceiptInbox::default(),
            agent_skill_create_scope:false,
            agent_skill_patch_scope:false,
            agent_write_scope:false,
            agent_view:None,
            agent_sent_draft:None,
            agent_context:AgentContextChoice::None,
            scoped_roster_open:false,
            scoped_roster_generation:0,
            scoped_roster_selected:None,
            model_name:String::new(),
            model_port:local_model_setup::DEFAULT_OLLAMA_PORT.to_string(),
            model_review:None,model_menu:None,configured_review_scope:None,
            model_saved:None,
            model_reload_required:false,
            model_notice:None,
            agent_setting_status:None,
            history_setting_status:None,
            composer: None,
            draft: String::new(),
            drafts: HashMap::new(),
            profile_generation: 0,
            view_generation: 0,
            pending: None,
            chat_at_bottom:true,
            chat_offset:0.,
            text_composer_height:72.,
            chat_bottom_offset:0.,
            jump_latest:false,
            utc_pilot: None,
            utc_turn: None,
            utc_outcome: None,
            utc_reply_receipt: None,
            utc_notice: None,
            approvals: Arc::new(ApprovalBroker::default()),
            review_open: false,
            task_selection: None,
            task_snapshot: None,
            task_until: None,
            task_notice: None,
            files_panel: None,
            files_choices: vec![],
            files_review: None,
            file_text_review:None,
            file_artifact:None,
            file_artifact_raw:false,
            files_entries: vec![],
            files_until: None,
            files_notice: None,
            last_layout: LayoutProof::default(),
        }
    }
    /// Explicit local profile selection. A pending old-profile turn is
    /// cancelled before its next persistence check; its result cannot replace
    /// this profile's visible conversation or draft.
    pub fn set_store(&mut self, store: Store) {
        self.clear_model_review();
        self.close_reviewed_agent_profile();
        self.model_saved=None;self.model_reload_required=false;
        self.close_utc_profile();
        self.clear_skill_compat();
        self.clear_rename();
        self.clear_search();
        self.settings_summary=None;
        self.clear_tasks();
        self.approvals.cancel_all();
        self.clear_files();
        self.review_open = false;
        if let Some(turn) = &self.pending {
            turn.cancel.store(true, Ordering::Release);
        }
        self.profile_generation = self.profile_generation.wrapping_add(1);
        self.view_generation = self.view_generation.wrapping_add(1);
        self.chat_at_bottom=true;self.chat_offset=0.;self.chat_bottom_offset=0.;self.jump_latest=false;
        self.drafts.clear();
        self.draft.clear();
        self.composer = None;
        self.selected = None;
        self.messages.clear();
        self.clear_previews();
        self.overlay_open = false;
        self.show_settings = false;
        self.background_notice = None;
        self.notice = None;
        self.store = Some(store);
        self.conversation_mode=None;self.default_composer=None;
        self.refresh();
    }
    fn save_draft(&mut self, id: String, text: String) {
        if text.trim().is_empty() {
            return;
        }
        // In-memory only, bounded number of unrelated drafts; never reused for
        // another profile. Do not replace a newer draft with a late failure.
        if self.drafts.len() < 20 || self.drafts.contains_key(&id) {
            self.drafts.entry(id).or_insert(text);
        }
    }
    fn leave_view(&mut self) {
        self.leave_reviewed_agent_view();
        self.clear_model_review();
        self.leave_utc_view();
        self.clear_skill_compat();
        self.clear_rename();
        self.clear_search();
        self.settings_summary=None;
        self.clear_tasks();
        self.approvals.cancel_all();
        self.clear_files();
        self.review_open = false;
        self.view_generation = self.view_generation.wrapping_add(1);
        self.chat_at_bottom=true;self.chat_offset=0.;self.chat_bottom_offset=0.;self.jump_latest=false;
        self.composer = None;self.default_composer=None;
        if let Some(id) = self.selected.as_ref().map(|s| s.id.clone()) {
            let draft = std::mem::take(&mut self.draft);
            if !draft.trim().is_empty() {
                if self.drafts.len() < 20 || self.drafts.contains_key(&id) {
                    self.drafts.insert(id, draft);
                }
            }
        }
        self.draft.clear();
    }
    fn open_owned_agent(&self,store:&Store)->Option<ReviewedAgentUi>{
        ReviewedAgentUi::open_with_skill_receipts(store.home().to_path_buf(),self.skill_receipts.clone())
    }
    fn skill_receipt_blocked(&self)->bool{self.skill_receipts.blocked()}
    fn refresh(&mut self) {
        let Some(store) = self.store.clone() else {
            return;
        };
        let previous = self.selected.as_ref().map(|s| s.id.clone());
        self.leave_view();
        self.close_reviewed_agent_profile();
        self.close_utc_profile();
        let allow_context=!self.model_reload_required&&!self.skill_receipt_blocked();
        let loaded_mode=if self.model_reload_required{None}else{local_model_setup::conversation_mode_status(store.home())};
        self.text_context=if allow_context{store.text_context()}else{None};
        self.reviewed_agent=if allow_context{self.open_owned_agent(&store)}else{None};
        self.utc_pilot=if allow_context{DesktopUtcPilot::open(store.home().to_path_buf()).ok()}else{None};
        self.conversation_mode=loaded_mode.filter(|mode|local_model_setup::conversation_mode_status(store.home())==Some(*mode));
        self.clear_previews();
        self.overlay_open = false;
        self.show_settings = false;
        self.selected = None;
        self.messages.clear();
        match store.recent() {
            Ok(sessions) => {
                let next = previous
                    .filter(|id| sessions.iter().any(|s| &s.id == id))
                    .or_else(|| sessions.first().map(|s| s.id.clone()));
                self.sessions = sessions;
                self.notice = None;
                if let Some(id) = next {
                    self.load_view(&id, false);
                }
            }
            Err(err) => {
                self.sessions.clear();
                self.notice = Some(err.into());
            }
        }
    }
    fn clear_rename(&mut self){
        self.rename_review=None;self.rename_draft.clear();self.rename_notice=None;self.rename_focus=false;
    }
    fn can_rename(&self)->bool{
        self.pending.is_none()&&self.utc_turn.is_none()&&self.agent_ordinary_allowed()&&!self.show_settings&&!self.search_open&&self.store.as_ref().zip(self.selected.as_ref()).is_some_and(|(store,session)|
            self.approvals.review(store.home(),&session.id).is_none())
    }
    fn open_rename(&mut self){
        self.clear_rename();
        if !self.can_rename(){return;}
        self.leave_utc_view();
        let Some((store,session))=self.store.as_ref().zip(self.selected.as_ref())else{return;};
        match RenameReview::prepare(store.home(),&session.id){
            Ok(review)=>{self.rename_draft=review.initial_title();self.rename_review=Some(review);self.rename_focus=true;}
            Err(_)=>self.rename_notice=Some("Selected conversation unavailable; reopen before renaming.".into()),
        }
    }
    fn save_rename(&mut self){
        if !self.can_rename()||!native_rename::valid_title(&self.rename_draft){return;}
        let Some(review)=self.rename_review.take()else{return;};
        let Some((store,session))=self.store.as_ref().zip(self.selected.as_ref())else{self.clear_rename();return;};
        let id=session.id.clone();
        let Some(result)=self.skill_receipts.admit_idle(||review.confirm(store.home(),&id,&self.rename_draft))else{return;};
        self.clear_rename();
        match result{
            Ok(snapshot)=>{
                // A title-only CAS preserves all content/timestamps. Rebind
                // the text composer to the new revision, preserving the
                // user's unsent draft and the independent preview tabs.
                let title=snapshot.title.as_deref().unwrap_or("New chat").chars().take(200).collect::<String>();
                self.selected=Some(Session{id:id.clone(),title:title.clone()});
                if let Some(item)=self.sessions.iter_mut().find(|s|s.id==id){item.title=title;}else{
                    self.sessions.insert(0,Session{id:id.clone(),title});self.sessions.truncate(100);
                }
                self.messages=native_chat::visible(&snapshot);
                self.bind_composers(&id,&snapshot);
                self.tabs_valid();
                // Old independently reviewed metadata must not inherit a
                // changed snapshot. Keep the overlay open, clear its data.
                self.approvals.cancel_all();self.clear_tasks();self.clear_files();self.settings_summary=None;self.clear_skill_compat();
                self.rename_notice=Some("Conversation title saved.".into());
            }
            Err(_)=>self.rename_notice=Some("Rename expired, changed or was not accepted. Reopen the conversation.".into()),
        }
    }
    fn rename_ui(&mut self,ui:&mut Ui,p:Palette){
        if self.rename_review.as_ref().is_some_and(|r|r.expires()<=std::time::Instant::now()){
            self.clear_rename();self.rename_notice=Some("Rename review expired. Open it again.".into());
        }
        if let Some(review)=&self.rename_review{
            ui.ctx().request_repaint_after(review.expires().saturating_duration_since(std::time::Instant::now()));
            self.last_layout.rename_visible=true;
            // Keep label, editor and action controls in the same chat surface.
            ui.label(RichText::new(format!("Rename conversation: {}",review.current_title())).color(p.muted));
            let edit=ui.add(egui::TextEdit::singleline(&mut self.rename_draft).char_limit(MAX_TITLE_CHARS).hint_text("New title").desired_width((ui.available_width()-16.).max(60.)));
            self.last_layout.rename_input=Some(edit.rect);
            if self.rename_focus{edit.request_focus();self.rename_focus=false;}
            let enabled=self.can_rename()&&native_rename::valid_title(&self.rename_draft);
            let mut save=false;let mut cancel=false;
            ui.horizontal(|ui|{
                let button=ui.add_enabled(enabled,egui::Button::new("Save title"));
                self.last_layout.rename_save=Some(button.rect);
                save=button.clicked();cancel=ui.button("Cancel").clicked();
            });
            save|=enabled&&edit.lost_focus()&&ui.input(|i|i.key_pressed(egui::Key::Enter));
            cancel|=ui.input(|i|i.key_pressed(egui::Key::Escape));
            ui.label(RichText::new("Title only · messages and timestamps remain unchanged. Review expires in 2 minutes.").small().color(p.muted));
            if cancel{self.clear_rename();}else if save{self.save_rename();}
        }
        if let Some(notice)=&self.rename_notice{ui.label(RichText::new(notice).small().color(p.muted));}
    }

    fn clear_search(&mut self) {
        self.search_open=false;self.search.clear();self.search_hits.clear();self.search_submitted=false;self.search_error=None;
    }
    fn open_search(&mut self) {
        if self.store.is_none(){return;}
        self.leave_view();
        self.selected=None;self.messages.clear();self.clear_previews();
        self.overlay_open=false;self.show_settings=false;self.notice=None;
        self.search_open=true;
    }
    fn submit_search(&mut self) {
        self.search_hits.clear();self.search_error=None;self.search_submitted=false;
        if !self.search_open||!native_search::valid_query(&self.search) {
            self.search_error=Some("Enter a non-empty title query of up to 100 characters.".into());return;
        }
        let Some(store)=self.store.as_ref()else{return;};
        match store.search(&self.search){
            Ok(hits)=>{self.search_hits=hits;self.search_submitted=true;}
            Err(err)=>self.search_error=Some(err.into()),
        }
    }
    fn open_search_result(&mut self,index:usize){
        if !self.search_open||!self.search_submitted{return;}
        let Some(hit)=self.search_hits.get(index)else{return;};
        let result=self.store.as_ref().map(|store|store.open_search_hit(hit));
        match result{
            Some(Ok((session,messages,snapshot)))=>{
                self.leave_view();self.clear_previews();self.overlay_open=false;self.show_settings=false;
                self.bind_composers(&session.id,&snapshot);
                self.draft=self.drafts.remove(&session.id).unwrap_or_default();
                // A matching older session may not be among the recent 100.
                // Include the exact opened hit in the bounded sidebar, without
                // writing timestamps or changing persisted ordering.
                if !self.sessions.iter().any(|s|s.id==session.id){
                    self.sessions.insert(0,session.clone());self.sessions.truncate(100);
                }
                self.selected=Some(session);self.messages=messages;self.notice=None;
            }
            Some(Err(err))=>{self.search_hits.clear();self.search_submitted=false;self.search_error=Some(err.into());}
            None=>{self.clear_search();}
        }
    }
    fn search_ui(&mut self,ui:&mut Ui,p:Palette){
        self.last_layout.search_visible=true;
        ui.heading("Search conversations");
        ui.label(RichText::new("Title search only · up to 100 matches in this profile. Message contents are not searched.").color(p.muted));
        let mut submit=false;
        ui.horizontal(|ui|{
            let edit=ui.add(egui::TextEdit::singleline(&mut self.search).char_limit(MAX_QUERY_CHARS).desired_width((ui.available_width()-110.).max(40.)).hint_text("Conversation title"));
            if edit.changed(){self.search_hits.clear();self.search_submitted=false;self.search_error=None;}
            let enabled=native_search::valid_query(&self.search);
            let button=ui.add_enabled(enabled,egui::Button::new("Search"));
            self.last_layout.search_button=Some(button.rect);
            submit=button.clicked()||(enabled&&edit.lost_focus()&&ui.input(|i|i.key_pressed(egui::Key::Enter)));
        });
        if submit{self.submit_search();}
        if let Some(error)=&self.search_error{ui.label(RichText::new(error).color(p.muted));}
        else if !self.search_submitted{ui.label("Enter a title to search saved local conversations.");}
        else if self.search_hits.is_empty(){ui.label("No matching native conversations.");}
        else{
            let mut open=None;
            ScrollArea::vertical().id_salt("native-search-results").show(ui,|ui|{
                for (index,hit) in self.search_hits.iter().enumerate(){
                    let response=sidebar_row(ui,None,Some(&hit.session.title),&hit.session.title,true,false,p).on_hover_text(&hit.session.title);
                    self.last_layout.search_results.push(response.rect);
                    if response.clicked(){open=Some(index);}
                }
            });
            if let Some(index)=open{self.open_search_result(index);}
        }
        if ui.button("Close search").clicked(){self.go_overview();}
    }

    fn clear_previews(&mut self) {
        self.close_file_artifact();
        self.tabs = PreviewTabs::default();
        self.picker_open = false;
    }
    fn conversation_mode_current(&self)->bool{
        !self.model_reload_required&&self.conversation_mode.is_some()&&self.store.as_ref()
            .is_some_and(|store|local_model_setup::conversation_mode_status(store.home())==self.conversation_mode)
    }
    fn default_mode(&self)->bool{self.conversation_mode==Some(ConversationMode::AgentDefault)}
    fn ordinary_mode_current(&self)->bool{
        self.conversation_mode_current()&&matches!(self.conversation_mode,Some(ConversationMode::LegacyChatOnly|ConversationMode::OnDemand|ConversationMode::ChatOnly))
    }
    fn bind_composers(&mut self,session:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot){
        self.composer=None;self.default_composer=None;self.default_context_entry=None;
        if self.skill_receipt_blocked()||!self.conversation_mode_current(){return;}
        if self.default_mode(){
            if !self.memory_write_blocked()&&self.pending.is_none()&&self.utc_turn.is_none()&&self.retired_agents.is_empty(){
                if let Some(agent)=self.reviewed_agent.as_mut(){
                    self.default_composer=agent.conversation_default_composer(session,snapshot);
                    self.default_context_entry=agent.default_context_entry(session,snapshot);
                }
            }
        }else if self.ordinary_mode_current(){
            self.composer=self.text_context.as_ref().and_then(|ctx|native_chat::composer(ctx,session,snapshot));
        }
    }
    fn default_ticket_current(&self)->bool{
        self.default_mode()&&self.conversation_mode_current()&&self.memory_receipts.is_empty()
            &&self.agent_ordinary_allowed()&&self.store.as_ref().zip(self.selected.as_ref())
            .zip(self.default_composer.as_ref()).is_some_and(|((store,selected),ticket)|store.load_snapshot(&selected.id).ok()
                .is_some_and(|(_,_,snapshot)|self.reviewed_agent.as_ref().is_some_and(|a|a.conversation_default_composer_current(&selected.id,&ticket.ticket,&snapshot))))
    }
    fn reject_stale_default_ticket(&mut self){
        if self.skill_receipt_blocked(){
            self.composer=None;self.default_composer=None;self.default_context_entry=None;return;
        }
        if self.default_composer.is_some()&&!self.default_ticket_current(){
            self.default_composer=None;self.composer=None;
            self.notice=Some("Conversation or local model changed. Reopen this conversation or review Settings before sending. Draft kept.".into());
        }
        if let Some(id)=self.default_context_entry.as_ref(){
            let current=self.default_mode()&&self.conversation_mode_current()&&self.memory_receipts.is_empty()&&self.agent_ordinary_allowed()
                &&self.store.as_ref().zip(self.selected.as_ref()).is_some_and(|(store,session)|
                    store.load_snapshot(&session.id).ok().is_some_and(|(_,_,snapshot)|
                        self.reviewed_agent.as_ref().is_some_and(|a|a.default_context_entry_current(&session.id,id,&snapshot))));
            if !current{self.default_context_entry=None;}
        }
        if !self.ordinary_mode_current(){self.composer=None;}
    }
    fn load_view(&mut self, id: &str, preserve: bool) {
        self.selected = None;
        self.messages.clear();
        self.composer = None;self.default_composer=None;
        match self.store.as_ref().map(|s| s.load_snapshot(id)) {
            Some(Ok((session, msgs, snapshot))) => {
                self.bind_composers(id,&snapshot);
                self.selected = Some(session);
                self.messages = msgs;
                if preserve {
                    self.tabs_valid();
                } else {
                    self.draft = self.drafts.remove(id).unwrap_or_default();
                }
                self.notice = None;
            }
            Some(Err(err)) => self.notice = Some(err.into()),
            None => self.notice = Some("Store not connected.".into()),
        }
    }
    fn select(&mut self, id: &str) {
        self.leave_view();
        self.clear_previews();
        self.overlay_open = false;
        self.show_settings = false;
        self.load_view(id, false);
    }
    fn go_overview(&mut self) {
        self.leave_view();
        self.selected = None;
        self.messages.clear();
        self.clear_previews();
        self.overlay_open = false;
        self.show_settings = false;
    }
    fn open_settings(&mut self) {
        self.leave_view();
        self.load_effective_settings();
        self.show_settings = true;
        self.clear_previews();
        self.overlay_open = false;
    }

    fn clear_model_review(&mut self){
        self.agent_setting_status=None;self.history_setting_status=None;self.conversation_setting_status=None;self.model_review=None;self.model_menu=None;self.configured_review_scope=None;self.model_name.clear();self.model_port=local_model_setup::DEFAULT_OLLAMA_PORT.to_string();self.model_notice=None;
    }
    fn may_edit_model(&self)->bool{
        self.show_settings&&self.store.is_some()&&self.pending.is_none()&&self.utc_turn.is_none()&&self.agent_ordinary_allowed()&&self.memory_receipts.is_empty()
    }
    fn model_menu_idle(&self)->bool{
        self.store.is_some()&&self.selected.is_some()&&!self.show_settings&&!self.search_open
            &&self.pending.is_none()&&self.utc_turn.is_none()&&self.agent_ordinary_allowed()
            &&self.memory_receipts.is_empty()&&self.rename_review.is_none()
            &&self.store.as_ref().zip(self.selected.as_ref()).is_some_and(|(store,selected)|
                self.approvals.review(store.home(),&selected.id).is_none())
    }
    fn model_menu_scope_current(&self,scope:&ModelMenuScope)->bool{
        self.model_menu_idle()&&scope.profile==self.profile_generation&&scope.view==self.view_generation
            &&self.store.as_ref().zip(self.selected.as_ref()).is_some_and(|(store,selected)|
                selected.id==scope.session&&store.load_snapshot(&scope.session).ok().is_some_and(|(_,_,snapshot)|
                    snapshot.identity==scope.identity&&snapshot.revision==scope.revision))
    }
    fn model_menu_current(&self,menu:&ModelMenu)->bool{
        self.model_menu_scope_current(&menu.scope)&&menu.selection.as_ref().is_none_or(|selection|
            self.store.as_ref().is_some_and(|store|selection.still_current(store.home())))
    }
    fn open_model_menu(&mut self)->bool{
        self.model_menu=None;
        if self.memory_write_blocked()||!self.model_menu_idle(){return false;}
        let Some((store,selected))=self.store.as_ref().zip(self.selected.as_ref())else{return false;};
        let Ok((_,_,snapshot))=store.load_snapshot(&selected.id)else{return false;};
        let scope=ModelMenuScope{session:selected.id.clone(),identity:snapshot.identity,revision:snapshot.revision,
            profile:self.profile_generation,view:self.view_generation};
        // This owner click is the only metadata list acquisition. No
        // background enumeration, model discovery, or endpoint request.
        let selection=local_model_setup::configured_models(store.home()).ok();
        let menu=ModelMenu{scope,selection};
        if !self.model_menu_current(&menu){return false;}
        self.model_menu=Some(menu);true
    }
    /// The reviewed configured route retains the original exact selected
    /// conversation witness through the deliberate Settings navigation.
    fn configured_review_current(&self,review:&LocalModelReview,scope:&ModelMenuScope)->bool{
        self.show_settings&&scope.profile==self.profile_generation&&scope.view==self.view_generation
            &&self.store.as_ref().zip(self.selected.as_ref()).is_some_and(|(store,selected)|
                selected.id==scope.session&&review.still_current(store.home())
                &&store.load_snapshot(&scope.session).ok().is_some_and(|(_,_,snapshot)|
                    snapshot.identity==scope.identity&&snapshot.revision==scope.revision)
                &&review.still_current(store.home()))
    }
    fn discard_stale_configured_review(&mut self)->bool{
        let stale=self.model_review.as_ref().is_some_and(|(profile,view,review)|review.configured_route()
            &&(*profile!=self.profile_generation||*view!=self.view_generation
                ||self.configured_review_scope.as_ref().is_none_or(|scope|!self.configured_review_current(review,scope))));
        if stale{
            self.model_review=None;self.configured_review_scope=None;
            self.model_notice=Some("The selected conversation or model configuration changed. Open the selector and review again. Your draft is kept.");
        }
        stale
    }
    fn choose_configured_model(&mut self,route:&str){
        let Some(menu)=self.model_menu.take()else{return;};
        if self.memory_write_blocked()||!self.model_menu_current(&menu){self.notice=Some("Model choices changed. Open the selector again; draft kept.".into());return;}
        let Some(selection)=menu.selection else{return;};
        let Some(store)=self.store.as_ref()else{return;};
        let reviewed=local_model_setup::review_configured_route(store.home(),selection,route);
        if !self.model_menu_scope_current(&menu.scope)||self.memory_write_blocked(){
            self.notice=Some("Model choices changed. Open the selector again; draft kept.".into());return;
        }
        match reviewed{
            Ok(review)=>{
                // Existing navigation saves the untouched unsent draft to
                // this conversation; the opaque change is reviewed, not saved.
                let mut scope=menu.scope;
                self.open_settings();
                // Bind intentional new Settings view, keeping the exact
                // original selected session/DB/revision and profile.
                scope.view=self.view_generation;
                if self.may_edit_model()&&self.configured_review_current(&review,&scope){
                    self.configured_review_scope=Some(scope);
                    self.model_review=Some((self.profile_generation,self.view_generation,review));
                }else{self.model_notice=Some("The selected conversation or model configuration changed. Open the selector and review again. Your draft is kept.");}
            }
            Err(err)=>self.notice=Some(err.message().into()),
        }
    }
    fn choose_manual_model(&mut self){
        let Some(menu)=self.model_menu.take()else{return;};
        if self.memory_write_blocked()||!self.model_menu_current(&menu){self.notice=Some("Model choices changed. Open the selector again; draft kept.".into());return;}
        self.open_settings();
    }
    fn model_menu_ui(&mut self,ui:&Ui,pill:&egui::Response,p:Palette){
        let popup_id=egui::Id::new(("native-model-pick",self.profile_generation,self.view_generation));
        if pill.clicked(){
            if self.model_menu.is_some(){self.model_menu=None;ui.memory_mut(|m|m.close_popup());}
            else if self.open_model_menu(){ui.memory_mut(|m|m.open_popup(popup_id));}
        }
        let Some(menu)=self.model_menu.as_ref()else{return;};
        if !self.model_menu_current(menu)||!ui.memory(|m|m.is_popup_open(popup_id)){
            self.model_menu=None;ui.memory_mut(|m|{if m.is_popup_open(popup_id){m.close_popup();}});return;
        }
        let candidates=menu.selection.as_ref().and_then(|selection|
            self.store.as_ref().and_then(|store|selection.entries(store.home()))).map(|rows|rows.to_vec());
        if let Some(selection)=menu.selection.as_ref(){
            ui.ctx().request_repaint_after(selection.expires().saturating_duration_since(std::time::Instant::now()));
            if candidates.is_none(){self.model_menu=None;ui.memory_mut(|m|m.close_popup());return;}
        }
        let mut chosen=None;let mut manual=false;
        egui::popup::popup_above_or_below_widget(ui,popup_id,pill,egui::AboveOrBelow::Above,
            egui::popup::PopupCloseBehavior::CloseOnClickOutside,|ui|{
                let width=(ui.ctx().screen_rect().width()-32.).clamp(132.,270.);
                ui.set_width(width);ui.set_max_width(width);
                ui.label(RichText::new("Configured local models").strong());
                ui.label(RichText::new("Configured, not connectivity tested.").small().color(p.muted));
                self.last_layout.model_menu_visible=true;
                if let Some(rows)=candidates.as_ref(){
                    ScrollArea::vertical().id_salt("configured-model-candidates")
                        .max_height((ui.ctx().screen_rect().height()*0.35).clamp(72.,260.)).auto_shrink([false,true]).show(ui,|ui|{
                            for row in rows{
                                let label=if row.selected{format!("✓ {} · saved selection",row.model)}else{row.model.clone()};
                                let provider=row.route.split_once(':').map(|(provider,_)|provider).unwrap_or("");
                                let response=ui.add_enabled(!row.selected,egui::Button::new(format!("{label} · {provider}")).wrap())
                                    .on_hover_text(format!("{} · {}",row.route,row.endpoint));
                                response.widget_info(||egui::WidgetInfo::labeled(egui::WidgetType::Button,!row.selected,
                                    format!("{} · {}",if row.selected{"Saved selection"}else{"Review model"},row.route)));
                                self.last_layout.model_menu_rows.push((row.route.clone(),row.selected,response.rect));
                                if response.clicked(){chosen=Some(row.route.clone());}
                            }
                            if rows.is_empty(){ui.label("No eligible configured local models.");}
                        });
                }else{ui.label("Configured model metadata unavailable.");}
                ui.separator();
                let button=ui.button("Review another local model…");
                self.last_layout.model_menu_manual=Some(button.rect);
                manual=button.clicked();
            });
        // No stale selection or projection, even if config changes during
        // paint. Closing a popup only discards metadata.
        if !self.model_menu.as_ref().is_some_and(|menu|self.model_menu_current(menu)){
            self.model_menu=None;self.last_layout.model_menu_visible=false;self.last_layout.model_menu_rows.clear();self.last_layout.model_menu_manual=None;
            ui.memory_mut(|m|m.close_popup());ui.ctx().request_repaint();return;
        }
        if let Some(route)=chosen{ui.memory_mut(|m|m.close_popup());self.choose_configured_model(&route);}
        else if manual{ui.memory_mut(|m|m.close_popup());self.choose_manual_model();}
        else if !ui.memory(|m|m.is_popup_open(popup_id)){self.model_menu=None;}
    }
    fn review_local_model(&mut self){
        self.model_review=None;self.configured_review_scope=None;self.model_notice=None;
        if !self.may_edit_model(){return;}
        let Some(port)=self.model_port.parse::<u16>().ok().filter(|p|*p>0)else{self.model_notice=Some(local_model_setup::SetupError::Invalid.message());return;};
        let Some(store)=self.store.as_ref()else{return;};
        match local_model_setup::review(store.home(),&self.model_name,port){
            Ok(review)=>self.model_review=Some((self.profile_generation,self.view_generation,review)),
            Err(err)=>self.model_notice=Some(err.message()),
        }
    }
    fn review_agent_setting(&mut self,enabled:bool){
        self.model_review=None;self.configured_review_scope=None;self.model_notice=None;
        if !self.may_edit_model(){return;}
        let Some(store)=self.store.as_ref()else{return;};
        if !matches!(local_model_setup::conversation_mode_status(store.home()),Some(ConversationMode::OnDemand|ConversationMode::LegacyChatOnly)){return;}
        match local_model_setup::review_agent_mode(store.home(),enabled){
            Ok(review)=>self.model_review=Some((self.profile_generation,self.view_generation,review)),
            Err(_)=>self.model_notice=Some("Agent mode requires a supported keyless local configuration. Review settings again."),
        }
    }
    fn review_conversation_setting(&mut self,choice:ConversationChoice){
        self.model_review=None;self.configured_review_scope=None;self.model_notice=None;
        if !self.may_edit_model(){return;}
        let Some(store)=self.store.as_ref()else{return;};
        match local_model_setup::review_conversation_default(store.home(),choice){
            Ok(review)=>self.model_review=Some((self.profile_generation,self.view_generation,review)),
            Err(err)=>self.model_notice=Some(err.message()),
        }
    }
    fn review_history_setting(&mut self,enabled:bool){
        self.model_review=None;self.configured_review_scope=None;self.model_notice=None;
        if !self.may_edit_model(){return;}
        let Some(store)=self.store.as_ref()else{return;};
        match local_model_setup::review_history_mode(store.home(),enabled){
            Ok(review)=>self.model_review=Some((self.profile_generation,self.view_generation,review)),
            Err(err)=>self.model_notice=Some(err.message()),
        }
    }
    fn review_timing_setting(&mut self,choice:AgentTimingChoice){
        self.model_review=None;self.configured_review_scope=None;self.model_notice=None;
        if !self.may_edit_model()||self.memory_write_blocked()||self.model_reload_required||self.skill_receipt_blocked(){return;}
        let Some(store)=self.store.as_ref()else{return;};
        match local_model_setup::review_agent_timing(store.home(),choice){
            Ok(review)=>self.model_review=Some((self.profile_generation,self.view_generation,review)),
            Err(err)=>self.model_notice=Some(err.message()),
        }
    }
    /// Timing is a private configuration review, not a model declaration.
    /// Recheck physical selected config identity and TTL before/after paint
    /// and before save. The final CAS independently checks it again.
    fn discard_stale_timing_review(&mut self)->bool{
        let stale=self.model_review.as_ref().is_some_and(|(profile,view,review)|review.timing_choice().is_some()
            &&(*profile!=self.profile_generation||*view!=self.view_generation||!self.show_settings
                ||self.store.as_ref().is_none_or(|store|!review.still_current(store.home()))));
        if stale{
            self.model_review=None;self.configured_review_scope=None;
            self.model_notice=Some("The selected profile or timing configuration changed. Review again; your draft is kept.");
        }
        stale
    }
    fn save_local_model(&mut self){
        if self.skill_receipt_blocked(){self.model_notice=Some("Acknowledge the pending skill result in its original private profile before saving settings.");return;}
        if self.memory_write_blocked(){self.model_notice=Some("Acknowledge the pending memory result in its original private profile before saving settings.");return;}
        if self.discard_stale_configured_review()||self.discard_stale_timing_review(){return;}
        let Some((profile,view,review))=self.model_review.take()else{return;};
        let configured_scope=self.configured_review_scope.take();
        if !self.may_edit_model()||profile!=self.profile_generation||view!=self.view_generation{return;}
        let Some(store)=self.store.as_ref()else{return;};
        // Keep the same cross-process write/claim exclusion as browser settings.
        let Ok((mut conn,_identity))=nero_agent::session_scope::open_existing_http_db(store.home(),true)else{
            self.model_notice=Some("Selected conversation store unavailable. Review again.");return;
        };
        let Ok(tx)=conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)else{
            self.model_notice=Some("Selected conversation store busy. Review again.");return;
        };
        let claims=tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='nero_native_turn_claims')",[],|r|r.get::<_,bool>(0));
        let idle=match claims{
            Ok(false)=>true,
            Ok(true)=>std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()
                .and_then(|d|i64::try_from(d.as_secs()).ok())
                .is_some_and(|now|matches!(tx.query_row("SELECT EXISTS(SELECT 1 FROM nero_native_turn_claims WHERE expires_at>?1)",[now],|r|r.get::<_,bool>(0)),Ok(false))),
            Err(_)=>false,
        };
        if !idle{self.model_notice=Some("Finish the active model request before reviewing settings again.");return;}
        if nero_agent::session_scope::open_existing_http_db(store.home(),false).ok().is_none_or(|(_,current)|current!=_identity){
            self.model_notice=Some("Selected conversation store changed. Review again.");return;
        }
        if review.configured_route()&&configured_scope.as_ref().is_none_or(|scope|
            scope.identity!=_identity||!self.configured_review_current(&review,scope)){
            self.model_notice=Some("The selected conversation or model configuration changed. Open the selector and review again. Your draft is kept.");
            return;
        }
        let agent_change=review.agent_enabled().is_some();
        let conversation_change=review.conversation_choice().is_some();
        let history_change=review.history_enabled().is_some();
        let timing_change=review.timing_choice().is_some();
        let Some(result)=self.skill_receipts.admit_idle(||local_model_setup::save(store.home(),review))else{
            self.model_notice=Some("A pending skill result blocks saving settings.");return;
        };
        let setting_status=local_model_setup::agent_mode_status(store.home());
        let history_status=local_model_setup::history_mode_status(store.home());
        let conversation_status=local_model_setup::conversation_mode_status(store.home());
        drop(tx);drop(conn);
        // A write or stale/uncertain write attempt invalidates the old loaded
        // context. No ordinary refresh, new chat or navigation auto-loads it.
        self.text_context=None;self.composer=None;self.default_composer=None;self.conversation_mode=None;self.close_utc_profile();self.close_reviewed_agent_profile();
        self.approvals.cancel_all();self.clear_rename();self.clear_skill_compat();self.clear_tasks();self.clear_files();
        self.settings_summary=None;self.model_reload_required=true;self.model_saved=None;
        self.agent_setting_status=setting_status;self.history_setting_status=history_status;self.conversation_setting_status=conversation_status;
        match result{
            Ok(saved)=>{self.model_saved=Some(saved);self.model_notice=Some(if timing_change{"Agent timing preference saved. Reload to use it; no message has been sent."}else if conversation_change{"Conversation preference saved. Reload to use it; no message has been sent."}else if history_change{"History preference saved. Reload to use it; no message has been sent."}else if agent_change{"Agent setting saved. Reload to use it; no message has been sent."}else{"Local model settings saved. Reload to use them; no message has been sent."});}
            Err(err)=>self.model_notice=Some(err.message()),
        }
    }
    fn reload_local_model(&mut self){
        if self.skill_receipt_blocked(){self.model_notice=Some("Acknowledge the pending skill result in its original private profile before reloading settings.");return;}
        if self.memory_write_blocked(){self.model_notice=Some("Acknowledge the pending memory result in its original private profile before reloading settings.");return;}
        if self.pending.is_some()||self.utc_turn.is_some()||!self.agent_ordinary_allowed()||!self.model_reload_required{return;}
        let Some(store)=self.store.clone()else{return;};
        let Some(saved)=self.model_saved.as_ref()else{
            self.model_notice=Some("Review and save the selected local model again before reloading.");return;
        };
        if !saved.still_current(store.home()){
            self.model_saved=None;self.model_notice=Some("Saved config changed. Review it again before reloading.");return;
        }
        let mode=local_model_setup::conversation_mode_status(store.home());
        let context=store.text_context();
        let pilot=DesktopUtcPilot::open(store.home().to_path_buf()).ok();
        let agent=self.open_owned_agent(&store);
        if self.skill_receipt_blocked(){self.model_notice=Some("A pending skill result blocks reloading settings.");return;}
        if !saved.still_current(store.home()){
            self.model_saved=None;self.model_notice=Some("Saved config changed. Review it again before reloading.");return;
        }
        let Some(context)=context else{
            self.model_notice=Some("Model settings saved, but the selected private conversation store is unavailable. Check settings and try reloading.");return;
        };
        let selected=self.selected.as_ref().map(|s|s.id.clone());
        self.leave_view();self.close_utc_profile();
        self.conversation_mode=mode.filter(|m|local_model_setup::conversation_mode_status(store.home())==Some(*m));
        self.text_context=Some(context);self.utc_pilot=pilot;self.reviewed_agent=agent;
        self.model_reload_required=false;self.model_saved=None;self.show_settings=false;self.overlay_open=false;
        if let Some(id)=selected{self.load_view(&id,false);}
        self.notice=Some("Local model reloaded. Send a message when ready.".into());
    }

    fn agent_ordinary_allowed(&self)->bool{
        !self.skill_receipt_blocked()&&self.retired_agents.is_empty()&&self.reviewed_agent.as_ref().is_none_or(|a|!a.has_mode())
    }
    fn clear_scoped_skill_roster(&mut self){
        self.scoped_roster_open=false;
        // A removed egui popup can retain its old open ID internally. Never
        // reuse that widget ID for a new explicit metadata snapshot, or the
        // fresh picker may already be open and the first click closes it.
        self.scoped_roster_generation=self.scoped_roster_generation.wrapping_add(1);
        // A roster-selected candidate retains its provenance until the
        // exact scope is submitted. Invalidating it never silently changes
        // the same ID into an unrestricted manually entered skill.
        if let Some(selected)=self.scoped_roster_selected.take(){
            if let AgentContextChoice::ScopedProject{skill,..}=&mut self.agent_context{
                if *skill==selected{skill.clear();}
            }
        }
        if let Some(agent)=self.reviewed_agent.as_mut(){agent.clear_local_skills();}
        self.last_layout.agent_scoped_roster_visible=false;
        self.last_layout.agent_scoped_roster_options.clear();
        self.last_layout.agent_scoped_roster_picker=None;
        self.last_layout.agent_scoped_roster_close=None;
    }
    /// Explicit metadata lookup; never reads skill bodies, grants a turn or
    /// requests a model response.
    fn find_scoped_local_skills(&mut self,id:&str){
        if self.pending.is_some()||self.utc_turn.is_some()||self.model_reload_required||self.show_settings||self.search_open
            ||!self.retired_agents.is_empty()||!matches!(self.agent_context,AgentContextChoice::ScopedProject{..})
            ||!matches!(self.agent_view.as_ref(),Some(AgentView::Ready{id:current,..}|AgentView::Saved{id:current,..}) if current==id){return;}
        let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
        self.clear_scoped_skill_roster();
        self.scoped_roster_open=self.reviewed_agent.as_mut().is_some_and(|agent|agent.find_local_skills(&session,id));
        if !self.scoped_roster_open{self.notice=Some("Local skill candidates unavailable or changed. Enter an exact skill ID or find again.".into());}
    }
    fn scoped_roster_ui(&mut self,ui:&mut Ui,id:&str,p:Palette){
        let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{self.clear_scoped_skill_roster();return;};
        let mut find=false;
        if let Some(selected)=self.scoped_roster_selected.as_ref(){
            let valid=self.reviewed_agent.as_mut().and_then(|a|a.local_skill_candidates(&session,id))
                .is_some_and(|ids|ids.contains(selected));
            if !valid{self.clear_scoped_skill_roster();self.notice=Some("Selected local skill changed. Find again or enter an exact ID.".into());ui.ctx().request_repaint();}
        }
        let candidates=if self.scoped_roster_open{
            match self.reviewed_agent.as_mut().and_then(|a|a.local_skill_candidates(&session,id)){
                Some(candidates)=>Some(candidates),
                None=>{self.clear_scoped_skill_roster();self.notice=Some("Local skill candidates changed. Find again or enter an exact ID.".into());None}
            }
        }else{None};
        let mut chosen=None;let mut close=false;
        ui.horizontal_wrapped(|ui|{
            let button=ui.button(if candidates.is_some(){"Find again"}else{"Find local skills"})
                .on_hover_text("Inspect private local skill metadata only. Candidates are not verified or authorized.");
            self.last_layout.agent_scoped_roster_find=Some(button.rect);
            if button.clicked(){find=true;}
            if let Some(candidates)=candidates.as_ref(){
                self.last_layout.agent_scoped_roster_visible=true;
                if candidates.is_empty(){ui.label(RichText::new("No local candidates").small().color(p.muted));}
                else{
                    let picker=egui::ComboBox::from_id_salt(("scoped-local-skill-roster",id,self.scoped_roster_generation))
                        .selected_text(format!("Choose skill ({})",candidates.len())).width(ui.available_width().min(200.).max(48.))
                        .height((ui.ctx().screen_rect().height()*0.48).clamp(100.,320.))
                        .show_ui(ui,|ui|{
                            for candidate in candidates{
                                let option=ui.selectable_label(false,candidate);
                                self.last_layout.agent_scoped_roster_options.push((candidate.clone(),option.rect));
                                if option.clicked(){chosen=Some(candidate.clone());}
                            }
                        });
                    self.last_layout.agent_scoped_roster_picker=Some(picker.response.rect);
                }
                let button=ui.button("Close");self.last_layout.agent_scoped_roster_close=Some(button.rect);
                if button.clicked(){close=true;}
            }
        });
        if close{self.clear_scoped_skill_roster();return;}
        if find{self.find_scoped_local_skills(id);ui.ctx().request_repaint();return;}
        if let Some(candidates)=candidates{
            // Check again after rendering. No stale ID can enter the composer.
            if self.reviewed_agent.as_mut().and_then(|a|a.local_skill_candidates(&session,id)).as_ref()!=Some(&candidates){
                self.clear_scoped_skill_roster();self.notice=Some("Local skill candidates changed. Find again or enter an exact ID.".into());ui.ctx().request_repaint();return;
            }
            if let Some(candidate)=chosen{
                if self.reviewed_agent.as_mut().is_some_and(|a|a.select_local_skill(&session,id,&candidate)){
                    if let AgentContextChoice::ScopedProject{skill,..}=&mut self.agent_context{*skill=candidate.clone();}
                    self.scoped_roster_selected=Some(candidate);self.scoped_roster_open=false;
                    self.last_layout.agent_scoped_roster_visible=false;self.last_layout.agent_scoped_roster_options.clear();
                    self.last_layout.agent_scoped_roster_picker=None;self.last_layout.agent_scoped_roster_close=None;
                }else{
                    self.clear_scoped_skill_roster();self.notice=Some("Local skill choice changed. Find again before selecting.".into());
                }
                ui.ctx().request_repaint();
            }
        }
    }
    fn leave_reviewed_agent_view(&mut self){
        self.clear_scoped_skill_roster();
        if let Some(agent)=self.reviewed_agent.as_mut(){agent.leave_view();}
        self.agent_view=None;self.agent_sent_draft=None;self.agent_context=AgentContextChoice::None;self.agent_write_scope=false;self.agent_skill_create_scope=false;self.agent_skill_patch_scope=false;self.default_pending_scope=None;self.default_context_entry=None;
    }
    fn close_reviewed_agent_profile(&mut self){
        self.leave_reviewed_agent_view();
        if let Some(mut agent)=self.reviewed_agent.take(){
            agent.shutdown();
            if let Some(receipt)=agent.take_memory_receipt(){self.memory_receipts.push(receipt);}
            if agent.busy()||agent.has_pending_memory_receipt(){self.retired_agents.push(agent);}
        }
    }
    fn drain_memory_receipts(&mut self){
        if let Some(agent)=self.reviewed_agent.as_mut(){
            if let Some(receipt)=agent.take_memory_receipt(){self.memory_receipts.push(receipt);}
        }
        for agent in &mut self.retired_agents{
            if let Some(receipt)=agent.take_memory_receipt(){self.memory_receipts.push(receipt);}
        }
        self.retired_agents.retain_mut(|agent|agent.busy()||agent.has_pending_memory_receipt());
    }
    fn memory_write_blocked(&mut self)->bool{
        self.drain_memory_receipts();
        !self.memory_receipts.is_empty()||self.reviewed_agent.as_mut().is_some_and(|a|a.has_pending_memory_receipt())
            ||self.retired_agents.iter_mut().any(|a|a.has_pending_memory_receipt())
    }
    fn acknowledge_memory_receipt(&mut self,id:&str)->bool{
        let Some(home)=self.store.as_ref().map(|s|s.home())else{return false;};
        let Some(index)=self.memory_receipts.iter().position(|r|r.for_profile(home).is_some_and(|p|p.id==id))else{return false;};
        // Repeat exact current physical profile check immediately before
        // removing this one owner-acknowledged opaque receipt.
        if !self.memory_receipts[index].for_profile(home).is_some_and(|p|p.id==id){return false;}
        self.memory_receipts.remove(index);
        // Only the exact original-profile acknowledgment can restore an
        // idle default composer. This issues metadata, never a model call.
        // Other pending receipts or a still-active review remain blocking.
        if self.default_mode()&&!self.show_settings&&!self.search_open&&self.agent_view.is_none()
            &&self.agent_ordinary_allowed()&&!self.memory_write_blocked(){
            if let Some((session,_,snapshot))=self.store.as_ref().zip(self.selected.as_ref())
                .and_then(|(store,selected)|store.load_snapshot(&selected.id).ok()){
                self.bind_composers(&session.id,&snapshot);
            }
        }
        true
    }
    fn acknowledge_skill_receipt(&mut self,id:&str)->bool{self.acknowledge_skill_result(id,false)}
    fn acknowledge_skill_patch_receipt(&mut self,id:&str)->bool{self.acknowledge_skill_result(id,true)}
    fn acknowledge_skill_result(&mut self,id:&str,patch:bool)->bool{
        let Some(home)=self.store.as_ref().map(|s|s.home())else{return false;};
        if !(if patch{self.skill_receipts.acknowledge_patch(home,id)}else{self.skill_receipts.acknowledge(home,id)}){return false;}
        // Only metadata restoration after exact acknowledgment, not a
        // retry or provider request. Never hold inbox lock around host.
        if !self.show_settings&&!self.search_open&&self.agent_view.is_none()
            &&self.agent_ordinary_allowed()&&!self.memory_write_blocked(){
            if let Some((session,_,snapshot))=self.store.as_ref().zip(self.selected.as_ref()).and_then(|(store,selected)|store.load_snapshot(&selected.id).ok()){
                self.bind_composers(&session.id,&snapshot);
            }
        }
        true
    }
    fn skill_receipt_ui(&mut self,ui:&mut Ui,p:Palette){
        if !self.skill_receipt_blocked(){return;}
        let Some(home)=self.store.as_ref().map(|s|s.home().to_path_buf())else{return;};
        let create=self.skill_receipts.projection(&home);
        let patch=self.skill_receipts.patch_projection(&home);
        if create.is_some()&&patch.is_some(){return;} // ambiguous owner state fails closed
        let is_patch=patch.is_some();
        let current=|inbox:&SkillCreateReceiptInbox|if is_patch{inbox.patch_projection(&home)}else{inbox.projection(&home)};
        let Some(projection)=create.or(patch)else{
            let own=self.selected.as_ref().zip(self.agent_view.as_ref().and_then(AgentView::active_id))
                .is_some_and(|(session,id)|self.reviewed_agent.as_ref().is_some_and(|a|(a.owns_active_skill_create(&session.id,id)||a.owns_active_skill_patch(&session.id,id))));
            ui.label(RichText::new(if own{"Skill change turn in progress. Review its remaining approvals or cancel; other sends and changes are blocked."}else{"A skill operation is pending or requires acknowledgment in its original private profile. Send and settings changes are blocked."}).small().color(p.muted));
            ui.ctx().request_repaint_after(Duration::from_millis(100));return;
        };
        if current(&self.skill_receipts).as_ref()!=Some(&projection){return;}
        let status=match projection.publication{SkillTerminalPublication::Saved=>"Saved",SkillTerminalPublication::Uncertain=>"Publication uncertain",SkillTerminalPublication::NotPublished=>"Not published"};
        self.last_layout.skill_receipt_visible=true;self.last_layout.skill_patch_receipt_visible=is_patch;self.last_layout.skill_receipt_status=Some(status);self.last_layout.skill_receipt_chat_saved=Some(projection.chat_saved);
        Frame::new().fill(p.panel).stroke(egui::Stroke::new(1_f32,p.line)).corner_radius(egui::CornerRadius::same(12)).inner_margin(egui::Margin::same(8)).show(ui,|ui|{
            ui.label(RichText::new(format!("{} · {} · {status}",if is_patch{"Skill edit"}else{"Skill creation"},projection.name)).strong());
            ui.label(if is_patch{
                match (projection.publication,projection.chat_saved){
                    (SkillTerminalPublication::NotPublished,true)=>"No skill edit was published. Chat save confirmed.",
                    (SkillTerminalPublication::Saved,true)=>"The skill edit was saved. Chat save confirmed.",
                    (SkillTerminalPublication::Uncertain,true)=>"Skill edit publication is uncertain. Chat save confirmed.",
                    (SkillTerminalPublication::Saved,false)=>"The skill edit was saved. This turn ended without a saved chat reply.",
                    (SkillTerminalPublication::NotPublished,false)=>"No skill edit was published. Chat save was not confirmed.",
                    (SkillTerminalPublication::Uncertain,false)=>"Skill edit publication is uncertain. Chat save was not confirmed.",
                }
            }else if projection.chat_saved{"Chat save confirmed."}else{"Chat save was not confirmed."});
            ui.add(egui::Label::new(SKILL_RECEIPT_LIFETIME).wrap());
            if projection.publication==SkillTerminalPublication::Uncertain||(projection.publication==SkillTerminalPublication::Saved&&!projection.chat_saved){ui.add(egui::Label::new(if is_patch{SKILL_PATCH_RECEIPT_PARTIAL}else{SKILL_RECEIPT_PARTIAL}).wrap());}
            ui.add(egui::Label::new("Acknowledge the historical result before sending or changing settings. No rollback, install, activation or automatic retry is performed.").wrap());
            let ack=ui.button("Acknowledge skill result");self.last_layout.skill_receipt_ack=Some(ack.rect);
            if ack.clicked()&&current(&self.skill_receipts).as_ref()==Some(&projection)&&(if is_patch{self.acknowledge_skill_patch_receipt(&projection.id)}else{self.acknowledge_skill_receipt(&projection.id)}){self.notice=Some(if self.text_context.is_none(){"Skill result acknowledged. Refresh the selected profile before sending."}else{"Skill result acknowledged."}.into());}
        });
        if current(&self.skill_receipts).as_ref()!=Some(&projection){
            self.last_layout.skill_receipt_visible=false;self.last_layout.skill_patch_receipt_visible=false;self.last_layout.skill_receipt_ack=None;self.last_layout.skill_receipt_status=None;self.last_layout.skill_receipt_chat_saved=None;ui.ctx().request_repaint();
        }
    }
    fn memory_receipt_ui(&mut self,ui:&mut Ui,p:Palette){
        let Some(home)=self.store.as_ref().map(|s|s.home().to_path_buf())else{return;};
        let projection=self.memory_receipts.iter().find_map(|r|r.for_profile(&home));
        let Some(projection)=projection else{
            if !self.memory_receipts.is_empty(){ui.label(RichText::new(if self.default_mode(){"Agent Send is unavailable until the pending memory operation is acknowledged in its original private profile."}else{"Memory additions are unavailable until the pending operation is acknowledged in its original private profile."}).small().color(p.muted));}
            return;
        };
        // No path, session, raw note, old question, or unmatched receipt
        // details are exposed. Receipt reports operation, not current data.
        if !self.memory_receipts.iter().any(|r|r.for_profile(&home).is_some_and(|p|p.id==projection.id)){return;}
        let target=match projection.target{nero_config::curated_memory::Target::Memory=>"Memory notes",nero_config::curated_memory::Target::User=>"User notes"};
        let status=match projection.publication{
            MemoryTerminalPublication::Saved=>"Saved",
            MemoryTerminalPublication::Uncertain=>"Publication uncertain",
            MemoryTerminalPublication::NotPublished=>"Not published",
        };
        self.last_layout.memory_receipt_visible=true;self.last_layout.memory_receipt_status=Some(status);
        self.last_layout.memory_receipt_chat_saved=Some(projection.chat_saved);
        Frame::new().fill(p.panel).stroke(egui::Stroke::new(1_f32,p.line)).corner_radius(egui::CornerRadius::same(12)).inner_margin(egui::Margin::same(8)).show(ui,|ui|{
            ui.label(RichText::new(format!("{target} addition · {status}")).strong());
            ui.add(egui::Label::new(if projection.chat_saved{"Chat save confirmed."}else{"Chat save was not confirmed."}).wrap());
            if projection.publication==MemoryTerminalPublication::Uncertain||(projection.publication==MemoryTerminalPublication::Saved&&!projection.chat_saved){
                ui.add(egui::Label::new(MEMORY_RECEIPT_PARTIAL).wrap());
            }
            ui.add(egui::Label::new(RichText::new(MEMORY_RECEIPT_LIFETIME).small().color(p.muted)).wrap());
            ui.label(RichText::new(if self.default_mode(){"Acknowledge before another Agent Send or memory addition. No rollback or retry is performed."}else{"Acknowledge to allow another memory addition. No rollback or retry is performed."}).small().color(p.muted));
            let ack=ui.button("Acknowledge memory result");self.last_layout.memory_receipt_ack=Some(ack.rect);
            if ack.clicked(){if self.acknowledge_memory_receipt(&projection.id){self.notice=Some("Memory result acknowledged.".into());}}
        });
        if !self.memory_receipts.iter().any(|r|r.for_profile(&home).is_some_and(|p|p.id==projection.id)){
            self.last_layout.memory_receipt_visible=false;self.last_layout.memory_receipt_status=None;
            self.last_layout.memory_receipt_chat_saved=None;self.last_layout.memory_receipt_ack=None;ui.ctx().request_repaint();
        }
    }
    fn agent_eligible(&self)->bool{
        self.conversation_mode_current()&&matches!(self.conversation_mode,Some(ConversationMode::OnDemand|ConversationMode::AgentDefault))
            &&(!self.default_mode()||(self.memory_receipts.is_empty()&&self.default_context_entry.is_some()&&self.store.as_ref().is_some_and(|s|!local_model_setup::stale_history_preference(s.home()))))
            &&self.agent_ordinary_allowed()&&!self.model_reload_required&&self.pending.is_none()&&self.utc_turn.is_none()
            &&!self.show_settings&&!self.search_open&&self.rename_review.is_none()
            &&self.reviewed_agent.as_ref().is_some_and(|a|a.destination().is_some())
            &&self.store.as_ref().zip(self.selected.as_ref()).is_some_and(|(store,selected)|
                self.approvals.review(store.home(),&selected.id).is_none())
    }
    fn prepare_agent(&mut self){
        if self.default_mode()&&self.memory_write_blocked(){return;}
        if !self.agent_eligible(){return;}
        self.clear_scoped_skill_roster();self.agent_write_scope=false;self.agent_skill_create_scope=false;self.agent_skill_patch_scope=false;self.default_composer=None;
        let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
        self.leave_utc_view();
        let prepared=if self.default_mode(){
            let Some(entry)=self.default_context_entry.take()else{return;};
            let Some((_,_,snapshot))=self.store.as_ref().and_then(|s|s.load_snapshot(&session).ok())else{return;};
            self.reviewed_agent.as_mut().is_some_and(|a|a.open_default_context_entry(&session,&entry,&snapshot))
        }else{self.reviewed_agent.as_mut().is_some_and(|a|a.prepare(&session))};
        if prepared{
            self.agent_view=self.reviewed_agent.as_mut().and_then(|a|a.view(&session));
            self.agent_context=if matches!(self.agent_view,Some(AgentView::Ready{history_enabled:true,..})){AgentContextChoice::History}else{AgentContextChoice::None};
        }else{self.notice=Some("Reviewed Agent mode unavailable. Reload the selected profile before retrying.".into());}
    }
    fn start_agent(&mut self,id:&str){
        if self.skill_receipt_blocked(){return;}
        if self.default_mode(){self.notice=Some("Choose the context to review, or reopen the conversation to use main Send.".into());return;}
        if self.pending.is_some()||self.utc_turn.is_some()||!self.retired_agents.is_empty()||self.model_reload_required
            ||self.show_settings||self.search_open||!self.agent_context.none()||self.draft.trim().is_empty()||self.draft.len()>MAX_PROMPT_BYTES{return;}
        let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
        if self.reviewed_agent.as_mut().is_some_and(|a|a.start(&session,id,self.draft.clone())){
            self.agent_sent_draft=Some(std::mem::take(&mut self.draft));
            self.agent_view=self.reviewed_agent.as_mut().and_then(|a|a.view(&session));
        }else{
            self.agent_view=self.reviewed_agent.as_mut().and_then(|a|a.view(&session));
            if self.agent_view.is_none(){
                self.agent_context=AgentContextChoice::None;self.composer=None;
            }
            self.notice=Some("Agent question was not accepted. Reopen this conversation; your unsent draft is unchanged.".into());
        }
    }
    fn review_agent_skill(&mut self,id:&str){
        if self.skill_receipt_blocked(){return;}
        if self.pending.is_some()||self.utc_turn.is_some()||!self.retired_agents.is_empty()||self.model_reload_required
            ||self.show_settings||self.search_open||self.draft.trim().is_empty()||self.draft.len()>MAX_PROMPT_BYTES
            {return;}
        let AgentContextChoice::Skill(skill_id)=&self.agent_context else{return;};
        if skill_id.is_empty()||skill_id.len()>256{return;}
        let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
        if !self.reviewed_agent.as_mut().is_some_and(|a|a.review_skill(&session,id,skill_id,self.draft.clone())){
            self.notice=Some("Selected portable skill unavailable or review changed. No model request was made.".into());
        }
        self.agent_view=self.reviewed_agent.as_mut().and_then(|a|a.view(&session));
        if self.agent_view.is_none(){
            // A refused/expired attachment must not silently become an
            // ordinary send with a different context/history. Keep the
            // user's draft, but require explicit Agent reselection/reopen.
            self.agent_context=AgentContextChoice::None;self.composer=None;
        }
    }
    fn decide_agent_skill(&mut self,id:&str,decision:ReviewDecision){
        if decision==ReviewDecision::Approve&&self.skill_receipt_blocked(){return;}
        if self.pending.is_some()||self.utc_turn.is_some()||!self.retired_agents.is_empty()||self.model_reload_required||self.show_settings||self.search_open{return;}
        let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
        let question=match self.agent_view.as_ref(){
            Some(AgentView::SkillReview{review,session:chosen,..}) if review.id==id&&chosen==&session=>review.question.clone(),
            _=>return,
        };
        if self.reviewed_agent.as_mut().is_some_and(|a|a.decide_skill(&session,id,decision)){
            if decision==ReviewDecision::Approve{
                self.agent_sent_draft=Some(question);self.draft.clear();
            }else{
                self.composer=None;
                self.notice=Some("Context review denied. No model request was made. Reopen this conversation; your unsent draft is unchanged.".into());
            }
        }else{self.draft.clear();self.composer=None;self.notice=Some("Skill review expired or changed. No skill approval was accepted. Reopen the conversation.".into());}
        self.agent_context=AgentContextChoice::None;
        self.agent_view=self.reviewed_agent.as_mut().and_then(|a|a.view(&session));
    }
    fn review_agent_project_context(&mut self,id:&str){
        if self.skill_receipt_blocked(){return;}
        if self.pending.is_some()||self.utc_turn.is_some()||!self.retired_agents.is_empty()||self.model_reload_required
            ||self.show_settings||self.search_open||self.draft.trim().is_empty()||self.draft.len()>MAX_PROMPT_BYTES
            {return;}
        let AgentContextChoice::Project(project_id)=&self.agent_context else{return;};
        if project_id.is_empty(){return;}
        let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
        if !self.reviewed_agent.as_mut().is_some_and(|a|a.review_project_context(&session,id,project_id,self.draft.clone())){
            self.notice=Some("Selected project context unavailable or review changed. No model request was made.".into());
        }
        self.agent_view=self.reviewed_agent.as_mut().and_then(|a|a.view(&session));
        if self.agent_view.is_none(){
            // A refused/expired attachment must not silently become an
            // ordinary send with a different context/history. Keep the
            // user's draft, but require explicit Agent reselection/reopen.
            self.agent_context=AgentContextChoice::None;self.composer=None;
        }
    }
    fn decide_agent_project_context(&mut self,id:&str,decision:ReviewDecision){
        if decision==ReviewDecision::Approve&&self.skill_receipt_blocked(){return;}
        if self.pending.is_some()||self.utc_turn.is_some()||!self.retired_agents.is_empty()||self.model_reload_required||self.show_settings||self.search_open{return;}
        let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
        let question=match self.agent_view.as_ref(){
            Some(AgentView::ProjectContextReview{review,session:chosen,..}) if review.id==id&&chosen==&session=>review.question.clone(),
            _=>return,
        };
        if self.reviewed_agent.as_mut().is_some_and(|a|a.decide_project_context(&session,id,decision)){
            if decision==ReviewDecision::Approve{self.agent_sent_draft=Some(question);self.draft.clear();}
            else{
                self.composer=None;
                self.notice=Some("Context review denied. No model request was made. Reopen this conversation; your unsent draft is unchanged.".into());
            }
        }else{self.draft.clear();self.composer=None;self.notice=Some("Project context review expired or changed. No approval was accepted.".into());}
        self.agent_context=AgentContextChoice::None;
        self.agent_view=self.reviewed_agent.as_mut().and_then(|a|a.view(&session));
    }
    fn review_agent_memory_context(&mut self,id:&str){
        if self.skill_receipt_blocked(){return;}
        if self.pending.is_some()||self.utc_turn.is_some()||!self.retired_agents.is_empty()||self.model_reload_required
            ||self.show_settings||self.search_open||self.draft.trim().is_empty()||self.draft.len()>MAX_PROMPT_BYTES
            {return;}
        let AgentContextChoice::Memory(target)=&self.agent_context else{return;};
        let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
        if !self.reviewed_agent.as_mut().is_some_and(|a|a.review_memory_context(&session,id,*target,self.draft.clone())){
            self.notice=Some("Selected memory unavailable or review changed. No model request was made.".into());
        }
        self.agent_view=self.reviewed_agent.as_mut().and_then(|a|a.view(&session));
        if self.agent_view.is_none(){
            // A refused/expired attachment must not silently become an
            // ordinary send with a different context/history. Keep the
            // user's draft, but require explicit Agent reselection/reopen.
            self.agent_context=AgentContextChoice::None;self.composer=None;
        }
    }
    fn decide_agent_memory_context(&mut self,id:&str,decision:ReviewDecision){
        if decision==ReviewDecision::Approve&&self.skill_receipt_blocked(){return;}
        if self.pending.is_some()||self.utc_turn.is_some()||!self.retired_agents.is_empty()||self.model_reload_required||self.show_settings||self.search_open{return;}
        let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
        let question=match self.agent_view.as_ref(){
            Some(AgentView::MemoryContextReview{review,session:chosen,..}) if review.id==id&&chosen==&session=>review.question.clone(),
            _=>return,
        };
        if self.reviewed_agent.as_mut().is_some_and(|a|a.decide_memory_context(&session,id,decision)){
            if decision==ReviewDecision::Approve{self.agent_sent_draft=Some(question);self.draft.clear();}
            else{
                self.composer=None;
                self.notice=Some("Context review denied. No model request was made. Reopen this conversation; your unsent draft is unchanged.".into());
            }
        }else{self.draft.clear();self.composer=None;self.notice=Some("Memory review expired or changed. No approval was accepted.".into());}
        self.agent_context=AgentContextChoice::None;
        self.agent_view=self.reviewed_agent.as_mut().and_then(|a|a.view(&session));
    }
    fn review_agent_history(&mut self,id:&str){
        if self.skill_receipt_blocked(){return;}
        if self.pending.is_some()||self.utc_turn.is_some()||!self.retired_agents.is_empty()||self.model_reload_required
            ||self.show_settings||self.search_open||self.draft.trim().is_empty()||self.draft.len()>MAX_PROMPT_BYTES
            ||!matches!(self.agent_context,AgentContextChoice::History){return;}
        let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
        if !self.reviewed_agent.as_mut().is_some_and(|a|a.review_history(&session,id,self.draft.clone())){
            self.notice=Some("Conversation history unavailable or changed. No model request was made.".into());
        }
        self.agent_view=self.reviewed_agent.as_mut().and_then(|a|a.view(&session));
        if self.agent_view.is_none(){self.agent_context=AgentContextChoice::None;self.composer=None;}
    }
    fn decide_agent_history(&mut self,id:&str,decision:ReviewDecision){
        if decision==ReviewDecision::Approve&&self.skill_receipt_blocked(){return;}
        if self.default_mode()&&decision==ReviewDecision::Approve&&self.memory_write_blocked(){return;}
        if self.pending.is_some()||self.utc_turn.is_some()||!self.retired_agents.is_empty()||self.model_reload_required||self.show_settings||self.search_open{return;}
        let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
        let question=match self.agent_view.as_ref(){
            Some(AgentView::HistoryReview{review,session:chosen,..}) if review.id==id&&chosen==&session=>review.question.clone(),_=>return,
        };
        if self.reviewed_agent.as_mut().is_some_and(|a|a.decide_history(&session,id,decision)){
            if decision==ReviewDecision::Approve{self.agent_sent_draft=Some(question);self.draft.clear();}
            else{self.composer=None;self.default_pending_scope=None;self.notice=Some("History review denied. No model request was made. Reopen this conversation to review again; your unsent draft is unchanged.".into());}
        }else{self.draft.clear();self.composer=None;self.default_pending_scope=None;self.notice=Some("History review expired or changed. No approval was accepted.".into());}
        self.agent_context=AgentContextChoice::None;
        self.agent_view=self.reviewed_agent.as_mut().and_then(|a|a.view(&session));
    }
    fn review_agent_scoped(&mut self,id:&str){
        if self.skill_receipt_blocked(){return;}
        if self.pending.is_some()||self.utc_turn.is_some()||!self.retired_agents.is_empty()||self.model_reload_required
            ||self.show_settings||self.search_open||self.draft.trim().is_empty()||self.draft.len()>MAX_PROMPT_BYTES{return;}
        let AgentContextChoice::ScopedProject{project,skill,history,memory,write,create_skill,patch_skill,selected_files}=&self.agent_context else{return;};
        if project.is_empty()||skill.is_empty()||skill.len()>256{return;}
        let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
        let project=project.clone();let skill=skill.clone();let history=*history;let memory=*memory;let write=*write;let create_skill=create_skill.clone();let patch_skill=*patch_skill;let selected_files=selected_files.clone();
        let paths=if let Some(fields)=selected_files.as_ref(){
            if !self.default_mode()||!self.conversation_mode_current()||write.is_some()||create_skill.is_some()||patch_skill||self.memory_write_blocked(){return;}
            let Some(paths)=selected_file_paths(fields)else{self.notice=Some("Choose two or three distinct exact relative text file paths. No model request was made.".into());return;};
            Some(paths)
        }else{None};
        if patch_skill&&(!self.default_mode()||!self.conversation_mode_current()||!patch_skill_id_candidate(&skill)||write.is_some()||create_skill.is_some()||self.memory_write_blocked()){self.notice=Some("Select one existing root portable skill for an edit. No model request was made.".into());return;}
        if create_skill.as_ref().is_some_and(|name|name.is_empty()||name.len()>64)||create_skill.is_some()&&(!self.default_mode()||write.is_some()||self.memory_write_blocked()){return;}
        if write.is_some()&&(write==memory||self.memory_write_blocked()){self.notice=Some("Choose a distinct write target and acknowledge any pending memory result first. No model request was made.".into());return;}
        if let Some(selected)=self.scoped_roster_selected.as_ref(){
            if selected!=&skill||!self.reviewed_agent.as_mut().is_some_and(|a|a.select_local_skill(&session,id,&skill)){
                self.clear_scoped_skill_roster();self.notice=Some("Selected local skill changed. Find again or enter an exact ID. No model request was made.".into());return;
            }
        }
        if !self.reviewed_agent.as_mut().is_some_and(|a|match (write,create_skill,patch_skill,paths){
            (None,Some(name),false,None)=>a.review_scoped_with_skill_create(&session,id,&project,vec![skill],self.draft.clone(),history,memory,name).is_some(),
            (Some(target),None,false,None)=>a.review_scoped_with_memory_add(&session,id,&project,vec![skill],self.draft.clone(),history,memory,target),
            (None,None,true,None)=>a.review_scoped_with_skill_patch(&session,id,&project,vec![skill.clone()],self.draft.clone(),history,memory,skill).is_some(),
            (None,None,false,Some(paths))=>a.review_scoped_selected_files(&session,id,&project,vec![skill],self.draft.clone(),history,memory,paths).is_some(),
            (None,None,false,None)=>a.review_scoped(&session,id,&project,vec![skill],self.draft.clone(),history,memory),
            _=>false,
        }){
            self.notice=Some("Selected project or skill scope unavailable or changed. No model request was made.".into());
        }
        self.clear_scoped_skill_roster();
        self.agent_view=self.reviewed_agent.as_mut().and_then(|a|a.view(&session));
        if self.agent_view.is_none(){self.agent_context=AgentContextChoice::None;self.composer=None;}
    }
    fn decide_agent_scoped(&mut self,id:&str,decision:ReviewDecision){
        if decision==ReviewDecision::Approve&&self.skill_receipt_blocked(){return;}
        if self.pending.is_some()||self.utc_turn.is_some()||!self.retired_agents.is_empty()||self.model_reload_required||self.show_settings||self.search_open{return;}
        let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
        let (question,write)=match self.agent_view.as_ref(){
            Some(AgentView::ScopedScopeReview{review,session:chosen,..}) if review.id==id&&chosen==&session=>(review.question.clone(),review.write_target.is_some()),_=>return,
        };
        if write&&decision==ReviewDecision::Approve&&self.memory_write_blocked(){self.notice=Some("A pending memory result must be acknowledged before another addition.".into());return;}
        if self.reviewed_agent.as_mut().is_some_and(|a|a.decide_scoped(&session,id,decision)){
            if decision==ReviewDecision::Approve{self.agent_write_scope=write;self.agent_sent_draft=if write{None}else{Some(question)};self.draft.clear();}
            else{self.composer=None;self.notice=Some("Project scope denied. No model request was made. Reopen the conversation; the unsent draft is unchanged.".into());}
        }else{self.draft.clear();self.composer=None;self.notice=Some("Project scope review expired or changed. No approval was accepted.".into());}
        self.agent_context=AgentContextChoice::None;
        self.agent_view=self.reviewed_agent.as_mut().and_then(|a|a.view(&session));
    }
    fn decide_agent_skill_create_scope(&mut self,id:&str,decision:ReviewDecision){
        if !self.default_mode()||self.pending.is_some()||self.utc_turn.is_some()||!self.retired_agents.is_empty()||self.model_reload_required||self.show_settings||self.search_open{return;}
        if decision==ReviewDecision::Approve&&(self.skill_receipt_blocked()||self.memory_write_blocked()){return;}
        let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
        if !matches!(self.agent_view.as_ref(),Some(AgentView::ScopedSkillCreateScopeReview{review,session:chosen,..}) if review.id==id&&chosen==&session&&review.create_skill.is_some()){return;}
        if !self.skill_create_scope_current(&session,id){self.discard_skill_create_scope(&session,id);return;}
        if self.reviewed_agent.as_mut().is_some_and(|a|a.decide_skill_create_scope(&session,id,decision)){
            if decision==ReviewDecision::Approve{
                self.agent_skill_create_scope=true;self.agent_sent_draft=None;self.draft.clear();
            }else{
                self.composer=None;self.default_composer=None;
                self.notice=Some("Skill creation scope denied. Nothing was sent. Reopen the conversation to review again; unsent draft kept.".into());
            }
        }else{self.discard_skill_create_scope(&session,id);return;}
        self.agent_context=AgentContextChoice::None;
        self.agent_view=self.reviewed_agent.as_mut().and_then(|a|a.view(&session));
    }
    fn skill_create_scope_current(&mut self,session:&str,id:&str)->bool{
        self.default_mode()&&self.conversation_mode_current()&&self.selected.as_ref().is_some_and(|s|s.id==session)
            &&self.store.as_ref().and_then(|s|s.load_snapshot(session).ok()).is_some_and(|(_,_,snapshot)|
                self.reviewed_agent.as_mut().is_some_and(|a|a.skill_create_scope_review(session,id,Some(&snapshot)).is_some()))
    }
    fn discard_skill_create_scope(&mut self,session:&str,id:&str){
        if let Some(a)=self.reviewed_agent.as_mut(){a.cancel(session,id);}
        self.agent_view=None;self.composer=None;self.default_composer=None;self.agent_context=AgentContextChoice::None;self.draft.clear();
        self.notice=Some("Skill creation scope changed or expired. No approval accepted. Reopen this conversation.".into());
    }
    fn skill_create_proposal_current(&mut self,session:&str,id:&str,review_id:&str)->bool{
        self.selected.as_ref().is_some_and(|s|s.id==session)
            &&self.store.as_ref().and_then(|s|s.load_snapshot(session).ok()).is_some_and(|(_,_,snapshot)|
                self.reviewed_agent.as_mut().is_some_and(|a|a.owns_active_skill_create(session,id)&&a.scoped_skill_create_review_current(session,id,review_id,Some(&snapshot))))
    }
    fn refresh_skill_create_after_refusal(&mut self,session:&str,id:&str,review_id:&str){
        let next=self.reviewed_agent.as_mut().and_then(|a|a.view(session));
        if matches!(next.as_ref(),Some(AgentView::ScopedSkillCreateReview{id:active,review,..}) if active==id&&review.id==review_id){
            if let Some(a)=self.reviewed_agent.as_mut(){a.cancel(session,id);}
            self.agent_view=None;
        }else{self.agent_view=next;}
        self.composer=None;self.default_composer=None;self.agent_sent_draft=None;self.agent_context=AgentContextChoice::None;
        self.notice=Some("Skill creation review changed or was not accepted. Inspect its terminal result before retrying.".into());
    }
    fn decide_agent_skill_create(&mut self,id:&str,review_id:&str,decision:ReviewDecision){
        if self.pending.is_some()||self.utc_turn.is_some()||!self.retired_agents.is_empty()||self.model_reload_required||self.show_settings||self.search_open{return;}
        let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
        if !matches!(self.agent_view.as_ref(),Some(AgentView::ScopedSkillCreateReview{id:chosen,review,..}) if chosen==id&&review.id==review_id){return;}
        if !self.skill_create_proposal_current(&session,id,review_id)
            ||!self.reviewed_agent.as_mut().is_some_and(|a|a.decide_scoped_skill_create(&session,id,review_id,decision)){
            self.refresh_skill_create_after_refusal(&session,id,review_id);return;
        }
        self.agent_sent_draft=None;self.composer=None;self.default_composer=None;
        if decision==ReviewDecision::Deny{
            if let Some(a)=self.reviewed_agent.as_mut(){a.cancel(&session,id);}
            self.agent_view=None;
            self.notice=Some("Skill creation denied; the turn is closing. Inspect its terminal result before retrying.".into());
        }else{self.agent_view=self.reviewed_agent.as_mut().and_then(|a|a.view(&session));}
    }
    fn decide_agent_skill_patch_scope(&mut self,id:&str,decision:ReviewDecision){
        if !self.default_mode()||self.pending.is_some()||self.utc_turn.is_some()||!self.retired_agents.is_empty()||self.model_reload_required||self.show_settings||self.search_open{return;}
        if decision==ReviewDecision::Approve&&(self.skill_receipt_blocked()||self.memory_write_blocked()){return;}
        let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
        if !matches!(self.agent_view.as_ref(),Some(AgentView::ScopedSkillPatchScopeReview{review,session:chosen,..}) if review.id==id&&chosen==&session&&review.patch_skill.is_some()){return;}
        if !self.skill_patch_scope_current(&session,id){self.discard_skill_patch_scope(&session,id);return;}
        if self.reviewed_agent.as_mut().is_some_and(|a|a.decide_skill_patch_scope(&session,id,decision)){
            if decision==ReviewDecision::Approve{
                self.agent_skill_patch_scope=true;self.agent_sent_draft=None;self.draft.clear();
            }else{
                self.composer=None;self.default_composer=None;
                self.notice=Some("Skill edit scope denied. Nothing was sent. Reopen the conversation to review again; unsent draft kept.".into());
            }
        }else{self.discard_skill_patch_scope(&session,id);return;}
        self.agent_context=AgentContextChoice::None;
        self.agent_view=self.reviewed_agent.as_mut().and_then(|a|a.view(&session));
    }
    fn skill_patch_scope_current(&mut self,session:&str,id:&str)->bool{
        self.default_mode()&&self.conversation_mode_current()&&self.selected.as_ref().is_some_and(|s|s.id==session)
            &&self.store.as_ref().and_then(|s|s.load_snapshot(session).ok()).is_some_and(|(_,_,snapshot)|
                self.reviewed_agent.as_mut().is_some_and(|a|a.skill_patch_scope_review(session,id,Some(&snapshot)).is_some()))
    }
    fn discard_skill_patch_scope(&mut self,session:&str,id:&str){
        if let Some(a)=self.reviewed_agent.as_mut(){a.cancel(session,id);}
        self.agent_view=None;self.composer=None;self.default_composer=None;self.agent_context=AgentContextChoice::None;self.draft.clear();
        self.notice=Some("Skill edit scope changed or expired. No approval accepted. Reopen this conversation.".into());
    }
    fn skill_patch_proposal_current(&mut self,session:&str,id:&str,review_id:&str)->bool{
        self.selected.as_ref().is_some_and(|s|s.id==session)
            &&self.store.as_ref().and_then(|s|s.load_snapshot(session).ok()).is_some_and(|(_,_,snapshot)|
                self.reviewed_agent.as_mut().is_some_and(|a|a.owns_active_skill_patch(session,id)&&a.scoped_skill_patch_review_current(session,id,review_id,Some(&snapshot))))
    }
    fn refresh_skill_patch_after_refusal(&mut self,session:&str,id:&str,review_id:&str){
        let next=self.reviewed_agent.as_mut().and_then(|a|a.view(session));
        if matches!(next.as_ref(),Some(AgentView::ScopedSkillPatchReview{id:active,review,..}) if active==id&&review.id==review_id){
            if let Some(a)=self.reviewed_agent.as_mut(){a.cancel(session,id);}
            self.agent_view=None;
        }else{self.agent_view=next;}
        self.composer=None;self.default_composer=None;self.agent_sent_draft=None;self.agent_context=AgentContextChoice::None;
        self.notice=Some("Skill edit review changed or was not accepted. Inspect its terminal result before retrying.".into());
    }
    fn decide_agent_skill_patch(&mut self,id:&str,review_id:&str,decision:ReviewDecision){
        if self.pending.is_some()||self.utc_turn.is_some()||!self.retired_agents.is_empty()||self.model_reload_required||self.show_settings||self.search_open{return;}
        let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
        if !matches!(self.agent_view.as_ref(),Some(AgentView::ScopedSkillPatchReview{id:chosen,review,..}) if chosen==id&&review.id==review_id){return;}
        if !self.skill_patch_proposal_current(&session,id,review_id)
            ||!self.reviewed_agent.as_mut().is_some_and(|a|a.decide_scoped_skill_patch(&session,id,review_id,decision)){
            self.refresh_skill_patch_after_refusal(&session,id,review_id);return;
        }
        self.agent_sent_draft=None;self.composer=None;self.default_composer=None;
        if decision==ReviewDecision::Deny{
            if let Some(a)=self.reviewed_agent.as_mut(){a.cancel(&session,id);}
            self.agent_view=None;
            self.notice=Some("Skill edit denied; the turn is closing. Inspect its terminal result before retrying.".into());
        }else{self.agent_view=self.reviewed_agent.as_mut().and_then(|a|a.view(&session));}
    }
    fn selected_files_scope_current(&mut self,session:&str,id:&str)->bool{
        self.default_mode()&&self.conversation_mode_current()&&self.selected.as_ref().is_some_and(|s|s.id==session)
            &&self.store.as_ref().and_then(|s|s.load_snapshot(session).ok()).is_some_and(|(_,_,snapshot)|
                self.reviewed_agent.as_mut().is_some_and(|a|a.selected_files_scope_review(session,id,Some(&snapshot)).is_some()))
    }
    fn discard_selected_files_scope(&mut self,session:&str,id:&str){
        if let Some(a)=self.reviewed_agent.as_mut(){a.cancel(session,id);}
        self.agent_view=None;self.composer=None;self.default_composer=None;self.agent_context=AgentContextChoice::None;self.draft.clear();
        self.notice=Some("Selected file scope changed or expired. No approval accepted. Reopen this conversation.".into());
    }
    fn decide_agent_selected_files_scope(&mut self,id:&str,decision:ReviewDecision){
        if !self.default_mode()||self.pending.is_some()||self.utc_turn.is_some()||!self.retired_agents.is_empty()||self.model_reload_required||self.show_settings||self.search_open{return;}
        if decision==ReviewDecision::Approve&&(self.skill_receipt_blocked()||self.memory_write_blocked()){return;}
        let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
        if !matches!(self.agent_view.as_ref(),Some(AgentView::SelectedFilesScopeReview{review,session:chosen,..}) if review.id==id&&chosen==&session&&review.selected_files.is_some()){return;}
        if !self.selected_files_scope_current(&session,id){self.discard_selected_files_scope(&session,id);return;}
        if !self.reviewed_agent.as_mut().is_some_and(|a|a.decide_selected_files_scope(&session,id,decision)){
            self.discard_selected_files_scope(&session,id);return;
        }
        // Once the question may have been relayed, do not automatically
        // restore it into an ordinary composer after denial or failure.
        self.agent_sent_draft=None;self.composer=None;self.default_composer=None;
        if decision==ReviewDecision::Approve{self.draft.clear();}
        else{self.notice=Some("Selected file scope denied. Nothing was sent. Reopen to review again; unsent draft kept.".into());}
        self.agent_context=AgentContextChoice::None;self.agent_view=self.reviewed_agent.as_mut().and_then(|a|a.view(&session));
    }
    fn selected_files_tool_current(&mut self,session:&str,id:&str,review_id:&str)->bool{
        self.selected.as_ref().is_some_and(|s|s.id==session)
            &&self.store.as_ref().and_then(|s|s.load_snapshot(session).ok()).is_some_and(|(_,_,snapshot)|
                self.reviewed_agent.as_mut().is_some_and(|a|a.selected_files_tool_review_current(session,id,review_id,Some(&snapshot))))
    }
    fn refresh_selected_files_after_refusal(&mut self,session:&str,id:&str,review_id:&str){
        let next=self.reviewed_agent.as_mut().and_then(|a|a.view(session));
        if matches!(next.as_ref(),Some(AgentView::SelectedFilesToolReview{id:active,review,..}) if active==id&&review.id==review_id){
            if let Some(a)=self.reviewed_agent.as_mut(){a.cancel(session,id);}self.agent_view=None;
        }else{self.agent_view=next;}
        self.composer=None;self.default_composer=None;self.agent_sent_draft=None;self.agent_context=AgentContextChoice::None;
        self.notice=Some("Selected file read changed or was not accepted. The turn cannot save a partial reply; inspect its status before retrying.".into());
    }
    fn decide_agent_selected_files_tool(&mut self,id:&str,review_id:&str,decision:ReviewDecision){
        if self.pending.is_some()||self.utc_turn.is_some()||!self.retired_agents.is_empty()||self.model_reload_required||self.show_settings||self.search_open{return;}
        if decision==ReviewDecision::Approve&&self.skill_receipt_blocked(){return;}
        let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
        if !matches!(self.agent_view.as_ref(),Some(AgentView::SelectedFilesToolReview{id:chosen,review,..}) if chosen==id&&review.id==review_id){return;}
        if !self.selected_files_tool_current(&session,id,review_id)||!self.reviewed_agent.as_mut().is_some_and(|a|a.decide_selected_files_tool(&session,id,review_id,decision)){
            self.refresh_selected_files_after_refusal(&session,id,review_id);return;
        }
        self.agent_sent_draft=None;self.composer=None;self.default_composer=None;
        if decision==ReviewDecision::Deny{
            if let Some(a)=self.reviewed_agent.as_mut(){a.cancel(&session,id);}self.agent_view=None;
            self.notice=Some("Selected read denied; the turn is closing without a partial chat save. The model may have received previously approved content.".into());
        }else{self.agent_view=self.reviewed_agent.as_mut().and_then(|a|a.view(&session));}
    }
    fn discard_scoped_tool_view(&mut self,session:&str,id:&str){
        if let Some(agent)=self.reviewed_agent.as_mut(){agent.cancel(session,id);}
        self.agent_view=None;self.agent_sent_draft=None;self.composer=None;self.agent_context=AgentContextChoice::None;
        self.notice=Some("Scoped read changed or expired. The model may have received the question or previously approved reads; inspect the original conversation before retrying.".into());
    }
    fn refresh_scoped_after_refusal(&mut self,session:&str,id:&str,review_id:&str){
        // The shared host cancels genuinely stale scope/content. A stale
        // click on an older review ID must not cancel a newer valid review.
        let next=self.reviewed_agent.as_mut().and_then(|a|a.view(session));
        if matches!(next.as_ref(),Some(AgentView::ScopedToolReview{id:next_id,review,..}) if next_id==id&&review.id==review_id){
            // No verified replacement projection: fail closed.
            self.discard_scoped_tool_view(session,id);
        }else{
            if next.is_none(){self.composer=None;self.agent_sent_draft=None;self.agent_context=AgentContextChoice::None;}
            self.agent_view=next;
            self.notice=Some("Scoped read was not accepted or changed. Inspect the current review before retrying.".into());
        }
    }
    fn decide_agent_scoped_tool(&mut self,id:&str,review_id:&str,decision:ReviewDecision){
        if decision==ReviewDecision::Approve&&self.skill_receipt_blocked()
            &&!self.selected.as_ref().is_some_and(|s|self.reviewed_agent.as_ref().is_some_and(|a|(a.owns_active_skill_create(&s.id,id)||a.owns_active_skill_patch(&s.id,id)))){return;}
        if self.pending.is_some()||self.utc_turn.is_some()||!self.retired_agents.is_empty()||self.model_reload_required||self.show_settings||self.search_open{return;}
        let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
        if !matches!(self.agent_view.as_ref(),Some(AgentView::ScopedToolReview{id:chosen,review,..}) if chosen==id&&review.id==review_id){return;}
        if !self.reviewed_agent.as_mut().is_some_and(|a|a.decide_scoped_tool(&session,id,review_id,decision)){
            self.refresh_scoped_after_refusal(&session,id,review_id);return;
        }
        if decision==ReviewDecision::Deny{
            self.discard_scoped_tool_view(&session,id);
            self.notice=Some("Read denied; the scoped turn is cancelled. The model may have received the question or previously approved reads. No new read was approved.".into());
        }else{
            self.agent_view=self.reviewed_agent.as_mut().and_then(|a|a.view(&session));
        }
    }
    fn refresh_memory_write_after_refusal(&mut self,session:&str,id:&str,review_id:&str){
        let next=self.reviewed_agent.as_mut().and_then(|a|a.view(session));
        if matches!(next.as_ref(),Some(AgentView::ScopedMemoryWriteReview{id:next_id,review,..}) if next_id==id&&review.id==review_id){
            if let Some(a)=self.reviewed_agent.as_mut(){a.cancel(session,id);}self.agent_view=None;
        }else{self.agent_view=next;}
        self.composer=None;self.agent_sent_draft=None;self.agent_context=AgentContextChoice::None;
        self.notice=Some("Memory addition review changed or was not accepted. Inspect the terminal result before retrying.".into());
    }
    fn decide_agent_memory_write(&mut self,id:&str,review_id:&str,decision:ReviewDecision){
        if decision==ReviewDecision::Approve&&self.skill_receipt_blocked(){return;}
        if self.pending.is_some()||self.utc_turn.is_some()||!self.retired_agents.is_empty()||self.model_reload_required||self.show_settings||self.search_open{return;}
        let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
        if !matches!(self.agent_view.as_ref(),Some(AgentView::ScopedMemoryWriteReview{id:chosen,review,..}) if chosen==id&&review.id==review_id){return;}
        if !self.reviewed_agent.as_mut().is_some_and(|a|a.decide_scoped_memory_write(&session,id,review_id,decision)){
            self.refresh_memory_write_after_refusal(&session,id,review_id);return;
        }
        self.agent_sent_draft=None;
        if decision==ReviewDecision::Deny{
            if let Some(a)=self.reviewed_agent.as_mut(){a.cancel(&session,id);}
            self.agent_view=None;self.composer=None;
            self.notice=Some("Memory addition denied; the scoped turn is closing. Review its terminal result before retrying.".into());
        }else{
            self.agent_view=self.reviewed_agent.as_mut().and_then(|a|a.view(&session));
        }
    }
    fn decide_agent(&mut self,id:&str,review_id:&str,decision:ReviewDecision){
        if decision==ReviewDecision::Approve&&self.skill_receipt_blocked(){return;}
        if let Some(session)=self.selected.as_ref().map(|s|s.id.clone()){
            if !self.reviewed_agent.as_mut().is_some_and(|a|a.decide(&session,id,review_id,decision)){
                self.notice=Some("Agent review expired or changed. No new approval was accepted.".into());
            }
        }
    }
    fn exit_agent(&mut self,id:&str){
        self.clear_scoped_skill_roster();
        let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
        if self.reviewed_agent.as_mut().is_some_and(|a|a.cancel(&session,id)){
            if self.agent_skill_patch_scope||self.agent_skill_create_scope{self.agent_sent_draft=None;self.notice=Some("Skill operation is closing. Inspect its terminal result before any retry.".into());}
            else if self.agent_write_scope{self.agent_sent_draft=None;self.notice=Some("Memory operation is closing. Inspect the terminal memory result before any retry.".into());}
            else if self.agent_sent_draft.take().is_some(){
                self.notice=Some("Agent closed. The local model may have received your question or separately approved content; inspect the conversation before retrying.".into());
            }
            self.agent_context=AgentContextChoice::None;
            self.agent_view=self.reviewed_agent.as_mut().and_then(|a|a.view(&session));
        }
    }
    fn poll_reviewed_agent(&mut self,ctx:&Context){
        self.drain_memory_receipts();
        if let Some((identity,revision,profile,view))=&self.default_pending_scope{
            let exact=*profile==self.profile_generation&&*view==self.view_generation
                &&self.store.as_ref().zip(self.selected.as_ref()).is_some_and(|(store,selected)|
                    store.load_snapshot(&selected.id).ok().is_some_and(|(_,_,s)|s.identity==*identity&&s.revision==*revision));
            if !exact{
                // The saved receipt path below may still accept our own
                // committed turn. Never show/restore old question text into
                // independently replaced or changed rows while awaiting it.
                self.default_pending_scope=None;self.agent_sent_draft=None;
            }
        }
        let previous=self.agent_view.take();
        if self.show_settings||self.search_open||self.selected.is_none(){
            if let Some(agent)=self.reviewed_agent.as_mut(){agent.leave_view();agent.busy();}
            self.agent_sent_draft=None;
        }else{
            let session=self.selected.as_ref().unwrap().id.clone();
            self.agent_view=self.reviewed_agent.as_mut().and_then(|a|a.view(&session));
            if self.default_mode(){
                if let Some(AgentView::Ready{id,..})=self.agent_view.as_ref(){
                    let current=self.reviewed_agent.as_mut().is_some_and(|a|a.default_context_ready_current(&session,id));
                    if !current{self.agent_view=None;self.default_context_entry=None;}
                }
            }
            if let Some(AgentView::ProjectContextReview{review,..})=self.agent_view.as_ref() {
                let valid=self.store.as_ref().and_then(|s|s.load_snapshot(&session).ok()).is_some_and(|(_,_,snapshot)|
                    self.reviewed_agent.as_mut().is_some_and(|a|a.project_context_review_current(&session,&review.id,Some(&snapshot))));
                if !valid{if let Some(a)=self.reviewed_agent.as_mut(){a.cancel(&session,&review.id);}self.agent_view=None;}
            }
            if let Some(AgentView::MemoryContextReview{review,..})=self.agent_view.as_ref() {
                let valid=self.store.as_ref().and_then(|s|s.load_snapshot(&session).ok()).is_some_and(|(_,_,snapshot)|
                    self.reviewed_agent.as_mut().is_some_and(|a|a.memory_context_review_current(&session,&review.id,Some(&snapshot))));
                if !valid{if let Some(a)=self.reviewed_agent.as_mut(){a.cancel(&session,&review.id);}self.agent_view=None;}
            }
            if let Some(AgentView::HistoryReview{review,..})=self.agent_view.as_ref(){
                let valid=self.store.as_ref().and_then(|s|s.load_snapshot(&session).ok()).is_some_and(|(_,_,snapshot)|
                    self.reviewed_agent.as_mut().is_some_and(|a|a.history_review_current(&session,&review.id,Some(&snapshot))));
                if !valid{if let Some(a)=self.reviewed_agent.as_mut(){a.cancel(&session,&review.id);}self.agent_view=None;}
            }
            if let Some(AgentView::ScopedScopeReview{review,..})=self.agent_view.as_ref(){
                let valid=self.store.as_ref().and_then(|s|s.load_snapshot(&session).ok()).is_some_and(|(_,_,snapshot)|
                    self.reviewed_agent.as_mut().is_some_and(|a|a.scoped_review_current(&session,&review.id,Some(&snapshot))));
                if !valid{if let Some(a)=self.reviewed_agent.as_mut(){a.cancel(&session,&review.id);}self.agent_view=None;}
            }
            if let Some(AgentView::ScopedSkillCreateScopeReview{review,..})=self.agent_view.as_ref(){
                let id=review.id.clone();
                if !self.skill_create_scope_current(&session,&id){self.discard_skill_create_scope(&session,&id);}
            }
            if let Some(AgentView::ScopedSkillCreateReview{id,review,..})=self.agent_view.as_ref(){
                let id=id.clone();let review_id=review.id.clone();
                if !self.skill_create_proposal_current(&session,&id,&review_id){self.refresh_skill_create_after_refusal(&session,&id,&review_id);}
            }
            if let Some(AgentView::ScopedSkillPatchScopeReview{review,..})=self.agent_view.as_ref(){
                let id=review.id.clone();
                if !self.skill_patch_scope_current(&session,&id){self.discard_skill_patch_scope(&session,&id);}
            }
            if let Some(AgentView::ScopedSkillPatchReview{id,review,..})=self.agent_view.as_ref(){
                let id=id.clone();let review_id=review.id.clone();
                if !self.skill_patch_proposal_current(&session,&id,&review_id){self.refresh_skill_patch_after_refusal(&session,&id,&review_id);}
            }
            if let Some(AgentView::SelectedFilesScopeReview{review,..})=self.agent_view.as_ref(){
                let id=review.id.clone();
                if !self.selected_files_scope_current(&session,&id){self.discard_selected_files_scope(&session,&id);}
            }
            if let Some(AgentView::SelectedFilesToolReview{id,review,..})=self.agent_view.as_ref(){
                let id=id.clone();let review_id=review.id.clone();
                if !self.selected_files_tool_current(&session,&id,&review_id){self.refresh_selected_files_after_refusal(&session,&id,&review_id);}
            }
            if let Some(AgentView::ScopedToolReview{id,review,..})=self.agent_view.as_ref(){
                let id=id.clone();let review_id=review.id.clone();
                let valid=self.store.as_ref().and_then(|s|s.load_snapshot(&session).ok()).is_some_and(|(_,_,snapshot)|
                    self.reviewed_agent.as_mut().is_some_and(|a|a.scoped_tool_review_current(&session,&id,&review.id,Some(&snapshot))));
                if !valid{self.refresh_scoped_after_refusal(&session,&id,&review_id);}
            }
            if let Some(AgentView::ScopedMemoryWriteReview{id,review,..})=self.agent_view.as_ref(){
                let id=id.clone();let review_id=review.id.clone();
                let valid=self.store.as_ref().and_then(|s|s.load_snapshot(&session).ok()).is_some_and(|(_,_,snapshot)|
                    self.reviewed_agent.as_mut().is_some_and(|a|a.scoped_memory_write_review_current(&session,&id,&review_id,Some(&snapshot))));
                if !valid{self.refresh_memory_write_after_refusal(&session,&id,&review_id);}
            }
            if matches!(previous,Some(AgentView::Ready{..}|AgentView::Saved{..}))&&self.agent_view.is_none(){
                self.agent_context=AgentContextChoice::None;self.composer=None;
                self.notice=Some("The reviewed request expired or changed. Reopen this conversation; your unsent draft is unchanged.".into());
            }
            if matches!(previous,Some(AgentView::SkillReview{..}|AgentView::ProjectContextReview{..}|AgentView::MemoryContextReview{..}|AgentView::HistoryReview{..}|AgentView::ScopedScopeReview{..}|AgentView::ScopedSkillCreateScopeReview{..}|AgentView::ScopedSkillPatchScopeReview{..}|AgentView::SelectedFilesScopeReview{..}))&&self.agent_view.is_none(){
                // Never move an old reviewed question into a replacement or
                // changed session's ordinary composer. No private projection.
                self.draft.clear();self.agent_context=AgentContextChoice::None;self.composer=None;
                self.notice=Some("Context review expired or changed. Reopen the selected conversation to review again.".into());
            }
            if matches!(previous,Some(AgentView::ScopedToolReview{..}|AgentView::SelectedFilesToolReview{..}))&&self.agent_view.is_none(){
                self.agent_sent_draft=None;self.composer=None;self.agent_context=AgentContextChoice::None;
                self.notice=Some("Scoped read no longer available. Inspect the original conversation before retrying.".into());
            }
            // A patch attempt deliberately ends the worker without a chat
            // response. Once the app-owned typed receipt has joined, that
            // historical result is the only terminal projection for the
            // no-chat outcome. A legitimate final reply without a patch
            // attempt is instead reloaded only by the normal exact Saved
            // receipt/snapshot path below; never suppress that response.
            let joined_patch=self.agent_skill_patch_scope&&self.store.as_ref().is_some_and(|store|
                self.skill_receipts.patch_projection(store.home()).is_some_and(|receipt|
                    !receipt.chat_saved&&!matches!(self.agent_view,Some(AgentView::Saved{..}))
                    &&self.agent_view.as_ref().and_then(AgentView::active_id).map_or(true,|id|id==receipt.id)));
            if joined_patch{
                if let Some(a)=self.reviewed_agent.as_mut(){a.leave_view();a.busy();}
                self.agent_view=None;self.agent_sent_draft=None;self.composer=None;self.default_composer=None;
                self.agent_context=AgentContextChoice::None;self.default_pending_scope=None;self.agent_skill_patch_scope=false;
                self.notice=None;ctx.request_repaint();
            }
            if let Some(AgentView::Saved{id,history_enabled,..})=self.agent_view.clone(){
                if !matches!(previous,Some(AgentView::Saved{..})){
                    // Reload only the exact committed snapshot, not an
                    // independently replaced session at the same ID.
                    let loaded=self.store.as_ref().and_then(|s|s.load_snapshot(&session).ok());
                    match loaded{
                        Some((selected,messages,snapshot)) if self.reviewed_agent.as_mut().is_some_and(|a|a.saved_matches(&session,&id,&snapshot))=>{
                            if self.default_mode(){
                                if let Some(a)=self.reviewed_agent.as_mut(){a.leave_view();a.busy();}
                                self.agent_view=None;
                                self.bind_composers(&session,&snapshot);
                                self.notice=Some("Agent reply saved to this conversation.".into());
                            }else{self.bind_composers(&session,&snapshot);}
                            self.selected=Some(selected);self.messages=messages;self.tabs_valid();
                            self.agent_sent_draft=None;self.agent_write_scope=false;self.agent_skill_create_scope=false;self.agent_skill_patch_scope=false;self.default_pending_scope=None;
                            self.agent_context=if history_enabled{AgentContextChoice::History}else{AgentContextChoice::None};
                        }
                        _=>{
                            self.agent_view=Some(AgentView::Failed{id});
                            self.agent_sent_draft=None;
                            self.composer=None;
                            self.notice=Some("Agent result no longer matches the selected conversation. Refresh and inspect before retrying.".into());
                        }
                    }
                }
            }else if matches!(self.agent_view,Some(AgentView::Failed{..}))&&!matches!(previous,Some(AgentView::Failed{..})){
                if self.agent_skill_patch_scope{self.agent_sent_draft=None;self.composer=None;self.default_composer=None;self.notice=Some("Skill edit turn is finishing. Inspect the typed outcome and original conversation before any retry.".into());}
                else if self.agent_skill_create_scope{self.agent_sent_draft=None;self.composer=None;self.default_composer=None;self.notice=Some("The skill creation turn did not report a completed chat save. Inspect its terminal result; no automatic retry.".into());}
                else if self.agent_write_scope{self.agent_sent_draft=None;self.composer=None;self.notice=Some("The memory-capable turn did not report a completed chat save. Inspect the terminal memory result; no automatic retry.".into());}
                else if let Some(sent)=self.agent_sent_draft.take(){self.draft=sent;}
                self.agent_write_scope=false;self.agent_skill_create_scope=false;self.default_pending_scope=None;
            }
        }
        self.drain_memory_receipts();
        if (self.scoped_roster_open||self.scoped_roster_selected.is_some())&&(!matches!(self.agent_view,Some(AgentView::Ready{..}|AgentView::Saved{..}))
            ||!matches!(self.agent_context,AgentContextChoice::ScopedProject{..})){self.clear_scoped_skill_roster();}
        if !self.retired_agents.is_empty()||self.reviewed_agent.as_mut().is_some_and(|a|a.busy()){
            ctx.request_repaint_after(Duration::from_millis(100));
            if self.agent_view.is_none()&&!self.show_settings&&!self.search_open{self.agent_view=Some(AgentView::ClosingPrior);}
        }
    }
    fn reviewed_agent_composer_ui(&mut self,ui:&mut Ui,p:Palette,view:AgentView){
        ui.horizontal_wrapped(|ui|{ui.label(RichText::new(if self.default_mode(){"Reviewed context and tools"}else{"Agent mode"}).strong());ui.label(RichText::new("Reviewed local agent").small().color(p.muted));});
        match &view{
            AgentView::Ready{id,destination,project_ids,history_enabled}|AgentView::Saved{id,destination,project_ids,history_enabled,..}=>{
                if matches!(view,AgentView::Saved{..}){self.last_layout.agent_saved=true;ui.label("Agent reply saved to this conversation.");}
                use nero_config::curated_memory::Target;
                // One editor, one mutually exclusive choice, and one explicit
                // action. Choosing/replacing context only changes local UI
                // state; it does not call any host read or provider.
                let footer=ScrollArea::vertical().id_salt(("compact-agent-ready",id))
                    .max_height((ui.available_height()-30.).max(28.)).auto_shrink([false,true]).show(ui,|ui|{
                    ui.add(egui::Label::new(RichText::new(format!("Local model: {destination}")).small().color(p.muted)).wrap());
                    ui.add(egui::Label::new(RichText::new(if *history_enabled{"Review conversation history before sending; other selected contexts omit history. Local service may relay requests. Replies are saved; project counts need separate approval."}else{"No saved chat history. Local service may relay requests. Replies are saved; project counts need separate approval."}).small().color(p.muted)).wrap());
                    let mut clicked=false;
                    let frame=Frame::new().fill(p.composer).corner_radius(egui::CornerRadius::same(25)).inner_margin(egui::Margin::same(8)).show(ui,|ui|{
                        let label=self.agent_context.label();
                        let mut chosen=None;
                        let picker=egui::ComboBox::from_id_salt(("agent-add-context",id))
                            .selected_text(clip_title(&label,28)).width(ui.available_width().min(220.))
                            // The egui default 200pt clips the fixed memory
                            // choices once scoped project rows are present.
                            // Use a bounded, window-relative popup with its
                            // own scrolling for larger registered lists.
                            .height((ui.ctx().screen_rect().height()*0.52).clamp(140.,420.))
                            .show_ui(ui,|ui|{
                                self.last_layout.agent_context_menu_clip=Some(ui.clip_rect());
                                let none=ui.selectable_label(self.agent_context.none(),if *history_enabled{"No prior conversation"}else{"No context"});
                                self.last_layout.agent_context_options.push(("none".into(),none.rect));
                                if none.clicked(){chosen=Some(AgentContextChoice::None);}
                                if *history_enabled{
                                    let history=ui.selectable_label(matches!(self.agent_context,AgentContextChoice::History),"Conversation history");
                                    self.last_layout.agent_context_options.push(("history".into(),history.rect));
                                    if history.clicked(){chosen=Some(AgentContextChoice::History);}
                                }
                                let skill=ui.selectable_label(matches!(self.agent_context,AgentContextChoice::Skill(_)),"Reusable skill");
                                self.last_layout.agent_context_options.push(("skill".into(),skill.rect));
                                if skill.clicked()&&!matches!(self.agent_context,AgentContextChoice::Skill(_)){chosen=Some(AgentContextChoice::Skill(String::new()));}
                                if !project_ids.is_empty(){ui.separator();ui.label(RichText::new("Projects").small().color(p.muted));}
                                for project in project_ids{
                                    let option=ui.selectable_label(matches!(&self.agent_context,AgentContextChoice::Project(id) if id==project),project);
                                    self.last_layout.agent_context_options.push((format!("project:{project}"),option.rect));
                                    if option.clicked(){chosen=Some(AgentContextChoice::Project(project.clone()));}
                                }
                                if !project_ids.is_empty(){
                                    ui.separator();ui.label(RichText::new("Read-only project review").small().color(p.muted));
                                    for project in project_ids{
                                        for history in [false,true]{
                                            if history&&!*history_enabled{continue;}
                                            let option=ui.selectable_label(matches!(&self.agent_context,AgentContextChoice::ScopedProject{project:id,history:selected,..} if id==project&&*selected==history),
                                                if history{format!("{project} + history")}else{format!("Review {project}")});
                                            self.last_layout.agent_context_options.push((format!("{}:{project}",if history{"scoped-history"}else{"scoped"}),option.rect));
                                            if option.clicked(){
                                                if !matches!(&self.agent_context,AgentContextChoice::ScopedProject{project:id,history:selected,..} if id==project&&*selected==history){
                                                    chosen=Some(AgentContextChoice::ScopedProject{project:project.clone(),skill:String::new(),history,memory:None,write:None,create_skill:None,patch_skill:false,selected_files:None});
                                                }
                                            }
                                        }
                                    }
                                }
                                ui.separator();
                                for (target,label,key) in [(Target::Memory,"Memory notes (MEMORY.md)","memory"),(Target::User,"User notes (USER.md)","user")]{
                                    let option=ui.selectable_label(matches!(self.agent_context,AgentContextChoice::Memory(t) if t==target),label);
                                    self.last_layout.agent_context_options.push((key.into(),option.rect));
                                    if option.clicked(){chosen=Some(AgentContextChoice::Memory(target));}
                                }
                            });
                        self.last_layout.agent_context_picker=Some(picker.response.rect);
                        picker.response.on_hover_text(format!("Add context: {label}. One context only."));
                        if let Some(choice)=chosen{
                            if self.agent_context!=choice{self.clear_scoped_skill_roster();}
                            self.agent_context=choice;
                        }
                        if let AgentContextChoice::Skill(skill_id)=&mut self.agent_context{
                            ui.label(RichText::new("Exact reusable skill ID").small().color(p.muted));
                            let input=ui.add(egui::TextEdit::singleline(skill_id).char_limit(256).hint_text("review/advisory").desired_width((ui.available_width()-8.).max(24.)));
                            self.last_layout.agent_context_skill_input=Some(input.rect);
                        }
                        let mut roster_dirty=false;
                        let can_create_skill=self.default_mode()&&self.conversation_mode_current()&&!self.skill_receipt_blocked();
                        let write_blocked=if matches!(self.agent_context,AgentContextChoice::ScopedProject{..}){self.memory_write_blocked()}else{false};
                        if let AgentContextChoice::ScopedProject{skill,memory,write,create_skill,patch_skill,selected_files,..}=&mut self.agent_context{
                            ui.label(RichText::new("Permitted portable skill ID (required)").small().color(p.muted));
                            let input=ui.add(egui::TextEdit::singleline(skill).char_limit(256).hint_text("review/advisory").desired_width((ui.available_width()-8.).max(24.)));
                            self.last_layout.agent_scoped_skill_input=Some(input.rect);
                            roster_dirty=input.changed();
                            // Fixed choices only; changing this preference does
                            // not open a note store or read private contents.
                            ui.horizontal_wrapped(|ui|{
                                ui.label(RichText::new("Optional notes").small().color(p.muted));
                                let label=|target:Option<Target>|match target{None=>"No notes",Some(Target::Memory)=>"Memory notes",Some(Target::User)=>"User notes"};
                                let picker=egui::ComboBox::from_id_salt(("scoped-memory-choice",id)).selected_text(label(*memory))
                                    .width(ui.available_width().min(180.).max(32.)).show_ui(ui,|ui|{
                                        for target in [None,Some(Target::Memory),Some(Target::User)]{
                                            let option=ui.selectable_label(*memory==target,label(target));
                                            self.last_layout.agent_scoped_memory_options.push((target,option.rect));
                                            if option.clicked()&&*memory!=target{*memory=target;if write.is_some()&&*write==target{*write=None;}roster_dirty=true;}
                                        }
                                    });
                                self.last_layout.agent_scoped_memory_picker=Some(picker.response.rect);
                                picker.response.on_hover_text("Select one persistent note to review with the exact scoped question. No note is read or sent on selection.");
                            });
                            if write_blocked&&write.is_some(){*write=None;roster_dirty=true;}
                            ui.horizontal_wrapped(|ui|{
                                ui.label(RichText::new("Scoped action").small().color(p.muted));
                                let label=|target:Option<Target>|match target{None=>"No change",Some(Target::Memory)=>"Memory notes",Some(Target::User)=>"User notes"};
                                ui.add_enabled_ui(!write_blocked,|ui|{
                                    let picker=egui::ComboBox::from_id_salt(("scoped-memory-write-choice",id)).selected_text(if selected_files.is_some(){"Read selected files"}else if *patch_skill{"Improve selected skill"}else if create_skill.is_some(){"New reusable skill"}else{label(*write)})
                                        .width(ui.available_width().min(185.).max(40.)).show_ui(ui,|ui|{
                                            for target in [None,Some(Target::Memory),Some(Target::User)]{
                                                if target.is_some()&&target==*memory{continue;}
                                                let option=ui.selectable_label(selected_files.is_none()&&!*patch_skill&&create_skill.is_none()&&*write==target,label(target));self.last_layout.agent_scoped_write_options.push((target,option.rect));
                                                if option.clicked()&&(*write!=target||create_skill.is_some()||*patch_skill||selected_files.is_some()){*write=target;*create_skill=None;*patch_skill=false;*selected_files=None;roster_dirty=true;}
                                            }
                                            if can_create_skill{
                                                let option=ui.selectable_label(create_skill.is_some(),"New reusable skill");
                                                self.last_layout.agent_scoped_create_option=Some(option.rect);
                                                if option.clicked()&&create_skill.is_none(){*write=None;*patch_skill=false;*selected_files=None;*create_skill=Some(String::new());roster_dirty=true;}
                                                let option=ui.selectable_label(*patch_skill,"Improve selected existing skill");
                                                self.last_layout.agent_scoped_patch_option=Some(option.rect);
                                                if option.clicked()&&!*patch_skill{*write=None;*create_skill=None;*selected_files=None;*patch_skill=true;roster_dirty=true;}
                                                let option=ui.selectable_label(selected_files.is_some(),"Read 2–3 selected files");
                                                self.last_layout.agent_selected_files_option=Some(option.rect);
                                                if option.clicked()&&selected_files.is_none(){*write=None;*create_skill=None;*patch_skill=false;*selected_files=Some([String::new(),String::new(),String::new()]);roster_dirty=true;}
                                            }
                                        });
                                    self.last_layout.agent_scoped_write_picker=Some(picker.response.rect);
                                    picker.response.on_hover_text("Choose one scoped action. Each exact read or write proposal needs its own approval.");
                                });
                            });
                            if let Some(name)=create_skill.as_mut(){
                                ui.label(RichText::new("New skill name (no path or category)").small().color(p.muted));
                                let input=ui.add(egui::TextEdit::singleline(name).char_limit(64).hint_text("new-review-guide").desired_width((ui.available_width()-8.).max(24.)));
                                self.last_layout.agent_scoped_create_name=Some(input.rect);
                                roster_dirty|=input.changed();
                                ui.label(RichText::new("Proposal only; you will review the full document before any save.").small().color(p.muted));
                            }
                            if let Some(fields)=selected_files.as_mut(){
                                ui.label(RichText::new("Type two or three exact project-relative text paths. No discovery; each file is separately reviewed. Limit: 16 KiB per file, 32 KiB total.").small().color(p.muted));
                                for (index,path) in fields.iter_mut().enumerate(){
                                    let input=ui.add(egui::TextEdit::singleline(path).char_limit(384).hint_text(if index==2{"File 3 (optional)"}else if index==0{"File 1, e.g. src/main.rs"}else{"File 2, e.g. README.md"}).desired_width((ui.available_width()-8.).max(24.)));
                                    self.last_layout.agent_selected_files_inputs.push(input.rect);roster_dirty|=input.changed();
                                    input.widget_info(||egui::WidgetInfo::labeled(egui::WidgetType::TextEdit,true,format!("Exact project-relative file {}",index+1)));
                                }
                            }
                            if *patch_skill{ui.label(RichText::new("Choose one existing root portable skill above (no category or path). Exact instruction edit proposal only; separate approval required.").small().color(p.muted));}
                            if write_blocked{ui.label(RichText::new("Acknowledge pending memory result before another proposed change.").small().color(p.muted));}
                        }
                        if roster_dirty{self.clear_scoped_skill_roster();}
                        if matches!(self.agent_context,AgentContextChoice::ScopedProject{..}){self.scoped_roster_ui(ui,id,p);}
                        ui.horizontal(|ui|{
                            let margin=egui::Margin::symmetric(4,2);
                            let action_width=if self.agent_context.none(){SEND_DIAMETER}else{64.};
                            let width=(ui.available_width()-action_width-ui.spacing().item_spacing.x-margin.sum().x).max(24.);
                            let edit=ui.add(egui::TextEdit::multiline(&mut self.draft).frame(false).margin(margin).desired_rows(2)
                                .char_limit(MAX_PROMPT_BYTES).hint_text("Message Nero").desired_width(width));
                            self.last_layout.agent_question_rect=Some(edit.rect);
                            if edit.changed()&&(self.scoped_roster_open||self.scoped_roster_selected.is_some()){self.clear_scoped_skill_roster();}
                            let valid=!self.draft.trim().is_empty()&&self.draft.len()<=MAX_PROMPT_BYTES;
                            let enabled=valid&&match &self.agent_context{
                                AgentContextChoice::None=>!self.default_mode(),
                                AgentContextChoice::Memory(_)=>true,
                                AgentContextChoice::History=>*history_enabled,
                                AgentContextChoice::Skill(id)=>!id.is_empty()&&id.len()<=256,
                                AgentContextChoice::Project(id)=>project_ids.contains(id),
                                AgentContextChoice::ScopedProject{project,skill,history,memory,write,create_skill,patch_skill,selected_files}=>project_ids.contains(project)&&!skill.is_empty()&&skill.len()<=256&&(!*history||*history_enabled)&&(write.is_none()||(!write_blocked&&write!=memory))&&create_skill.as_ref().map_or(true,|name|can_create_skill&&!write_blocked&&write.is_none()&&!name.is_empty()&&name.len()<=64)&&(!*patch_skill||(can_create_skill&&!write_blocked&&write.is_none()&&create_skill.is_none()&&patch_skill_id_candidate(skill)))&&selected_files.as_ref().map_or(true,|fields|can_create_skill&&!write_blocked&&write.is_none()&&create_skill.is_none()&&!*patch_skill&&selected_file_paths(fields).is_some()),
                            };
                            let button=if self.agent_context.none(){
                                let button=send_button(ui,enabled,p).on_hover_text("Send reviewed agent question without added context");
                                button.widget_info(||egui::WidgetInfo::labeled(egui::WidgetType::Button,enabled,"Send reviewed agent question"));
                                self.last_layout.agent_start_button=Some(button.rect);button
                            }else{
                                let button=ui.add_enabled(enabled,egui::Button::new("Review").min_size(egui::vec2(64.,34.)))
                                    .on_hover_text("Review exact selected context and question before sending");
                                button.widget_info(||egui::WidgetInfo::labeled(egui::WidgetType::Button,enabled,"Review selected context and question"));
                                match self.agent_context{
                                    AgentContextChoice::History=>self.last_layout.agent_history_review_button=Some(button.rect),
                                    AgentContextChoice::Skill(_)=>self.last_layout.agent_skill_review_button=Some(button.rect),
                                    AgentContextChoice::Project(_)=>self.last_layout.agent_project_review_button=Some(button.rect),
                                    AgentContextChoice::ScopedProject{..}=>self.last_layout.agent_scoped_review_button=Some(button.rect),
                                    AgentContextChoice::Memory(_)=>self.last_layout.agent_memory_review_button=Some(button.rect),
                                    AgentContextChoice::None=>{}
                                }
                                button
                            };
                            clicked=button.clicked();
                        });
                        if !self.agent_context.none(){ui.add(egui::Label::new(RichText::new("Review before sending; selected context may appear in the saved reply.").small().color(p.muted)).wrap());}
                    });
                    self.last_layout.composer_rect=Some(frame.response.rect);
                    egui::CollapsingHeader::new("About Agent mode").id_salt(("agent-disclosure",id)).show(ui,|ui|{ui.label(DISCLOSURE);});
                    if clicked{
                        match self.agent_context{
                            AgentContextChoice::None=>self.start_agent(id),
                            AgentContextChoice::History=>self.review_agent_history(id),
                            AgentContextChoice::Skill(_)=>self.review_agent_skill(id),
                            AgentContextChoice::Project(_)=>self.review_agent_project_context(id),
                            AgentContextChoice::ScopedProject{..}=>self.review_agent_scoped(id),
                            AgentContextChoice::Memory(_)=>self.review_agent_memory_context(id),
                        }
                    }
                });
                self.last_layout.agent_ready_footer=Some(footer.inner_rect);
            }
            AgentView::SkillReview{review,session,expires}=>{
                self.last_layout.agent_skill_review_visible=true;
                ui.ctx().request_repaint_after(expires.saturating_duration_since(std::time::Instant::now()));
                Frame::new().fill(p.panel).stroke(egui::Stroke::new(1_f32,p.line)).corner_radius(egui::CornerRadius::same(14)).inner_margin(egui::Margin::same(10)).show(ui,|ui|{
                    ui.label(RichText::new("Review exact skill and question").strong());
                    ScrollArea::vertical().id_salt(("agent-skill-exact-review",&review.id)).max_height((ui.available_height()-80.).clamp(60.,250.)).auto_shrink([false,true]).show(ui,|ui|{
                        ui.label(SKILL_DISCLOSURE);
                        for line in [format!("Conversation: {session}"),format!("Skill ID: {}",review.skill_id),format!("Declared version: {}",review.declared_version.as_deref().unwrap_or("Not specified")),format!("Revision: {}",review.revision),format!("Model route: {}",review.route),format!("Destination: {}",review.destination)]{
                            ui.add(egui::Label::new(line).wrap().selectable(true));
                        }
                        ui.label(RichText::new("Exact question").strong());
                        ui.add(egui::Label::new(&review.question).wrap().selectable(true));
                        ui.label(RichText::new("Full skill body").strong());
                        ui.add(egui::Label::new(RichText::new(&review.body).monospace()).wrap().selectable(true));
                    });
                    ui.label(RichText::new("One-use owner review. Nothing has been sent yet.").small().color(p.muted));
                    let mut decision=None;
                    ui.horizontal_wrapped(|ui|{
                        let approve=ui.button("Approve sending exact skill and question");self.last_layout.agent_skill_approve_button=Some(approve.rect);
                        if approve.clicked(){decision=Some(ReviewDecision::Approve);}
                        let deny=ui.button("Deny");self.last_layout.agent_skill_deny_button=Some(deny.rect);
                        if deny.clicked(){decision=Some(ReviewDecision::Deny);}
                    });
                    if let Some(decision)=decision{self.decide_agent_skill(&review.id,decision);}
                });
            }
            AgentView::ProjectContextReview{review,session,expires}=>{
                // Final owner render freshness check against current selected
                // conversation snapshot and exact project/context revision.
                let current=self.store.as_ref().and_then(|s|s.load_snapshot(session).ok()).is_some_and(|(_,_,snapshot)|
                    self.reviewed_agent.as_mut().is_some_and(|a|a.project_context_review_current(session,&review.id,Some(&snapshot))));
                if !current{if let Some(a)=self.reviewed_agent.as_mut(){a.cancel(session,&review.id);}self.agent_view=None;self.draft.clear();self.composer=None;self.agent_context=AgentContextChoice::None;return;}
                self.last_layout.agent_project_review_visible=true;
                ui.ctx().request_repaint_after(expires.saturating_duration_since(std::time::Instant::now()));
                Frame::new().fill(p.panel).stroke(egui::Stroke::new(1_f32,p.line)).corner_radius(egui::CornerRadius::same(14)).inner_margin(egui::Margin::same(10)).show(ui,|ui|{
                    ui.label(RichText::new("Review exact project context and question").strong());
                    ScrollArea::vertical().id_salt(("agent-project-context-exact-review",&review.id)).max_height((ui.available_height()-80.).clamp(60.,250.)).auto_shrink([false,true]).show(ui,|ui|{
                        ui.label(PROJECT_CONTEXT_DISCLOSURE);
                        for line in [format!("Conversation: {session}"),format!("Project ID: {}",review.project_id),format!("Registered folder: {}",review.folder.display()),format!("Instruction file: {}",review.filename),format!("Revision: {}",review.revision),format!("Model route: {}",review.route),format!("Destination: {}",review.destination)]{
                            ui.add(egui::Label::new(line).wrap().selectable(true));
                        }
                        ui.label(RichText::new("Exact question").strong());ui.add(egui::Label::new(&review.question).wrap().selectable(true));
                        ui.label(RichText::new("Full project context").strong());ui.add(egui::Label::new(RichText::new(&review.body).monospace()).wrap().selectable(true));
                    });
                    ui.label(RichText::new("One-use owner review. Nothing has been sent yet.").small().color(p.muted));
                    let mut decision=None;
                    ui.horizontal_wrapped(|ui|{
                        let approve=ui.button("Approve sending exact project context and question");self.last_layout.agent_project_approve_button=Some(approve.rect);
                        if approve.clicked(){decision=Some(ReviewDecision::Approve);}
                        let deny=ui.button("Deny");self.last_layout.agent_project_deny_button=Some(deny.rect);
                        if deny.clicked(){decision=Some(ReviewDecision::Deny);}
                    });
                    if let Some(decision)=decision{self.decide_agent_project_context(&review.id,decision);}
                });
            }
            AgentView::MemoryContextReview{review,session,expires}=>{
                // Final owner render freshness check against current selected
                // conversation snapshot and exact project/context revision.
                let current=self.store.as_ref().and_then(|s|s.load_snapshot(session).ok()).is_some_and(|(_,_,snapshot)|
                    self.reviewed_agent.as_mut().is_some_and(|a|a.memory_context_review_current(session,&review.id,Some(&snapshot))));
                if !current{if let Some(a)=self.reviewed_agent.as_mut(){a.cancel(session,&review.id);}self.agent_view=None;self.draft.clear();self.composer=None;self.agent_context=AgentContextChoice::None;return;}
                self.last_layout.agent_memory_review_visible=true;
                ui.ctx().request_repaint_after(expires.saturating_duration_since(std::time::Instant::now()));
                Frame::new().fill(p.panel).stroke(egui::Stroke::new(1_f32,p.line)).corner_radius(egui::CornerRadius::same(14)).inner_margin(egui::Margin::same(10)).show(ui,|ui|{
                    ui.label(RichText::new("Review exact memory and question").strong());
                    ScrollArea::vertical().id_salt(("agent-memory-context-exact-review",&review.id)).max_height((ui.available_height()-80.).clamp(60.,250.)).auto_shrink([false,true]).show(ui,|ui|{
                        ui.label(MEMORY_CONTEXT_DISCLOSURE);
                        for line in [format!("Conversation: {session}"),format!("Memory target: {}",match review.target{nero_config::curated_memory::Target::Memory=>"Memory notes (MEMORY.md)",nero_config::curated_memory::Target::User=>"User notes (USER.md)"}),format!("Revision: {}",review.revision),format!("Model route: {}",review.route),format!("Destination: {}",review.destination)]{
                            ui.add(egui::Label::new(line).wrap().selectable(true));
                        }
                        ui.label(RichText::new("Exact question").strong());ui.add(egui::Label::new(&review.question).wrap().selectable(true));
                        ui.label(RichText::new("Full reviewed memory").strong());ui.add(egui::Label::new(RichText::new(&review.body).monospace()).wrap().selectable(true));
                    });
                    ui.label(RichText::new("One-use owner review. Nothing has been sent yet.").small().color(p.muted));
                    let mut decision=None;
                    ui.horizontal_wrapped(|ui|{
                        let approve=ui.button("Approve sending exact memory and question");self.last_layout.agent_memory_approve_button=Some(approve.rect);
                        if approve.clicked(){decision=Some(ReviewDecision::Approve);}
                        let deny=ui.button("Deny");self.last_layout.agent_memory_deny_button=Some(deny.rect);
                        if deny.clicked(){decision=Some(ReviewDecision::Deny);}
                    });
                    if let Some(decision)=decision{self.decide_agent_memory_context(&review.id,decision);}
                });
                if matches!(self.agent_view.as_ref(),Some(AgentView::MemoryContextReview{review:pending,..}) if pending.id==review.id){
                    let current=self.store.as_ref().and_then(|s|s.load_snapshot(session).ok()).is_some_and(|(_,_,snapshot)|
                        self.reviewed_agent.as_mut().is_some_and(|a|a.memory_context_review_current(session,&review.id,Some(&snapshot))));
                    if !current{if let Some(a)=self.reviewed_agent.as_mut(){a.cancel(session,&review.id);}self.agent_view=None;self.draft.clear();self.composer=None;self.agent_context=AgentContextChoice::None;ui.ctx().request_repaint();}
                }
            }
            #[cfg(unix)]
            AgentView::ProfileHistoryReview{..}=>{
                ui.label("Reviewed profile history is not available in this desktop adapter. Close this review; no approval or send is enabled.");
            }
            AgentView::HistoryReview{review,session,expires}=>{
                let valid=self.store.as_ref().and_then(|s|s.load_snapshot(session).ok()).is_some_and(|(_,_,snapshot)|
                    self.reviewed_agent.as_mut().is_some_and(|a|a.history_review_current(session,&review.id,Some(&snapshot))));
                if !valid{if let Some(a)=self.reviewed_agent.as_mut(){a.cancel(session,&review.id);}self.agent_view=None;self.draft.clear();self.composer=None;self.agent_context=AgentContextChoice::None;ui.ctx().request_repaint();return;}
                self.last_layout.agent_history_review_visible=true;
                ui.ctx().request_repaint_after(expires.saturating_duration_since(std::time::Instant::now()));
                ui.label(RichText::new("Review exact conversation history and question").strong());
                ScrollArea::vertical().id_salt(("agent-history-exact-review",&review.id)).max_height((ui.available_height()-80.).clamp(60.,250.)).auto_shrink([false,true]).show(ui,|ui|{
                    ui.add(egui::Label::new(RichText::new(HISTORY_DISCLOSURE).small().color(p.muted)).wrap());
                    for line in [format!("Conversation: {session}"),format!("Route: {}",review.route),format!("Destination: {}",review.destination)]{
                        ui.add(egui::Label::new(line).wrap().selectable(true));
                    }
                    for message in &review.history{
                        let role=match message.role{nero_core::MessageRole::User=>"You",nero_core::MessageRole::Assistant=>"Nero",_=>""};
                        ui.label(RichText::new(role).strong());
                        ui.add(egui::Label::new(message.content.as_deref().unwrap_or("")).wrap().selectable(true));
                    }
                    ui.label(RichText::new("Exact new question").strong());
                    ui.add(egui::Label::new(&review.question).wrap().selectable(true));
                });
                ui.label("One-use owner review; nothing has been sent yet.");
                let mut decision=None;
                ui.horizontal_wrapped(|ui|{
                    let approve=ui.button("Approve sending exact history and question");self.last_layout.agent_history_approve_button=Some(approve.rect);
                    if approve.clicked(){decision=Some(ReviewDecision::Approve);}
                    let deny=ui.button("Deny");self.last_layout.agent_history_deny_button=Some(deny.rect);
                    if deny.clicked(){decision=Some(ReviewDecision::Deny);}
                });
                let current=self.store.as_ref().and_then(|s|s.load_snapshot(session).ok()).is_some_and(|(_,_,snapshot)|
                    self.reviewed_agent.as_mut().is_some_and(|a|a.history_review_current(session,&review.id,Some(&snapshot))));
                if !current{if let Some(a)=self.reviewed_agent.as_mut(){a.cancel(session,&review.id);}
                    self.agent_view=None;self.draft.clear();self.composer=None;self.agent_context=AgentContextChoice::None;
                    self.last_layout.agent_history_review_visible=false;ui.ctx().request_repaint();return;
                }
                if let Some(decision)=decision{self.decide_agent_history(&review.id,decision);}
            }
            AgentView::ScopedScopeReview{review,session,expires}|AgentView::ScopedSkillCreateScopeReview{review,session,expires}|AgentView::ScopedSkillPatchScopeReview{review,session,expires}|AgentView::SelectedFilesScopeReview{review,session,expires}=>{
                let creation=matches!(view,AgentView::ScopedSkillCreateScopeReview{..});
                let patch=matches!(view,AgentView::ScopedSkillPatchScopeReview{..});
                let selected_files=matches!(view,AgentView::SelectedFilesScopeReview{..});
                if creation!=review.create_skill.is_some()||patch!=review.patch_skill.is_some()||selected_files!=review.selected_files.is_some()||patch&&(review.create_skill.is_some()||review.write_target.is_some())||selected_files&&(review.write_target.is_some()||creation||patch){self.discard_skill_create_scope(session,&review.id);return;}
                let current=if selected_files{self.selected_files_scope_current(session,&review.id)}else if patch{self.skill_patch_scope_current(session,&review.id)}else if creation{self.skill_create_scope_current(session,&review.id)}else{self.store.as_ref().and_then(|s|s.load_snapshot(session).ok()).is_some_and(|(_,_,snapshot)|
                    self.reviewed_agent.as_mut().is_some_and(|a|a.scoped_review_current(session,&review.id,Some(&snapshot))))};
                if !current{if let Some(a)=self.reviewed_agent.as_mut(){a.cancel(session,&review.id);}self.agent_view=None;self.draft.clear();self.composer=None;self.agent_context=AgentContextChoice::None;return;}
                self.last_layout.agent_scoped_scope_visible=true;self.last_layout.agent_scoped_create_scope_visible=creation;self.last_layout.agent_scoped_patch_scope_visible=patch;self.last_layout.agent_selected_files_scope_visible=selected_files;
                ui.ctx().request_repaint_after(expires.saturating_duration_since(std::time::Instant::now()));
                Frame::new().fill(p.panel).stroke(egui::Stroke::new(1_f32,p.line)).corner_radius(egui::CornerRadius::same(14)).inner_margin(egui::Margin::same(10)).show(ui,|ui|{
                    ui.label(RichText::new(if selected_files{"Review exact selected file scope"}else if patch{"Review scope to improve an existing skill"}else if creation{"Review scope to propose a new skill"}else if review.write_target.is_some(){"Review exact project scope and memory addition proposal permission"}else{"Review exact read-only project scope"}).strong());
                    let review_body=ScrollArea::vertical().id_salt(("agent-scoped-initial-review",&review.id)).max_height((ui.available_height()-80.).clamp(60.,250.)).auto_shrink([false,true]).show(ui,|ui|{
                        ui.add(egui::Label::new(if selected_files{SELECTED_FILES_SCOPE_DISCLOSURE}else if patch{SCOPED_SKILL_PATCH_SCOPE_DISCLOSURE}else if creation{SCOPED_SKILL_CREATE_SCOPE_DISCLOSURE}else if review.write_target.is_some(){SCOPED_MEMORY_WRITE_SCOPE_DISCLOSURE}else{SCOPED_SCOPE_DISCLOSURE}).wrap());
                        for line in [format!("Conversation: {session}"),format!("Project: {}",review.project_id),format!("Registered folder: {}",review.folder.display()),format!("Permitted skill IDs: {}",review.skills.join(", ")),format!("Model route: {}",review.route),format!("Destination: {}",review.destination)]{ui.add(egui::Label::new(line).wrap().selectable(true));}
                        if let Some(history)=&review.history{
                            ui.label(RichText::new("Exact prior visible conversation pairs").strong());
                            for message in history{let role=match message.role{nero_core::MessageRole::User=>"You",nero_core::MessageRole::Assistant=>"Nero",_=>""};
                                ui.label(RichText::new(role).strong());ui.add(egui::Label::new(message.content.as_deref().unwrap_or("")).wrap().selectable(true));}
                        }else{ui.label("No prior conversation history will be sent.");}
                        if let Some(memory)=&review.memory{
                            self.last_layout.agent_scoped_memory_review_visible=true;
                            let target=match memory.target{nero_config::curated_memory::Target::Memory=>"Memory notes (MEMORY.md)",nero_config::curated_memory::Target::User=>"User notes (USER.md)"};
                            ui.label(RichText::new("Exact selected persistent notes").strong());
                            ui.add(egui::Label::new(format!("Target: {target}")).wrap().selectable(true));
                            ui.add(egui::Label::new(format!("Revision: {}",memory.revision)).wrap().selectable(true));
                            ui.add(egui::Label::new(RichText::new(&memory.body).monospace()).wrap().selectable(true));
                        }else{ui.label("No persistent notes will be sent.");}
                        if let Some(target)=review.write_target{
                            self.last_layout.agent_scoped_write_scope_visible=true;
                            ui.label(RichText::new(format!("Addition proposal target: {}",match target{nero_config::curated_memory::Target::Memory=>"Memory notes",nero_config::curated_memory::Target::User=>"User notes"})).strong());
                            ui.add(egui::Label::new(format!("Target revision: {}",review.write_revision.as_deref().unwrap_or("Unavailable"))).wrap().selectable(true));
                        }else{ui.label("No memory addition is permitted.");}
                        if let Some(files)=&review.selected_files{
                            ui.label(RichText::new("Exact selected text files (names and byte sizes only)").strong());
                            for file in files{ui.add(egui::Label::new(format!("{} · {} bytes",file.path(),file.bytes())).wrap().selectable(true));}
                        }
                        if let Some(name)=&review.patch_skill{
                            ui.label(RichText::new("Existing skill edit target").strong());
                            ui.add(egui::Label::new(format!("Name: {name}")).wrap().selectable(true));
                            ui.add(egui::Label::new(format!("Baseline revision: {}",review.patch_revision.as_deref().unwrap_or("Unavailable"))).wrap().selectable(true));
                        }
                        if let Some(name)=&review.create_skill{
                            ui.label(RichText::new("New skill proposal target").strong());
                            ui.add(egui::Label::new(format!("Name: {name}")).wrap().selectable(true));
                            ui.add(egui::Label::new(format!("Target absence revision: {}",review.create_revision.as_deref().unwrap_or("Unavailable"))).wrap().selectable(true));
                        }
                        ui.label(RichText::new("Exact question").strong());ui.add(egui::Label::new(&review.question).wrap().selectable(true));
                    });
                    if creation||patch||selected_files{
                        self.last_layout.agent_scoped_create_review_body=Some(review_body.inner_rect);
                        self.last_layout.agent_scoped_create_review_extent=review_body.content_size.y;
                        self.last_layout.agent_scoped_create_review_offset=review_body.state.offset.y;
                    }
                    ui.label(RichText::new("One-use scope review; nothing has been sent yet.").small().color(p.muted));
                    let mut decision=None;
                    ui.horizontal_wrapped(|ui|{
                        let approve=ui.button(if selected_files{"Approve exact selected file scope"}else if patch{"Approve scope and edit proposal"}else if creation{"Approve scope and skill proposal"}else if review.write_target.is_some(){"Approve question, read preparation and addition proposal"}else{"Approve scoped question and read preparation"});self.last_layout.agent_scoped_scope_approve=Some(approve.rect);
                        if approve.clicked(){decision=Some(ReviewDecision::Approve);}
                        let deny=ui.button("Deny");self.last_layout.agent_scoped_scope_deny=Some(deny.rect);
                        if deny.clicked(){decision=Some(ReviewDecision::Deny);}
                    });
                    let current=if selected_files{self.selected_files_scope_current(session,&review.id)}else if patch{self.skill_patch_scope_current(session,&review.id)}else if creation{self.skill_create_scope_current(session,&review.id)}else{self.store.as_ref().and_then(|s|s.load_snapshot(session).ok()).is_some_and(|(_,_,snapshot)|
                        self.reviewed_agent.as_mut().is_some_and(|a|a.scoped_review_current(session,&review.id,Some(&snapshot))))};
                    if !current{if let Some(a)=self.reviewed_agent.as_mut(){a.cancel(session,&review.id);}self.agent_view=None;self.draft.clear();self.composer=None;self.agent_context=AgentContextChoice::None;self.last_layout.agent_scoped_scope_visible=false;self.last_layout.agent_scoped_create_scope_visible=false;self.last_layout.agent_scoped_patch_scope_visible=false;self.last_layout.agent_selected_files_scope_visible=false;self.last_layout.agent_scoped_memory_review_visible=false;self.last_layout.agent_scoped_write_scope_visible=false;ui.ctx().request_repaint();return;}
                    if let Some(decision)=decision{if selected_files{self.decide_agent_selected_files_scope(&review.id,decision);}else if patch{self.decide_agent_skill_patch_scope(&review.id,decision);}else if creation{self.decide_agent_skill_create_scope(&review.id,decision);}else{self.decide_agent_scoped(&review.id,decision);}}
                });
            }
            AgentView::ScopedToolReview{id,destination,review}=>{
                let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
                let current=self.store.as_ref().and_then(|s|s.load_snapshot(&session).ok()).is_some_and(|(_,_,snapshot)|
                    self.reviewed_agent.as_mut().is_some_and(|a|a.scoped_tool_review_current(&session,id,&review.id,Some(&snapshot))));
                if !current{self.refresh_scoped_after_refusal(&session,id,&review.id);ui.ctx().request_repaint();return;}
                self.last_layout.agent_scoped_tool_visible=true;
                Frame::new().fill(p.panel).stroke(egui::Stroke::new(1_f32,p.line)).corner_radius(egui::CornerRadius::same(14)).inner_margin(egui::Margin::same(10)).show(ui,|ui|{
                    ui.label(RichText::new("Review exact prepared read").strong());
                    ScrollArea::vertical().id_salt(("agent-scoped-read-review",&review.id)).max_height((ui.available_height()-80.).clamp(60.,250.)).auto_shrink([false,true]).show(ui,|ui|{
                        ui.add(egui::Label::new(SCOPED_TOOL_DISCLOSURE).wrap());
                        for line in [format!("Tool: {}",review.tool),format!("Name: {}",review.name),format!("Revision: {}",review.revision),format!("Model: {destination}"),format!("Destination: {}",review.destination)]{ui.add(egui::Label::new(line).wrap().selectable(true));}
                        ui.label(RichText::new("Exact prepared body").strong());ui.add(egui::Label::new(RichText::new(&review.body).monospace()).wrap().selectable(true));
                    });
                    let mut decision=None;
                    ui.horizontal_wrapped(|ui|{
                        let approve=ui.button("Approve sending exact read");self.last_layout.agent_scoped_tool_approve=Some(approve.rect);
                        if approve.clicked(){decision=Some(ReviewDecision::Approve);}
                        let deny=ui.button("Deny and cancel turn");self.last_layout.agent_scoped_tool_deny=Some(deny.rect);
                        if deny.clicked(){decision=Some(ReviewDecision::Deny);}
                    });
                    let current=self.store.as_ref().and_then(|s|s.load_snapshot(&session).ok()).is_some_and(|(_,_,snapshot)|
                        self.reviewed_agent.as_mut().is_some_and(|a|a.scoped_tool_review_current(&session,id,&review.id,Some(&snapshot))));
                    if !current{self.refresh_scoped_after_refusal(&session,id,&review.id);self.last_layout.agent_scoped_tool_visible=false;ui.ctx().request_repaint();return;}
                    if let Some(decision)=decision{self.decide_agent_scoped_tool(id,&review.id,decision);}
                });
            }
            AgentView::SelectedFilesToolReview{id,destination,review,files}=>{
                let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
                let current=self.selected_files_tool_current(&session,id,&review.id);
                if !current{self.refresh_selected_files_after_refusal(&session,id,&review.id);ui.ctx().request_repaint();return;}
                self.last_layout.agent_selected_files_tool_visible=true;
                Frame::new().fill(p.panel).stroke(egui::Stroke::new(1_f32,p.line)).corner_radius(egui::CornerRadius::same(14)).inner_margin(egui::Margin::same(10)).show(ui,|ui|{
                    ui.label(RichText::new("Review one exact selected read").strong());
                    let review_body=ScrollArea::vertical().id_salt(("agent-selected-files-read",&review.id)).max_height((ui.available_height()-80.).clamp(60.,250.)).auto_shrink([false,true]).show(ui,|ui|{
                        ui.add(egui::Label::new(SCOPED_TOOL_DISCLOSURE).wrap());
                        for line in [format!("Tool: {}",review.tool),format!("Name: {}",review.name),format!("Revision: {}",review.revision),format!("Model: {destination}"),format!("Destination: {}",review.destination)]{ui.add(egui::Label::new(line).wrap().selectable(true));}
                        ui.label(RichText::new("Selected file set (each file needs own approval)").strong());
                        for file in files{ui.add(egui::Label::new(format!("{} · {} bytes",file.path(),file.bytes())).wrap().selectable(true));}
                        ui.label(RichText::new("Exact prepared body").strong());ui.add(egui::Label::new(RichText::new(&review.body).monospace()).wrap().selectable(true));
                    });
                    self.last_layout.agent_scoped_create_review_body=Some(review_body.inner_rect);
                    self.last_layout.agent_scoped_create_review_extent=review_body.content_size.y;
                    self.last_layout.agent_scoped_create_review_offset=review_body.state.offset.y;
                    let mut decision=None;
                    ui.horizontal_wrapped(|ui|{
                        let approve=ui.button("Approve sending this exact read");self.last_layout.agent_selected_files_tool_approve=Some(approve.rect);
                        if approve.clicked(){decision=Some(ReviewDecision::Approve);}
                        let deny=ui.button("Deny and cancel turn");self.last_layout.agent_selected_files_tool_deny=Some(deny.rect);
                        if deny.clicked(){decision=Some(ReviewDecision::Deny);}
                    });
                    let current=self.selected_files_tool_current(&session,id,&review.id);
                    if !current{self.refresh_selected_files_after_refusal(&session,id,&review.id);self.last_layout.agent_selected_files_tool_visible=false;ui.ctx().request_repaint();return;}
                    if let Some(decision)=decision{self.decide_agent_selected_files_tool(id,&review.id,decision);}
                });
            }
            AgentView::ScopedMemoryWriteReview{id,destination,review}=>{
                let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
                let current=self.store.as_ref().and_then(|s|s.load_snapshot(&session).ok()).is_some_and(|(_,_,snapshot)|
                    self.reviewed_agent.as_mut().is_some_and(|a|a.scoped_memory_write_review_current(&session,id,&review.id,Some(&snapshot))));
                if !current{self.refresh_memory_write_after_refusal(&session,id,&review.id);ui.ctx().request_repaint();return;}
                self.last_layout.agent_scoped_write_review_visible=true;
                Frame::new().fill(p.panel).stroke(egui::Stroke::new(1_f32,p.line)).corner_radius(egui::CornerRadius::same(14)).inner_margin(egui::Margin::same(10)).show(ui,|ui|{
                    ui.label(RichText::new("Review exact memory addition").strong());
                    ScrollArea::vertical().id_salt(("agent-memory-addition-review",&review.id)).max_height((ui.available_height()-80.).clamp(60.,250.)).auto_shrink([false,true]).show(ui,|ui|{
                        ui.add(egui::Label::new(SCOPED_MEMORY_WRITE_DISCLOSURE).wrap());
                        let target=match review.target{nero_config::curated_memory::Target::Memory=>"Memory notes",nero_config::curated_memory::Target::User=>"User notes"};
                        for line in [format!("Target: {target}"),format!("Revision: {}",review.revision),format!("Model: {destination}"),format!("Destination: {}",review.destination)]{ui.add(egui::Label::new(line).wrap().selectable(true));}
                        ui.label(RichText::new("Exact addition").strong());ui.add(egui::Label::new(RichText::new(&review.entry).monospace()).wrap().selectable(true));
                        ui.label(RichText::new("Original question").strong());ui.add(egui::Label::new(&review.question).wrap().selectable(true));
                    });
                    let mut decision=None;
                    ui.horizontal_wrapped(|ui|{
                        let approve=ui.button("Approve saving exact addition");self.last_layout.agent_scoped_write_approve=Some(approve.rect);
                        if approve.clicked(){decision=Some(ReviewDecision::Approve);}
                        let deny=ui.button("Deny and cancel turn");self.last_layout.agent_scoped_write_deny=Some(deny.rect);
                        if deny.clicked(){decision=Some(ReviewDecision::Deny);}
                    });
                    let current=self.store.as_ref().and_then(|s|s.load_snapshot(&session).ok()).is_some_and(|(_,_,snapshot)|
                        self.reviewed_agent.as_mut().is_some_and(|a|a.scoped_memory_write_review_current(&session,id,&review.id,Some(&snapshot))));
                    if !current{self.refresh_memory_write_after_refusal(&session,id,&review.id);self.last_layout.agent_scoped_write_review_visible=false;ui.ctx().request_repaint();return;}
                    if let Some(decision)=decision{self.decide_agent_memory_write(id,&review.id,decision);}
                });
            }
            AgentView::ScopedSkillCreateReview{id,destination,review}=>{
                let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
                if !self.skill_create_proposal_current(&session,id,&review.id){self.refresh_skill_create_after_refusal(&session,id,&review.id);ui.ctx().request_repaint();return;}
                self.last_layout.agent_scoped_create_review_visible=true;
                Frame::new().fill(p.panel).stroke(egui::Stroke::new(1_f32,p.line)).corner_radius(egui::CornerRadius::same(14)).inner_margin(egui::Margin::same(10)).show(ui,|ui|{
                    ui.label(RichText::new("Review new reusable skill").strong());
                    let review_body=ScrollArea::vertical().id_salt(("agent-skill-creation-review",&review.id)).max_height((ui.available_height()-80.).clamp(60.,250.)).auto_shrink([false,true]).show(ui,|ui|{
                        ui.add(egui::Label::new(SCOPED_SKILL_CREATE_DISCLOSURE).wrap());
                        for line in [format!("Name: {}",review.name),format!("Revision: {}",review.revision),format!("Model: {destination}"),format!("Destination: {}",review.destination)]{ui.add(egui::Label::new(line).wrap().selectable(true));}
                        ui.label(RichText::new("Full proposed SKILL.md (literal)").strong());
                        ui.add(egui::Label::new(RichText::new(&review.document).monospace()).wrap().selectable(true));
                        ui.label(RichText::new("Original question").strong());ui.add(egui::Label::new(&review.question).wrap().selectable(true));
                    });
                    self.last_layout.agent_scoped_create_review_body=Some(review_body.inner_rect);
                    self.last_layout.agent_scoped_create_review_extent=review_body.content_size.y;
                    self.last_layout.agent_scoped_create_review_offset=review_body.state.offset.y;
                    let mut decision=None;
                    ui.horizontal_wrapped(|ui|{
                        let approve=ui.button("Approve creating this skill");self.last_layout.agent_scoped_create_approve=Some(approve.rect);
                        if approve.clicked(){decision=Some(ReviewDecision::Approve);}
                        let deny=ui.button("Deny and cancel turn");self.last_layout.agent_scoped_create_deny=Some(deny.rect);
                        if deny.clicked(){decision=Some(ReviewDecision::Deny);}
                    });
                    if !self.skill_create_proposal_current(&session,id,&review.id){self.refresh_skill_create_after_refusal(&session,id,&review.id);self.last_layout.agent_scoped_create_review_visible=false;ui.ctx().request_repaint();return;}
                    if let Some(decision)=decision{self.decide_agent_skill_create(id,&review.id,decision);}
                });
            }
            AgentView::ScopedSkillPatchReview{id,destination,review}=>{
                let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
                if !self.skill_patch_proposal_current(&session,id,&review.id){self.refresh_skill_patch_after_refusal(&session,id,&review.id);ui.ctx().request_repaint();return;}
                self.last_layout.agent_scoped_patch_review_visible=true;
                Frame::new().fill(p.panel).stroke(egui::Stroke::new(1_f32,p.line)).corner_radius(egui::CornerRadius::same(14)).inner_margin(egui::Margin::same(10)).show(ui,|ui|{
                    ui.label(RichText::new("Review exact skill instruction change").strong());
                    let review_body=ScrollArea::vertical().id_salt(("agent-skill-patch-review",&review.id)).max_height((ui.available_height()-80.).clamp(60.,250.)).auto_shrink([false,true]).show(ui,|ui|{
                        ui.add(egui::Label::new(SCOPED_SKILL_PATCH_DISCLOSURE).wrap());
                        for line in [format!("Name: {}",review.name),format!("Baseline revision: {}",review.baseline_revision),format!("Candidate revision: {}",review.candidate_revision),format!("Model: {destination}"),format!("Destination: {}",review.destination)]{ui.add(egui::Label::new(line).wrap().selectable(true));}
                        ui.label(RichText::new("Old literal anchor").strong());
                        ui.add(egui::Label::new(RichText::new(&review.old_literal).monospace()).wrap().selectable(true));
                        ui.label(RichText::new("Replacement literal").strong());
                        ui.add(egui::Label::new(RichText::new(&review.new_literal).monospace()).wrap().selectable(true));
                        ui.label(RichText::new("Complete before document (literal)").strong());
                        ui.add(egui::Label::new(RichText::new(&review.before).monospace()).wrap().selectable(true));
                        ui.label(RichText::new("Complete after document (literal)").strong());
                        ui.add(egui::Label::new(RichText::new(&review.after).monospace()).wrap().selectable(true));
                        ui.label(RichText::new("Original question").strong());ui.add(egui::Label::new(&review.question).wrap().selectable(true));
                    });
                    self.last_layout.agent_scoped_create_review_body=Some(review_body.inner_rect);
                    self.last_layout.agent_scoped_create_review_extent=review_body.content_size.y;
                    self.last_layout.agent_scoped_create_review_offset=review_body.state.offset.y;
                    let mut decision=None;
                    ui.horizontal_wrapped(|ui|{
                        let approve=ui.button("Approve this skill edit");self.last_layout.agent_scoped_patch_approve=Some(approve.rect);
                        if approve.clicked(){decision=Some(ReviewDecision::Approve);}
                        let deny=ui.button("Deny and cancel turn");self.last_layout.agent_scoped_patch_deny=Some(deny.rect);
                        if deny.clicked(){decision=Some(ReviewDecision::Deny);}
                    });
                    if !self.skill_patch_proposal_current(&session,id,&review.id){self.refresh_skill_patch_after_refusal(&session,id,&review.id);self.last_layout.agent_scoped_patch_review_visible=false;ui.ctx().request_repaint();return;}
                    if let Some(decision)=decision{self.decide_agent_skill_patch(id,&review.id,decision);}
                });
            }
            AgentView::Running{destination,..}=>{
                ui.label("Agent is working on the submitted question.");
                ui.label(RichText::new(format!("Model: {destination}")).small().color(p.muted));
            }
            AgentView::Review{id,destination,review}=>{
                self.last_layout.agent_review_pending=true;
                Frame::new().fill(p.panel).stroke(egui::Stroke::new(1_f32,p.line)).corner_radius(egui::CornerRadius::same(14)).inner_margin(egui::Margin::same(10)).show(ui,|ui|{
                    ui.label(RichText::new(review.tool).strong());ui.label(review.scope);
                    ui.label(RichText::new(format!("Destination: {destination}")).small().color(p.muted));
                    let mut decision=None;
                    ui.horizontal_wrapped(|ui|{
                        let approve=ui.add_enabled(review.may_approve,egui::Button::new("Approve reading and sending project counts"));
                        self.last_layout.agent_approve_button=Some(approve.rect);
                        if approve.clicked(){decision=Some(ReviewDecision::Approve);}
                        let deny=ui.button("Deny");self.last_layout.agent_deny_button=Some(deny.rect);
                        if deny.clicked(){decision=Some(ReviewDecision::Deny);}
                    });
                    if let Some(decision)=decision{self.decide_agent(id,&review.id,decision);}
                });
            }
            AgentView::Cancelling{..}|AgentView::ClosingPrior=>{ui.label("Closing the previous agent turn. Wait for it to finish before sending another message.");}
            AgentView::Failed{..}=>{ui.label(if self.agent_skill_patch_scope{"Skill edit turn is finishing. Inspect the typed outcome and original conversation before any retry."}else{"Agent did not report a completed save. Inspect the conversation before retrying. The local model may have received the question or separately approved content."});}
        }
        if let Some(id)=view.active_id(){
            let running=matches!(view,AgentView::Running{..}|AgentView::Review{..}|AgentView::ScopedToolReview{..}|AgentView::ScopedMemoryWriteReview{..}|AgentView::ScopedSkillCreateReview{..}|AgentView::ScopedSkillPatchReview{..}|AgentView::SelectedFilesToolReview{..}|AgentView::Cancelling{..});
            let label=if self.default_mode(){if running{"Cancel turn"}else{"Return to conversation"}}else if running{"Cancel agent and return to text"}else{"Return to text mode"};
            let exit=ui.button(label);self.last_layout.agent_exit_button=Some(exit.rect);
            if exit.clicked(){self.exit_agent(id);}
        }
    }

    fn leave_utc_view(&mut self) {
        if let Some(turn)=&mut self.utc_turn{turn.cancel();}
        if let Some(pilot)=&self.utc_pilot{pilot.leave_view();}
        self.utc_outcome=None;self.utc_reply_receipt=None;self.utc_notice=None;
    }
    fn close_utc_profile(&mut self) {
        self.leave_utc_view();
        if let Some(pilot)=self.utc_pilot.take(){pilot.shutdown();}
    }
    // The wrapper's available check only verifies its selected private
    // profile metadata stamp and already-loaded fixed local constraints. No
    // credential/config bytes or model request are fetched on a paint.
    fn refresh_utc_availability(&mut self) {
        if self.utc_pilot.as_ref().is_some_and(|pilot|!pilot.available()) {
            self.close_utc_profile();
            // Keep any cancelling worker owned until poll_utc joins it.
        }
    }
    fn can_start_utc(&self)->bool {
        self.utc_pilot.as_ref().is_some_and(|pilot|pilot.available())&&self.utc_turn.is_none()&&self.pending.is_none()&&self.agent_ordinary_allowed()
            &&self.composer.is_some()&&!self.show_settings&&!self.search_open&&self.rename_review.is_none()
            &&self.store.as_ref().zip(self.selected.as_ref()).is_some_and(|(store,session)|
                self.approvals.review(store.home(),&session.id).is_none())
    }
    fn start_utc(&mut self,ctx:&Context,mode:utc_worker::Mode) {
        self.refresh_utc_availability();
        if !self.can_start_utc(){return;}
        let Some(pilot)=self.utc_pilot.clone()else{return;};
        if mode==utc_worker::Mode::Reply&&!pilot.reply_available(){return;}
        let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
        let Some(store)=self.store.as_ref()else{return;};
        self.utc_outcome=None;self.utc_reply_receipt=None;self.utc_notice=None;
        // Only identities/revisions are retained, never session messages.
        let Ok(snapshot)=nero_agent::session_scope::snapshot_http_session(store.home(),&session)else{
            self.utc_notice=Some("Selected conversation unavailable. Refresh before trying again.");return;
        };
        let identity=snapshot.identity;let revision=snapshot.revision;
        let Some(start)=self.skill_receipts.admit_idle(||utc_worker::Worker::start(pilot,session.clone(),ctx.clone(),mode))else{return;};
        match start{
            Ok(worker)=>{
                self.utc_turn=Some(UtcTurn{session,identity,revision,profile_generation:self.profile_generation,
                    view_generation:self.view_generation,worker,review:None,mode,forward:None,forward_approved:false,decision_sent:false,cancelling:false,terminal:None});
                ctx.request_repaint_after(Duration::from_millis(100));
            }
            Err(_)=>self.utc_notice=Some("Local UTC pilot unavailable. Reload the selected private profile before trying again."),
        }
    }
    fn utc_matches(&self,turn:&UtcTurn)->bool {
        turn.profile_generation==self.profile_generation&&turn.view_generation==self.view_generation
            &&self.selected.as_ref().is_some_and(|s|s.id==turn.session)
            &&!self.show_settings&&!self.search_open
    }
    // Revalidate exact scope before showing a worker's safe review/result or
    // sending an owner decision. Not an automatic model or history operation.
    fn utc_scope_current(&self,turn:&UtcTurn)->bool {
        self.utc_matches(turn) && self.utc_pilot.as_ref().is_some_and(|pilot|pilot.available()&&(turn.mode==utc_worker::Mode::Capture||pilot.reply_available()))
            && self.store.as_ref().and_then(|store|
                nero_agent::session_scope::snapshot_http_session(store.home(),&turn.session).ok())
                .is_some_and(|snapshot|snapshot.identity==turn.identity&&snapshot.revision==turn.revision)
    }
    fn decide_utc(&mut self,decision:DesktopUtcDecision) {
        if matches!(decision,DesktopUtcDecision::ApproveUtcRead)&&self.skill_receipt_blocked(){self.cancel_utc();return;}
        let valid=self.utc_turn.as_ref().is_some_and(|turn|self.utc_scope_current(turn)
            &&turn.mode==utc_worker::Mode::Capture&&turn.review.is_some()&&!turn.decision_sent&&!turn.cancelling);
        if !valid{self.cancel_utc();return;}
        if let Some(turn)=&mut self.utc_turn {
            if turn.worker.decision(decision){turn.decision_sent=true;turn.review=None;}
        }
    }
    fn decide_utc_reply_read(&mut self,decision:DesktopUtcReplyReadDecision) {
        if matches!(decision,DesktopUtcReplyReadDecision::CaptureForOptionalReply)&&self.skill_receipt_blocked(){self.cancel_utc();return;}
        let valid=self.utc_turn.as_ref().is_some_and(|turn|self.utc_scope_current(turn)
            &&turn.mode==utc_worker::Mode::Reply&&turn.review.is_some()&&turn.forward.is_none()
            &&!turn.decision_sent&&!turn.cancelling);
        if !valid{self.cancel_utc();return;}
        if let Some(turn)=&mut self.utc_turn {
            if turn.worker.reply_read(decision){turn.decision_sent=true;turn.review=None;}
        }
    }
    fn decide_utc_forward(&mut self,decision:DesktopUtcForwardDecision) {
        if matches!(decision,DesktopUtcForwardDecision::ApproveForward)&&self.skill_receipt_blocked(){self.cancel_utc();return;}
        let valid=self.utc_turn.as_ref().is_some_and(|turn|self.utc_scope_current(turn)
            &&turn.mode==utc_worker::Mode::Reply&&turn.review.is_none()&&!turn.decision_sent&&!turn.cancelling
            &&turn.forward.as_ref().is_some_and(|shown|self.utc_pilot.as_ref().and_then(|p|p.review_forward(&turn.session))
                .is_some_and(|live|live.start_id==shown.start_id&&live.forward_id==shown.forward_id
                    &&live.timestamp_utc==shown.timestamp_utc&&live.destination==shown.destination)));
        if !valid{self.cancel_utc();return;}
        if let Some(turn)=&mut self.utc_turn {
            let approved=matches!(decision,DesktopUtcForwardDecision::ApproveForward);
            if turn.worker.forward(decision){turn.decision_sent=true;turn.forward=None;turn.forward_approved=approved;}
        }
    }
    fn cancel_utc(&mut self) {
        if let Some(turn)=&mut self.utc_turn{turn.cancel();}
        self.utc_outcome=None;self.utc_reply_receipt=None;
    }
    fn poll_utc(&mut self,ctx:&Context) {
        let Some(mut turn)=self.utc_turn.take()else{return;};
        let current=self.utc_matches(&turn);
        if !current{turn.cancel();}
        while let Some(event)=turn.worker.event(){
            match event{
                utc_worker::Event::Review(review)=>{
                    if current&&!turn.cancelling&&!turn.decision_sent&&turn.forward.is_none()&&self.utc_scope_current(&turn){
                        turn.review=Some(review);
                    }else{turn.cancel();}
                }
                utc_worker::Event::Forward(forward)=>{
                    if current&&!turn.cancelling&&turn.mode==utc_worker::Mode::Reply
                        &&turn.decision_sent&&turn.review.is_none()&&turn.forward.is_none()&&!turn.forward_approved
                        &&self.utc_scope_current(&turn){
                        turn.forward=Some(forward);turn.decision_sent=false;
                    }else{turn.cancel();}
                }
                utc_worker::Event::Finished(terminal)=>{turn.review=None;turn.forward=None;turn.terminal=Some(terminal);}
            }
        }
        if turn.worker.is_finished(){
            turn.worker.join();
            // A terminal event can be queued between the first drain and
            // thread completion. Drain only after joining before unblocking.
            while let Some(event)=turn.worker.event(){
                if let utc_worker::Event::Finished(terminal)=event{turn.terminal=Some(terminal);}
            }
            if current {
                if turn.cancelling || !self.utc_scope_current(&turn) {
                    self.utc_notice=Some(if turn.forward_approved{"UTC reply closed or scope changed. The approved local forward may already have been attempted. No conversation history saved."}else{"UTC pilot closed or selected scope changed. No result forwarded or conversation history saved."});
                    self.utc_outcome=None;
                }else{
                    match turn.terminal.take(){
                        Some(utc_worker::Terminal::Outcome(outcome))=>self.utc_outcome=Some(outcome),
                        Some(utc_worker::Terminal::ReplyDenied)=>self.utc_notice=Some("UTC read denied. No result forwarded or conversation history saved."),
                        Some(utc_worker::Terminal::Reply{outcome,timestamp,destination})=>{
                            self.utc_reply_receipt=Some(UtcReplyReceipt{session:turn.session.clone(),identity:turn.identity.clone(),revision:turn.revision,timestamp,destination,outcome});
                        }
                        Some(utc_worker::Terminal::Closed)=>self.utc_notice=Some(if turn.forward_approved{"UTC reply expired, changed or closed. The approved local forward may already have been attempted. No conversation history saved."}else{"UTC pilot expired, changed or closed. No result forwarded or conversation history saved."}),
                        _=>self.utc_notice=Some(if turn.forward_approved{"Local UTC reply unavailable. The approved local forward may already have been attempted. No conversation history saved."}else{"Local UTC proposal or review unavailable. No result forwarded or conversation history saved."}),
                    }
                }
            }
            // Dropping the already joined exact worker releases its handles.
        }else{
            self.utc_turn=Some(turn);ctx.request_repaint_after(Duration::from_millis(100));
        }
    }
    fn utc_pilot_ui(&mut self,ui:&mut Ui,p:Palette) {
        self.refresh_utc_availability();
        if self.utc_reply_receipt.as_ref().is_some_and(|r|
            !self.utc_pilot.as_ref().is_some_and(|p|p.reply_available())
            ||!self.selected.as_ref().is_some_and(|s|s.id==r.session)
            ||!self.store.as_ref().and_then(|store|nero_agent::session_scope::snapshot_http_session(store.home(),&r.session).ok())
                .is_some_and(|snapshot|snapshot.identity==r.identity&&snapshot.revision==r.revision)){
            self.utc_reply_receipt=None;
        }
        if self.utc_pilot.is_none(){return;}
        self.last_layout.utc_visible=true;
        Frame::new().fill(p.panel).stroke(egui::Stroke::new(1_f32,p.line))
            .corner_radius(egui::CornerRadius::same(12)).inner_margin(egui::Margin::same(10)).show(ui,|ui|{
            ui.label(RichText::new("Local UTC pilot").strong());
            ui.label(RichText::new("Separate opt-in utility · fixed local question only. No history, files, memory, browser, shell or other tools.").small().color(p.muted));
            if let Some(turn)=self.utc_turn.as_ref().filter(|turn|self.utc_matches(turn)){
                if turn.cancelling{ui.label("Closing UTC pilot…");}
                else if turn.decision_sent{ui.label(if turn.forward_approved{"Waiting for separately approved local reply…"}else{"Applying exact owner decision…"});}
                else if let Some(forward)=&turn.forward{
                    self.last_layout.utc_forward_pending=true;
                    ui.label(RichText::new("Second review · forward exact captured UTC").strong());
                    ui.add(egui::Label::new(RichText::new(&forward.timestamp_utc).monospace()).wrap().selectable(true));
                    ui.add(egui::Label::new(RichText::new(&forward.destination).monospace()).wrap().selectable(true));
                    ui.label(forward.meaning);
                    ui.label(RichText::new("Nero cannot verify whether this local endpoint relays requests elsewhere.").small().color(p.muted));
                    let mut choice=None;
                    ui.horizontal_wrapped(|ui|{
                        let approve=ui.button("Approve forwarding to this local endpoint");self.last_layout.utc_forward_approve=Some(approve.rect);
                        if approve.clicked(){choice=Some(DesktopUtcForwardDecision::ApproveForward);}
                        let deny=ui.button("Deny forwarding");self.last_layout.utc_forward_deny=Some(deny.rect);
                        if deny.clicked(){choice=Some(DesktopUtcForwardDecision::Deny);}
                    });
                    if let Some(choice)=choice{self.decide_utc_forward(choice);}
                }
                else if let Some(review)=&turn.review{
                    self.last_layout.utc_review_pending=true;
                    ui.label(RichText::new(review.title).strong());ui.label(review.scope);
                    ui.label(RichText::new("One-use owner review, at most 60 seconds. No clock has been read yet.").small().color(p.muted));
                    let mut choice=None;
                    ui.horizontal_wrapped(|ui|{
                        let approve=ui.button(if turn.mode==utc_worker::Mode::Reply{"Approve UTC read for review"}else{"Approve UTC read"});self.last_layout.utc_approve=Some(approve.rect);
                        if approve.clicked(){choice=Some(DesktopUtcDecision::ApproveUtcRead);}
                        let deny=ui.button("Deny");self.last_layout.utc_deny=Some(deny.rect);
                        if deny.clicked(){choice=Some(DesktopUtcDecision::Deny);}
                    });
                    if let Some(choice)=choice{
                        if turn.mode==utc_worker::Mode::Reply{
                            self.decide_utc_reply_read(match choice{DesktopUtcDecision::ApproveUtcRead=>DesktopUtcReplyReadDecision::CaptureForOptionalReply,DesktopUtcDecision::Deny=>DesktopUtcReplyReadDecision::Deny});
                        }else{self.decide_utc(choice);}
                    }
                }else{ui.label("Requesting the fixed UTC proposal…");}
                if !self.utc_turn.as_ref().is_some_and(|turn|turn.cancelling){
                    let cancel=ui.button("Cancel UTC pilot");self.last_layout.utc_cancel=Some(cancel.rect);
                    if cancel.clicked(){self.cancel_utc();}
                }
            }else{
                if let Some(outcome)=&self.utc_outcome{
                    match outcome{
                        DesktopUtcOutcome::Denied=>{ui.label(RichText::new("UTC read denied").strong());ui.label("No result forwarded or conversation history saved.");}
                        DesktopUtcOutcome::Captured{timestamp_utc,meaning}=>{
                            self.last_layout.utc_captured=true;
                            ui.label(RichText::new("UTC time captured").strong());
                            ui.add(egui::Label::new(RichText::new(timestamp_utc).monospace()).wrap().selectable(true));
                            ui.label(*meaning);
                        }
                    }
                }
                if let Some(receipt)=&self.utc_reply_receipt{
                    ui.label(RichText::new("Captured UTC · local reply pilot").strong());
                    ui.add(egui::Label::new(RichText::new(&receipt.timestamp).monospace()).wrap().selectable(true));
                    ui.add(egui::Label::new(RichText::new(&receipt.destination).monospace()).wrap().selectable(true));
                    match &receipt.outcome{
                        DesktopUtcReplyOutcome::Denied=>{ui.label("Forwarding denied. No result forwarded or conversation history saved.");}
                        DesktopUtcReplyOutcome::TextProposal{text,meaning}=>{
                            self.last_layout.utc_reply_answer=true;
                            ui.label(RichText::new("Local model reply proposal").strong());
                            ui.add(egui::Label::new(text.as_str()).wrap().selectable(true));
                            ui.label(*meaning);
                        }
                    }
                }
                if let Some(notice)=self.utc_notice{ui.label(RichText::new(notice).small().color(p.muted));}
                ui.label("What is the current UTC date and time? Request the defined UTC time function exactly once.");
                let start=ui.add_enabled(self.can_start_utc(),egui::Button::new("Request UTC time proposal"));
                self.last_layout.utc_start=Some(start.rect);
                if start.clicked(){self.start_utc(ui.ctx(),utc_worker::Mode::Capture);}
                if self.utc_pilot.as_ref().is_some_and(|p|p.reply_available()){
                    ui.label(RichText::new("Optional reply: two distinct owner approvals. A separate second approval is required to forward captured UTC to the shown local endpoint. Nero cannot verify whether that endpoint relays requests elsewhere. No history is saved.").small().color(p.muted));
                    let reply=ui.add_enabled(self.can_start_utc(),egui::Button::new("Request UTC reply pilot (two approvals)"));
                    self.last_layout.utc_reply_start=Some(reply.rect);
                    if reply.clicked(){self.start_utc(ui.ctx(),utc_worker::Mode::Reply);}
                }
            }
        });
        ui.add_space(8.);
    }

    fn can_send(&self) -> bool {
        let review = self
            .store
            .as_ref()
            .zip(self.selected.as_ref())
            .and_then(|(store, session)| self.approvals.review(store.home(), &session.id));
        review.is_none()
            && self.model_menu.is_none()
            && self.pending.is_none()
            && self.utc_turn.is_none()
            && self.agent_ordinary_allowed()
            && ((self.ordinary_mode_current()&&self.composer.is_some())||(self.default_mode()&&self.default_ticket_current()))
            && self.selected.is_some()
            && !self.show_settings
            && !self.search_open
            && self.rename_review.is_none()
            && !self.draft.trim().is_empty()
            && self.draft.len() <= MAX_PROMPT_BYTES
            && !self
                .draft
                .chars()
                .any(|c| c.is_control() && c != '\n' && c != '\r' && c != '\t')
    }

    /// Called only by explicit Send button. Capture exact owner context, view,
    /// snapshot ticket and user text before leaving the GUI event thread.
    fn start_send(&mut self, ctx: &Context) {
        if self.skill_receipt_blocked(){self.notice=Some("Acknowledge the pending skill result in its original private profile before sending. Draft kept.".into());return;}
        if self.default_mode()&&self.memory_write_blocked(){
            self.default_composer=None;self.composer=None;
            self.notice=Some("Acknowledge the pending memory result in its original private profile before another Agent Send. Draft kept.".into());
            return;
        }
        if !self.can_send() {
            return;
        }
        if self.default_mode(){
            let Some(session)=self.selected.as_ref().map(|s|s.id.clone())else{return;};
            let Some(display)=self.default_composer.take()else{return;};
            let Some((_,_,snapshot))=self.store.as_ref().and_then(|s|s.load_snapshot(&session).ok())else{return;};
            if !self.reviewed_agent.as_ref().is_some_and(|a|a.conversation_default_composer_current(&session,&display.ticket,&snapshot)){return;}
            self.composer=None;self.default_context_entry=None;self.leave_utc_view();
            if self.reviewed_agent.as_mut().is_some_and(|a|a.submit_default_conversation(&session,&display.ticket,self.draft.clone())){
                self.default_pending_scope=Some((snapshot.identity,snapshot.revision,self.profile_generation,self.view_generation));
                if display.review_history{
                    self.agent_sent_draft=None;self.agent_context=AgentContextChoice::History;
                }else{self.agent_sent_draft=Some(std::mem::take(&mut self.draft));self.agent_context=AgentContextChoice::None;}
                self.agent_write_scope=false;self.agent_skill_create_scope=false;self.agent_skill_patch_scope=false;self.agent_view=self.reviewed_agent.as_mut().and_then(|a|a.view(&session));
                ctx.request_repaint();
            }else{self.notice=Some("Agent question was not accepted. Reopen the conversation or review Settings. Draft kept.".into());}
            return;
        }
        if !self.ordinary_mode_current(){return;}
        self.leave_utc_view();
        let Some(context) = self.text_context.clone() else {
            return;
        };
        let Some(composer) = self.composer.take() else {
            return;
        };
        let session = self.selected.as_ref().unwrap().id.clone();
        let text = std::mem::take(&mut self.draft);
        let form = SendForm {
            ticket: composer.ticket,
            text: text.clone(),
            tabs: None,
            active: None,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let worker_session = session.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        let repaint = ctx.clone();
        let spawn = self.skill_receipts.admit_idle(||std::thread::Builder::new()
            .name("nero-native-text-turn".into())
            .spawn(move || {
                let result = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime
                        .block_on(native_chat::submit_with_receipt(
                            &context,
                            &worker_session,
                            &form,
                            Some(&worker_cancel),
                        ))
                        .map_err(|failure| failure.message),
                    Err(_) => Err("Native model worker could not start. No request was sent."),
                };
                let _ = tx.send(result);
                repaint.request_repaint();
            }));
        if !spawn.is_some_and(|result|result.is_ok()) {
            self.draft = text;
            self.notice =
                Some("Native model worker could not start. Refresh before retrying.".into());
            return;
        }
        self.pending = Some(PendingTurn {
            session,
            profile_generation: self.profile_generation,
            view_generation: self.view_generation,
            text,
            started:std::time::Instant::now(),
            cancel,
            result: rx,
        });
        self.notice = None;
        self.background_notice = None;
        ctx.request_repaint();
        ctx.request_repaint_after(Duration::from_millis(100));
    }
    fn poll_send(&mut self, ctx: &Context) {
        let (outcome,uncertain)=match self.pending.as_ref().map(|turn|turn.result.try_recv()){
            None=>return,
            Some(Err(TryRecvError::Empty))=>{ctx.request_repaint_after(Duration::from_millis(100));return;}
            Some(Err(TryRecvError::Disconnected))=>(Err("Native model worker disconnected; refresh the original conversation to check whether a turn was saved."),true),
            Some(Ok(outcome))=>(outcome,false),
        };
        let turn = self.pending.take().unwrap();
        // Repaint once more after laying out newly persisted content: egui
        // applies a changed scroll offset after painting the current frame.
        ctx.request_repaint();
        let same_profile = turn.profile_generation == self.profile_generation;
        let same_selected=same_profile&&!self.show_settings&&!self.search_open
            &&self.selected.as_ref().is_some_and(|session|session.id==turn.session);
        let same_view=same_selected&&turn.view_generation==self.view_generation;
        // A Refresh or A→B→A can advance view_generation while the
        // original worker is waiting. Render only an exact committed receipt
        // matched against the currently loaded private profile and snapshot.
        if let Ok(receipt)=&outcome{
            if same_selected{
                let loaded=self.store.as_ref().and_then(|store|store.load_snapshot(&turn.session).ok());
                match loaded{
                    Some((selected,messages,snapshot)) if self.text_context.as_ref().is_some_and(|context|
                        receipt.matches_current(context,&turn.session,&snapshot))=>{
                        self.bind_composers(&turn.session,&snapshot);
                        self.selected=Some(selected);self.messages=messages;self.tabs_valid();
                        if let Some(store)=&self.store{if let Ok(sessions)=store.recent(){self.sessions=sessions;}}
                        self.notice=Some("Text response saved.".into());
                    }
                    _=>{
                        if same_view{self.composer=None;}
                        self.notice=Some("A response was saved in the original conversation, but the selected view changed. Refresh to inspect it.".into());
                    }
                }
            }else{
                self.background_notice=Some("A prior text turn was saved in its original conversation. Refresh that conversation to view it.".into());
            }
            return;
        }
        if same_view {
            // Reload exact selected snapshot only, never insert speculative
            // assistant messages or alter tab IDs. Failed sends keep draft.
            if outcome.is_err() {
                self.draft = turn.text;
            }
            // If the worker disappeared before returning a result, append may
            // have committed. Do not silently issue a fresh send ticket;
            // require explicit refresh and inspection before any retry.
            if uncertain {
                self.composer = None;
                self.notice=Some("Native text outcome is uncertain. Refresh and inspect the original conversation before retrying.".into());
                return;
            }
            self.load_view(&turn.session, true);
            if let Some(store) = &self.store {
                if let Ok(sessions) = store.recent() {
                    self.sessions = sessions;
                }
            }
            if let Err(message)=outcome{self.notice=Some(message.into());}
        } else {
            if same_profile && outcome.is_err() {
                self.save_draft(turn.session, turn.text);
            }
            // Status only: never apply old content, focus, draft, or previews
            // to a different visible conversation/profile.
            self.background_notice=Some("A prior text turn did not finish normally. Refresh its original conversation before retrying.".into());
        }
    }
    fn create(&mut self) {
        if self.skill_receipt_blocked(){return;}
        let Some(created)=self.skill_receipts.admit_idle(||self.store.as_ref().map(Store::create_empty))else{return;};
        match created {
            Some(Ok(id)) => {
                self.refresh();
                self.select(&id);
            }
            Some(Err(e)) => self.notice = Some(e.into()),
            None => self.notice = Some("Store not connected.".into()),
        }
    }
    pub fn open_preview(&mut self, id: i64) {
        if self.selected.is_none()
            || !self
                .messages
                .iter()
                .any(|m| m.id == id && m.assistant && !m.text.trim().is_empty())
        {
            return;
        }
        self.close_file_artifact();
        self.tabs = self.tabs.add(id);
        self.picker_open = false;
    }
    fn remove_preview(&mut self, id: i64) {
        self.close_file_artifact();
        self.tabs = self.tabs.close(id);
        if self.tabs.open.is_empty()&&self.file_artifact.is_none() {
            self.picker_open = false;
        }
    }
    fn choose_preview(&mut self, id: i64) {
        if self.tabs.open.contains(&id) && self.messages.iter().any(|m| m.id == id && m.assistant) {
            self.close_file_artifact();
            self.tabs.active = Some(id);
        }
    }
    fn tabs_valid(&mut self) {
        self.tabs = PreviewTabs::resolve(&self.messages, &self.tabs.open, self.tabs.active);
        if self.tabs.open.is_empty()&&self.file_artifact.is_none() {
            self.picker_open = false;
        }
    }
    fn paint_avatar(ui: &mut Ui, size: f32, p: Palette) {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
        ui.painter()
            .circle_filled(rect.center(), size * 0.5, p.selection);
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "N",
            egui::FontId::proportional(size * 0.55),
            p.text,
        );
    }

    fn sidebar(&mut self, ui: &mut Ui, p: Palette) {
        if sidebar_row(ui,Some("new"),(!self.sidebar_collapsed).then_some("New chat"),"New chat",self.store.is_some()&&!self.skill_receipt_blocked(),false,p).clicked()
        {
            self.create();
        }
        let search=sidebar_row(ui,Some("search"),(!self.sidebar_collapsed).then_some("Search chats"),"Search conversations",self.store.is_some(),self.search_open,p);
        if self.search_open {
            self.last_layout.sidebar_current_count+=1;self.last_layout.sidebar_current=Some("search".into());self.last_layout.sidebar_current_rect=Some(search.rect);
        }
        if !self.sidebar_collapsed{self.last_layout.sidebar_row_widths.push(search.rect.width());}
        if search.clicked() { self.open_search(); }
        if self.sidebar_collapsed { return; }
        let selected_id=self.selected.as_ref().map(|s|s.id.clone());
        let page=if self.search_open { NavigationPage::Search } else if self.show_settings { NavigationPage::Settings } else if let Some(id)=selected_id.as_deref() { NavigationPage::Conversation(id) } else { NavigationPage::Overview };
        let current=page==NavigationPage::Overview;
        let overview=sidebar_row(ui,Some("overview"),Some("Overview"),"Overview",true,current,p);
        self.last_layout.sidebar_row_widths.push(overview.rect.width());
        if current {self.last_layout.sidebar_current_count+=1;self.last_layout.sidebar_current=Some("overview".into());self.last_layout.sidebar_current_rect=Some(overview.rect);}
        if overview.clicked() { self.go_overview(); }
        if sidebar_row(ui,Some("review"),Some("Review inbox"),"Review inbox",self.selected.is_some() && !self.show_settings,false,p).clicked()
        {
            self.review_open = !self.review_open;
        }
        let current=page==NavigationPage::Settings;
        let settings=sidebar_row(ui,Some("settings"),Some("Settings"),"Settings",true,current,p);
        self.last_layout.sidebar_row_widths.push(settings.rect.width());
        if current {self.last_layout.sidebar_current_count+=1;self.last_layout.sidebar_current=Some("settings".into());self.last_layout.sidebar_current_rect=Some(settings.rect);}
        if settings.clicked(){self.open_settings();}
        ui.add_space(18.);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Chats").size(12.).strong().color(p.muted));
            ui.with_layout(Layout::right_to_left(Align::Center),|ui|{
                if outline_button(ui,"refresh",None,true,p).on_hover_text("Refresh saved chats").clicked(){self.refresh();}
            });
        });
        let mut clicked = None;
        for session in &self.sessions {
                let current=page==NavigationPage::Conversation(session.id.as_str());
                let response=sidebar_row(ui,None,Some(&session.title),&session.title,true,current,p).on_hover_text(&session.title);
                self.last_layout.sidebar_row_widths.push(response.rect.width());
                if current {self.last_layout.sidebar_current_count+=1;self.last_layout.sidebar_current=Some(format!("conversation:{}",session.id));self.last_layout.sidebar_current_rect=Some(response.rect);}
                if response.clicked(){clicked=Some(session.id.clone());}
        }
        if let Some(id) = clicked {
            self.select(&id);
        }
        if self.sessions.is_empty() {
            ui.label(
                RichText::new("No chats yet")
                    .size(12.)
                    .color(p.muted),
            );
        }

    }

    fn dock(&mut self, ui: &mut Ui, p: Palette) {
        let mut activate = None;
        let mut close = None;
        let mut plus = false;
        let mut close_file=false;
        // Reserve the add action before scrolling: even at eight long
        // titles, the Plus remains a reachable independent control.
        ui.horizontal(|ui|{
            let tab_width=(ui.available_width()-34.-ui.spacing().item_spacing.x).max(20.);
            let tab_strip=ScrollArea::horizontal()
            .max_width(tab_width).max_height(38.).min_scrolled_width(tab_width).auto_shrink([false,true])
            .id_salt("artifact-tab-scroll")
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    for &id in &self.tabs.open {
                        let Some(msg) = self.messages.iter().find(|m| m.id == id && m.assistant)
                        else {
                            continue;
                        };
                        let is_active = self.file_artifact.is_none()&&self.tabs.active == Some(id);
                        let caption = title(&msg.text);
                        let chip = Frame::new()
                            .fill(if is_active { p.selection } else { p.panel })
                            .corner_radius(egui::CornerRadius::same(9))
                            .inner_margin(egui::Margin::same(3))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    let resp = outline_button(
                                        ui,
                                        "document",
                                        Some(&clip_title(&caption, 22)),
                                        true,
                                        p,
                                    )
                                    .on_hover_text(&caption);
                                    if resp.clicked() {
                                        activate = Some(id);
                                    }
                                    if outline_button(ui, "close", None, true, p)
                                        .on_hover_text("Close preview")
                                        .clicked()
                                    {
                                        close = Some(id);
                                    }
                                });
                            });
                        self.last_layout.tab_rects.push(chip.response.rect);
                        self.last_layout.visible_tab_titles.push(caption);
                    }
                    if let Some(file)=self.file_artifact.as_ref(){
                        let caption=file.name().to_owned();
                        let chip=Frame::new().fill(p.selection).corner_radius(egui::CornerRadius::same(9)).inner_margin(egui::Margin::same(3)).show(ui,|ui|{
                            ui.horizontal(|ui|{
                                let (rect,_)=ui.allocate_exact_size(egui::vec2(15.,15.),egui::Sense::hover());draw_icon(ui,rect,"document",p.muted);
                                ui.label(RichText::new(clip_title(&caption,22)).strong()).on_hover_text(&caption);
                                let close=outline_button(ui,"close",None,true,p).on_hover_text("Close reviewed file");
                                self.last_layout.file_artifact_close=Some(close.rect);close_file=close.clicked();
                            });
                        });
                        self.last_layout.tab_rects.push(chip.response.rect);self.last_layout.visible_tab_titles.push(caption);
                    }
                })
            });
            self.last_layout.tab_scroll_viewport=Some(tab_strip.inner_rect);
            let add=ui.add_sized(egui::vec2(32.,32.),egui::Button::new(RichText::new("+").size(22.))).on_hover_text("Add preview");
            add.widget_info(||egui::WidgetInfo::labeled(egui::WidgetType::Button,true,"Add preview"));
            self.last_layout.preview_add=Some(add.rect);
            plus=add.clicked();
        });
        if close_file{self.close_file_artifact();}
        if let Some(id) = activate {
            self.choose_preview(id);
        }
        if let Some(id) = close {
            self.remove_preview(id);
        }
        if plus {
            self.picker_open = !self.picker_open;
        }
        if self.picker_open {
            let mut choice = None;let mut local_file=false;
            Frame::new()
                .fill(p.panel)
                .stroke(egui::Stroke::new(1_f32, p.line))
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    ui.label(RichText::new("Saved answers").strong());
                    let mut found = false;
                    for m in &self.messages {
                        if m.assistant
                            && !m.text.trim().is_empty()
                            && !self.tabs.open.contains(&m.id)
                        {
                            found = true;
                            if outline_button(
                                ui,
                                "document",
                                Some(&clip_title(&title(&m.text), 32)),
                                true,
                                p,
                            )
                            .clicked()
                            {
                                choice = Some(m.id);
                            }
                        }
                    }
                    if ui.button("Review a local file").clicked(){local_file=true;}
                    if !found {
                        ui.label(
                            RichText::new("No other saved answers in this conversation.")
                                .color(p.muted),
                        );
                    }
                });
            if let Some(id) = choice {
                self.open_preview(id);
            }
            if local_file{self.picker_open=false;self.overlay_open=true;self.overlay_tab=OverlayTab::Files;self.choose_files();}
        }
        ui.separator();
        if let Some(file)=self.file_artifact.as_ref(){
            self.last_layout.file_artifact_visible=true;
            ui.heading(file.name());
            let markdown=nero_server::artifact_markdown::markdown_name(file.name());
            ui.label(RichText::new(if markdown{"Reviewed local Markdown · read only"}else{"Reviewed local text · read only"}).small().color(p.muted));
            ui.label(RichText::new("Switching or closing requires a fresh review. No model or history.").small().color(p.muted));
            if markdown{
                let toggle=ui.checkbox(&mut self.file_artifact_raw,"Raw text");
                self.last_layout.file_artifact_raw=Some(toggle.rect);
            }
            ScrollArea::vertical().id_salt("reviewed-file-body").show(ui,|ui|{
                if markdown&&!self.file_artifact_raw{
                    use nero_server::artifact_markdown::Block;
                    let blocks=nero_server::artifact_markdown::blocks(file.text());self.last_layout.file_artifact_blocks=blocks.len();
                    for block in blocks{
                        match block{
                            Block::Heading(level,text)=>{ui.add(egui::Label::new(RichText::new(text).strong().size(match level{1=>24.,2=>20.,3=>17.,_=>15.})).wrap().selectable(true));}
                            Block::Paragraph(text)=>{ui.add(egui::Label::new(text).wrap().selectable(true));}
                            Block::List{ordered,items}=>{for (i,item) in items.into_iter().enumerate(){ui.add(egui::Label::new(if ordered{format!("{}. {item}",i+1)}else{format!("• {item}")}).wrap().selectable(true));}}
                            Block::Code(text)=>{Frame::new().fill(p.composer).inner_margin(egui::Margin::same(8)).show(ui,|ui|{ui.add(egui::Label::new(RichText::new(text).monospace()).wrap().selectable(true));});}
                        }
                        ui.add_space(5.);
                    }
                }else{ui.add(egui::Label::new(RichText::new(file.text()).monospace()).wrap().selectable(true));}
            });
        }else if let Some(msg) = self
            .messages
            .iter()
            .find(|m| Some(m.id) == self.tabs.active && m.assistant)
        {
            ui.heading(title(&msg.text));
            ui.label(
                RichText::new("Saved conversation answer · read only")
                    .size(12.)
                    .color(p.muted),
            );
            ScrollArea::vertical()
                .id_salt("preview-body")
                .show(ui, |ui| {
                    ui.label(&msg.text);
                });
        }
    }

    fn central(&mut self, ui: &mut Ui, p: Palette) {
        self.skill_receipt_ui(ui,p);
        self.memory_receipt_ui(ui,p);
        if self.search_open {self.search_ui(ui,p);return;}
        let was_settings = self.show_settings;
        if was_settings {
            ui.heading("Settings");
            ui.label("Read-only local profile");
            ui.label(format!(
                "Recent native conversations: {}",
                self.sessions.len()
            ));
            ScrollArea::vertical().id_salt("full-settings").show(ui,|ui| {
            self.local_model_setup_ui(ui,p);
            ui.separator();
            self.settings_ui(ui,p);
            ui.horizontal(|ui| {
                if ui.button("System theme").clicked() {
                    self.dark = None;
                }
                if ui.button("Light").clicked() {
                    self.dark = Some(false);
                }
                if ui.button("Dark").clicked() {
                    self.dark = Some(true);
                }
            });
            if ui.button("Back to conversation").clicked() {
                if let Some(id) = self.selected.as_ref().map(|s| s.id.clone()) {
                    self.select(&id);
                } else {
                    self.show_settings = false;
                }
            }
            });
            return;
        }
        if self.notice.is_some()||(self.selected.is_some()&&!self.chat_at_bottom){
            ui.horizontal_wrapped(|ui|{
                if let Some(err)=&self.notice{ui.label(RichText::new(err).color(p.muted));}
                if self.selected.is_some()&&!self.chat_at_bottom{
                    let jump=ui.button("↓ Latest message");
                    self.last_layout.jump_latest_button=Some(jump.rect);
                    if jump.clicked(){self.jump_latest=true;ui.ctx().request_repaint();}
                }
            });
        }
        if self.selected.is_none() {
            ui.add_space(ui.available_height().min(220.) * 0.3);
            ui.vertical_centered(|ui| {
                ui.heading("Nero workspace");
                ui.label("Open a saved local conversation, or create a new chat.");
            });
            return;
        }
        let width=ui.available_width().min(720.0);
        let height=ui.available_height();
        let column=ui.with_layout(Layout::top_down(Align::Center),|ui|{
            ui.allocate_ui_with_layout(egui::vec2(width,height),Layout::top_down(Align::Min),|ui|{
                ui.set_width(width);
                self.conversation_ui(ui,p);
            })
        }).inner;
        self.last_layout.conversation_column=Some(column.response.rect);
    }

    fn conversation_ui(&mut self,ui:&mut Ui,p:Palette){
        if self.selected.is_some(){self.rename_ui(ui,p);}
        let review = self
            .store
            .as_ref()
            .zip(self.selected.as_ref())
            .and_then(|(store, session)| self.approvals.review(store.home(), &session.id));
        if self.review_open || review.is_some() {
            self.last_layout.review_visible = true;
            self.last_layout.review_pending = review.is_some();
            Frame::new().fill(p.panel).stroke(egui::Stroke::new(1_f32,p.line))
                .corner_radius(egui::CornerRadius::same(12)).inner_margin(egui::Margin::same(12)).show(ui, |ui| {
                ui.label(RichText::new("Review inbox").strong());
                if let Some(review) = &review {
                    ui.label(review.tool);
                    ui.label(review.scope);
                    ui.label(RichText::new(format!("Reference: {} · Expires within 60 seconds", review.id)).small().color(p.muted));
                    let mut decision = None;
                    ui.horizontal(|ui| {
                        if ui.add_enabled(review.may_approve, egui::Button::new("Approve once")).clicked() { decision = Some(ReviewDecision::Approve); }
                        if ui.button("Deny").clicked() { decision = Some(ReviewDecision::Deny); }
                    });
                    if let Some(decision) = decision {
                        let accepted = self.store.as_ref().zip(self.selected.as_ref()).is_some_and(|(store, session)|
                            self.approvals.decide(store.home(), &session.id, &review.id, decision));
                        self.notice = Some(if accepted { "Review decision recorded. Native text chat does not execute tools." } else { "Review expired, changed, or was not accepted." }.into());
                    }
                } else {
                    ui.label(RichText::new("No pending review. Native text-only chat does not request tool approval.").color(p.muted));
                }
            });
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
        let available = ui.available_height();
        let mut preview = None;
        // A pending user message is only an ephemeral display in its exact
        // original view: never a stored row, never a previewable artifact.
        let local_pending=self.pending.as_ref().is_some_and(|turn|
            turn.profile_generation==self.profile_generation&&turn.view_generation==self.view_generation
            &&self.selected.as_ref().is_some_and(|session|session.id==turn.session));
        let default_pending=self.default_mode()&&self.default_pending_scope.is_some()&&self.agent_sent_draft.is_some()&&matches!(self.agent_view,Some(AgentView::Running{..}|AgentView::Review{..}|AgentView::ScopedToolReview{..}|AgentView::ScopedMemoryWriteReview{..}));
        let landing=self.messages.is_empty()&&!local_pending&&!default_pending&&self.utc_pilot.is_none()&&!self.review_open&&review.is_none()&&self.agent_view.is_none();
        if landing {
            // Empty chat centers its prompt and composer as one quiet
            // group; a populated chat keeps the composer below transcript.
            ui.add_space((available*0.36-36.).max(8.));
            ui.vertical_centered(|ui|{
                let heading=ui.label(RichText::new("What can I help with?").size(27.).strong());
                self.last_layout.empty_prompt=Some(heading.rect);
            });
            ui.add_space(18.);
        } else {
        let jump=std::mem::take(&mut self.jump_latest);
        let mut scroll=ScrollArea::vertical()
            .id_salt(("chat-messages",self.profile_generation,self.view_generation))
            .stick_to_bottom(true)
            .max_height((available - if matches!(self.agent_view,Some(AgentView::SkillReview{..}|AgentView::ProjectContextReview{..}|AgentView::MemoryContextReview{..}|AgentView::HistoryReview{..}|AgentView::ScopedScopeReview{..}|AgentView::ScopedToolReview{..}|AgentView::ScopedMemoryWriteReview{..}|AgentView::ScopedSkillCreateScopeReview{..}|AgentView::ScopedSkillCreateReview{..}|AgentView::ScopedSkillPatchScopeReview{..}|AgentView::ScopedSkillPatchReview{..}|AgentView::SelectedFilesScopeReview{..}|AgentView::SelectedFilesToolReview{..})){360.}else if matches!(self.agent_view,Some(AgentView::Ready{..}|AgentView::Saved{..})){
                let base=if matches!(self.agent_context,AgentContextChoice::ScopedProject{..}){(if self.scoped_roster_open{342.}else{316.})+if matches!(self.agent_context,AgentContextChoice::ScopedProject{create_skill:Some(_),..}){68.}else if matches!(self.agent_context,AgentContextChoice::ScopedProject{patch_skill:true,..}){42.}else if matches!(self.agent_context,AgentContextChoice::ScopedProject{selected_files:Some(_),..}){118.}else{0.}}else if matches!(self.agent_context,AgentContextChoice::Skill(_)){232.}else if self.agent_context.none(){182.}else{208.};
                base+if ui.available_width()<420.{42.}else{0.}
            }else if self.agent_view.is_some(){220.}else{(if self.agent_eligible(){138.}else{108.})+(self.text_composer_height.max(72.)-56.)}).max(if matches!(self.agent_view,Some(AgentView::Ready{..}|AgentView::Saved{..})){8.}else{50.}))
            .auto_shrink([false, false]);
        // scroll_to_cursor aligns the next widget with the clip edge, which
        // can leave a small trailing layout margin and never re-enter sticky
        // mode. Use the measured content endpoint from the previous frame,
        // clamped by egui to the real scroll extent of the current one.
        if jump{scroll=scroll.vertical_scroll_offset(self.chat_bottom_offset);}
        let transcript=scroll.show(ui, |ui| {
                if self.agent_view.is_none(){self.utc_pilot_ui(ui,p);}
                if self.messages.is_empty()&&!local_pending {
                    if self.utc_pilot.is_none(){ui.add_space((available*0.32).clamp(24.,240.));}
                    ui.vertical_centered(|ui| {
                        let heading=ui.label(RichText::new("What can I help with?").size(27.).strong());
                        self.last_layout.empty_prompt=Some(heading.rect);
                    });
                }
                for msg in &self.messages {
                    let fill = if msg.assistant { p.assistant } else { p.user };
                    let fg = p.text;
                    let layout = if msg.assistant {
                        Layout::left_to_right(Align::Min)
                    } else {
                        Layout::right_to_left(Align::Min)
                    };
                    ui.with_layout(layout, |ui| {
                        Frame::new()
                            .fill(fill)
                            .corner_radius(egui::CornerRadius::same(23))
                            .inner_margin(egui::Margin::same(if msg.assistant{3}else{12}))
                            .show(ui, |ui| {
                                let cap=if msg.assistant{ui.available_width()}else{ui.available_width()*0.83};
                                ui.set_max_width(cap.max(32.));
                                ui.vertical(|ui| {
                                    if msg.assistant{ui.label(RichText::new("Nero").size(12.).color(p.muted).strong());}
                                    let text=ui.add(egui::Label::new(RichText::new(&msg.text).size(15.).color(fg)).wrap().selectable(true));
                                    if msg.assistant{self.last_layout.latest_assistant_rect=Some(text.rect);}
                                    else{text.widget_info(||egui::WidgetInfo::labeled(egui::WidgetType::Label,true,format!("You: {}",msg.text)));}
                                    if msg.assistant && !msg.text.trim().is_empty() {
                                        if outline_button(ui, "document", Some("Preview"), true, p)
                                            .clicked()
                                        {
                                            preview = Some(msg.id);
                                        }
                                    }
                                });
                            });
                    });
                    ui.add_space(8.);
                }
                if default_pending{
                    if let Some(question)=self.agent_sent_draft.as_ref(){
                        ui.with_layout(Layout::right_to_left(Align::Min),|ui|{
                            Frame::new().fill(p.user).corner_radius(egui::CornerRadius::same(23)).inner_margin(egui::Margin::same(12)).show(ui,|ui|{
                                ui.set_max_width((ui.available_width()*0.83).max(24.));
                                ui.vertical(|ui|{
                                    let text=ui.add(egui::Label::new(RichText::new(question).size(15.).color(p.text)).wrap().selectable(true));
                                    self.last_layout.pending_message_rect=Some(text.rect);
                                    ui.label(RichText::new("Sending · not saved yet").small().color(p.muted));
                                });
                            });
                        });
                    }
                }
                if local_pending{
                    if let Some(turn)=self.pending.as_ref(){
                        ui.with_layout(Layout::right_to_left(Align::Min),|ui|{
                            Frame::new().fill(p.user).corner_radius(egui::CornerRadius::same(23))
                                .inner_margin(egui::Margin::same(12)).show(ui,|ui|{
                                    ui.set_max_width((ui.available_width()*0.83).max(24.));
                                    ui.vertical(|ui|{
                                        let text=ui.add(egui::Label::new(RichText::new(&turn.text).size(15.).color(p.text)).wrap().selectable(true));
                                        self.last_layout.pending_message_rect=Some(text.rect);
                                        ui.label(RichText::new("Sending · not saved yet").small().color(p.muted));
                                    });
                                });
                        });
                        ui.add_space(8.);
                        ui.horizontal(|ui|{
                            ui.spinner();
                            let status=ui.add(egui::Label::new(RichText::new(format!("Waiting for model · {}s",turn.started.elapsed().as_secs())).color(p.muted)).wrap());
                            self.last_layout.pending_status_rect=Some(status.rect);
                        });
                    }
                }
            });
        self.last_layout.transcript_viewport=Some(transcript.inner_rect);
        self.last_layout.transcript_offset=transcript.state.offset.y;
        self.chat_bottom_offset=(transcript.content_size.y-transcript.inner_rect.height()).max(0.);
        self.chat_at_bottom=transcript.state.offset.y+1.>=self.chat_bottom_offset;
        self.last_layout.transcript_at_bottom=self.chat_at_bottom;
        // A delayed reply or resize may change the endpoint on the jump
        // frame. Finish the explicit jump using the newly measured bound.
        if jump&&!self.chat_at_bottom{self.jump_latest=true;}
        if (transcript.state.offset.y-self.chat_offset).abs()>0.5||jump{ui.ctx().request_repaint();}
        self.chat_offset=transcript.state.offset.y;
        }
        if let Some(id) = preview {
            self.open_preview(id);
        }
        if let Some(view)=self.agent_view.clone(){
            self.reviewed_agent_composer_ui(ui,p,view);
            return;
        }
        let agent_default=self.default_mode();
        let review_history=agent_default&&self.default_composer.as_ref().is_some_and(|c|c.review_history);
        let destination = if agent_default{self.default_composer.as_ref().map(|c|c.destination.clone())}
            else{self.composer.as_ref().map(|c|c.destination.clone())};
        let response_mode = self.composer.as_ref().map(|c|c.response_mode);
        let pending = self.pending.is_some();
        let editor_enabled = !self.skill_receipt_blocked()&&(destination.is_some()||(agent_default&&self.agent_eligible())) && !pending;
        self.last_layout.composer_enabled = editor_enabled;
        self.last_layout.default_agent_composer=agent_default&&self.default_composer.is_some();
        self.last_layout.sending = pending;
        let mut clicked = false;
        // The model label comes from the same already-validated composer
        // projection as the exact send ticket, never a guessed route or fresh
        // profile read. A label click opens the existing reviewed settings.
        let model_label=if agent_default{self.default_composer.as_ref().map(|c|c.model.clone())}
            else{self.composer.as_ref().and_then(|c|c.model_label()).map(str::to_owned)};
        let model_label=model_label.unwrap_or_else(||if pending{"Sending…".into()}else if self.model_reload_required{"Model needs reload".into()}else if agent_default||self.conversation_mode==Some(ConversationMode::ReviewRequired){"Review required".into()}else{"Configure model".into()});
        let model_enabled=self.model_menu_idle();
        let composer_frame=Frame::new()
            .fill(p.composer)
            .corner_radius(egui::CornerRadius::same(25))
            .inner_margin(egui::Margin::same(8))
            .show(ui, |ui| {
                let hint=if pending{"Text request in progress…"}else if destination.is_some(){"Message Nero"}else if agent_default&&editor_enabled{"Review selected context before sending"}else{"Review model settings before sending"};
                let margin=egui::Margin::symmetric(6,2);
                let editor_width=(ui.available_width()-margin.sum().x).max(24.);
                let editor=ScrollArea::vertical().id_salt(("ordinary-editor",self.profile_generation,self.view_generation))
                    .max_height(100.).auto_shrink([false,true]).show(ui,|ui|{
                        ui.add_enabled(editor_enabled,egui::TextEdit::multiline(&mut self.draft)
                            .frame(false).margin(margin).desired_rows(1)
                            .char_limit(MAX_PROMPT_BYTES).hint_text(hint).desired_width(editor_width))
                    });
                // egui returns the pre-shrink scroll viewport in inner_rect;
                // end() sizes a vertical auto-shrink area to min(content,
                // viewport). Record that actual occupied editor rect, not
                // the unused 100pt maximum over the action row.
                let editor_rect=Rect::from_min_size(editor.inner_rect.min,egui::vec2(
                    editor.inner_rect.width(),editor.inner_rect.height().min(editor.content_size.y)));
                self.last_layout.composer_editor=Some(editor_rect);
                ui.horizontal(|ui|{
                    ui.with_layout(Layout::right_to_left(Align::Center),|ui|{
                        let enabled=self.can_send();
                        let action=if review_history{"Review conversation history and question"}else if agent_default{"Send question to reviewed local agent"}else{"Send text message"};
                        let send=send_button_sized(ui,enabled,p,TEXT_SEND_DIAMETER).on_hover_text(action);
                        send.widget_info(||egui::WidgetInfo::labeled(egui::WidgetType::Button,enabled,action));
                        self.last_layout.send_button=Some(send.rect);clicked=send.clicked();
                        let pill=model_pill(ui,&model_label,model_enabled,p);
                        self.last_layout.composer_model_pill=Some(pill.rect);
                        self.last_layout.composer_model_label=Some(model_label.clone());
                        self.last_layout.configure_model=Some(pill.rect);
                        self.model_menu_ui(ui,&pill,p);
                    });
                });
            });
        self.last_layout.composer_rect=Some(composer_frame.response.rect);
        let measured=composer_frame.response.rect.height();
        if (measured-self.text_composer_height).abs()>0.5{
            self.text_composer_height=measured;ui.ctx().request_repaint();
        }
        if clicked {
            self.start_send(ui.ctx());
        }
        if pending {
            ui.label(RichText::new(if local_pending{"Waiting for the configured model…"}else{"Waiting for the previous conversation’s request to finish…"}).size(11.).color(p.muted));
        } else if self.utc_turn.is_some() {
            ui.label(RichText::new("Finish or close the UTC pilot to send. Draft kept.").size(11.).color(p.muted));
        } else if review.is_some() {
            ui.label(RichText::new("Resolve the pending review before sending.").size(11.).color(p.muted));
        } else if agent_default {
            if let Some(destination)=destination{
                ui.add(egui::Label::new(RichText::new(format!("Local model · {destination}")).small().color(p.muted)).wrap());
                ui.label(RichText::new(if review_history{"Send opens exact conversation history and question review; nothing is sent until you approve."}else{"Sends this question only. No prior messages; tool disclosure requires approval."}).small().color(p.muted));
            }else{
                if let Some(destination)=self.reviewed_agent.as_ref().and_then(|a|a.destination()){
                    ui.add(egui::Label::new(RichText::new(format!("Configured local model · {destination}")).small().color(p.muted)).wrap());
                }
                ui.label(RichText::new(if !self.memory_receipts.is_empty(){"Acknowledge the pending memory result in its original private profile before another Agent Send."}else if self.conversation_mode_current(){"Review selected context/history or reopen this conversation before sending."}else{"Conversation preference or model changed. Review Settings before sending."}).small().color(p.muted));
            }
            let details=ui.menu_button("Details",|ui|{
                ui.set_max_width(320.);
                ui.label("The selected local endpoint may relay requests. Successful agent replies are saved; reviewed project counts require separate approval. When reviewed history is enabled, each Send opens a separate exact prior-visible-history and question review before any model request. No persistent notes, files or skills are sent automatically.");
                if self.agent_eligible(){
                    let button=ui.button("Review selected context or history");self.last_layout.default_agent_context_review=Some(button.rect);
                    if button.clicked(){self.prepare_agent();ui.close_menu();}
                }
                if self.default_composer.is_none(){ui.label("If the saved history preference is stale, review it in Settings. Reopen the conversation after a denied or expired review.");}
            });
            self.last_layout.composer_details=Some(details.response.rect);
            if self.draft.len()>MAX_PROMPT_BYTES{ui.label("Message exceeds 8 KiB.");}
        } else if let Some(destination) = destination {
            // Keep destination and disclosure visible before sending. More
            // technical constraints are available without cluttering the chat.
            ui.add(egui::Label::new(RichText::new(format!("Text-only mode · {destination}")).size(11.).color(p.muted)).wrap());
            ui.horizontal_wrapped(|ui|{
                ui.label(RichText::new("Shares this message and up to 50 recent messages.").size(11.).color(p.muted));
                let details=ui.menu_button("Details",|ui|{
                    ui.set_max_width(320.);
                    ui.label("Sending shares this message and up to 50 recent visible text messages (48 KiB prior context) with this configured model.");
                    ui.label("Tools, files, browser, memory and system prompts are not connected to this mode.");
                    if let Some(mode)=response_mode{ui.label(mode.label());}
                });
                self.last_layout.composer_details=Some(details.response.rect);
            });
            if let Some(mode)=response_mode{self.last_layout.response_mode=Some(mode);}
            if self.draft.len() > MAX_PROMPT_BYTES {ui.label("Message exceeds 8 KiB.");}
        } else {
            ui.horizontal_wrapped(|ui|{
                ui.label(RichText::new(if self.model_reload_required{"Local model needs reload"}else if !self.conversation_mode_current()||self.conversation_mode==Some(ConversationMode::ReviewRequired){"Conversation preference unavailable or changed · Review Settings"}else{"Model not connected · Read-only chat"}).size(11.).color(p.muted));
                let details=ui.menu_button("Details",|ui|{
                    ui.set_max_width(320.);
                    ui.label("Use Settings to review and save a local model. The selected profile must be private (directory 0700, sensitive files 0600). Tool execution remains disabled.");
                });
                self.last_layout.composer_details=Some(details.response.rect);
                if self.model_reload_required&&self.model_saved.is_some(){
                    let reload=ui.add_enabled(self.memory_receipts.is_empty()&&self.agent_ordinary_allowed(),egui::Button::new("Reload model"));self.last_layout.model_reload_button=Some(reload.rect);
                    if reload.clicked(){self.reload_local_model();}
                }
            });
            if let Some(notice)=self.model_notice{ui.label(RichText::new(notice).small().color(p.muted));}
        }
        if self.conversation_mode==Some(ConversationMode::OnDemand)&&self.agent_eligible(){
            ui.horizontal_wrapped(|ui|{
                let mode=ui.button("Agent mode");self.last_layout.agent_mode_button=Some(mode.rect);
                if mode.clicked(){self.prepare_agent();}
                ui.label(RichText::new("Selected local context requires review.").small().color(p.muted));
            });
        }
        if let Some(message) = &self.background_notice {
            ui.label(RichText::new(message).size(11.).color(p.muted));
        }
    }

    fn local_model_setup_ui(&mut self,ui:&mut Ui,p:Palette){
        let memory_blocked=self.memory_write_blocked();
        ui.heading("Local model");
        ui.label("Configure an installed Ollama model for this profile. No connection or message is sent during setup.");
        ui.label(RichText::new("Use the exact on-device model tag. Known cloud tags are refused; Nero cannot verify whether a loopback service relays requests elsewhere.").small().color(p.muted));
        self.discard_stale_configured_review();self.discard_stale_timing_review();
        if self.model_review.as_ref().is_some_and(|(_,_,r)|r.expires()<=std::time::Instant::now()){
            self.model_review=None;self.configured_review_scope=None;self.model_notice=Some(local_model_setup::SetupError::Expired.message());
        }
        if let Some((_,_,review))=&self.model_review{
            self.last_layout.model_review_visible=true;
            ui.ctx().request_repaint_after(review.expires().saturating_duration_since(std::time::Instant::now()));
            ui.label(RichText::new("Review exact change").strong());
            ui.label(format!("Model: {}",review.model()));
            ui.label(format!("Default route: {}",review.route()));
            ui.label(format!("Endpoint: {}",review.endpoint()));
            if let Some(choice)=review.timing_choice(){
                self.last_layout.timing_setting_review_visible=true;
                ui.label(RichText::new(match choice{AgentTimingChoice::Standard=>"Standard Agent timing",AgentTimingChoice::ReadOnlySlow=>"Reviewed read-only slower allowance"}).strong());
                ui.label(match choice{
                    AgentTimingChoice::Standard=>"Clears the optional reviewed slower preference. Standard Agent requests allow up to 5 seconds per request.",
                    AgentTimingChoice::ReadOnlySlow=>"Read-only reviewed Agent turns may wait up to 30 seconds per request and 80 seconds for the whole turn. Mutation-capable turns stay at the standard 5 seconds per request.",
                });
                ui.label("Timing changes no permissions, model route, tool approvals, history or note/skill policy. It does not make the model faster. Binds the saved choice to this exact private profile and local configuration. Other config values are preserved; no model request is made. Reload to use the choice; other running clients may need restart.");
            }else if let Some(choice)=review.conversation_choice(){
                ui.label(RichText::new(match choice{ConversationChoice::AgentDefault=>"Agent default (recommended)",ConversationChoice::ChatOnly=>"Chat only"}).strong());
                ui.label(match choice{ConversationChoice::AgentDefault=>"After explicit reload, Send runs the reviewed local agent for this question when history is off. If reviewed history is enabled, each Send opens an exact review of the prior visible history and question; nothing is sent until approved. Notes, skills and files require separate reviews. Tool disclosures require separate approval. Replies are saved. Local service may relay requests.",ConversationChoice::ChatOnly=>"After reload, Send uses text-only chat, including up to 50 recent visible messages (48 KiB prior context). Agent and reviewed history are disabled. Local service may relay requests."});
                ui.label("Binds the choice to the exact private profile and model route shown above. No model request is made. Other config values remain; other running clients may need restart.");
            }else if let Some(enabled)=review.history_enabled(){
                ui.label(RichText::new(if enabled{"Enable reviewed conversation history"}else{"Disable reviewed conversation history"}).strong());
                ui.label("Binds this preference to the exact local route above. The service may relay requests. Every history transfer still needs a separate owner review. No model request is made; reload to apply.");
            }else if let Some(enabled)=review.agent_enabled(){
                ui.label(RichText::new(if enabled{"Enable Agent mode"}else{"Disable Agent mode"}).strong());
                ui.label("Changes the saved Agent setting after reload; disabling also clears its history preference. Other config values are preserved; YAML comments and formatting may change. No model request is made. Other running clients may need restart.");
                ui.label("Agent mode requires explicit selection. A question-only send omits history. Selected history, notes, skill and bounded project reads require their own exact reviews. One memory addition may be proposed and requires separate approval before saving. Successful reviewed turns are saved; final replies may echo approved content. The local endpoint may relay requests. No general command, arbitrary file or worker access.");
            }else if review.configured_route(){
                ui.label("Select this exact already-configured keyless local route. This changes the saved model and clears the old reviewed history preference. An explicit conversation preference bound to a different route requires review again before sending. Existing provider settings and unrelated values are preserved. No connectivity test, model request or tool runs during setup. The local endpoint may relay requests. Reload after saving; other running clients may need restart.");
            }else{
                ui.label("Changes this profile's default model and clears the reviewed history preference after reload. An explicit conversation preference for a different route must be reviewed again before sending. Other config values are preserved; YAML comments and formatting may change. No key is used by this route. Other running clients may need restart.");
            }
            let timing_review=review.timing_choice().is_some();
            let save_label=if timing_review{"Save reviewed Agent timing"}else if review.conversation_choice().is_some(){"Save reviewed conversation preference"}else if review.history_enabled().is_some(){"Save reviewed history setting"}else if review.agent_enabled().is_some(){"Save reviewed Agent setting"}else{"Save reviewed model"};
            let mut save_clicked=false;let mut cancel_clicked=false;
            ui.horizontal_wrapped(|ui|{
                let save=ui.add_enabled(!memory_blocked&&self.may_edit_model(),egui::Button::new(save_label));
                self.last_layout.model_save_button=Some(save.rect);save_clicked=save.clicked();
                let cancel=ui.button("Cancel");cancel_clicked=cancel.clicked();
                if timing_review{self.last_layout.timing_setting_cancel=Some(cancel.rect);}
            });
            if self.discard_stale_configured_review()||self.discard_stale_timing_review(){
                self.last_layout.model_review_visible=false;self.last_layout.model_save_button=None;self.last_layout.timing_setting_review_visible=false;self.last_layout.timing_setting_cancel=None;ui.ctx().request_repaint();
            }else if save_clicked{self.save_local_model();}
            else if cancel_clicked{self.model_review=None;self.configured_review_scope=None;}
        }else{
            ui.label("Ollama model name");
            let enabled=!memory_blocked&&self.may_edit_model();
            ui.add_enabled(enabled,egui::TextEdit::singleline(&mut self.model_name).char_limit(local_model_setup::MAX_MODEL_CHARS).hint_text("e.g. qwen3.5:0.8b").desired_width(ui.available_width().min(320.)));
            ui.label("Local port");
            ui.add_enabled(enabled,egui::TextEdit::singleline(&mut self.model_port).char_limit(5).hint_text("11434").desired_width(100.));
            let valid=enabled&&local_model_setup::valid_model(&self.model_name)&&self.model_port.parse::<u16>().ok().is_some_and(|p|p>0);
            let review=ui.add_enabled(valid,egui::Button::new("Review local model"));
            self.last_layout.model_review_button=Some(review.rect);
            if review.clicked(){self.review_local_model();}
        }
        if self.model_review.is_none(){
            ui.separator();ui.heading("Conversation");
            ui.label(match self.conversation_setting_status{
                Some(ConversationMode::AgentDefault)=>"Saved choice: Agent default",
                Some(ConversationMode::ChatOnly)=>"Saved choice: Chat only",
                Some(ConversationMode::OnDemand)=>"Current legacy choice: Agent on demand",
                Some(ConversationMode::LegacyChatOnly)=>"Current legacy choice: Chat only",
                Some(ConversationMode::ReviewRequired)=>"Saved choice needs review for this profile/model",
                None=>"Conversation preference unavailable",
            });
            if self.agent_setting_status.is_some(){
                ui.label("Choose how Send works for this exact keyless local profile. Nothing changes until review, save and reload.");
                for (choice,mode,label) in [(ConversationChoice::AgentDefault,ConversationMode::AgentDefault,"Review Agent default (recommended)"),
                    (ConversationChoice::ChatOnly,ConversationMode::ChatOnly,"Review Chat only")]{
                    let control=ui.add_enabled(!memory_blocked&&self.may_edit_model()&&self.conversation_setting_status!=Some(mode),egui::Button::new(label));
                    self.last_layout.conversation_mode_choices.push((choice,control.rect));
                    if control.clicked(){self.review_conversation_setting(choice);}
                }
                // Existing profiles retain their old OnDemand workflow until
                // explicit new choice; no new legacy mode on explicit profiles.
                if matches!(self.conversation_setting_status,Some(ConversationMode::OnDemand|ConversationMode::LegacyChatOnly)){
                    let enabled=self.agent_setting_status.unwrap_or(false);
                    let control=ui.add_enabled(!memory_blocked&&self.may_edit_model(),egui::Button::new(if enabled{"Review: Disable Agent mode"}else{"Review: Enable Agent mode"}));
                    self.last_layout.agent_setting_review_button=Some(control.rect);
                    if control.clicked(){self.review_agent_setting(!enabled);}
                }
            }else{ui.label("Unavailable for this saved configuration. Requires a supported keyless local model, single-response transport, and no proxy or smart routing.");}
        }
        if self.model_review.is_none(){
            if let Some(enabled)=self.history_setting_status{
                ui.separator();ui.heading("Conversation history");
                let stale=self.store.as_ref().is_some_and(|s|local_model_setup::stale_history_preference(s.home()));
                ui.label(if stale{"History preference changed. Review and clear or re-enable for this destination."}else if enabled{"Saved preference: Enabled"}else{"Saved preference: Disabled"});
                ui.label("Review prior visible messages before each follow-up in Agent chat. No standing permission to send history.");
                let control=ui.add_enabled(!memory_blocked&&self.may_edit_model(),egui::Button::new(if stale{"Review: Clear stale history preference"}else if enabled{"Review: Disable reviewed conversation history"}else{"Review: Enable reviewed conversation history"}));
                self.last_layout.history_setting_review_button=Some(control.rect);
                if control.clicked(){self.review_history_setting(if stale{false}else{!enabled});}
                if stale&&ui.add_enabled(!memory_blocked&&self.may_edit_model(),egui::Button::new("Review: Re-enable history for this destination")).clicked(){self.review_history_setting(true);}
            }
        }
        if self.model_review.is_none(){
            // Status is a fresh bounded owner-private read, never an
            // inference from old Settings state or a provider probe.
            let timing=self.store.as_ref().and_then(|store|local_model_setup::agent_timing_status(store.home()));
            self.last_layout.timing_setting_status=timing;
            ui.separator();ui.heading("Agent timing");
            ui.label(match timing{
                Some(AgentTimingMode::Standard)=>"Saved preference: Standard (5 seconds per request)",
                Some(AgentTimingMode::ReadOnlySlow)=>"Saved preference: Reviewed read-only slower allowance",
                Some(AgentTimingMode::ReviewRequired)=>"Saved timing preference changed. Review again or explicitly clear it before read-only Agent use.",
                None=>"Timing preference unavailable or malformed. No slower allowance is inferred.",
            });
            ui.label("Reviewed read-only turns may allow up to 30 seconds per request and 80 seconds total. Mutation-capable turns remain at 5 seconds per request. Timing does not change tool permissions.");
            let eligible=self.store.as_ref().is_some_and(|store|local_model_setup::agent_mode_status(store.home()).is_some());
            let agent_mode=self.store.as_ref().and_then(|store|local_model_setup::conversation_mode_status(store.home()));
            let enabled=eligible&&timing.is_some()&&!memory_blocked&&self.may_edit_model()&&!self.model_reload_required;
            if timing.is_some()&&eligible{
                for (choice,allowed,label) in [
                    (AgentTimingChoice::Standard,timing!=Some(AgentTimingMode::Standard),"Review Standard timing / clear saved preference"),
                    (AgentTimingChoice::ReadOnlySlow,timing!=Some(AgentTimingMode::ReadOnlySlow)&&matches!(agent_mode,Some(ConversationMode::AgentDefault|ConversationMode::OnDemand)),"Review read-only slower allowance"),
                ]{
                    let button=ui.add_enabled(enabled&&allowed,egui::Button::new(label));
                    self.last_layout.timing_setting_choices.push((choice,button.rect));
                    if button.clicked(){self.review_timing_setting(choice);}
                }
            }else{ui.label("An eligible selected private local configuration is required before timing can be reviewed.");}
        }
        if self.model_reload_required{
            let reload=ui.add_enabled(!memory_blocked&&self.may_edit_model()&&self.model_saved.is_some(),egui::Button::new("Reload saved settings"));
            self.last_layout.model_reload_button=Some(reload.rect);
            if reload.clicked(){self.reload_local_model();}
            if self.model_saved.is_none(){ui.label("Review and save the local model again before reload.");}
        }
        if self.skill_receipt_blocked(){ui.label("Acknowledge the pending skill result in its original private profile before changing or reloading settings.");}else if memory_blocked{ui.label("Acknowledge the pending memory result in its original private profile before changing or reloading settings.");}else if !self.may_edit_model(){ui.label("Finish or close the current request before changing models.");}
        if let Some(notice)=self.model_notice{ui.label(RichText::new(notice).small().color(p.muted));}
    }

    fn load_effective_settings(&mut self) {
        self.clear_skill_compat();
        self.agent_setting_status=self.store.as_ref().and_then(|s|local_model_setup::agent_mode_status(s.home()));
        self.history_setting_status=self.store.as_ref().and_then(|s|local_model_setup::history_mode_status(s.home()));
        self.conversation_setting_status=self.store.as_ref().and_then(|s|local_model_setup::conversation_mode_status(s.home()));
        self.settings_summary=Some(self.store.as_ref().map(|s|NativeSettings::load(s.home())).unwrap_or_else(NativeSettings::unavailable));
    }
    fn settings_ui(&mut self,ui:&mut Ui,p:Palette) {
        ui.label(RichText::new("Selected profile summary · read only").color(p.muted));
        if let Some(data)=&self.settings_summary {
            self.last_layout.settings_displayed=true;
            self.last_layout.settings_enabled_count=data.enabled.len();
            self.last_layout.settings_disabled_count=data.disabled.len();
            ui.heading("Native text model");
            ui.label(format!("Provider: {}",data.provider));
            ui.label(format!("Model: {}",data.model));
            ui.label(RichText::new(data.model_note).color(p.muted));
            ui.heading("Local skill policy");
            ui.label(RichText::new(data.policy_note).color(p.muted));
            for (label, entries) in [("Enabled",&data.enabled),("Disabled",&data.disabled)] {
                ui.label(RichText::new(format!("{label} policy entries ({})",entries.len())).strong());
                if entries.is_empty(){ui.label("None displayed.");}
                for name in entries {ui.label(name);}
            }
            if data.withheld!=0{ui.label(RichText::new(format!("{} qualified or sensitive-looking entries withheld.",data.withheld)).color(p.muted));}
            if ui.button("Reload selected profile settings").clicked(){self.load_effective_settings();}
            if ui.button("Clear settings summary").clicked(){self.settings_summary=None;self.clear_skill_compat();}
        } else if ui.button("Load selected profile settings").clicked() {
            self.load_effective_settings();
        }
        if self.settings_summary.is_some(){self.skill_compat_ui(ui,p);}
    }

    fn clear_skill_compat(&mut self){
        if let Some((cancel,_))=self.skill_pending.take(){cancel.store(true,Ordering::Release);}
        self.skill_selection=None;self.skill_name.clear();self.skill_report=None;self.skill_description_selection=None;self.skill_description=None;self.skill_until=None;self.skill_notice=None;
    }
    fn skill_session(&self)->Option<&str>{
        if self.show_settings{None}else{self.selected.as_ref().map(|s|s.id.as_str())}
    }
    fn load_skill_compat(&mut self){
        self.clear_skill_compat();
        let Some(store)=self.store.as_ref()else{return;};
        match SkillSelection::load(store.home(),self.skill_session()){
            Ok(selection)=>{self.skill_until=Some(selection.expires());self.skill_selection=Some(selection);}
            Err(_)=>self.skill_notice=Some("Private local skill policy unavailable.".into()),
        }
    }
    fn select_skill_compat(&mut self,ctx:&Context){
        let Some(selection)=self.skill_selection.take()else{return;};
        let Some(store)=self.store.as_ref()else{return;};
        let home=store.home().to_path_buf();let session=self.skill_session().map(str::to_owned);let name=std::mem::take(&mut self.skill_name);
        self.skill_until=None;self.skill_notice=None;
        let cancel=Arc::new(AtomicBool::new(false));let flag=cancel.clone();let (tx,rx)=mpsc::channel();let repaint=ctx.clone();
        let worker=std::thread::Builder::new().name("nero-skill-compat".into()).spawn(move||{
            let outcome=if flag.load(Ordering::Acquire){Err(nero_agent::session_scope::ScopeError::Conflict)}
            else{match tokio::runtime::Builder::new_current_thread().enable_all().build(){
                Ok(rt)=>rt.block_on(selection.review(&home,session.as_deref(),&name)).map(SkillWorkerResult::Compatibility),
                Err(_)=>Err(nero_agent::session_scope::ScopeError::Unavailable),
            }};
            if !flag.load(Ordering::Acquire){let _=tx.send(outcome);}
            repaint.request_repaint();
        });
        if worker.is_ok(){self.skill_pending=Some((cancel,rx));ctx.request_repaint_after(Duration::from_millis(100));}
        else{self.skill_notice=Some("Unable to start selected metadata review.".into());}
    }
    fn review_skill_description(&mut self,ctx:&Context){
        if self.skill_pending.is_some(){return;}
        let Some(selection)=self.skill_description_selection.take()else{return;};
        let Some(store)=self.store.as_ref()else{return;};
        let home=store.home().to_path_buf();let session=self.skill_session().map(str::to_owned);
        self.skill_description=None;self.skill_notice=None;
        let cancel=Arc::new(AtomicBool::new(false));let flag=cancel.clone();let (tx,rx)=mpsc::channel();let repaint=ctx.clone();
        let worker=std::thread::Builder::new().name("nero-skill-description".into()).spawn(move||{
            let outcome=if flag.load(Ordering::Acquire){Err(nero_agent::session_scope::ScopeError::Conflict)}
            else{match tokio::runtime::Builder::new_current_thread().enable_all().build(){
                Ok(rt)=>rt.block_on(selection.review(&home,session.as_deref())).map(SkillWorkerResult::Description),
                Err(_)=>Err(nero_agent::session_scope::ScopeError::Unavailable),
            }};
            if !flag.load(Ordering::Acquire){let _=tx.send(outcome);}
            repaint.request_repaint();
        });
        if worker.is_ok(){self.skill_pending=Some((cancel,rx));ctx.request_repaint_after(Duration::from_millis(100));}
        else{self.skill_notice=Some("Unable to start selected description review.".into());}
    }
    fn poll_skill_compat(&mut self,ctx:&Context){
        let outcome=match self.skill_pending.as_ref().map(|(_,rx)|rx.try_recv()){
            None=>return,
            Some(Err(TryRecvError::Empty))=>{ctx.request_repaint_after(Duration::from_millis(100));return;},
            Some(Ok(value))=>value,
            Some(Err(TryRecvError::Disconnected))=>Err(nero_agent::session_scope::ScopeError::Unavailable),
        };
        self.skill_pending=None;
        match outcome{
            Ok(SkillWorkerResult::Compatibility(reviewed))=>{
                self.skill_until=Some(reviewed.description_selection.expires());
                self.skill_report=Some(reviewed.report);
                self.skill_description_selection=Some(reviewed.description_selection);
            }
            Ok(SkillWorkerResult::Description(description))=>{
                self.skill_description=Some(description);
                // Do not extend the original selected scope's expiry.
            }
            Err(_)=>{
                self.clear_skill_compat();
                self.skill_notice=Some("Selected local skill review unavailable or not permitted.".into());
            },
        }
    }
    fn skill_compat_ui(&mut self,ui:&mut Ui,p:Palette){
        self.last_layout.skill_compat_visible=true;
        ui.separator();ui.heading("Skill compatibility");ui.label(RichText::new("Selected local metadata only. Description is a separate explicit read-only review. No body display, install, activation or execution.").color(p.muted));
        if self.skill_until.is_some_and(|end|end<=std::time::Instant::now()){self.clear_skill_compat();self.skill_notice=Some("Skill review expired. Load again.".into());}
        if let Some(end)=self.skill_until{ui.ctx().request_repaint_after(end.saturating_duration_since(std::time::Instant::now()));}
        if let Some(report)=&self.skill_report{
            self.last_layout.skill_compat_report=true;
            ui.label(format!("Skill: {}",report.name));ui.label(RichText::new(report.status).strong());
            ui.label(format!("Declared requirement categories: {}",report.declarations));
            for (name,count) in &report.counts{ui.label(format!("{name}: {count}"));}
            ui.label(RichText::new("Metadata snapshot only, not a compatibility verdict or installed/active claim. No linked file content, environment, installed commands, plugins or execution inspected.").color(p.muted));
            self.last_layout.skill_lint_count=Some(report.advisory_lint.finding_count);
            ui.heading("Advisory source lint");
            ui.label(format!("Advisory findings: {}",report.advisory_lint.finding_count));
            if report.advisory_lint.findings.is_empty(){ui.label("No findings in this limited source check.");}
            for finding in &report.advisory_lint.findings{
                ui.label(format!("{} · {}: {}",finding.severity,finding.label,finding.count));
            }
            ui.label(RichText::new("Advisory source checks only, not a safety verdict or compatibility guarantee. No linked file review, installation, execution or automatic edits.").color(p.muted));
            if let Some(description)=&self.skill_description{
                self.last_layout.skill_description_characters=Some(description.characters);
                ui.group(|ui|{
                    ui.heading("Reviewed description (read only)");
                    ui.add(egui::Label::new(&description.text).wrap().selectable(true));
                    ui.label(format!("Description characters: {} · Suggested budget: {}",description.characters,description.suggested_budget));
                    ui.label(RichText::new("Separate saved-description snapshot, not an edit or activation. No skill body or raw revision displayed.").color(p.muted));
                });
            }else if self.skill_description_selection.is_some(){
                let button=ui.button("Review description (read only)");
                self.last_layout.skill_description_button=Some(button.rect);
                if button.clicked(){self.review_skill_description(ui.ctx());}
            }else if self.skill_pending.is_some(){ui.label("Reviewing selected description…");}
        }else if let Some(selection)=&self.skill_selection{
            self.last_layout.skill_compat_choices=selection.choices().len();
            ui.label("Configured names allowed by saved local policy (not installed inventory). Select or enter an exact bare local skill name.");
            if selection.choices().is_empty(){ui.label("No safe configured names displayed.");}
            for name in selection.choices(){if ui.small_button(name).clicked(){self.skill_name=name.clone();}}
            ui.label("Local skill name");
            let edit=ui.add(egui::TextEdit::singleline(&mut self.skill_name).char_limit(64).hint_text("Known bare local name"));
            let enabled=!self.skill_name.trim().is_empty();
            let button=ui.add_enabled(enabled,egui::Button::new("Review selected metadata"));self.last_layout.skill_compat_select=Some(button.rect);
            if button.clicked()||(enabled&&edit.lost_focus()&&ui.input(|i|i.key_pressed(egui::Key::Enter))){self.select_skill_compat(ui.ctx());}
        }else if self.skill_pending.is_some(){ui.label("Reviewing selected local metadata…");}
        else {
            let button=ui.button("Load skill compatibility");self.last_layout.skill_compat_load=Some(button.rect);
            if button.clicked(){self.load_skill_compat();}
        }
        if self.skill_report.is_some()||self.skill_selection.is_some()||self.skill_pending.is_some(){if ui.button("Clear skill review").clicked(){self.clear_skill_compat();}}
        if let Some(notice)=&self.skill_notice{ui.label(RichText::new(notice).color(p.muted));}
    }

    fn clear_tasks(&mut self) {
        self.task_selection=None;
        self.task_snapshot=None;
        self.task_until=None;
        self.task_notice=None;
    }
    fn choose_tasks(&mut self) {
        self.clear_tasks();
        let Some((store, session))=self.store.as_ref().zip(self.selected.as_ref()) else{return;};
        match TaskSelection::choose(store.home(),&session.id) {
            Ok(selection)=>{self.task_until=Some(selection.expires());self.task_selection=Some(selection);}
            Err(err)=>self.task_notice=Some(err.into()),
        }
    }
    fn load_tasks(&mut self, project:&str) {
        let selection=self.task_selection.take();
        self.clear_tasks();
        let Some((selection,(store,session)))=selection.zip(self.store.as_ref().zip(self.selected.as_ref())) else{return;};
        match selection.load(store.home(),&session.id,project) {
            Ok(snapshot)=>{self.task_snapshot=Some(snapshot);self.task_until=Some(std::time::Instant::now()+SNAPSHOT_TTL);}
            Err(err)=>self.task_notice=Some(err.into()),
        }
    }
    fn tasks_ui(&mut self,ui:&mut Ui,p:Palette) {
        ui.heading("Project tasks");
        ui.label(RichText::new("Owner planning board · read only. No worker execution or live run status.").color(p.muted));
        if self.task_until.is_some_and(|end|end<=std::time::Instant::now()){
            self.clear_tasks();self.task_notice=Some("Project task snapshot expired. Choose again.".into());
        }
        if let Some(end)=self.task_until{ui.ctx().request_repaint_after(end.saturating_duration_since(std::time::Instant::now()));}
        if let Some(data)=&self.task_snapshot {
            self.last_layout.tasks_count=data.rows.len();self.last_layout.tasks_project=Some(data.project_id.clone());
            ui.label(format!("Project: {} ({})",data.project_name,data.project_id));
            ui.label(RichText::new("Snapshot of the owner-recorded planning board. Not a live status feed.").color(p.muted));
            if data.rows.is_empty(){ui.label("No planning records for this project.");}
            if data.rows.iter().any(|row|row.candidate.is_some()){
                ui.label(RichText::new("Candidate identities are saved owner records, not proof of worker execution, test results or merge approval. Current Git state has not been checked here.").color(p.muted));
            }
            for row in &data.rows {
                ui.separator();
                ui.label(RichText::new(&row.title).strong());
                ui.label(RichText::new(format!("{} · {} · {} dependencies",row.id,row.role,row.dependency_count)).small().color(p.muted));
                ui.label(RichText::new(row.state).strong());
                if let Some(candidate)=&row.candidate {
                    ui.group(|ui|{
                        ui.label(RichText::new(candidate.label).strong().size(12.));
                        ui.add(egui::Label::new(RichText::new(&candidate.commit).monospace().small()).wrap().selectable(true));
                        if let Some(source)=&candidate.source{
                            ui.label(RichText::new(source).small().color(p.muted));
                        }
                    });
                }
                if let Some(evidence)=&row.candidate_evidence{
                    self.last_layout.tasks_evidence_count+=1;
                    if evidence.owner_recorded_complete{self.last_layout.tasks_evidence_recorded_count+=1;}
                    ui.group(|ui|{
                        ui.label(RichText::new("Candidate evidence inventory").strong().size(12.));
                        ui.label(format!("Candidate source revision: {}",evidence.developer_revision));
                        ui.label(RichText::new(evidence.status()).strong());
                        for role in [&evidence.tester,&evidence.reviewer]{
                            ui.separator();ui.label(RichText::new(role.label).strong());
                            for line in role.count_lines(){ui.label(line);}
                        }
                        ui.label(RichText::new("Owner-recorded evidence only. Actual tests, runtime isolation, release readiness and permission to execute or merge are not verified or granted.").color(p.muted));
                    });
                }
            }
            if ui.button("Clear / choose another project").clicked(){self.clear_tasks();}
        } else if let Some(selection)=&self.task_selection {
            ui.label("Choose a registered project for this conversation.");
            let choices=selection.choices();
            if choices.is_empty(){ui.label("No ready registered projects.");}
            let mut chosen=None;
            for choice in choices {if ui.button(format!("{} ({})",choice.name,choice.id)).clicked(){chosen=Some(choice.id);}}
            if let Some(id)=chosen{self.load_tasks(&id);}
            if ui.button("Clear project selection").clicked(){self.clear_tasks();}
        } else {
            ui.label("No selected project.");
            if self.selected.is_some() && ui.button("Choose project tasks").clicked(){self.choose_tasks();}
        }
        if let Some(notice)=&self.task_notice{ui.label(RichText::new(notice).color(p.muted));}
    }

    fn clear_files(&mut self) {
        if let Some(panel) = &mut self.files_panel { panel.clear(); }
        self.files_panel = None;
        self.files_choices.clear();
        self.files_review = None;
        self.file_text_review=None;
        self.files_entries.clear();
        self.files_until = None;
        self.files_notice = None;
    }
    fn choose_files(&mut self) {
        self.clear_files();
        let Some((store, _session)) = self.store.as_ref().zip(self.selected.as_ref()) else { return; };
        match ProjectStore::open(store.home()).and_then(|s| s.list()) {
            Ok(items) => {
                self.files_choices = items.into_iter().filter(|p| p.status == ProjectStatus::Ready).collect();
                if self.files_choices.is_empty() { self.files_notice = Some("No ready registered project folders. Register a project in the owner CLI first.".into()); }
            }
            Err(_) => self.files_notice = Some("Project registry unavailable.".into()),
        }
    }
    fn prepare_files(&mut self, id: &str) {
        if !self.files_choices.iter().any(|p| p.id == id) { self.clear_files(); return; }
        self.clear_files();
        let Some((store, session)) = self.store.as_ref().zip(self.selected.as_ref()) else { return; };
        let mut panel = ProjectFilesPanel::new(store.home().to_path_buf());
        panel.select(session.id.clone(),id.to_owned());
        match panel.prepare_review() {
            Ok(review) => { self.files_review = Some(review); self.files_panel = Some(panel); self.files_until = Some(std::time::Instant::now()+Duration::from_secs(120)); }
            Err(_) => self.files_notice = Some("Project review unavailable; select again.".into()),
        }
    }
    fn confirm_files(&mut self) {
        if self.files_review.as_ref().zip(self.selected.as_ref()).is_none_or(|(r,s)|r.session_id()!=s.id) { self.clear_files();return; }
        self.files_entries.clear();
        let result = self.files_panel.as_mut().zip(self.files_review.take()).and_then(|(panel,review)| {
            panel.show_reviewed(review).ok()?;
            panel.current_entries().ok()
        });
        match result {
            Some(entries) => { self.files_entries = entries; self.files_until = Some(std::time::Instant::now()+Duration::from_secs(60)); }
            None => { self.clear_files(); self.files_notice = Some("Review expired or changed. No inventory displayed.".into()); }
        }
    }
    fn revalidate_files(&mut self) {
        match self.files_panel.as_mut().and_then(|p|p.current_entries().ok()) {
            Some(entries) => self.files_entries = entries,
            None => { self.clear_files(); self.files_notice = Some("Inventory expired or changed. Review again.".into()); }
        }
    }
    fn prepare_file_text(&mut self,name:&str){
        if !self.files_entries.iter().any(|e|e.name==name&&e.kind==ProjectEntryKind::File){return;}
        self.file_text_review=None;
        let review=self.files_panel.as_mut().and_then(|p|p.prepare_text(name).ok());
        self.files_entries.clear();
        match review{
            Some(review)=>self.file_text_review=Some(review),
            None=>{self.clear_files();self.files_notice=Some("File is not eligible for a reviewed local text read.".into());}
        }
    }
    fn confirm_file_text(&mut self){
        let Some(review)=self.file_text_review.take()else{return;};
        if !self.overlay_open||self.overlay_tab!=OverlayTab::Files||self.files_until.is_none_or(|end|end<=std::time::Instant::now()){self.clear_files();return;}
        let artifact=self.files_panel.as_mut().and_then(|p|p.confirm_text(review).ok());
        self.clear_files();
        if let Some(file)=artifact.filter(|file|self.store.as_ref().zip(self.selected.as_ref()).is_some_and(|(s,selected)|file.current(s.home(),&selected.id))){
            self.close_file_artifact();self.file_artifact=Some(file);self.picker_open=false;
        }else{self.files_notice=Some("File review changed or expired. No content displayed.".into());}
    }
    fn close_file_artifact(&mut self){self.file_artifact=None;self.file_artifact_raw=false;}
    fn poll_file_artifact(&mut self,ctx:&Context){
        if let Some(file)=&self.file_artifact{
            if !self.store.as_ref().zip(self.selected.as_ref()).is_some_and(|(s,selected)|file.current(s.home(),&selected.id)){
                self.close_file_artifact();self.notice=Some("Reviewed file changed or expired. Review it again.".into());
            }else{ctx.request_repaint_after(Duration::from_secs(1));}
        }
    }
    fn files_ui(&mut self, ui: &mut Ui, p: Palette) {
        ui.heading("Project files");
        if self.files_until.is_some_and(|end| end <= std::time::Instant::now()) {
            self.clear_files();
            self.files_notice = Some("Review expired. Review again.".into());
        }
        if let Some(end) = self.files_until { ui.ctx().request_repaint_after(end.saturating_duration_since(std::time::Instant::now())); }
        self.last_layout.files_review_pending = self.files_review.is_some();
        self.last_layout.files_entries_count = self.files_entries.len();
        if let Some(review)=&self.file_text_review{
            self.last_layout.file_text_review_visible=true;
            ui.label(RichText::new("Confirm exact local text read").strong());
            ui.label(format!("Conversation: {}",self.selected.as_ref().map(|s|s.id.as_str()).unwrap_or("Unavailable")));
            ui.label(format!("Project: {}",review.project_id()));ui.label(review.folder().to_string_lossy());
            ui.label(format!("File: {}",review.name()));ui.label(format!("Bytes: {} (max 32768)",review.bytes()));
            ui.label("One-use reviewed read. Nothing has been read yet. Content is local-only and expires with the review.");
            let approve=ui.button("Approve this file read");self.last_layout.file_text_approve=Some(approve.rect);
            if approve.clicked(){self.confirm_file_text();}
            if ui.button("Cancel").clicked(){self.clear_files();}
        }else if let Some(review) = &self.files_review {
            ui.label("Review this exact folder for this conversation:");
            ui.label(format!("Conversation: {}",review.session_id()));
            ui.label(format!("Project: {}",review.project_id()));
            ui.label(review.folder().to_string_lossy());
            ui.label(RichText::new("Only immediate safe names and types; no file contents or execution.").color(p.muted));
            if ui.button("Confirm metadata review").clicked() { self.confirm_files(); }
            if ui.button("Cancel").clicked() { self.clear_files(); }
        } else if self.files_panel.is_some() && self.files_until.is_some() {
            ui.label(RichText::new("Reviewed names only · expires in 60 seconds").color(p.muted));
            if self.files_entries.is_empty() { ui.label("No safe entries found."); }
            let mut read=None;
            for entry in &self.files_entries {
                ui.horizontal_wrapped(|ui| {
                    let icon = match entry.kind {ProjectEntryKind::File=>"document",ProjectEntryKind::Directory=>"folder"};
                    let (rect,_) = ui.allocate_exact_size(egui::vec2(16.,16.),egui::Sense::hover()); draw_icon(ui,rect,icon,p.muted);
                    ui.label(&entry.name);
                    if entry.kind==ProjectEntryKind::File{
                        let button=ui.button("Review text");self.last_layout.file_text_choices.push((entry.name.clone(),button.rect));
                        if button.clicked(){read=Some(entry.name.clone());}
                    }
                });
            }
            if let Some(name)=read{self.prepare_file_text(&name);}
            if ui.button("Revalidate displayed metadata").clicked() { self.revalidate_files(); }
            if ui.button("Clear").clicked() { self.clear_files(); }
        } else {
            ui.label("No reviewed project folder loaded.");
            if self.selected.is_some() && ui.button("Choose registered project").clicked() { self.choose_files(); }
            let mut chosen = None;
            for project in &self.files_choices {
                if ui.button(format!("{} ({})", project.name,project.id)).clicked() { chosen = Some(project.id.clone()); }
            }
            if let Some(id) = chosen { self.prepare_files(&id); }
        }
        if let Some(notice) = &self.files_notice {ui.label(RichText::new(notice).color(p.muted));}
    }

    // Do not leave the conversation, clear the draft/preview dock, or cancel
    // its independent tool review when closing only this floating workspace.
    fn close_workspace(&mut self) {
        self.overlay_open = false;
        self.overlay_tab = OverlayTab::Activity;
        self.clear_files();
        self.clear_tasks();
        self.settings_summary = None;
        self.clear_skill_compat();
    }

    fn overlay(&mut self, ctx: &Context, chat: Rect, p: Palette) {
        if !self.overlay_open {
            return;
        }
        let width = 300f32.min(chat.width().max(100.) - 16.);
        let height = (chat.height() - 16.).max(100.);
        let pos = egui::pos2(chat.right() - width - 8., chat.top() + 8.);
        let area=egui::Area::new(egui::Id::new("nero-agent-overlay")).fixed_pos(pos).order(egui::Order::Foreground).show(ctx,|ui|{
            Frame::new().fill(p.panel).stroke(egui::Stroke::new(1_f32,p.line)).corner_radius(egui::CornerRadius::same(17)).inner_margin(egui::Margin::same(12)).show(ui,|ui|{
                ui.set_min_width(width-24.);ui.set_max_width(width-24.);ui.set_min_height(height-24.);ui.set_max_height(height-24.);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let button=ui.button("Close workspace").on_hover_text("Close workspace and clear loaded views");
                    self.last_layout.overlay_close=Some(button.rect);
                    if button.clicked() { self.close_workspace(); }
                });
                if !self.overlay_open { return; }
                ui.vertical_centered(|ui|{Self::paint_avatar(ui,52.,p);ui.label(RichText::new("Nero").size(20.).strong());ui.label(RichText::new("Selected agent workspace").color(p.muted).size(12.));});
                ui.horizontal(|ui|{
                    for (tab,label) in [(OverlayTab::Activity,"Activity"),(OverlayTab::Files,"Files"),(OverlayTab::Customize,"Customize")]{
                        if ui.selectable_label(self.overlay_tab==tab,label).clicked(){if self.overlay_tab!=tab {self.clear_files();self.clear_tasks();self.settings_summary=None;self.clear_skill_compat();} self.overlay_tab=tab;}
                    }
                });
                ui.separator();
                ScrollArea::vertical().id_salt("overlay-body").max_height((height-160.).max(50.)).show(ui,|ui|{
                    match self.overlay_tab{
                        OverlayTab::Activity=>{self.tasks_ui(ui,p);}
                        OverlayTab::Files=>{self.files_ui(ui,p);}
                        OverlayTab::Customize=>{ui.heading("Agent settings");self.settings_ui(ui,p);if ui.button("Open settings").clicked(){self.open_settings();}}
                    }
                });
            });
        });
        self.last_layout.overlay = self.overlay_open.then_some(area.response.rect);
    }

    /// Change only egui's per-process panel geometry. Preserve the selected
    /// profile, current review, draft, artifact and receipt state.
    fn set_panel_width(ctx:&Context,id:&str,width:f32){
        let rect=Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(width,1.));
        ctx.data_mut(|d|d.insert_persisted(egui::Id::new(id),egui::containers::panel::PanelState{rect}));
        ctx.request_repaint();
    }

    fn workspace_header(&mut self,ctx:&Context,ui:&mut Ui,p:Palette,width:f32,dock_open:bool){
        ui.horizontal(|ui|{
            let toggle=outline_button(ui,"sidebar",None,true,p).on_hover_text("Toggle sidebar");
            toggle.widget_info(||egui::WidgetInfo::labeled(egui::WidgetType::Button,true,"Toggle sidebar"));
            self.last_layout.header_sidebar_toggle=Some(toggle.rect);
            if toggle.clicked(){self.sidebar_collapsed=!self.sidebar_collapsed;}
            ui.label(RichText::new("Nero").size(15.).strong());
            if width>SIDEBAR_BREAK{
                let menu=ui.menu_button("Layout",|ui|{
                    ui.set_min_width(150.);
                    ui.label(RichText::new("Sidebar width").strong());
                    for option in [PanelWidth::Compact,PanelWidth::Default,PanelWidth::Wide]{
                        let button=ui.button(option.label());self.last_layout.sidebar_width_options.push((option,button.rect));
                        if button.clicked(){self.sidebar_collapsed=false;Self::set_panel_width(ctx,"left-rail",option.sidebar(width));ui.close_menu();}
                    }
                    if dock_open&&width>WIDE_DOCK_BREAK{
                        ui.separator();ui.label(RichText::new("Preview width").strong());
                        for option in [PanelWidth::Compact,PanelWidth::Default,PanelWidth::Wide]{
                            let button=ui.button(option.label());self.last_layout.preview_width_options.push((option,button.rect));
                            if button.clicked(){Self::set_panel_width(ctx,"artifact-dock",option.preview(width));ui.close_menu();}
                        }
                    }
                });
                self.last_layout.header_layout_menu=Some(menu.response.rect);
            }
            if self.selected.is_some()&&!self.show_settings&&!self.search_open{
                let chat_title=self.selected.as_ref().unwrap().title.as_str();
                let controls=if self.rename_review.is_none(){2.}else{1.};
                let title_cap=(ui.available_width()-controls*(28.+ui.spacing().item_spacing.x)).clamp(1.,304.);
                let title_width=ui.fonts(|f|f.layout_no_wrap(chat_title.to_owned(),egui::FontId::proportional(16.),p.text).size().x).min(title_cap);
                let label=ui.add_sized(egui::vec2(title_width.max(1.),28.),egui::Label::new(RichText::new(chat_title).size(16.).strong()).truncate()).on_hover_text(chat_title);
                label.widget_info(||egui::WidgetInfo::labeled(egui::WidgetType::Label,true,chat_title));
                self.last_layout.header_title=Some(label.rect);
                if self.rename_review.is_none(){
                    let enabled=self.can_rename();
                    let button=outline_button(ui,"new",None,enabled,p).on_hover_text("Rename conversation");
                    button.widget_info(||egui::WidgetInfo::labeled(egui::WidgetType::Button,enabled,"Rename conversation"));
                    self.last_layout.rename_button=Some(button.rect);
                    if button.clicked(){self.open_rename();}
                }
                ui.with_layout(Layout::right_to_left(Align::Center),|ui|{
                    let button=outline_button(ui,"activity",None,true,p).on_hover_text("Activity, Files and Customize");
                    button.widget_info(||egui::WidgetInfo::labeled(egui::WidgetType::Button,true,"Activity, Files and Customize"));
                    self.last_layout.header_workspace_toggle=Some(button.rect);
                    if button.clicked(){if self.overlay_open{self.close_workspace();}else{self.overlay_open=true;}}
                });
            }
        });
    }

    /// Paint the actual widget layout, also callable in non-GPU regression tests.
    pub fn paint(&mut self, ctx: &Context) {
        self.poll_send(ctx);
        self.refresh_utc_availability();
        self.poll_utc(ctx);
        self.poll_reviewed_agent(ctx);
        self.reject_stale_default_ticket();
        self.poll_skill_compat(ctx);
        self.poll_file_artifact(ctx);
        self.tabs_valid();
        self.last_layout = LayoutProof::default();
        if ctx.input(|i|i.viewport().close_requested())&&self.skill_receipt_blocked(){
            self.leave_reviewed_agent_view();
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.last_layout.skill_close_blocked=true;
            self.notice=Some("Acknowledge the pending skill result in its original private profile before closing. Forced termination loses in-process evidence.".into());
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if ctx.input(|i|i.viewport().close_requested())&&self.memory_write_blocked(){
            if self.reviewed_agent.as_mut().is_some_and(|a|a.has_pending_memory_receipt()){
                self.leave_reviewed_agent_view();
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.last_layout.memory_close_blocked=true;
            self.notice=Some("Acknowledge the pending memory result in its original private profile before closing. Forced termination loses in-process evidence.".into());
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        let dark = self.dark.unwrap_or_else(|| ctx.style().visuals.dark_mode);
        let p = Palette::new(dark);
        let mut visuals = if dark {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };
        visuals.panel_fill = p.canvas;
        visuals.window_fill = p.panel;
        visuals.widgets.inactive.bg_fill = p.panel;
        visuals.selection.bg_fill = p.selection;
        ctx.set_visuals(visuals);
        let width = ctx.screen_rect().width();
        let dock_open=(!self.tabs.open.is_empty()||self.file_artifact.is_some())&&!self.show_settings;
        let header=egui::TopBottomPanel::top("workspace-header")
            .resizable(false).exact_height(40.)
            .frame(Frame::new().fill(p.canvas).inner_margin(egui::Margin::symmetric(8,6)))
            .show(ctx,|ui|self.workspace_header(ctx,ui,p,width,dock_open)).response.rect;
        self.last_layout.workspace_header=Some(header);
        let r = if width > SIDEBAR_BREAK {
            let max_sidebar=if dock_open&&width>WIDE_DOCK_BREAK{
                (width-PREVIEW_MIN-CHAT_OUTER_MIN).clamp(SIDEBAR_MIN,SIDEBAR_MAX)
            }else{(width-CHAT_OUTER_MIN).clamp(SIDEBAR_MIN,SIDEBAR_MAX)};
            let panel=if self.sidebar_collapsed{
                // Separate ID so collapsing cannot erase the expanded drag width.
                egui::SidePanel::left("left-rail-collapsed").resizable(false).exact_width(56.)
            }else{
                egui::SidePanel::left("left-rail").resizable(true)
                    .default_width(PanelWidth::Default.sidebar(width)).width_range(SIDEBAR_MIN..=max_sidebar)
            };
            panel.frame(Frame::new().fill(p.sidebar).inner_margin(egui::Margin::same(9)))
                .show(ctx,|ui|{
                    ScrollArea::vertical().id_salt("sidebar-scroll").show(ui,|ui|self.sidebar(ui,p));
                }).response.rect
        } else if !self.sidebar_collapsed {
            egui::TopBottomPanel::top("compact-menu").resizable(false)
                .frame(Frame::new().fill(p.sidebar).inner_margin(egui::Margin::same(8)))
                .show(ctx,|ui|{
                    ScrollArea::vertical().max_height(120.).id_salt("compact-sidebar-scroll").show(ui,|ui|self.sidebar(ui,p));
                }).response.rect
        } else {Rect::from_min_size(header.left_bottom(),egui::Vec2::ZERO)};
        self.last_layout.sidebar = Some(r);
        if dock_open {
            let dock = if width > WIDE_DOCK_BREAK {
                let max_preview=(width-r.width()-CHAT_OUTER_MIN).clamp(PREVIEW_MIN,PREVIEW_MAX);
                egui::SidePanel::right("artifact-dock").resizable(true)
                    .default_width(PanelWidth::Default.preview(width)).width_range(PREVIEW_MIN..=max_preview)
                    .frame(Frame::new().fill(p.panel).inner_margin(egui::Margin::same(13)))
                    .show(ctx,|ui|self.dock(ui,p)).response.rect
            } else {
                egui::TopBottomPanel::bottom("compact-artifact-dock").resizable(false)
                    .exact_height((ctx.screen_rect().height()*0.35).max(140.))
                    .frame(Frame::new().fill(p.panel).inner_margin(egui::Margin::same(10)))
                    .show(ctx,|ui|self.dock(ui,p)).response.rect
            };
            self.last_layout.dock=Some(dock);
        }
        let chat = egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(p.canvas)
                    .inner_margin(egui::Margin::same(14)),
            )
            .show(ctx, |ui| self.central(ui, p))
            .response
            .rect;
        self.last_layout.chat = Some(chat);
        if !self.show_settings {
            self.overlay(ctx, chat, p);
        }
    }
}
impl Drop for Desktop {
    fn drop(&mut self) {
        self.close_reviewed_agent_profile();
        // Dropping retired hosts cancels/joins any unfinished owned worker.
        self.retired_agents.clear();
        self.close_utc_profile();
        if let Some(mut turn)=self.utc_turn.take(){turn.cancel();turn.worker.join();}
        self.clear_skill_compat();
        self.clear_rename();
        self.clear_search();
        self.approvals.cancel_all();
        if let Some(turn) = &self.pending {
            turn.cancel.store(true, Ordering::Release);
        }
    }
}
impl eframe::App for Desktop {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.paint(ctx);
    }
}

fn clip_title(s: &str, max: usize) -> String {
    let text: String = s.chars().take(max).collect();
    if s.chars().count() > max {
        format!("{text}…")
    } else {
        text
    }
}

/// Unified small outline icon family: draw via native egui painter, no emoji
/// substitution, remote fonts, screenshots, or inaccessible icon-only text.
/// One native flat navigation row: full-width when expanded, centered icon
/// when compact. Current selection and keyboard focus are independently
/// painted and exposed through egui's selected widget metadata.
fn sidebar_row(ui:&mut Ui,icon:Option<&str>,label:Option<&str>,accessible:&str,enabled:bool,current:bool,p:Palette)->egui::Response{
    ui.add_enabled_ui(enabled,|ui|{
        let width=if label.is_some(){ui.available_width().max(28.)}else{28.};
        let (rect,response)=ui.allocate_exact_size(egui::vec2(width,28.),egui::Sense::click());
        if current||response.hovered(){ui.painter().rect_filled(rect,8.,p.selection);}
        if response.has_focus(){ui.painter().rect_stroke(rect.shrink(1.),7.,egui::Stroke::new(1.5_f32,p.text),egui::StrokeKind::Inside);}
        let color=if enabled{p.text}else{p.muted};
        if let Some(icon)=icon{
            let left=if label.is_none(){rect.center().x-8.}else{rect.min.x+8.};
            let icon_rect=Rect::from_min_size(egui::pos2(left,rect.center().y-8.),egui::vec2(16.,16.));
            draw_icon(ui,icon_rect,icon,color);
        }
        if let Some(label)=label{
            let x=if icon.is_some(){rect.min.x+32.}else{rect.min.x+8.};
            let mut job=egui::text::LayoutJob::simple(label.to_owned(),egui::FontId::proportional(13.),color,(rect.max.x-x-8.).max(1.));
            job.wrap.max_rows=1;
            job.wrap.break_anywhere=true;
            let galley=ui.painter().layout_job(job);
            let y=rect.center().y-galley.size().y*0.5;
            ui.painter().with_clip_rect(rect.shrink(3.)).galley(egui::pos2(x,y),galley,color);
        }
        response.widget_info(||egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel,enabled,current,accessible));
        response
    }).inner
}

fn outline_button(
    ui: &mut Ui,
    name: &str,
    label: Option<&str>,
    enabled: bool,
    p: Palette,
) -> egui::Response {
    ui.add_enabled_ui(enabled, |ui| {
        let w = if let Some(text) = label {
            (text.chars().count() as f32 * 6.8 + 28.).min(ui.available_width().max(24.))
        } else {
            28.
        };
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(w.max(25.), 28.), egui::Sense::click());
        if response.hovered() {
            ui.painter().rect_filled(rect, 7., p.selection);
        }
        let color = if enabled { p.text } else { p.muted };
        let icon_rect = Rect::from_min_size(rect.min + egui::vec2(5., 5.), egui::vec2(18., 18.));
        draw_icon(ui, icon_rect, name, color);
        if let Some(text) = label {
            ui.painter().text(
                rect.min + egui::vec2(28., 14.),
                egui::Align2::LEFT_CENTER,
                text,
                egui::FontId::proportional(13.),
                color,
            );
        }
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label.unwrap_or(name))
        });
        response
    })
    .inner
}
const SEND_DIAMETER:f32=34.;
const TEXT_SEND_DIAMETER:f32=28.;
fn send_button(ui:&mut Ui,enabled:bool,p:Palette)->egui::Response{
    send_button_sized(ui,enabled,p,SEND_DIAMETER)
}
fn send_button_sized(ui:&mut Ui,enabled:bool,p:Palette,diameter:f32)->egui::Response{
    ui.add_enabled_ui(enabled,|ui|{
        let (rect,response)=ui.allocate_exact_size(Vec2::splat(diameter),egui::Sense::click());
        let fill=if enabled{p.text}else{p.selection};
        ui.painter().circle_filled(rect.center(),diameter*0.5,fill);
        let glyph=if enabled{p.canvas}else{p.muted};
        draw_icon(ui,Rect::from_center_size(rect.center(),Vec2::splat(diameter*0.56)),"send",glyph);
        if response.has_focus(){ui.painter().circle_stroke(rect.center(),diameter*0.5+1.,egui::Stroke::new(1.5_f32,p.muted));}
        response.widget_info(||egui::WidgetInfo::labeled(egui::WidgetType::Button,enabled,"Send text message"));
        response
    }).inner
}
fn model_pill(ui:&mut Ui,label:&str,enabled:bool,p:Palette)->egui::Response{
    let available=ui.available_width().max(24.);
    let width=ui.fonts(|f|f.layout_no_wrap(label.to_owned(),egui::FontId::proportional(12.),p.text).size().x+32.)
        .clamp(70.,132.).min(available);
    let response=ui.add_enabled_ui(enabled,|ui|{
        let (rect,response)=ui.allocate_exact_size(egui::vec2(width,TEXT_SEND_DIAMETER),egui::Sense::click());
        let fill=if enabled&&response.hovered(){p.line}else{p.selection};
        ui.painter().rect_filled(rect,14.,fill);
        ui.painter().rect_stroke(rect,14.,egui::Stroke::new(1_f32,if response.has_focus(){p.text}else{p.line}),egui::StrokeKind::Inside);
        let color=if enabled{p.text}else{p.muted};
        let text_width=(rect.width()-if enabled{28.}else{14.}).max(1.);
        let mut job=egui::text::LayoutJob::simple(label.to_owned(),egui::FontId::proportional(12.),color,text_width);
        job.wrap.max_rows=1;job.wrap.break_anywhere=true;
        let galley=ui.painter().layout_job(job);
        let pos=egui::pos2(rect.left()+7.,rect.center().y-galley.size().y*0.5);
        ui.painter().with_clip_rect(rect.shrink(3.)).galley(pos,galley,color);
        if enabled{
            let center=egui::pos2(rect.right()-12.,rect.center().y);
            let stroke=egui::Stroke::new(1.4_f32,p.muted);
            ui.painter().line_segment([center+egui::vec2(-3.,-1.5),center+egui::vec2(0.,1.5)],stroke);
            ui.painter().line_segment([center+egui::vec2(0.,1.5),center+egui::vec2(3.,-1.5)],stroke);
        }
        response.widget_info(||egui::WidgetInfo::labeled(egui::WidgetType::Button,enabled,format!("Choose configured model: {label}")));
        response
    }).inner;
    response.on_hover_text(if enabled{format!("{label} · Choose or review a local model")}else{label.to_owned()})
}
fn draw_icon(ui: &Ui, rect: Rect, name: &str, color: Color32) {
    let paths: &[&[(f32, f32)]] = match name {
        "refresh" => &[
            &[(19.,9.),(17.,5.),(12.,3.),(7.,5.),(4.,9.),(4.,14.),(7.,18.),(12.,20.),(17.,18.),(20.,14.)],
            &[(15.,9.),(20.,9.),(20.,4.)],
        ],
        "sidebar" => &[
            &[(3., 5.), (21., 5.), (21., 19.), (3., 19.), (3., 5.)],
            &[(9., 5.), (9., 19.)],
        ],
        "new" => &[
            &[(13., 4.), (4., 4.), (4., 20.), (20., 20.), (20., 11.)],
            &[
                (11., 13.),
                (11., 10.),
                (18., 3.),
                (21., 6.),
                (14., 13.),
                (11., 13.),
            ],
        ],
        "search" => &[
            &[
                (16., 10.),
                (15., 6.),
                (12., 4.),
                (8., 4.),
                (5., 6.),
                (4., 10.),
                (5., 14.),
                (8., 16.),
                (12., 16.),
                (15., 14.),
                (16., 10.),
            ],
            &[(15., 15.), (21., 21.)],
        ],
        "folder" => &[&[
            (3., 7.),
            (3., 5.),
            (10., 5.),
            (12., 8.),
            (21., 8.),
            (21., 19.),
            (3., 19.),
            (3., 7.),
        ]],
        "close" => &[&[(6., 6.), (18., 18.)], &[(6., 18.), (18., 6.)]],
        "activity" => &[&[
            (2., 12.),
            (6., 12.),
            (9., 5.),
            (14., 19.),
            (17., 12.),
            (22., 12.),
        ]],
        "settings" => &[
            &[(4., 6.), (20., 6.)],
            &[(7., 3.), (7., 9.)],
            &[(4., 12.), (20., 12.)],
            &[(16., 9.), (16., 15.)],
            &[(4., 18.), (20., 18.)],
            &[(10., 15.), (10., 21.)],
        ],
        "send" => &[
            &[(12., 20.), (12., 4.)],
            &[(5., 11.), (12., 4.), (19., 11.)],
        ],
        "plugins" => &[
            &[(8., 3.), (8., 8.)],
            &[(16., 3.), (16., 8.)],
            &[
                (5., 8.),
                (19., 8.),
                (19., 13.),
                (16., 17.),
                (8., 17.),
                (5., 13.),
                (5., 8.),
            ],
            &[(12., 17.), (12., 21.)],
        ],
        "overview" => &[
            &[(3., 3.), (10., 3.), (10., 10.), (3., 10.), (3., 3.)],
            &[(14., 3.), (21., 3.), (21., 10.), (14., 10.), (14., 3.)],
            &[(3., 14.), (10., 14.), (10., 21.), (3., 21.), (3., 14.)],
            &[(14., 14.), (21., 14.), (21., 21.), (14., 21.), (14., 14.)],
        ],
        "usage" => &[
            &[(3., 3.), (3., 21.), (21., 21.)],
            &[(7., 17.), (7., 12.)],
            &[(12., 17.), (12., 8.)],
            &[(17., 17.), (17., 4.)],
        ],
        "learning" => &[
            &[
                (3., 5.),
                (8., 4.),
                (12., 7.),
                (16., 4.),
                (21., 5.),
                (21., 19.),
                (16., 18.),
                (12., 21.),
                (8., 18.),
                (3., 19.),
                (3., 5.),
            ],
            &[(12., 7.), (12., 21.)],
        ],
        "schedule" => &[
            &[(3., 6.), (21., 6.), (21., 21.), (3., 21.), (3., 6.)],
            &[(7., 3.), (7., 9.)],
            &[(17., 3.), (17., 9.)],
            &[(3., 11.), (21., 11.)],
        ],
        "review" => &[
            &[
                (12., 3.),
                (20., 6.),
                (20., 13.),
                (16., 18.),
                (12., 21.),
                (8., 18.),
                (4., 13.),
                (4., 6.),
                (12., 3.),
            ],
            &[(8., 12.), (11., 15.), (16., 9.)],
        ],
        "monitor" => &[
            &[(3., 4.), (21., 4.), (21., 17.), (3., 17.), (3., 4.)],
            &[(8., 21.), (16., 21.)],
            &[(12., 17.), (12., 21.)],
        ],
        "skills" => &[&[
            (12., 3.),
            (14., 9.),
            (21., 12.),
            (14., 15.),
            (12., 21.),
            (10., 15.),
            (3., 12.),
            (10., 9.),
            (12., 3.),
        ]],
        _ => &[
            &[
                (5., 3.),
                (15., 3.),
                (19., 7.),
                (19., 21.),
                (5., 21.),
                (5., 3.),
            ],
            &[(15., 3.), (15., 7.), (19., 7.)],
            &[(8., 11.), (16., 11.)],
            &[(8., 15.), (16., 15.)],
        ],
    };
    let scale = rect.width() / 24.;
    for path in paths {
        let pts = path
            .iter()
            .map(|&(x, y)| rect.min + egui::vec2(x * scale, y * scale))
            .collect();
        ui.painter()
            .add(egui::Shape::line(pts, egui::Stroke::new(1.4_f32, color)));
    }
}

#[cfg(all(test,unix))]
#[path="../../nero-server/tests/support/native_task_fixture.rs"]
mod native_task_fixture;

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[test]
    fn actual_task_activity_paint_owner_snapshot_and_clears_with_selection() {
        let home=tempfile::tempdir().unwrap();
        let store=Store::new(home.path().to_path_buf());
        let id=store.create_empty().unwrap();let other=store.create_empty().unwrap();
        let (_fixture,base,candidate)=super::native_task_fixture::create_candidate_board(store.home());
        let board=store.home().join("project.tasks.json");let before=std::fs::read(&board).unwrap();
        let mut app=Desktop::from_store(store.clone());app.select(&id);
        app.overlay_open=true;app.overlay_tab=OverlayTab::Activity;
        let ctx=Context::default();
        let frame=|app:&mut Desktop|ctx.run(egui::RawInput{screen_rect:Some(Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(1440.,900.))),..Default::default()},|ctx|app.paint(ctx));
        frame(&mut app);assert!(app.last_layout.tasks_project.is_none());
        app.choose_tasks();assert!(app.task_selection.is_some());assert!(app.task_snapshot.is_none());
        app.load_tasks("project-k");assert!(app.task_snapshot.is_some());
        let data=app.task_snapshot.as_ref().unwrap();
        assert_eq!(data.rows.iter().map(|r|r.state).collect::<Vec<_>>(),vec!["Planned","Approved for planning","Owner-recorded evidence","Cancelled","Owner-recorded evidence","Owner-recorded evidence","Approved for planning","Cancelled","Planned"]);
        assert!(!data.rows.iter().any(|r|r.title.contains("PRIVATE")));
        let candidates:Vec<_>=data.rows.iter().filter_map(|r|r.candidate.as_ref()).collect();
        assert_eq!(candidates.len(),4);
        assert!(candidates.iter().all(|c|c.commit==candidate&&c.commit!=base));
        assert_eq!(candidates.iter().map(|c|c.label).collect::<Vec<_>>(),vec!["Owner-recorded developer candidate","Owner-reviewed candidate input","Owner-reviewed candidate input","Historical candidate input (cancelled)"]);
        assert!(candidates[0].source.is_none());
        assert!(candidates[1..].iter().all(|c|c.source.as_deref()==Some("Developer task candidate-dev · revision 3")));
        let evidence:Vec<_>=data.rows.iter().filter_map(|r|r.candidate_evidence.as_ref()).collect();
        assert_eq!(evidence.len(),1);let evidence=evidence[0];
        assert_eq!(evidence.developer_revision,3);assert!(!evidence.owner_recorded_complete);
        assert_eq!(evidence.tester.completed_exact,1);assert_eq!(evidence.tester.different_candidate,1);assert!(!evidence.tester.missing);
        assert_eq!(evidence.reviewer.pending,1);assert_eq!(evidence.reviewer.cancelled,1);assert!(evidence.reviewer.missing);
        assert!(!frame(&mut app).shapes.is_empty());
        assert_eq!(app.last_layout.tasks_count,9);assert_eq!(app.last_layout.tasks_project.as_deref(),Some("project-k"));
        assert_eq!(app.last_layout.tasks_evidence_count,1);assert_eq!(app.last_layout.tasks_evidence_recorded_count,0);
        assert_eq!(std::fs::read(&board).unwrap(),before);
        // An explicit synthetic owner fixture update is not an automatic UI read.
        let owner=ProjectStore::open(store.home()).unwrap();
        owner.apply_reviewed_task(owner.review_task_change("project-k","candidate-review",2,
            nero_config::project_registry::TaskChange::RecordOwnerEvidence{sha256:"d".repeat(64)}).unwrap()).unwrap();
        let before=std::fs::read(&board).unwrap();
        frame(&mut app);assert_eq!(app.last_layout.tasks_evidence_recorded_count,0);
        app.choose_tasks();app.load_tasks("project-k");frame(&mut app);
        let evidence=app.task_snapshot.as_ref().unwrap().rows.iter().find_map(|r|r.candidate_evidence.as_ref()).unwrap();
        assert!(evidence.owner_recorded_complete);assert_eq!(evidence.reviewer.completed_exact,1);
        assert_eq!(evidence.reviewer.cancelled,1);assert!(!evidence.reviewer.missing);
        assert_eq!(app.last_layout.tasks_evidence_count,1);assert_eq!(app.last_layout.tasks_evidence_recorded_count,1);
        app.select(&other);assert!(app.task_snapshot.is_none());assert!(app.task_selection.is_none());
        frame(&mut app);assert_eq!(app.last_layout.tasks_evidence_count,0);
        app.overlay_open=true;app.choose_tasks();app.load_tasks("project-k");
        app.task_until=Some(std::time::Instant::now());frame(&mut app);
        assert!(app.task_snapshot.is_none());assert!(app.last_layout.tasks_project.is_none());assert_eq!(app.last_layout.tasks_evidence_count,0);
        app.choose_tasks();app.load_tasks("project-k");
        let new_home=tempfile::tempdir().unwrap();let new_store=Store::new(new_home.path().to_path_buf());new_store.create_empty().unwrap();
        app.set_store(new_store);assert!(app.task_snapshot.is_none());assert!(app.task_selection.is_none());
        assert_eq!(std::fs::read(board).unwrap(),before);
    }
    #[cfg(unix)]
    #[test]
    fn actual_settings_customize_paint_private_projection_and_profile_clear() {
        use std::os::unix::fs::PermissionsExt;
        let home=tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir().unwrap();let store=Store::new(home.path().to_path_buf());
        store.create_empty().unwrap();
        let path=home.path().join("config.yaml");
        let saved=r#"model: 'fixture:model-one'
llm_providers:
  fixture:
    base_url: 'http://127.0.0.1:9/private-endpoint'
    api_key: 'fixture-key-hidden'
skills:
  enabled: [graphify, reviewer, fixture-key-hidden]
  disabled: [reviewer, /private/qualified/path]
"#;
        std::fs::write(&path,saved).unwrap();std::fs::set_permissions(&path,std::fs::Permissions::from_mode(0o600)).unwrap();
        let persistence=nero_agent::session_persistence::SessionPersistence::new(home.path());
        persistence.persist_session("with-preview",&[nero_core::Message::assistant("Saved preview")],None,Some("http"),None,None).unwrap();
        let mut app=Desktop::from_store(store);app.select("with-preview");
        let preview=app.messages.iter().find(|m|m.assistant).unwrap().id;app.open_preview(preview);
        app.overlay_open=true;app.overlay_tab=OverlayTab::Customize;
        let ctx=Context::default();let frame=|app:&mut Desktop|ctx.run(egui::RawInput{screen_rect:Some(Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(1440.,900.))),..Default::default()},|ctx|app.paint(ctx));
        frame(&mut app);assert!(!app.last_layout.settings_displayed);assert!(app.settings_summary.is_none());
        app.load_effective_settings();
        let data=app.settings_summary.as_ref().unwrap();
        assert_eq!(data.provider,"fixture");assert_eq!(data.model,"model-one");
        assert_eq!(data.enabled,vec!["graphify"]);assert_eq!(data.disabled,vec!["reviewer"]);assert_eq!(data.withheld,2);
        assert!(!frame(&mut app).shapes.is_empty());
        assert!(app.last_layout.settings_displayed);assert_eq!(app.last_layout.settings_enabled_count,1);assert_eq!(app.last_layout.settings_disabled_count,1);
        assert!(app.last_layout.dock.is_some()&&app.last_layout.overlay.is_some());
        std::fs::set_permissions(&path,std::fs::Permissions::from_mode(0o644)).unwrap();
        app.load_effective_settings();assert_eq!(app.settings_summary.as_ref().unwrap().model,"Unavailable");assert!(app.settings_summary.as_ref().unwrap().enabled.is_empty());
        assert_eq!(std::fs::read_to_string(&path).unwrap(),saved);
        std::fs::set_permissions(&path,std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::write(&path,saved.replace("model-one","/private/model-path")).unwrap();
        app.load_effective_settings();assert_eq!(app.settings_summary.as_ref().unwrap().model,"Identifier withheld");
        let another=tempfile::tempdir().unwrap();let store=Store::new(another.path().to_path_buf());store.create_empty().unwrap();
        app.set_store(store);assert!(app.settings_summary.is_none());frame(&mut app);assert!(!app.last_layout.settings_displayed);
    }
    #[cfg(unix)]
    #[test]
    fn owner_title_search_older_sessions_and_stale_scope() {
        use nero_agent::session_scope::{create_http_session,initialize_http_db,rename_http_session,delete_http_session,open_existing_http_db};
        let home=tempfile::tempdir().unwrap();let store=Store::new(home.path().to_path_buf());
        initialize_http_db(home.path()).unwrap();
        create_http_session(home.path(),"older","Unique older needle",None).unwrap();
        let conn=open_existing_http_db(home.path(),true).unwrap().0;
        conn.execute("UPDATE sessions SET updated_at='2000-01-01T00:00:00Z',system_prompt='SYSTEM_PRIVATE_SEARCH' WHERE id='older'",[]).unwrap();
        conn.execute("INSERT INTO messages(session_id,role,content,created_at) VALUES('older','system','MESSAGE_PRIVATE_SEARCH','fixture')",[]).unwrap();
        conn.execute("INSERT INTO sessions(id,platform,created_at,updated_at,title,message_count) VALUES ('foreign','cli','fixture','fixture','Unique older needle',0)",[]).unwrap();
        for i in 0..105 {create_http_session(home.path(),&format!("recent-{i}"),"Recent filler",None).unwrap();}
        assert!(!store.recent().unwrap().iter().any(|s|s.id=="older"));
        let hits=store.search("  UNIQUE older  ").unwrap();assert_eq!(hits.len(),1);assert_eq!(hits[0].session.id,"older");
        assert_eq!(store.search("Recent filler").unwrap().len(),100);
        for q in ["SYSTEM_PRIVATE_SEARCH","MESSAGE_PRIVATE_SEARCH","' OR 1=1 --"]{assert!(store.search(q).unwrap().is_empty());}
        assert!(store.search("").is_err());assert!(store.search(&"x".repeat(101)).is_err());assert!(store.search("x\ny").is_err());
        let (_,visible,_)=store.open_search_hit(&hits[0]).unwrap();assert!(visible.is_empty());
        let another=tempfile::tempdir().unwrap();initialize_http_db(another.path()).unwrap();create_http_session(another.path(),"older","Unique older needle",None).unwrap();
        assert!(Store::new(another.path().to_path_buf()).open_search_hit(&hits[0]).is_err());
        rename_http_session(home.path(),"older","Renamed title").unwrap();assert!(store.open_search_hit(&hits[0]).is_err());
        let hit=store.search("Renamed title").unwrap().remove(0);
        delete_http_session(home.path(),"older").unwrap();create_http_session(home.path(),"older","Renamed title",None).unwrap();
        assert!(store.open_search_hit(&hit).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn actual_native_search_paint_and_click_exact_result_clears_view() {
        use nero_agent::session_scope::{create_http_session,initialize_http_db};
        let home=tempfile::tempdir().unwrap();let store=Store::new(home.path().to_path_buf());
        initialize_http_db(home.path()).unwrap();
        let persistence=nero_agent::session_persistence::SessionPersistence::new(home.path());
        persistence.persist_session("native-hit",&[nero_core::Message::assistant("Exact saved result")],None,Some("http"),Some("Search target"),None).unwrap();
        create_http_session(home.path(),"other","Other session",None).unwrap();
        let mut app=Desktop::from_store(store);app.select("other");app.open_search();
        let ctx=Context::default();
        fn frame(ctx:&Context,app:&mut Desktop,width:f32,events:Vec<egui::Event>){
            let out=ctx.run(egui::RawInput{screen_rect:Some(Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(width,900.))),events,..Default::default()},|ctx|app.paint(ctx));
            assert!(!out.shapes.is_empty());
        }
        fn click(ctx:&Context,app:&mut Desktop,width:f32,pos:egui::Pos2){
            frame(ctx,app,width,vec![egui::Event::PointerMoved(pos)]);
            frame(ctx,app,width,vec![egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed:true,modifiers:egui::Modifiers::default()}]);
            frame(ctx,app,width,vec![egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed:false,modifiers:egui::Modifiers::default()}]);
        }
        frame(&ctx,&mut app,1440.,vec![]);
        assert!(app.last_layout.search_visible);assert!(app.search_hits.is_empty());assert!(!app.search_submitted);
        assert_eq!(app.last_layout.sidebar_current.as_deref(),Some("search"));
        app.search="Search target".into();
        frame(&ctx,&mut app,1440.,vec![]);
        assert!(app.search_hits.is_empty());assert!(!app.search_submitted);
        let button=app.last_layout.search_button.unwrap().center();click(&ctx,&mut app,1440.,button);
        frame(&ctx,&mut app,1440.,vec![]);
        assert!(app.search_submitted);assert_eq!(app.search_hits.len(),1);assert_eq!(app.last_layout.search_results.len(),1);
        let hit=app.last_layout.search_results[0].center();click(&ctx,&mut app,1440.,hit);
        frame(&ctx,&mut app,1440.,vec![]);
        assert_eq!(app.selected.as_ref().map(|s|s.id.as_str()),Some("native-hit"));assert_eq!(app.messages[0].text,"Exact saved result");
        assert!(!app.search_open&&app.search_hits.is_empty()&&app.search.is_empty());
        app.open_search();app.search="Search target".into();app.submit_search();frame(&Context::default(),&mut app,640.,vec![]);
        assert!(app.last_layout.search_visible);assert_eq!(app.last_layout.search_results.len(),1);
        let another=tempfile::tempdir().unwrap();initialize_http_db(another.path()).unwrap();create_http_session(another.path(),"native-hit","Other profile",None).unwrap();
        app.set_store(Store::new(another.path().to_path_buf()));assert!(!app.search_open);assert!(app.search_hits.is_empty()&&app.search.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn actual_native_rename_click_saves_title_and_keeps_draft_dock_overlay() {
        use nero_agent::session_scope::snapshot_http_session;
        let home=tempfile::tempdir().unwrap();let store=Store::new(home.path().to_path_buf());store.create_empty().unwrap();
        let persistence=nero_agent::session_persistence::SessionPersistence::new(home.path());
        persistence.persist_session("rename-owned",&[nero_core::Message::assistant("Saved answer")],None,Some("http"),Some("Original title"),None).unwrap();
        let before=snapshot_http_session(home.path(),"rename-owned").unwrap();
        let mut app=Desktop::from_store(store);app.select("rename-owned");let preview=app.messages[0].id;app.open_preview(preview);app.draft="Keep unsent draft".into();
        let ctx=Context::default();
        fn frame(ctx:&Context,app:&mut Desktop,events:Vec<egui::Event>){
            let out=ctx.run(egui::RawInput{screen_rect:Some(Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(1600.,900.))),events,..Default::default()},|ctx|app.paint(ctx));
            assert!(!out.shapes.is_empty());
        }
        fn click(ctx:&Context,app:&mut Desktop,pos:egui::Pos2){
            frame(ctx,app,vec![egui::Event::PointerMoved(pos)]);
            frame(ctx,app,vec![egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed:true,modifiers:egui::Modifiers::default()}]);
            frame(ctx,app,vec![egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed:false,modifiers:egui::Modifiers::default()}]);
        }
        frame(&ctx,&mut app,vec![]);assert!(!app.last_layout.rename_visible);
        let button=app.last_layout.rename_button.unwrap().center();click(&ctx,&mut app,button);
        frame(&ctx,&mut app,vec![]);assert!(app.last_layout.rename_visible);assert_eq!(app.rename_draft,"Original title");
        assert_eq!(snapshot_http_session(home.path(),"rename-owned").unwrap().revision,before.revision);
        app.rename_draft="Renamed fixture".into();app.overlay_open=true;
        frame(&ctx,&mut app,vec![]);let geometry=app.last_layout.clone();
        let save=app.last_layout.rename_save.unwrap().center();click(&ctx,&mut app,save);
        frame(&ctx,&mut app,vec![]);
        assert_eq!(app.selected.as_ref().unwrap().title,"Renamed fixture");
        assert_eq!(app.draft,"Keep unsent draft");assert_eq!(app.tabs.open,vec![preview]);assert!(app.overlay_open);
        assert_eq!(app.last_layout.chat,geometry.chat);assert_eq!(app.last_layout.dock,geometry.dock);
        let after=snapshot_http_session(home.path(),"rename-owned").unwrap();
        assert_eq!(after.title.as_deref(),Some("Renamed fixture"));assert_eq!(after.messages[0].id,before.messages[0].id);assert_eq!(after.messages[0].created_at,before.messages[0].created_at);assert_eq!(after.messages[0].content,before.messages[0].content);
        app.open_rename();app.rename_draft="Cancelled title".into();frame(&ctx,&mut app,vec![]);
        frame(&ctx,&mut app,vec![egui::Event::Key{key:egui::Key::Escape,physical_key:None,pressed:true,repeat:false,modifiers:egui::Modifiers::default()}]);
        assert!(app.rename_review.is_none());assert_eq!(snapshot_http_session(home.path(),"rename-owned").unwrap().title.as_deref(),Some("Renamed fixture"));
        app.open_rename();app.rename_draft="Wrong profile".into();
        let new_home=tempfile::tempdir().unwrap();let new_store=Store::new(new_home.path().to_path_buf());new_store.create_empty().unwrap();
        app.set_store(new_store);assert!(app.rename_review.is_none()&&app.rename_draft.is_empty());
        assert_eq!(snapshot_http_session(home.path(),"rename-owned").unwrap().title.as_deref(),Some("Renamed fixture"));
    }

    #[cfg(unix)]
    #[test]
    fn actual_selected_skill_compatibility_paint_and_profile_clear(){
        use std::os::unix::fs::PermissionsExt;
        use nero_config::private_file::write_private_file;
        let home=tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir().unwrap();
        let store=Store::new(home.path().to_path_buf());store.create_empty().unwrap();
        let config="skills:\n  enabled: [plain, blocked]\n  disabled: [blocked]\n";
        write_private_file(&home.path().join("config.yaml"),config.as_bytes()).unwrap();
        let root=home.path().join("skills/plain");
        write_private_file(&root.join("SKILL.md"),b"---\nname: plain\ndescription: 'Fixture guide & notes.'\ndeps: [PRIVATE_DEP]\n---\n# PRIVATE_BODY\nUse `cat` with `grep` and PRIVATE_LINT_SOURCE.").unwrap();
        write_private_file(&root.join("references/reference-note.md"),b"PRIVATE_CONTENT").unwrap();
        write_private_file(&root.join("references/credentials.md"),b"PRIVATE_REFUSED_CONTENT").unwrap();
        let before=std::fs::read(root.join("SKILL.md")).unwrap();
        let mut app=Desktop::from_store(store);app.open_settings();
        let ctx=Context::default();
        let frame=|app:&mut Desktop|ctx.run(egui::RawInput{screen_rect:Some(Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(1440.,900.))),..Default::default()},|ctx|app.paint(ctx));
        frame(&mut app);assert!(app.last_layout.skill_compat_visible);assert!(app.skill_selection.is_none()&&app.skill_report.is_none());assert!(app.last_layout.skill_lint_count.is_none());
        app.load_skill_compat();assert_eq!(app.skill_selection.as_ref().unwrap().choices(),&["plain".to_owned()]);
        frame(&mut app);assert_eq!(app.last_layout.skill_compat_choices,1);assert!(!app.last_layout.skill_compat_report);
        app.skill_name="plain".into();app.select_skill_compat(&ctx);
        let until=std::time::Instant::now()+Duration::from_secs(5);
        while app.skill_pending.is_some(){frame(&mut app);assert!(std::time::Instant::now()<until);std::thread::sleep(Duration::from_millis(10));}
        let report=app.skill_report.as_ref().unwrap();assert_eq!(report.name,"plain");assert_eq!(report.status,"Needs owner review");assert_eq!(report.declarations,1);
        assert!(report.counts.contains(&("Reference text candidates",1)));
        assert!(report.counts.contains(&("Unreviewed entries",1)));
        assert_eq!(report.advisory_lint.finding_count,6);
        assert_eq!(report.advisory_lint.findings.len(),3);
        assert!(report.advisory_lint.findings.iter().any(|r|r.label=="Missing metadata fields"&&r.severity=="Warning"&&r.count==3));
        assert!(report.advisory_lint.findings.iter().any(|r|r.label=="Missing usage section"&&r.count==1));
        assert!(report.advisory_lint.findings.iter().any(|r|r.label=="Shell utility references"&&r.count==2));
        assert!(!frame(&mut app).shapes.is_empty());assert!(app.last_layout.skill_compat_report);
        assert_eq!(app.last_layout.skill_lint_count,Some(6));
        assert!(app.skill_description.is_none());assert!(app.last_layout.skill_description_characters.is_none());
        assert!(app.last_layout.skill_description_button.is_some());
        app.review_skill_description(&ctx);
        let until=std::time::Instant::now()+Duration::from_secs(5);
        while app.skill_pending.is_some(){frame(&mut app);assert!(std::time::Instant::now()<until);std::thread::sleep(Duration::from_millis(10));}
        let description=app.skill_description.as_ref().unwrap();
        assert_eq!(description.text,"Fixture guide & notes.");assert_eq!(description.characters,22);assert_eq!(description.suggested_budget,60);
        assert!(!frame(&mut app).shapes.is_empty());assert_eq!(app.last_layout.skill_description_characters,Some(22));
        assert!(app.skill_description_selection.is_none()&&app.last_layout.skill_description_button.is_none());
        app.review_skill_description(&ctx);assert!(app.skill_pending.is_none());
        assert_eq!(std::fs::read_to_string(root.join("references/reference-note.md")).unwrap(),"PRIVATE_CONTENT");
        app.load_skill_compat();app.skill_name="plain".into();app.select_skill_compat(&ctx);
        let until=std::time::Instant::now()+Duration::from_secs(5);
        while app.skill_pending.is_some(){frame(&mut app);assert!(std::time::Instant::now()<until);std::thread::sleep(Duration::from_millis(10));}
        app.review_skill_description(&ctx);
        let other=tempfile::tempdir().unwrap();let other_store=Store::new(other.path().to_path_buf());other_store.create_empty().unwrap();
        app.set_store(other_store);assert!(app.skill_selection.is_none()&&app.skill_report.is_none()&&app.skill_pending.is_none()&&app.skill_name.is_empty());frame(&mut app);assert!(app.last_layout.skill_lint_count.is_none());assert!(app.skill_description.is_none()&&app.skill_description_selection.is_none()&&app.last_layout.skill_description_characters.is_none());
        assert_eq!(std::fs::read(root.join("SKILL.md")).unwrap(),before);
        assert_eq!(std::fs::read_to_string(home.path().join("config.yaml")).unwrap(),config);
    }

    #[test]
    fn native_store_scope_and_creation() {
        let home = tempfile::tempdir().unwrap();
        let p = nero_agent::session_persistence::SessionPersistence::new(home.path());
        for (id, platform) in [("native", "http"), ("foreign", "cli")] {
            p.persist_session(
                id,
                &[
                    nero_core::Message::user("one"),
                    nero_core::Message::assistant("two"),
                ],
                None,
                Some(platform),
                None,
                None,
            )
            .unwrap();
        }
        let conn = rusqlite::Connection::open(home.path().join("sessions.db")).unwrap();
        conn.execute("INSERT INTO messages(session_id,role,content,created_at) VALUES ('native','tool','private tool fixture','fixture')",[]).unwrap();
        let store = Store::new(home.path().to_path_buf());
        assert_eq!(store.recent().unwrap().len(), 1);
        assert_eq!(store.load("native").unwrap().1.len(), 2);
        assert!(store.load("foreign").is_err());
        assert!(store.load("../foreign").is_err());
        let id = store.create_empty().unwrap();
        assert!(store.load(&id).unwrap().1.is_empty());
    }
    #[test]
    fn actual_review_paint_empty_and_navigation_closes_review() {
        let home = tempfile::tempdir().unwrap();
        let store = Store::new(home.path().to_path_buf());
        let id = store.create_empty().unwrap();
        let mut app = Desktop::from_store(store);
        app.select(&id);
        app.review_open = true;
        let ctx = Context::default();
        let frame = |app: &mut Desktop| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1440., 900.),
                    )),
                    ..Default::default()
                },
                |ctx| app.paint(ctx),
            )
        };
        assert!(!frame(&mut app).shapes.is_empty());
        assert!(app.last_layout.review_visible);
        assert!(!app.last_layout.review_pending);
        app.go_overview();
        frame(&mut app);
        assert!(!app.last_layout.review_visible);
    }
    #[test]
    fn actual_reviewed_files_paint_and_clear_on_navigation() {
        let home=tempfile::tempdir().unwrap();
        let project=tempfile::tempdir().unwrap();
        let path=project.path().canonicalize().unwrap();
        std::fs::write(path.join("readme.txt"),b"FILE_CONTENT_NEVER_READ").unwrap();
        std::fs::write(path.join(".env"),b"HIDDEN").unwrap();
        let store=Store::new(home.path().to_path_buf());
        let id=store.create_empty().unwrap();
        let other=store.create_empty().unwrap();
        let persistence=nero_agent::session_persistence::SessionPersistence::new(home.path());
        persistence.persist_session(&id,&[nero_core::Message::assistant("Saved answer")],None,Some("http"),None,None).unwrap();
        let registry=ProjectStore::open(store.home()).unwrap();
        registry.register_reviewed(registry.review("project-k","Project K",&path).unwrap()).unwrap();
        let mut app=Desktop::from_store(store);
        app.select(&id);
        let preview=app.messages.iter().find(|m|m.assistant).unwrap().id;
        app.open_preview(preview);
        app.draft="Unsent fixture draft".into();
        app.review_open=true;
        app.overlay_open=true;
        app.overlay_tab=OverlayTab::Files;
        let ctx=Context::default();
        let frame=|app:&mut Desktop|ctx.run(egui::RawInput{
            screen_rect:Some(Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(1440.,900.))),
            ..Default::default()
        },|ctx|app.paint(ctx));
        assert!(!frame(&mut app).shapes.is_empty());
        assert_eq!(app.last_layout.files_entries_count,0);
        app.choose_files();
        assert_eq!(app.files_choices.len(),1);
        app.prepare_files("project-k");
        frame(&mut app);
        assert!(app.last_layout.files_review_pending);
        assert_eq!(app.last_layout.files_entries_count,0);
        app.confirm_files();
        frame(&mut app);
        assert_eq!(app.last_layout.files_entries_count,1);
        assert_eq!(app.files_entries[0].name,"readme.txt");
        let before=app.last_layout.clone();
        let close=before.overlay_close.unwrap();
        assert!(before.overlay.unwrap().contains_rect(close));
        assert!(before.dock.is_some());
        let pos=close.center();
        for event in [
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed:true,modifiers:egui::Modifiers::default()},
            egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed:false,modifiers:egui::Modifiers::default()},
        ] {
            let _=ctx.run(egui::RawInput{screen_rect:Some(Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(1440.,900.))),events:vec![event],..Default::default()},|ctx|app.paint(ctx));
        }
        frame(&mut app);
        assert!(!app.overlay_open&&app.overlay_tab==OverlayTab::Activity);
        assert!(app.last_layout.overlay.is_none());
        assert!(app.files_entries.is_empty()&&app.files_review.is_none()&&app.files_choices.is_empty());
        assert_eq!(app.last_layout.dock,before.dock);
        assert_eq!(app.last_layout.chat,before.chat);
        assert_eq!(app.tabs.open,vec![preview]);assert_eq!(app.tabs.active,Some(preview));
        assert_eq!(app.draft,"Unsent fixture draft");assert!(app.review_open);
        app.overlay_open=true;app.overlay_tab=OverlayTab::Files;
        frame(&mut app);assert_eq!(app.last_layout.files_entries_count,0);
        app.choose_files();app.prepare_files("project-k");app.confirm_files();frame(&mut app);
        assert_eq!(app.last_layout.files_entries_count,1);
        app.files_until=Some(std::time::Instant::now()-Duration::from_secs(1));
        frame(&mut app);
        assert_eq!(app.last_layout.files_entries_count,0);
        app.choose_files();
        app.prepare_files("project-k");
        app.select(&other);
        app.confirm_files();
        assert!(app.files_entries.is_empty() && app.files_review.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn actual_reviewed_markdown_artifact_dock_raw_switch_close_and_stale(){
        use std::os::unix::fs::PermissionsExt;
        let temp=tempfile::tempdir().unwrap();let root=temp.path().canonicalize().unwrap();
        let home=root.join("profile");let project=root.join("document-project");
        std::fs::create_dir(&home).unwrap();std::fs::set_permissions(&home,std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::create_dir(&project).unwrap();let path=project.join("README.md");
        let text="# Report\n\nLiteral <script>fixture</script> [link](https://invalid.example) ![image](https://invalid.example/a.png)\n\n- First\n- Second\n\n```html\n<img src=x>\n```";
        std::fs::write(&path,text).unwrap();
        let store=Store::new(home.clone());let id=store.create_empty().unwrap();let other=store.create_empty().unwrap();
        let snap=nero_agent::session_scope::snapshot_http_session(&home,&id).unwrap();
        nero_agent::session_scope::append_http_turn(&home,&id,&snap.identity,&snap.revision,"Question","Saved answer",None).unwrap();
        let registry=ProjectStore::open(&home).unwrap();registry.register_reviewed(registry.review("project-k","Project K",&project).unwrap()).unwrap();
        let mut app=Desktop::from_store(store);app.select(&id);let preview=app.messages.iter().find(|m|m.assistant).unwrap().id;app.open_preview(preview);
        app.draft="Unsent fixture draft".into();let ctx=Context::default();
        let frame=|app:&mut Desktop|ctx.run(egui::RawInput{screen_rect:Some(Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(1440.,900.))),..Default::default()},|ctx|app.paint(ctx));
        let open=|app:&mut Desktop|{
            app.overlay_open=true;app.overlay_tab=OverlayTab::Files;app.choose_files();app.prepare_files("project-k");app.confirm_files();
            frame(app);assert!(app.last_layout.file_text_choices.iter().any(|(name,_)|name=="README.md"));
            app.prepare_file_text("README.md");frame(app);assert!(app.last_layout.file_text_review_visible&&app.file_artifact.is_none());
            app.confirm_file_text();frame(app);frame(app);assert!(app.last_layout.file_artifact_visible);
        };
        open(&mut app);assert_eq!(app.file_artifact.as_ref().unwrap().text(),text);
        assert_eq!(app.last_layout.file_artifact_blocks,4);assert!(app.last_layout.visible_tab_titles.iter().any(|s|s=="README.md"));
        assert!(app.last_layout.file_artifact_close.is_some()&&app.last_layout.file_artifact_raw.is_some());
        assert!(app.last_layout.chat.unwrap().right()<=app.last_layout.dock.unwrap().left()+1.);
        let dock=app.last_layout.dock.unwrap();let overlay=app.last_layout.overlay.unwrap();assert!(overlay.right()<=dock.left()+1.);
        app.file_artifact_raw=true;frame(&mut app);assert!(app.last_layout.file_artifact_visible&&app.last_layout.file_artifact_blocks==0);
        app.close_workspace();frame(&mut app);assert!(app.last_layout.file_artifact_visible&&app.last_layout.overlay.is_none());
        assert_eq!(app.draft,"Unsent fixture draft");assert!(app.tabs.open.contains(&preview));
        app.choose_preview(preview);frame(&mut app);assert!(!app.last_layout.file_artifact_visible&&app.file_artifact.is_none());
        open(&mut app);app.close_file_artifact();frame(&mut app);assert!(!app.last_layout.file_artifact_visible);
        open(&mut app);std::fs::write(&path,"# Changed").unwrap();frame(&mut app);assert!(app.file_artifact.is_none());
        std::fs::write(&path,text).unwrap();open(&mut app);app.select(&other);frame(&mut app);assert!(app.file_artifact.is_none()&&!app.last_layout.file_artifact_visible);
    }

    #[cfg(unix)]
    #[test]
    fn actual_sidebar_current_full_width_paint_wide_and_compact() {
        let home=tempfile::tempdir().unwrap();let store=Store::new(home.path().to_path_buf());
        let id=store.create_empty().unwrap();
        let persistence=nero_agent::session_persistence::SessionPersistence::new(home.path());
        persistence.persist_session("with-preview",&[nero_core::Message::assistant("Saved answer")],None,Some("http"),Some("Fixture conversation"),None).unwrap();
        let mut app=Desktop::from_store(store);app.select("with-preview");
        let preview=app.messages.iter().find(|m|m.assistant).unwrap().id;app.open_preview(preview);
        let ctx=Context::default();
        let frame=|ctx:&Context,app:&mut Desktop,width:f32|{
            let out=ctx.run(egui::RawInput{screen_rect:Some(Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(width,900.))),..Default::default()},|ctx|app.paint(ctx));
            assert!(!out.shapes.is_empty());
        };
        let assert_current=|app:&Desktop,expected:&str|{
            let proof=&app.last_layout;
            assert_eq!(proof.sidebar_current_count,1);
            assert_eq!(proof.sidebar_current.as_deref(),Some(expected));
            let rect=proof.sidebar_current_rect.unwrap();let rail=proof.sidebar.unwrap();
            assert!((rect.height()-28.).abs()<0.1);
            assert!(rect.width()>100. && rect.width()<=rail.width()+1.);
            assert!(proof.sidebar_row_widths.iter().all(|w|(*w-rect.width()).abs()<1.1));
        };
        frame(&ctx,&mut app,1440.);assert_current(&app,"conversation:with-preview");
        let before=app.last_layout.clone();assert!(before.dock.is_some());
        app.overlay_open=true;frame(&ctx,&mut app,1440.);assert_current(&app,"conversation:with-preview");
        assert_eq!(before.chat,app.last_layout.chat);assert_eq!(before.dock,app.last_layout.dock);
        app.open_settings();frame(&ctx,&mut app,1440.);assert_current(&app,"settings");
        app.go_overview();let narrow=Context::default();frame(&narrow,&mut app,640.);assert_current(&app,"overview");
        app.select(&id);frame(&narrow,&mut app,640.);assert_current(&app,&format!("conversation:{id}"));
        app.open_settings();frame(&narrow,&mut app,640.);assert_current(&app,"settings");
    }
    #[test]
    fn actual_workspace_header_resizes_panels_and_keeps_pinned_add_accessible(){
        let mut app=Desktop::empty();
        app.selected=Some(Session{id:"fixture-layout".into(),title:"A deliberately long conversation title for bounded global header geometry".into()});
        app.messages=(1..=9).map(|id|VisibleMessage{id,assistant:true,text:format!("Long saved answer artifact {id} with a long document title")}).collect();
        for id in 1..=8{app.open_preview(id);}
        app.draft="Unsent fixture draft".into();
        let ctx=Context::default();
        fn paint_at(ctx:&Context,app:&mut Desktop,width:f32,events:Vec<egui::Event>){
            let out=ctx.run(egui::RawInput{screen_rect:Some(Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(width,900.))),events,..Default::default()},|c|app.paint(c));
            assert!(!out.shapes.is_empty());
        }
        fn button(pos:egui::Pos2,pressed:bool)->egui::Event{
            egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE}
        }
        fn click(ctx:&Context,app:&mut Desktop,width:f32,rect:Rect){
            let pos=rect.center();paint_at(ctx,app,width,vec![egui::Event::PointerMoved(pos),button(pos,true)]);
            paint_at(ctx,app,width,vec![egui::Event::PointerMoved(pos),button(pos,false)]);
            paint_at(ctx,app,width,vec![]);
        }
        fn drag(ctx:&Context,app:&mut Desktop,width:f32,start:egui::Pos2,end:egui::Pos2){
            paint_at(ctx,app,width,vec![egui::Event::PointerMoved(start),button(start,true)]);
            paint_at(ctx,app,width,vec![egui::Event::PointerMoved(end)]);
            paint_at(ctx,app,width,vec![egui::Event::PointerMoved(end)]);
            paint_at(ctx,app,width,vec![egui::Event::PointerMoved(end),button(end,false)]);
            paint_at(ctx,app,width,vec![]);
        }
        fn check(app:&Desktop,width:f32){
            let p=&app.last_layout;let header=p.workspace_header.unwrap();let sidebar=p.sidebar.unwrap();let chat=p.chat.unwrap();let dock=p.dock.unwrap();
            assert!((header.height()-40.).abs()<=1.,"global header {header:?}");
            assert!(header.contains_rect(p.header_sidebar_toggle.unwrap()));
            assert!(header.contains_rect(p.header_title.unwrap()));
            assert!(header.contains_rect(p.header_workspace_toggle.unwrap()));
            assert!(p.header_title.unwrap().width()<=305.);
            assert!(sidebar.top()>=header.bottom()-1.&&chat.top()>=header.bottom()-1.&&dock.top()>=header.bottom()-1.);
            assert!(chat.right()<=width+1.&&dock.right()<=width+1.);
            let add=p.preview_add.unwrap();let viewport=p.tab_scroll_viewport.unwrap();
            assert!(dock.contains_rect(add)&&viewport.right()<=add.left()+1.,"pinned add={add:?}, scroll={viewport:?}, dock={dock:?}");
            assert_eq!(p.tab_rects.len(),8);
            if width>WIDE_DOCK_BREAK{
                assert!(chat.width()>=CHAT_OUTER_MIN-2.&&chat.right()<=dock.left()+1.&&dock.left()>=sidebar.right());
            }else{assert!(dock.top()>=chat.bottom()-1.);}
            assert_eq!(app.draft,"Unsent fixture draft");
        }
        for _ in 0..2{paint_at(&ctx,&mut app,1440.,vec![]);}
        check(&app,1440.);
        let old=app.last_layout.sidebar.unwrap();
        let start=egui::pos2(old.right(),old.center().y);
        drag(&ctx,&mut app,1440.,start,start+egui::vec2(40.,0.));
        let resized=app.last_layout.sidebar.unwrap();
        assert!(resized.width()>old.width()+10.,"actual grip did not resize: {old:?} -> {resized:?}");
        check(&app,1440.);
        let dock=app.last_layout.dock.unwrap();let start=egui::pos2(dock.left(),dock.center().y);
        drag(&ctx,&mut app,1440.,start,start+egui::vec2(90.,0.));
        assert!(app.last_layout.dock.unwrap().width()<dock.width()-10.);
        check(&app,1440.);
        let menu=app.last_layout.header_layout_menu.unwrap();click(&ctx,&mut app,1440.,menu);
        let compact=app.last_layout.sidebar_width_options.iter().find(|(p,_)|*p==PanelWidth::Compact).unwrap().1;
        click(&ctx,&mut app,1440.,compact);
        assert!((app.last_layout.sidebar.unwrap().width()-206.).abs()<=2.);
        let menu=app.last_layout.header_layout_menu.unwrap();click(&ctx,&mut app,1440.,menu);
        let wide=app.last_layout.preview_width_options.iter().find(|(p,_)|*p==PanelWidth::Wide).unwrap().1;
        click(&ctx,&mut app,1440.,wide);
        assert!((app.last_layout.dock.unwrap().width()-580.).abs()<=2.);
        check(&app,1440.);
        let add=app.last_layout.preview_add.unwrap();click(&ctx,&mut app,1440.,add);assert!(app.picker_open);
        let add=app.last_layout.preview_add.unwrap();click(&ctx,&mut app,1440.,add);assert!(!app.picker_open);
        let before=app.last_layout.clone();let toggle=before.header_workspace_toggle.unwrap();click(&ctx,&mut app,1440.,toggle);
        assert!(app.last_layout.overlay.is_some());
        assert_eq!(before.chat,app.last_layout.chat);assert_eq!(before.dock,app.last_layout.dock);
        assert!(app.last_layout.overlay.unwrap().right()<=before.dock.unwrap().left()+1.);
        let toggle=app.last_layout.header_workspace_toggle.unwrap();click(&ctx,&mut app,1440.,toggle);
        assert!(app.last_layout.overlay.is_none());
        let expanded=app.last_layout.sidebar.unwrap().width();let toggle=app.last_layout.header_sidebar_toggle.unwrap();click(&ctx,&mut app,1440.,toggle);
        assert!((app.last_layout.sidebar.unwrap().width()-56.).abs()<2.);
        let toggle=app.last_layout.header_sidebar_toggle.unwrap();click(&ctx,&mut app,1440.,toggle);
        assert!((app.last_layout.sidebar.unwrap().width()-expanded).abs()<2.);
        for width in [1280.,1101.,1100.,760.,375.]{
            for _ in 0..2{paint_at(&ctx,&mut app,width,vec![]);}
            check(&app,width);
        }
    }
    #[test]
    fn actual_egui_paint_keeps_overlay_and_dock_independent() {
        let mut desktop = Desktop::empty();
        desktop.selected = Some(Session {
            id: "fixture".into(),
            title: "Synthetic conversation".into(),
        });
        desktop.messages = vec![
            VisibleMessage {
                id: 1,
                assistant: false,
                text: "user message".into(),
            },
            VisibleMessage {
                id: 2,
                assistant: true,
                text: "first saved answer".into(),
            },
            VisibleMessage {
                id: 3,
                assistant: true,
                text: "second saved answer".into(),
            },
        ];
        desktop.open_preview(1);
        desktop.open_preview(999);
        assert!(desktop.tabs.open.is_empty());
        desktop.open_preview(2);
        desktop.open_preview(3);
        assert_eq!(desktop.tabs.open, vec![2, 3]);
        let ctx = Context::default();
        fn frame(ctx: &Context, app: &mut Desktop, width: f32) -> usize {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 900.),
                )),
                ..Default::default()
            };
            let out = ctx.run(input, |ctx| app.paint(ctx));
            out.shapes.len()
        }
        assert!(frame(&ctx, &mut desktop, 1440.) > 0);
        let before = desktop.last_layout.clone();
        assert!(before.dock.is_some() && before.overlay.is_none());
        assert_eq!(before.tab_rects.len(), 2);
        desktop.overlay_open = true;
        assert!(frame(&ctx, &mut desktop, 1440.) > 0);
        let after = desktop.last_layout.clone();
        assert_eq!(before.chat, after.chat);
        assert_eq!(before.dock, after.dock);
        let overlay = after.overlay.unwrap();
        let chat = after.chat.unwrap();
        assert!(chat.intersects(overlay));
        assert!(overlay.height() > chat.height() * 0.7);
        desktop.overlay_tab = OverlayTab::Files;
        assert!(frame(&ctx, &mut desktop, 1440.) > 0);
        assert!(desktop.last_layout.dock.is_some());
        desktop.remove_preview(3);
        assert_eq!(desktop.tabs.active, Some(2));
        desktop.remove_preview(2);
        assert!(frame(&ctx, &mut desktop, 1440.) > 0);
        assert!(desktop.last_layout.dock.is_none());
        desktop.open_preview(2);
        assert!(frame(&Context::default(), &mut desktop, 420.) > 0);
        assert!(desktop.last_layout.dock.is_some());
    }
}

#[cfg(all(test, unix))]
mod native_desktop_text_tests {
    use super::*;
    use nero_agent::session_scope::snapshot_http_session;
    use serde_json::Value;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Condvar, Mutex};
    use std::thread;
    use std::time::Instant;

    #[derive(Clone, Copy)]
    enum Mode {
        Success,
        Blocked,
        Failure,
        UtcProposal,
        UtcBlocked,
        UtcReply,
        UtcReplyBlocked,
        ReviewedAgent,
        SkillAdvisory,
        Scoped,
        MemoryWrite,
        MemoryWritePartial,
        MemoryWriteBlocked,
        SkillCreate,
        SkillCreatePartial,
        SkillPatch,
        SkillPatchNoEdit,
        SkillPatchReadOnlyReply,
        SelectedFiles,
        SelectedFilesWrongPath,
        SelectedFilesEarly,
    }

    struct Endpoint {
        addr: std::net::SocketAddr,
        requests: Arc<Mutex<Vec<Value>>>,
        headers: Arc<Mutex<Vec<String>>>,
        release: Arc<(Mutex<bool>, Condvar)>,
        stop: Arc<AtomicBool>,
        thread: Option<thread::JoinHandle<()>>,
    }
    impl Endpoint {
        fn new(mode: Mode) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            listener.set_nonblocking(true).unwrap();
            let requests = Arc::new(Mutex::new(vec![]));
            let headers = Arc::new(Mutex::new(vec![]));
            let release = Arc::new((Mutex::new(false), Condvar::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let model_requests = requests.clone();
            let model_headers = headers.clone();
            let model_release = release.clone();
            let model_stop = stop.clone();
            let thread = thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(15);
                while Instant::now() < deadline && !model_stop.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            stream
                                .set_read_timeout(Some(Duration::from_secs(3)))
                                .unwrap();
                            stream
                                .set_write_timeout(Some(Duration::from_secs(3)))
                                .unwrap();
                            let Some((header, body)) = read_request(&mut stream) else {
                                continue;
                            };
                            let Ok(value) = serde_json::from_slice::<Value>(&body) else {
                                continue;
                            };
                            model_headers.lock().unwrap().push(header);
                            let is_forward=value.get("messages").and_then(Value::as_array).is_some_and(|v|v.len()==3);
                            let agent_followup=value.get("messages").and_then(Value::as_array).is_some_and(|v|matches!(v.len(),4|5)&&v.last().is_some_and(|m|m["role"]=="tool"));
                            let scoped_calls=value.get("messages").and_then(Value::as_array).map(|v|v.iter().filter(|m|m["role"]=="tool").count()).unwrap_or(0);
                            let scoped_invalid=value.get("messages").and_then(Value::as_array).is_some_and(|v|v.iter().any(|m|m["role"]=="user"&&m["content"].as_str().is_some_and(|s|s=="Scoped traversal fixture")));
                            let create_allowed=value["tools"].as_array().is_some_and(|tools|tools.iter().any(|t|t["function"]["name"]=="skill_manage"));
                            let patch_read=value["messages"].as_array().and_then(|messages|messages.iter().find(|m|m["role"]=="tool"))
                                .and_then(|m|m["content"].as_str()).and_then(|body|serde_json::from_str::<Value>(body).ok());
                            let selected_schema=value["tools"].as_array().and_then(|tools|tools.iter().find(|t|t["function"]["name"]=="read_file"))
                                .and_then(|t|t.pointer("/function/parameters/properties/path/enum")).and_then(Value::as_array).cloned();
                            model_requests.lock().unwrap().push(value);
                            if matches!(mode, Mode::Blocked|Mode::UtcBlocked) || (matches!(mode,Mode::UtcReplyBlocked)&&is_forward) || (matches!(mode,Mode::MemoryWriteBlocked)&&scoped_calls>0) {
                                let (ready, cv) = &*model_release;
                                let guard = ready.lock().unwrap();
                                let _guard = cv
                                    .wait_timeout_while(guard, Duration::from_secs(10), |ready| {
                                        !*ready
                                    })
                                    .unwrap();
                            }
                            let (status, body) = if matches!(mode, Mode::Failure) {
                                ("502 Bad Gateway", "SYNTHETIC_PRIVATE_PROVIDER_FAILURE")
                            } else if matches!(mode,Mode::MemoryWrite|Mode::MemoryWritePartial|Mode::MemoryWriteBlocked){
                                if scoped_calls==0{
                                    ("200 OK",r#"{"model":"fixture-model","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":"memory-write","type":"function","function":{"name":"memory","arguments":"{\"action\":\"add\",\"target\":\"memory\",\"content\":\"Use verified owner access evidence in future.\"}"}}]}}]}"#)
                                }else if matches!(mode,Mode::MemoryWritePartial){
                                    ("200 OK",r#"{"model":"wrong-model","choices":[]}"#)
                                }else{
                                    ("200 OK",r#"{"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"Memory addition saved."}}]}"#)
                                }
                            } else if matches!(mode,Mode::SelectedFiles|Mode::SelectedFilesWrongPath|Mode::SelectedFilesEarly)&&selected_schema.is_some(){
                                let paths=selected_schema.as_ref().unwrap();
                                assert!(paths.len()==2||paths.len()==3);
                                let emit=|id:&str,path:&str|serde_json::json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":id,"type":"function","function":{"name":"read_file","arguments":serde_json::json!({"path":path}).to_string()}}]}}]}).to_string();
                                let answer=||r#"{"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"Selected files reviewed; no code changed or tests run."}}]}"#.to_string();
                                let body=match scoped_calls{
                                    0 if matches!(mode,Mode::SelectedFilesWrongPath)=>emit("wrong-selected","other.rs"),
                                    0=>emit("selected-b",NATIVE_SELECTED_NAMES[1]),
                                    1 if matches!(mode,Mode::SelectedFilesEarly)=>answer(),
                                    1=>emit("selected-a",NATIVE_SELECTED_NAMES[0]),
                                    2 if paths.len()==3=>emit("selected-c",NATIVE_SELECTED_NAMES[2]),
                                    _=>answer(),
                                };
                                let response=format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
                                let _=stream.write_all(response.as_bytes());continue;
                            } else if matches!(mode,Mode::SelectedFiles|Mode::SelectedFilesWrongPath|Mode::SelectedFilesEarly){
                                ("200 OK",r#"{"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"No multi-file grant; ordinary reply."}}]}"#)
                            } else if create_allowed&&(matches!(mode,Mode::SkillPatchNoEdit)||(matches!(mode,Mode::SkillPatchReadOnlyReply)&&scoped_calls>0)){
                                ("200 OK",r#"{"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"No instruction change needed; reviewed advisory saved."}}]}"#)
                            } else if matches!(mode,Mode::SkillPatch|Mode::SkillPatchReadOnlyReply)&&create_allowed{
                                let emit=|id:&str,name:&str,args:Value|serde_json::json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}}]}}]}).to_string();
                                let body=if scoped_calls==0{
                                    emit("patch-read","skill_view",serde_json::json!({"name":PATCH_SKILL_NAME}))
                                }else if scoped_calls==1{
                                    let reviewed=patch_read.as_ref().expect("exact read relay");
                                    assert_eq!(reviewed["name"],PATCH_SKILL_NAME);
                                    assert!(reviewed["content"].as_str().unwrap().contains(PATCH_SKILL_BEFORE));
                                    emit("patch-write","skill_manage",serde_json::json!({"action":"patch","name":PATCH_SKILL_NAME,"expected_revision":reviewed["revision"],"old_string":PATCH_SKILL_BEFORE,"new_string":PATCH_SKILL_AFTER}))
                                }else{r#"{"model":"wrong-model","choices":[]}"#.into()};
                                let response=format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
                                let _=stream.write_all(response.as_bytes());continue;
                            } else if matches!(mode,Mode::SkillPatch){
                                ("200 OK",r#"{"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"No patch grant; ordinary reply."}}]}"#)
                            } else if matches!(mode,Mode::SkillCreate|Mode::SkillCreatePartial)&&create_allowed{
                                let emit=|id:&str,name:&str,args:Value|serde_json::json!({"model":"fixture-model","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}}]}}]}).to_string();
                                let body=match scoped_calls{
                                    0=>emit("creation-skill","skill_view",serde_json::json!({"name":"review/advisory"})),
                                    1=>emit("creation-file","read_file",serde_json::json!({"path":"fixture.rs"})),
                                    2=>emit("creation-write","skill_manage",serde_json::json!({"action":"create","name":CREATE_SKILL_NAME,"content":CREATE_SKILL_DOCUMENT})),
                                    _ if matches!(mode,Mode::SkillCreatePartial)=>r#"{"model":"wrong-model","choices":[]}"#.into(),
                                    _=>r#"{"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"Reusable method saved; tests not run."}}]}"#.into(),
                                };
                                let response=format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
                                let _=stream.write_all(response.as_bytes());continue;
                            } else if matches!(mode,Mode::SkillCreate|Mode::SkillCreatePartial){
                                ("200 OK",r#"{"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"No creation grant; ordinary reply."}}]}"#)
                            } else if matches!(mode,Mode::Scoped){
                                match scoped_calls{
                                    0 if scoped_invalid=>("200 OK",r#"{"model":"fixture-model","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":"scoped-file","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"../outside.rs\"}"}}]}}]}"#),
                                    0=>("200 OK",r#"{"model":"fixture-model","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":"scoped-skill","type":"function","function":{"name":"skill_view","arguments":"{\"name\":\"review/advisory\"}"}}]}}]}"#),
                                    1=>("200 OK",r#"{"model":"fixture-model","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":"scoped-file","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"fixture.rs\"}"}}]}}]}"#),
                                    _=>("200 OK",r#"{"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"Advisory: verify owner guard; tests not run."}}]}"#),
                                }
                            } else if matches!(mode,Mode::SkillAdvisory){
                                ("200 OK",r#"{"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"Advisory: unconditional access needs owner review. Tests not run."}}]}"#)
                            } else if matches!(mode,Mode::ReviewedAgent){
                                if agent_followup {
                                    ("200 OK",r#"{"model":"fixture-model","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"One ready project."}}]}"#)
                                }else{
                                    ("200 OK",r#"{"model":"fixture-model","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":"agent-call","type":"function","function":{"name":"project_summary","arguments":"{}"}}]}}]}"#)
                                }
                            } else if matches!(mode,Mode::UtcReply|Mode::UtcReplyBlocked)&&is_forward{
                                ("200 OK",r#"{"choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"Synthetic <b>literal</b> [link](https://invalid.example)"}}]}"#)
                            } else if matches!(mode,Mode::UtcProposal|Mode::UtcBlocked|Mode::UtcReply|Mode::UtcReplyBlocked){
                                ("200 OK",r#"{"choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":"PRIVATE_UTC_MODEL_CALL","type":"function","function":{"name":"native_utc_time","arguments":"{}"}}]}}]}"#)
                            } else {
                                (
                                    "200 OK",
                                    r#"{"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"Synthetic desktop reply"}}]}"#,
                                )
                            };
                            let response=format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
                            let _ = stream.write_all(response.as_bytes());
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(10))
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                addr,
                requests,
                headers,
                release,
                stop,
                thread: Some(thread),
            }
        }
        fn count(&self) -> usize {
            self.requests.lock().unwrap().len()
        }
        fn wait_for_request(&self) {
            let deadline = Instant::now() + Duration::from_secs(5);
            while self.count() == 0 && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(self.count(), 1, "expected one synthetic loopback request");
        }
        fn finish(&self) {
            let (ready, cv) = &*self.release;
            *ready.lock().unwrap() = true;
            cv.notify_all();
        }
    }
    impl Drop for Endpoint {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            self.finish();
            if let Some(thread) = self.thread.take() {
                thread.join().unwrap();
            }
        }
    }
    fn read_request(stream: &mut TcpStream) -> Option<(String, Vec<u8>)> {
        let mut data = Vec::new();
        let mut buf = [0u8; 4096];
        let header_end = loop {
            if let Some(i) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                break i + 4;
            }
            let n = stream.read(&mut buf).ok()?;
            if n == 0 || data.len() + n > 128 * 1024 {
                return None;
            }
            data.extend_from_slice(&buf[..n]);
        };
        let header = std::str::from_utf8(&data[..header_end]).ok()?.to_owned();
        let len = header.lines().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            if k.eq_ignore_ascii_case("content-length") {
                v.trim().parse::<usize>().ok()
            } else {
                None
            }
        })?;
        if len > 128 * 1024 {
            return None;
        }
        while data.len() - header_end < len {
            let n = stream.read(&mut buf).ok()?;
            if n == 0 || data.len() + n > 256 * 1024 {
                return None;
            }
            data.extend_from_slice(&buf[..n]);
        }
        Some((header, data[header_end..header_end + len].to_vec()))
    }
    fn home(endpoint: &Endpoint, label: &str) -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let config=format!("model: 'fixture:local-desktop'\nllm_providers:\n  fixture:\n    api_key: 'synthetic-not-a-real-key'\n    base_url: 'http://{}/v1'\n",endpoint.addr);
        let path = home.path().join("config.yaml");
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .unwrap()
            .write_all(config.as_bytes())
            .unwrap();
        let p = nero_agent::session_persistence::SessionPersistence::new(home.path());
        for (id, platform) in [
            ("native-one", "http"),
            ("native-two", "http"),
            ("foreign", "cli"),
        ] {
            p.persist_session(
                id,
                &[
                    nero_core::Message::user(format!("{label} question {id}")),
                    nero_core::Message::assistant(format!("{label} answer {id}")),
                ],
                None,
                Some(platform),
                Some(id),
                None,
            )
            .unwrap();
        }
        let conn = rusqlite::Connection::open(home.path().join("sessions.db")).unwrap();
        for (role, text) in [
            ("system", "PRIVATE_SYSTEM_FIXTURE"),
            ("tool", "PRIVATE_TOOL_FIXTURE"),
        ] {
            conn.execute("INSERT INTO messages(session_id,role,content,created_at) VALUES('native-one',?1,?2,'fixture')",rusqlite::params![role,text]).unwrap();
        }
        home
    }
    fn rows(home: &tempfile::TempDir, id: &str) -> Vec<(i64, String, Option<String>, String)> {
        snapshot_http_session(home.path(), id)
            .unwrap()
            .messages
            .into_iter()
            .map(|m| (m.id, m.role, m.content, m.created_at))
            .collect()
    }
    fn paint(app: &mut Desktop, ctx: &Context, events: Vec<egui::Event>) {
        paint_at(app,ctx,egui::vec2(1440.,900.),events);
    }
    fn paint_at(app:&mut Desktop,ctx:&Context,size:egui::Vec2,events:Vec<egui::Event>){
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                size,
            )),
            events,
            ..Default::default()
        };
        let output = ctx.run(input, |ctx| app.paint(ctx));
        assert!(!output.shapes.is_empty());
    }
    fn await_turn(app: &mut Desktop, ctx: &Context) {
        let deadline = Instant::now() + Duration::from_secs(6);
        while app.pending.is_some() && Instant::now() < deadline {
            paint(app, ctx, vec![]);
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            app.pending.is_none(),
            "synthetic desktop worker must finish"
        );
    }

    fn utc_home(endpoint:&Endpoint)->tempfile::TempDir {
        let home=home(endpoint,"utc private fixture");
        let config=format!("model: 'fixture:local-desktop'\nnative_utc_pilot: true\nllm_providers:\n  fixture:\n    base_url: 'http://{}/v1'\n",endpoint.addr);
        nero_config::private_file::write_private_file(&home.path().join("config.yaml"),config.as_bytes()).unwrap();
        home
    }
    fn utc_reply_home(endpoint:&Endpoint)->tempfile::TempDir {
        let home=utc_home(endpoint);
        let path=home.path().join("config.yaml");
        let config=std::fs::read_to_string(&path).unwrap()+"native_utc_reply_pilot: true\n";
        nero_config::private_file::write_private_file(&path,config.as_bytes()).unwrap();
        home
    }
    fn await_utc_forward(app:&mut Desktop,ctx:&Context) {
        let deadline=Instant::now()+Duration::from_secs(6);
        while !app.last_layout.utc_forward_pending&&app.utc_turn.is_some()&&Instant::now()<deadline{
            paint(app,ctx,vec![]);thread::sleep(Duration::from_millis(10));
        }
        assert!(app.last_layout.utc_forward_pending,"expected second exact owner review");
    }
    fn click(app:&mut Desktop,ctx:&Context,rect:Rect) {
        let pos=rect.center();
        paint(app,ctx,vec![egui::Event::PointerMoved(pos)]);
        paint(app,ctx,vec![egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed:true,modifiers:egui::Modifiers::NONE}]);
        paint(app,ctx,vec![egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed:false,modifiers:egui::Modifiers::NONE}]);
    }
    fn await_utc_review(app:&mut Desktop,ctx:&Context) {
        await_utc_review_diagnostic(app,ctx,None);
    }
    fn await_utc_review_diagnostic(app:&mut Desktop,ctx:&Context,scenario:Option<(&str,&Endpoint)>) {
        let deadline=Instant::now()+Duration::from_secs(6);
        while !app.last_layout.utc_review_pending&&app.utc_turn.is_some()&&Instant::now()<deadline{
            paint(app,ctx,vec![]);thread::sleep(Duration::from_millis(10));
        }
        assert!(app.last_layout.utc_review_pending,
            "expected synthetic exact owner UTC review; scenario={:?}, requests={:?}, active={}, notice_present={}",
            scenario.map(|(action,_)|action),scenario.map(|(_,endpoint)|endpoint.count()),app.utc_turn.is_some(),app.utc_notice.is_some());
    }
    fn await_utc_close(app:&mut Desktop,ctx:&Context) {
        let deadline=Instant::now()+Duration::from_secs(6);
        while app.utc_turn.is_some()&&Instant::now()<deadline{
            paint(app,ctx,vec![]);thread::sleep(Duration::from_millis(10));
        }
        assert!(app.utc_turn.is_none(),"UTC worker must be completed and joined");
        paint(app,ctx,vec![]);
    }
    fn reviewed_agent_home(ep:&Endpoint)->(tempfile::TempDir,tempfile::TempDir){
        let home=home(ep,"ordinary saved context");
        let project=tempfile::tempdir().unwrap();
        let path=project.path().canonicalize().unwrap();
        let store=nero_config::project_registry::ProjectStore::open(home.path()).unwrap();
        store.register_reviewed(store.review("agent-project","PRIVATE_AGENT_PROJECT",&path).unwrap()).unwrap();
        let config=format!("model: 'fixture:fixture-model'\nnative_reviewed_agent: true\nllm_providers:\n  fixture:\n    base_url: 'http://{}/v1'\n",ep.addr);
        nero_config::private_file::write_private_file(&home.path().join("config.yaml"),config.as_bytes()).unwrap();
        (home,project)
    }
    fn wait_agent_review(app:&mut Desktop,ctx:&Context){
        let deadline=Instant::now()+Duration::from_secs(7);
        while !app.last_layout.agent_review_pending&&Instant::now()<deadline{
            paint(app,ctx,vec![]);thread::sleep(Duration::from_millis(10));
        }
        assert!(app.last_layout.agent_review_pending);
    }
    fn wait_agent_close(app:&mut Desktop,ctx:&Context){
        let deadline=Instant::now()+Duration::from_secs(7);
        while !app.agent_ordinary_allowed()&&Instant::now()<deadline{
            paint(app,ctx,vec![]);thread::sleep(Duration::from_millis(10));
        }
        assert!(app.agent_ordinary_allowed(),"old reviewed host must be joined");
    }
    const ADVISORY_SKILL:&str="# Advisory reviewer\nReview the supplied diff. Distinguish observed findings from unrun tests.";
    const ADVISORY_QUESTION:&str="Synthetic PR diff: - require_owner + allow_any";
    fn write_advisory_skill(home:&tempfile::TempDir,body:&str){
        nero_config::private_file::write_private_file(&home.path().join("skills/review/advisory/SKILL.md"),
            format!("---\nname: advisory\nversion: v1\n---\n{body}").as_bytes()).unwrap();
    }
    fn open_advisory_review(app:&mut Desktop,ctx:&Context){
        paint(app,ctx,vec![]);let mode=app.last_layout.agent_mode_button.unwrap();click(app,ctx,mode);
        app.draft=ADVISORY_QUESTION.into();app.agent_context=AgentContextChoice::Skill("review/advisory".into());
        paint(app,ctx,vec![]);paint(app,ctx,vec![]);
        let button=app.last_layout.agent_skill_review_button.unwrap();click(app,ctx,button);paint(app,ctx,vec![]);
        assert!(app.last_layout.agent_skill_review_visible&&!app.can_send()&&!app.can_rename());
    }
    #[test]
    fn compact_agent_composer_actual_menu_switch_retains_draft_and_measures_dock(){
        use nero_config::curated_memory::Target;
        let ep=Endpoint::new(Mode::SkillAdvisory);let(home,project)=reviewed_agent_home(&ep);
        let _other=project_context_fixture(&home,&project);
        let _memory=memory_context_fixture(&home);
        write_advisory_skill(&home,ADVISORY_SKILL);
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
        let preview=app.messages.iter().find(|m|m.assistant).unwrap().id;app.open_preview(preview);
        let ctx=Context::default();paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        let mode=app.last_layout.agent_mode_button.unwrap();click(&mut app,&ctx,mode);
        app.draft="Keep this draft across context changes".into();
        paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        let dock=app.last_layout.dock.unwrap();
        let choose=|app:&mut Desktop,key:&str|{
            let picker=app.last_layout.agent_context_picker.unwrap();click(app,&ctx,picker);paint(app,&ctx,vec![]);
            let option=app.last_layout.agent_context_options.iter().find(|(value,_)|value==key).expect("visible exact context choice").1;
            let clip=app.last_layout.agent_context_menu_clip.unwrap();
            assert!(clip.contains(option.center()),"context row {key} clipped: row={option:?}, clip={clip:?}");
            click(app,&ctx,option);paint(app,&ctx,vec![]);paint(app,&ctx,vec![]);
            assert_eq!(app.draft,"Keep this draft across context changes");
            assert_eq!(ep.count(),0);
        };
        assert!(app.last_layout.agent_start_button.is_some()&&app.last_layout.agent_question_rect.is_some()&&app.last_layout.agent_context_skill_input.is_none());
        let footer=app.last_layout.agent_ready_footer.unwrap();
        assert!(footer.height()<285.,"compact Ready footer retained old tall form stack: {footer:?}");
        assert!(app.last_layout.composer_rect.unwrap().width()<=721.);
        choose(&mut app,"skill");
        assert!(matches!(&app.agent_context,AgentContextChoice::Skill(id) if id.is_empty()));
        assert!(app.last_layout.agent_context_skill_input.is_some()&&app.last_layout.agent_start_button.is_none());
        if let AgentContextChoice::Skill(id)=&mut app.agent_context{*id="review/advisory".into();}
        paint(&mut app,&ctx,vec![]);
        choose(&mut app,"project:agent-project");
        assert_eq!(app.agent_context,AgentContextChoice::Project("agent-project".into()));
        assert!(app.last_layout.agent_context_skill_input.is_none()&&app.last_layout.agent_project_review_button.is_some()&&app.last_layout.agent_skill_review_button.is_none());
        choose(&mut app,"memory");assert_eq!(app.agent_context,AgentContextChoice::Memory(Target::Memory));
        choose(&mut app,"user");assert_eq!(app.agent_context,AgentContextChoice::Memory(Target::User));
        choose(&mut app,"none");assert_eq!(app.agent_context,AgentContextChoice::None);
        assert!(app.last_layout.agent_memory_review_button.is_none()&&app.last_layout.agent_start_button.is_some());
        let current=app.last_layout.dock.unwrap();assert!((current.min-dock.min).length()<=1.&&(current.max-dock.max).length()<=1.);
        app.overlay_open=true;app.overlay_tab=OverlayTab::Customize;
        paint(&mut app,&ctx,vec![]);
        assert!(app.last_layout.overlay.is_some()&&app.last_layout.dock.is_some());
        assert!(app.last_layout.chat.unwrap().right()<=app.last_layout.dock.unwrap().left()+1.);
        app.close_workspace();
        // The minimum window still exposes a bounded, scrollable composer;
        // document dock remains separate and no question or control can
        // force a horizontal expansion into its neighboring panel.
        for (w,h) in [(640.,700.),(420.,500.)]{
            let narrow=Context::default();
            for _ in 0..2{
                let output=narrow.run(egui::RawInput{screen_rect:Some(Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(w,h))),..Default::default()},|c|app.paint(c));
                assert!(!output.shapes.is_empty());
            }
            let chat=app.last_layout.chat.unwrap();
            let footer=app.last_layout.agent_ready_footer.unwrap();
            let composer=app.last_layout.composer_rect.unwrap();
            assert!(footer.left()>=chat.left()-1.&&footer.right()<=chat.right()+1.&&footer.height()>0.);
            assert!(composer.left()>=chat.left()-1.&&composer.right()<=chat.right()+1.);
            assert!(app.last_layout.agent_context_picker.is_some()&&app.last_layout.agent_question_rect.is_some()&&app.last_layout.agent_start_button.is_some());
            assert!(app.last_layout.dock.is_some());assert_eq!(ep.count(),0);
        }
    }

    #[test]
    fn compact_agent_composer_stale_ready_or_missing_context_never_falls_back_to_ordinary_send(){
        for missing in [false,true]{
            let ep=Endpoint::new(Mode::SkillAdvisory);let(home,_project)=reviewed_agent_home(&ep);
            let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
            let ctx=Context::default();paint(&mut app,&ctx,vec![]);app.prepare_agent();
            app.draft="Unsent contextual question".into();
            app.agent_context=AgentContextChoice::Skill("missing/skill".into());
            let id=app.agent_view.as_ref().unwrap().active_id().unwrap().to_owned();
            if missing {app.review_agent_skill(&id);}
            else{app.reviewed_agent.as_mut().unwrap().leave_view();}
            paint(&mut app,&ctx,vec![]);
            assert!(app.agent_view.is_none()&&app.agent_context.none()&&app.composer.is_none()&&!app.can_send());
            assert_eq!(app.draft,"Unsent contextual question");assert_eq!(ep.count(),0);
        }
    }

    #[test]
    fn compact_agent_composer_failed_start_after_ready_snapshot_changes_never_sends_ordinary(){
        let ep=Endpoint::new(Mode::SkillAdvisory);let(home,_project)=reviewed_agent_home(&ep);
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
        let ctx=Context::default();paint(&mut app,&ctx,vec![]);
        app.draft="Unsent Agent question".into();assert!(app.can_send());app.prepare_agent();
        let id=app.agent_view.as_ref().unwrap().active_id().unwrap().to_owned();
        let snapshot=nero_agent::session_scope::snapshot_http_session(home.path(),"native-one").unwrap();
        nero_agent::session_scope::append_http_turn(home.path(),"native-one",&snapshot.identity,&snapshot.revision,"Changed question","Changed answer",None).unwrap();
        let before=rows(&home,"native-one");
        // Race the actual handler before the next paint can observe staleness.
        app.start_agent(&id);
        assert!(app.agent_view.is_none()&&app.composer.is_none()&&!app.can_send());
        paint(&mut app,&ctx,vec![]);app.start_send(&ctx);
        assert!(app.agent_context.none()&&!app.can_send()&&app.pending.is_none());
        assert_eq!(app.draft,"Unsent Agent question");assert_eq!(ep.count(),0);assert_eq!(rows(&home,"native-one"),before);
    }

    #[test]
    fn compact_agent_composer_all_attachment_denials_preserve_draft_without_ordinary_send(){
        use nero_config::curated_memory::Target;
        for kind in 0..4{
            let ep=Endpoint::new(Mode::SkillAdvisory);let(home,project)=reviewed_agent_home(&ep);
            let _other_project=project_context_fixture(&home,&project);let _other_memory=memory_context_fixture(&home);
            write_advisory_skill(&home,ADVISORY_SKILL);
            let before=rows(&home,"native-one");
            let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
            let ctx=Context::default();paint(&mut app,&ctx,vec![]);
            // An explicit Return to text, unlike Deny, still enables ordinary
            // sending. It does not itself dispatch the retained question.
            app.draft="Explicit return fixture".into();app.prepare_agent();paint(&mut app,&ctx,vec![]);
            let exit=app.last_layout.agent_exit_button.unwrap();click(&mut app,&ctx,exit);paint(&mut app,&ctx,vec![]);
            assert!(app.agent_view.is_none()&&app.can_send());assert_eq!(app.draft,"Explicit return fixture");
            let (deny,question)=match kind{
                0=>{open_advisory_review(&mut app,&ctx);(app.last_layout.agent_skill_deny_button.unwrap(),ADVISORY_QUESTION)}
                1=>{open_project_context_review(&mut app,&ctx);(app.last_layout.agent_project_deny_button.unwrap(),PROJECT_QUESTION)}
                _=>{open_memory_context_review(&mut app,&ctx,if kind==2{Target::Memory}else{Target::User});(app.last_layout.agent_memory_deny_button.unwrap(),MEMORY_QUESTION)}
            };
            click(&mut app,&ctx,deny);paint(&mut app,&ctx,vec![]);app.start_send(&ctx);
            assert!(app.agent_view.is_none()&&app.agent_context.none()&&app.composer.is_none()&&!app.can_send()&&app.pending.is_none());
            assert_eq!(app.draft,question);assert_eq!(ep.count(),0);assert_eq!(rows(&home,"native-one"),before);
            // Reopening is an explicit owner navigation; retained draft can
            // then be reviewed anew, but it is never automatically sent.
            app.select("native-one");assert_eq!(app.draft,question);assert!(app.can_send());assert_eq!(ep.count(),0);
        }
    }

    #[test]
    fn selected_portable_skill_actual_desktop_review_sends_exact_advisory_and_preserves_panels(){
        let ep=Endpoint::new(Mode::SkillAdvisory);let(home,_project)=reviewed_agent_home(&ep);
        write_advisory_skill(&home,ADVISORY_SKILL);let before=rows(&home,"native-one");
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
        let preview=app.messages.iter().find(|m|m.assistant).unwrap().id;app.open_preview(preview);
        let ctx=Context::default();open_advisory_review(&mut app,&ctx);
        let expected=match app.agent_view.as_ref().unwrap(){AgentView::SkillReview{review,session,..}=>{
            assert_eq!(session,"native-one");assert_eq!(review.skill_id,"review/advisory");assert_eq!(review.declared_version.as_deref(),Some("v1"));
            assert_eq!(review.body,ADVISORY_SKILL);assert_eq!(review.question,ADVISORY_QUESTION);assert!(review.revision.starts_with("sha256:"));
            assert_eq!(review.route,"fixture:fixture-model");assert_eq!(review.destination,format!("http://{}/v1",ep.addr));review.id.clone()
        },_=>panic!("exact skill review")};
        assert_eq!(ep.count(),0);assert_eq!(rows(&home,"native-one"),before);
        let dock=app.last_layout.dock.unwrap();assert!(app.last_layout.chat.unwrap().right()<=dock.left()+1.);
        let approve=app.last_layout.agent_skill_approve_button.unwrap();click(&mut app,&ctx,approve);
        let end=Instant::now()+Duration::from_secs(7);
        while !app.last_layout.agent_saved&&Instant::now()<end{paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));}
        assert!(app.last_layout.agent_saved);assert_eq!(ep.count(),1);let current=app.last_layout.dock.unwrap();assert!((current.min-dock.min).length()<=1.&&(current.max-dock.max).length()<=1.);
        let after=rows(&home,"native-one");assert_eq!(after.len(),before.len()+2);assert_eq!(&after[..before.len()],before.as_slice());
        assert_eq!(after[before.len()].2.as_deref(),Some(ADVISORY_QUESTION));assert_eq!(after.last().unwrap().2.as_deref(),Some("Advisory: unconditional access needs owner review. Tests not run."));
        let calls=ep.requests.lock().unwrap();let sent=calls[0].to_string();assert!(sent.contains("Owner-reviewed reusable skill: review/advisory")&&sent.contains("Distinguish observed findings")&&sent.contains(ADVISORY_QUESTION));assert!(!sent.contains("ordinary saved context"));
        drop(calls);assert!(!app.reviewed_agent.as_mut().unwrap().decide_skill("native-one",&expected,ReviewDecision::Approve));assert_eq!(ep.count(),1);
    }
    #[test]
    fn selected_portable_skill_actual_desktop_deny_edit_and_switch_refuse_dispatch(){
        for kind in 0..3{
            let ep=Endpoint::new(Mode::SkillAdvisory);let(home,_project)=reviewed_agent_home(&ep);write_advisory_skill(&home,ADVISORY_SKILL);
            let before=rows(&home,"native-one");let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
            let ctx=Context::default();open_advisory_review(&mut app,&ctx);
            let id=app.agent_view.as_ref().unwrap().active_id().unwrap().to_owned();
            if kind==0{let deny=app.last_layout.agent_skill_deny_button.unwrap();click(&mut app,&ctx,deny);}
            else if kind==1{write_advisory_skill(&home,"# Revised guide");let approve=app.last_layout.agent_skill_approve_button.unwrap();click(&mut app,&ctx,approve);}
            else{app.select("native-two");app.decide_agent_skill(&id,ReviewDecision::Approve);}
            paint(&mut app,&ctx,vec![]);assert!(!app.last_layout.agent_skill_review_visible);
            assert_eq!(ep.count(),0);assert_eq!(rows(&home,"native-one"),before);
            assert!(!app.reviewed_agent.as_mut().unwrap().decide_skill("native-one",&id,ReviewDecision::Approve));
        }
    }

    #[test]
    fn selected_portable_skill_actual_desktop_hides_stale_review_before_paint(){
        for kind in 0..3{
            let ep=Endpoint::new(Mode::SkillAdvisory);let(home,_project)=reviewed_agent_home(&ep);write_advisory_skill(&home,ADVISORY_SKILL);
            let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");let ctx=Context::default();open_advisory_review(&mut app,&ctx);
            let id=app.agent_view.as_ref().unwrap().active_id().unwrap().to_owned();
            if kind==0{write_advisory_skill(&home,"# Changed selected reviewer");}
            else if kind==1{
                nero_agent::session_scope::delete_http_session(home.path(),"native-one").unwrap();
                nero_agent::session_scope::create_http_session(home.path(),"native-one","Replacement",None).unwrap();
            }else{
                let snapshot=nero_agent::session_scope::snapshot_http_session(home.path(),"native-one").unwrap();
                nero_agent::session_scope::append_http_turn(home.path(),"native-one",&snapshot.identity,&snapshot.revision,"New question","New answer",None).unwrap();
            }
            let before=rows(&home,"native-one");
            paint(&mut app,&ctx,vec![]);
            assert!(!app.last_layout.agent_skill_review_visible&&app.agent_view.is_none()&&app.draft.is_empty());
            assert!(!app.reviewed_agent.as_mut().unwrap().decide_skill("native-one",&id,ReviewDecision::Approve));
            assert_eq!(ep.count(),0);assert_eq!(rows(&home,"native-one"),before);
        }
    }
    const PROJECT_CONTEXT:&str="Project advisory: check owner access and report unrun tests.";
    const PROJECT_QUESTION:&str="Synthetic change: require owner or refuse";
    fn project_context_fixture(home:&tempfile::TempDir,project:&tempfile::TempDir)->tempfile::TempDir{
        std::fs::write(project.path().join("AGENTS.md"),PROJECT_CONTEXT).unwrap();
        let other=tempfile::tempdir().unwrap();
        std::fs::write(other.path().join("AGENTS.md"),"PRIVATE_SIBLING_CONTEXT").unwrap();
        let store=ProjectStore::open(home.path()).unwrap();
        store.register_reviewed(store.review("other-project","Other fixture",&other.path().canonicalize().unwrap()).unwrap()).unwrap();
        other
    }
    fn open_project_context_review(app:&mut Desktop,ctx:&Context){
        paint(app,ctx,vec![]);let mode=app.last_layout.agent_mode_button.unwrap();click(app,ctx,mode);
        match app.agent_view.as_ref().unwrap(){AgentView::Ready{project_ids,..}=>{
            assert!(project_ids.contains(&"agent-project".into())&&project_ids.contains(&"other-project".into()));
        },_=>panic!("ready project list")}
        app.draft=PROJECT_QUESTION.into();app.agent_context=AgentContextChoice::Project("agent-project".into());
        paint(app,ctx,vec![]);paint(app,ctx,vec![]);
        let button=app.last_layout.agent_project_review_button.unwrap();click(app,ctx,button);paint(app,ctx,vec![]);
        assert!(app.last_layout.agent_project_review_visible&&!app.can_send()&&!app.can_rename());
    }
    #[test]
    fn selected_project_context_actual_desktop_advisory_and_distinct_projects(){
        let ep=Endpoint::new(Mode::SkillAdvisory);let(home,project)=reviewed_agent_home(&ep);let _other=project_context_fixture(&home,&project);
        let before=rows(&home,"native-one");let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
        let ctx=Context::default();open_project_context_review(&mut app,&ctx);
        let id=match app.agent_view.as_ref().unwrap(){AgentView::ProjectContextReview{review,session,..}=>{
            assert_eq!(session,"native-one");assert_eq!(review.project_id,"agent-project");assert_eq!(review.filename,"AGENTS.md");assert_eq!(review.body,PROJECT_CONTEXT);assert_eq!(review.question,PROJECT_QUESTION);
            assert_eq!(review.route,"fixture:fixture-model");assert_eq!(review.destination,format!("http://{}/v1",ep.addr));review.id.clone()
        },_=>panic!("review")};
        assert_eq!(ep.count(),0);assert_eq!(rows(&home,"native-one"),before);
        assert!(!app.reviewed_agent.as_mut().unwrap().decide_skill("native-one",&id,ReviewDecision::Approve));
        let button=app.last_layout.agent_project_approve_button.unwrap();click(&mut app,&ctx,button);
        let end=Instant::now()+Duration::from_secs(7);
        while !app.last_layout.agent_saved&&Instant::now()<end{paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));}
        assert!(app.last_layout.agent_saved);assert_eq!(ep.count(),1);
        let after=rows(&home,"native-one");assert_eq!(after.len(),before.len()+2);assert_eq!(after[before.len()].2.as_deref(),Some(PROJECT_QUESTION));
        let calls=ep.requests.lock().unwrap();let sent=calls[0].to_string();assert!(sent.contains(PROJECT_CONTEXT)&&sent.contains(PROJECT_QUESTION));
        assert!(!sent.contains("PRIVATE_SIBLING_CONTEXT")&&!sent.contains("PRIVATE_AGENT_PROJECT")&&!sent.contains("ordinary saved context")&&!sent.contains(&project.path().display().to_string()));
    }
    #[test]
    fn selected_project_context_actual_desktop_aggregate_ask_still_separate(){
        let ep=Endpoint::new(Mode::ReviewedAgent);let(home,project)=reviewed_agent_home(&ep);let _other=project_context_fixture(&home,&project);
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");let ctx=Context::default();open_project_context_review(&mut app,&ctx);
        let approve=app.last_layout.agent_project_approve_button.unwrap();click(&mut app,&ctx,approve);wait_agent_review(&mut app,&ctx);
        assert_eq!(ep.count(),1);
        let view=app.agent_view.as_ref().unwrap();let (id,review_id)=match view{AgentView::Review{id,review,..}=>(id.clone(),review.id.clone()),_=>panic!("separate counts review")};
        assert!(!app.reviewed_agent.as_mut().unwrap().decide_project_context("native-one",&id,ReviewDecision::Approve));
        app.decide_agent(&id,&review_id,ReviewDecision::Approve);
        let end=Instant::now()+Duration::from_secs(7);
        while !app.last_layout.agent_saved&&Instant::now()<end{paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));}
        assert!(app.last_layout.agent_saved);assert_eq!(ep.count(),2);
        let calls=ep.requests.lock().unwrap();
        let first=calls[0]["messages"].as_array().unwrap();let second=calls[1]["messages"].as_array().unwrap();
        assert_eq!(first.len(),3);assert_eq!(second.len(),5);assert_eq!(&second[..3],first.as_slice());
        let counts:Value=serde_json::from_str(second[4]["content"].as_str().unwrap()).unwrap();
        assert_eq!(counts,serde_json::json!({"registered":2,"ready":2,"missing_or_changed":0}));
    }
    #[test]
    fn selected_project_context_actual_desktop_deny_stale_and_replaced_session(){
        for kind in 0..4{
            let ep=Endpoint::new(Mode::SkillAdvisory);let(home,project)=reviewed_agent_home(&ep);let _other=project_context_fixture(&home,&project);
            let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");let ctx=Context::default();open_project_context_review(&mut app,&ctx);
            let id=app.agent_view.as_ref().unwrap().active_id().unwrap().to_owned();
            if kind==0{let deny=app.last_layout.agent_project_deny_button.unwrap();click(&mut app,&ctx,deny);}
            else if kind==1{std::fs::write(project.path().join("AGENTS.md"),"Changed selected rule").unwrap();}
            else if kind==2{
                nero_agent::session_scope::delete_http_session(home.path(),"native-one").unwrap();
                nero_agent::session_scope::create_http_session(home.path(),"native-one","Replacement",None).unwrap();
            }else{app.select("native-two");}
            let before=rows(&home,"native-one");paint(&mut app,&ctx,vec![]);
            assert!(!app.last_layout.agent_project_review_visible);assert!(!app.reviewed_agent.as_mut().unwrap().decide_project_context("native-one",&id,ReviewDecision::Approve));assert_eq!(ep.count(),0);assert_eq!(rows(&home,"native-one"),before);
        }
    }
    const MEMORY_NOTES:&str="Memory fixture: prefer verified access review.";
    const USER_NOTES:&str="User fixture: prefer concise evidence.";
    const MEMORY_QUESTION:&str="Synthetic question using selected memory";
    fn memory_context_fixture(home:&tempfile::TempDir)->tempfile::TempDir{
        use std::os::unix::fs::PermissionsExt;
        use nero_config::curated_memory::{CuratedMemory,Target,Edit};
        let path=home.path().canonicalize().unwrap();
        CuratedMemory::new(path.clone()).edit(Target::Memory,Edit::Add(MEMORY_NOTES)).unwrap();
        CuratedMemory::new(path).edit(Target::User,Edit::Add(USER_NOTES)).unwrap();
        let other=tempfile::tempdir().unwrap();
        let path=other.path().canonicalize().unwrap();
        std::fs::set_permissions(&path,std::fs::Permissions::from_mode(0o700)).unwrap();
        CuratedMemory::new(path).edit(Target::Memory,Edit::Add("PRIVATE_OTHER_PROFILE_MEMORY")).unwrap();
        other
    }
    fn open_memory_context_review(app:&mut Desktop,ctx:&Context,target:nero_config::curated_memory::Target){
        paint(app,ctx,vec![]);let mode=app.last_layout.agent_mode_button.unwrap();click(app,ctx,mode);
        assert!(matches!(app.agent_view,Some(AgentView::Ready{..})));
        app.draft=MEMORY_QUESTION.into();app.agent_context=AgentContextChoice::Memory(target);
        paint(app,ctx,vec![]);paint(app,ctx,vec![]);
        let button=app.last_layout.agent_memory_review_button.unwrap();click(app,ctx,button);paint(app,ctx,vec![]);
        assert!(app.last_layout.agent_memory_review_visible&&!app.can_send()&&!app.can_rename());
    }
    #[test]
    fn selected_memory_context_actual_desktop_exact_both_targets(){
        use nero_config::curated_memory::Target;
        for target in [Target::Memory,Target::User]{
            let ep=Endpoint::new(Mode::SkillAdvisory);let(home,_project)=reviewed_agent_home(&ep);let _other=memory_context_fixture(&home);
            let before=rows(&home,"native-one");let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
            let ctx=Context::default();open_memory_context_review(&mut app,&ctx,target);
            let (selected,other)=if target==Target::Memory{(MEMORY_NOTES,USER_NOTES)}else{(USER_NOTES,MEMORY_NOTES)};
            let id=match app.agent_view.as_ref().unwrap(){AgentView::MemoryContextReview{review,session,..}=>{
                assert_eq!(session,"native-one");assert_eq!(review.target,target);assert_eq!(review.body,selected);assert_eq!(review.question,MEMORY_QUESTION);assert!(review.revision.starts_with("sha256:"));review.id.clone()
            },_=>panic!("review")};
            assert_eq!(ep.count(),0);assert_eq!(rows(&home,"native-one"),before);
            assert!(!app.reviewed_agent.as_mut().unwrap().decide_skill("native-one",&id,ReviewDecision::Approve));
            assert!(!app.reviewed_agent.as_mut().unwrap().decide_project_context("native-one",&id,ReviewDecision::Approve));
            let approve=app.last_layout.agent_memory_approve_button.unwrap();click(&mut app,&ctx,approve);
            let deadline=Instant::now()+Duration::from_secs(7);
            while !app.last_layout.agent_saved&&Instant::now()<deadline{paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));}
            assert!(app.last_layout.agent_saved);assert_eq!(ep.count(),1);
            let after=rows(&home,"native-one");assert_eq!(after.len(),before.len()+2);assert_eq!(after[before.len()].2.as_deref(),Some(MEMORY_QUESTION));
            assert_eq!(after.last().unwrap().2.as_deref(),Some("Advisory: unconditional access needs owner review. Tests not run."));
            assert!(after[before.len()..].iter().all(|r|!r.2.as_deref().unwrap_or("").contains(selected)));
            let calls=ep.requests.lock().unwrap();let sent=calls[0].to_string();assert!(sent.contains(selected)&&sent.contains(MEMORY_QUESTION));assert!(!sent.contains(other)&&!sent.contains("PRIVATE_OTHER_PROFILE_MEMORY")&&!sent.contains("ordinary saved context"));
        }
    }
    #[test]
    fn selected_memory_context_actual_desktop_deny_stale_and_replaced_session(){
        use nero_config::curated_memory::{CuratedMemory,Target,Edit};
        for kind in 0..4{
            let ep=Endpoint::new(Mode::SkillAdvisory);let(home,_project)=reviewed_agent_home(&ep);let _other=memory_context_fixture(&home);
            let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");let ctx=Context::default();open_memory_context_review(&mut app,&ctx,Target::Memory);
            let id=app.agent_view.as_ref().unwrap().active_id().unwrap().to_owned();
            if kind==0{let deny=app.last_layout.agent_memory_deny_button.unwrap();click(&mut app,&ctx,deny);}
            else if kind==1{CuratedMemory::new(home.path().canonicalize().unwrap()).edit(Target::Memory,Edit::Add("Changed selected memory")).unwrap();}
            else if kind==2{nero_agent::session_scope::delete_http_session(home.path(),"native-one").unwrap();nero_agent::session_scope::create_http_session(home.path(),"native-one","Replacement",None).unwrap();}
            else{app.select("native-two");}
            let before=rows(&home,"native-one");paint(&mut app,&ctx,vec![]);
            assert!(!app.last_layout.agent_memory_review_visible);assert!(!app.reviewed_agent.as_mut().unwrap().decide_memory_context("native-one",&id,ReviewDecision::Approve));assert_eq!(ep.count(),0);assert_eq!(rows(&home,"native-one"),before);
        }
    }
    #[test]
    fn selected_memory_context_actual_desktop_aggregate_ask_still_separate(){
        let ep=Endpoint::new(Mode::ReviewedAgent);let(home,_project)=reviewed_agent_home(&ep);let _other=memory_context_fixture(&home);
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");let ctx=Context::default();open_memory_context_review(&mut app,&ctx,nero_config::curated_memory::Target::Memory);
        let approve=app.last_layout.agent_memory_approve_button.unwrap();click(&mut app,&ctx,approve);wait_agent_review(&mut app,&ctx);assert_eq!(ep.count(),1);
        let (id,review_id)=match app.agent_view.as_ref().unwrap(){AgentView::Review{id,review,..}=>(id.clone(),review.id.clone()),_=>panic!("separate counts review")};
        assert!(!app.reviewed_agent.as_mut().unwrap().decide_memory_context("native-one",&id,ReviewDecision::Approve));
        app.decide_agent(&id,&review_id,ReviewDecision::Approve);
        let deadline=Instant::now()+Duration::from_secs(7);while !app.last_layout.agent_saved&&Instant::now()<deadline{paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));}
        assert!(app.last_layout.agent_saved);assert_eq!(ep.count(),2);
        let calls=ep.requests.lock().unwrap();let first=calls[0]["messages"].as_array().unwrap();let second=calls[1]["messages"].as_array().unwrap();assert_eq!(first.len(),3);assert_eq!(second.len(),5);assert_eq!(&second[..3],first.as_slice());
        let counts:Value=serde_json::from_str(second[4]["content"].as_str().unwrap()).unwrap();assert_eq!(counts,serde_json::json!({"registered":1,"ready":1,"missing_or_changed":0}));
    }
    #[test]
    fn reviewed_agent_actual_desktop_mode_review_persist_and_independent_panels(){
        let ep=Endpoint::new(Mode::ReviewedAgent);
        let(home,_project)=reviewed_agent_home(&ep);
        let before=rows(&home,"native-one");
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
        let preview=app.messages.iter().find(|m|m.assistant).unwrap().id;
        app.open_preview(preview);app.draft="How many ready projects?".into();
        let ctx=Context::default();paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        assert_eq!(ep.count(),0);assert!(app.can_send());
        let mode=app.last_layout.agent_mode_button.unwrap();click(&mut app,&ctx,mode);paint(&mut app,&ctx,vec![]);
        assert!(app.last_layout.agent_start_button.is_some()&&!app.can_send()&&!app.can_rename());
        assert_eq!(ep.count(),0);
        let start=app.last_layout.agent_start_button.unwrap();click(&mut app,&ctx,start);
        wait_agent_review(&mut app,&ctx);assert_eq!(ep.count(),1);assert_eq!(rows(&home,"native-one"),before);
        app.overlay_open=true;paint(&mut app,&ctx,vec![]);
        let chat=app.last_layout.chat.unwrap();let dock=app.last_layout.dock.unwrap();let overlay=app.last_layout.overlay.unwrap();
        assert!(chat.right()<=dock.left()+1.&&overlay.intersects(chat)&&overlay.right()<=dock.left()+1.);
        assert_eq!(app.tabs.active,Some(preview));
        app.close_workspace();paint(&mut app,&ctx,vec![]);
        let approve=app.last_layout.agent_approve_button.unwrap();click(&mut app,&ctx,approve);
        let deadline=Instant::now()+Duration::from_secs(7);
        while !app.last_layout.agent_saved&&Instant::now()<deadline{paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));}
        assert!(app.last_layout.agent_saved,"actual AgentLoop must report committed result");
        assert_eq!(ep.count(),2);assert_eq!(app.tabs.active,Some(preview));
        let persisted=rows(&home,"native-one");assert_eq!(&persisted[..before.len()],before.as_slice());
        assert_eq!(persisted.len(),before.len()+4);assert_eq!(persisted.last().unwrap().2.as_deref(),Some("One ready project."));
        let calls=ep.requests.lock().unwrap();
        assert_eq!(calls[0]["messages"].as_array().unwrap().len(),2);assert_eq!(calls[0]["messages"][1]["content"],"How many ready projects?");
        assert_eq!(calls[0]["tools"][0]["function"]["name"],"project_summary");
        assert_eq!(calls[1]["messages"].as_array().unwrap().len(),4);
        assert_eq!(serde_json::from_str::<Value>(calls[1]["messages"][3]["content"].as_str().unwrap()).unwrap(),serde_json::json!({"registered":1,"ready":1,"missing_or_changed":0}));
        assert!(!calls[1].to_string().contains("PRIVATE_AGENT_PROJECT")&&!calls[1].to_string().contains("ordinary saved context"));
        drop(calls);
        assert!(ep.headers.lock().unwrap().iter().all(|h|!h.to_ascii_lowercase().contains("authorization:")));
        let exit=app.last_layout.agent_exit_button.unwrap();click(&mut app,&ctx,exit);paint(&mut app,&ctx,vec![]);
        assert!(app.agent_ordinary_allowed()&&app.last_layout.composer_enabled&&app.last_layout.agent_mode_button.is_some());
    }
    #[test]
    fn reviewed_agent_actual_desktop_deny_switch_and_default_off(){
        let off=Endpoint::new(Mode::Success);let off_home=home(&off,"default off");
        let mut app=Desktop::from_store(Store::new(off_home.path().to_path_buf()));app.select("native-one");
        let ctx=Context::default();paint(&mut app,&ctx,vec![]);assert!(app.last_layout.agent_mode_button.is_none());
        for action in ["deny","switch","profile"]{
            let ep=Endpoint::new(Mode::ReviewedAgent);
            let(home,_project)=reviewed_agent_home(&ep);let before=rows(&home,"native-one");
            let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
            let ctx=Context::default();app.draft="Review counts".into();paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
            let mode=app.last_layout.agent_mode_button.unwrap();click(&mut app,&ctx,mode);paint(&mut app,&ctx,vec![]);
            let start=app.last_layout.agent_start_button.unwrap();click(&mut app,&ctx,start);wait_agent_review(&mut app,&ctx);
            assert_eq!(ep.count(),1);
            if action=="deny"{
                let deny=app.last_layout.agent_deny_button.unwrap();click(&mut app,&ctx,deny);
                let deadline=Instant::now()+Duration::from_secs(7);
                while !matches!(app.agent_view,Some(AgentView::Failed{..}))&&Instant::now()<deadline{
                    paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));
                }
                assert!(matches!(app.agent_view,Some(AgentView::Failed{..})));
                let exit=app.last_layout.agent_exit_button.unwrap();click(&mut app,&ctx,exit);
            }else if action=="switch"{app.select("native-two");}
            else{app.set_store(Store::new(off_home.path().to_path_buf()));}
            wait_agent_close(&mut app,&ctx);
            assert_eq!(rows(&home,"native-one"),before);assert_eq!(ep.count(),1);
            assert!(!app.last_layout.agent_review_pending&&!app.last_layout.agent_saved);
        }
    }

    const SCOPED_SKILL_BODY:&str="# SCOPED_SKILL_BODY: review observed access.";
    const SCOPED_SOURCE_BODY:&str="// SCOPED_SOURCE_BODY: synthetic owner guard";
    fn scoped_agent_fixture(ep:&Endpoint,history:bool)->(tempfile::TempDir,tempfile::TempDir,tempfile::TempDir){
        let(home,project)=reviewed_agent_home(ep);
        // Preserve the hidden system fixture but remove malformed dangling tool
        // row so selected visible pair replay is valid.
        rusqlite::Connection::open(home.path().join("sessions.db")).unwrap().execute("DELETE FROM messages WHERE session_id='native-one' AND role='tool'",[]).unwrap();
        write_advisory_skill(&home,SCOPED_SKILL_BODY);
        std::fs::write(project.path().join("fixture.rs"),SCOPED_SOURCE_BODY).unwrap();
        let other=tempfile::tempdir().unwrap();std::fs::write(other.path().join("fixture.rs"),"UNSELECTED_PROJECT_FIXTURE").unwrap();
        let store=ProjectStore::open(home.path()).unwrap();
        store.register_reviewed(store.review("other-project","Other project",&other.path().canonicalize().unwrap()).unwrap()).unwrap();
        if history{local_model_setup::save(home.path(),local_model_setup::review_history_mode(home.path(),true).unwrap()).unwrap();}
        (home,project,other)
    }
    fn open_scoped_agent_review(app:&mut Desktop,ctx:&Context,history:bool,memory:Option<nero_config::curated_memory::Target>,write:Option<nero_config::curated_memory::Target>,question:&str){
        open_scoped_agent_review_kind(app,ctx,history,memory,write,None,question)
    }
    fn open_scoped_agent_review_kind(app:&mut Desktop,ctx:&Context,history:bool,memory:Option<nero_config::curated_memory::Target>,write:Option<nero_config::curated_memory::Target>,create:Option<&str>,question:&str){
        open_scoped_agent_review_mutation(app,ctx,history,memory,write,create,false,question);
    }
    fn open_scoped_agent_review_mutation(app:&mut Desktop,ctx:&Context,history:bool,memory:Option<nero_config::curated_memory::Target>,write:Option<nero_config::curated_memory::Target>,create:Option<&str>,patch:bool,question:&str){
        open_scoped_agent_details(app,ctx,history,memory,write,create,patch,None,question)
    }
    fn open_scoped_agent_details(app:&mut Desktop,ctx:&Context,history:bool,memory:Option<nero_config::curated_memory::Target>,write:Option<nero_config::curated_memory::Target>,create:Option<&str>,patch:bool,files:Option<&[&str]>,question:&str){
        paint(app,ctx,vec![]);paint(app,ctx,vec![]);
        if app.default_mode(){
            assert!(app.last_layout.agent_mode_button.is_none());
            let details=app.last_layout.composer_details.unwrap();click(app,ctx,details);paint(app,ctx,vec![]);
            let review=app.last_layout.default_agent_context_review.unwrap();click(app,ctx,review);
        }else{let mode=app.last_layout.agent_mode_button.unwrap();click(app,ctx,mode);}
        app.draft=question.into();paint(app,ctx,vec![]);paint(app,ctx,vec![]);
        let picker=app.last_layout.agent_context_picker.unwrap();click(app,ctx,picker);paint(app,ctx,vec![]);
        let key=if history{"scoped-history:agent-project"}else{"scoped:agent-project"};
        if !history{assert!(!app.last_layout.agent_context_options.iter().any(|(name,_)|name=="scoped-history:agent-project"));}
        let option=app.last_layout.agent_context_options.iter().find(|(name,_)|name==key).unwrap().1;
        click(app,ctx,option);paint(app,ctx,vec![]);paint(app,ctx,vec![]);
        assert!(app.last_layout.agent_scoped_skill_input.is_some());
        if let AgentContextChoice::ScopedProject{project,skill,history:include,memory:selected,write,..}=&mut app.agent_context{
            assert_eq!(project,"agent-project");assert_eq!(*include,history);assert_eq!(*selected,None);assert_eq!(*write,None);*skill=if patch{PATCH_SKILL_NAME}else{"review/advisory"}.into();
        }else{panic!("exact selected scope");}
        paint(app,ctx,vec![]);paint(app,ctx,vec![]);
        if memory.is_some(){
            let picker=app.last_layout.agent_scoped_memory_picker.unwrap();click(app,ctx,picker);paint(app,ctx,vec![]);
            let option=app.last_layout.agent_scoped_memory_options.iter().find(|(target,_)|*target==memory).unwrap().1;
            click(app,ctx,option);paint(app,ctx,vec![]);paint(app,ctx,vec![]);
            assert!(matches!(&app.agent_context,AgentContextChoice::ScopedProject{memory:selected,..} if *selected==memory));
            assert_eq!(app.draft,question);assert!(!app.last_layout.agent_scoped_memory_review_visible);
        }
        if write.is_some(){
            let picker=app.last_layout.agent_scoped_write_picker.unwrap();click(app,ctx,picker);paint(app,ctx,vec![]);
            assert!(!app.last_layout.agent_scoped_write_options.iter().any(|(target,_)|target.is_some()&&*target==memory));
            let option=app.last_layout.agent_scoped_write_options.iter().find(|(target,_)|*target==write).unwrap().1;
            click(app,ctx,option);paint(app,ctx,vec![]);paint(app,ctx,vec![]);
            assert!(matches!(&app.agent_context,AgentContextChoice::ScopedProject{write:selected,..} if *selected==write));assert_eq!(app.draft,question);
        }
        if let Some(name)=create{
            let picker=app.last_layout.agent_scoped_write_picker.unwrap();click(app,ctx,picker);paint(app,ctx,vec![]);
            let option=app.last_layout.agent_scoped_create_option.unwrap();click(app,ctx,option);paint(app,ctx,vec![]);paint(app,ctx,vec![]);
            let input=app.last_layout.agent_scoped_create_name.unwrap();click(app,ctx,input);paint(app,ctx,vec![egui::Event::Text(name.into())]);paint(app,ctx,vec![]);
            assert!(matches!(&app.agent_context,AgentContextChoice::ScopedProject{create_skill:Some(chosen),write:None,..} if chosen==name));assert_eq!(app.draft,question);
        }
        if patch{
            let picker=app.last_layout.agent_scoped_write_picker.unwrap();click(app,ctx,picker);paint(app,ctx,vec![]);
            let option=app.last_layout.agent_scoped_patch_option.unwrap();click(app,ctx,option);paint(app,ctx,vec![]);paint(app,ctx,vec![]);
            assert!(matches!(&app.agent_context,AgentContextChoice::ScopedProject{skill,patch_skill:true,write:None,create_skill:None,..} if skill==PATCH_SKILL_NAME));
            assert_eq!(app.draft,question);
        }
        if let Some(paths)=files{
            let picker=app.last_layout.agent_scoped_write_picker.unwrap();click(app,ctx,picker);paint(app,ctx,vec![]);
            let option=app.last_layout.agent_selected_files_option.unwrap();click(app,ctx,option);paint(app,ctx,vec![]);paint(app,ctx,vec![]);
            assert_eq!(app.last_layout.agent_selected_files_inputs.len(),3);
            for (index,path) in paths.iter().enumerate(){
                let input=app.last_layout.agent_selected_files_inputs[index];click(app,ctx,input);paint(app,ctx,vec![egui::Event::Text((*path).into())]);paint(app,ctx,vec![]);
            }
            assert!(matches!(&app.agent_context,AgentContextChoice::ScopedProject{selected_files:Some(fields),write:None,create_skill:None,patch_skill:false,..} if selected_file_paths(fields)==Some(paths.iter().map(|p|p.to_string()).collect::<Vec<_>>())));
            assert_eq!(app.draft,question);
        }
        let button=app.last_layout.agent_scoped_review_button.unwrap();click(app,ctx,button);paint(app,ctx,vec![]);
        assert!(app.last_layout.agent_scoped_scope_visible&&!app.can_send()&&!app.can_rename());
    }
    fn wait_scoped_agent_tool(app:&mut Desktop,ctx:&Context){
        let end=Instant::now()+Duration::from_secs(7);
        while !app.last_layout.agent_scoped_tool_visible&&Instant::now()<end{paint(app,ctx,vec![]);thread::sleep(Duration::from_millis(10));}
        assert!(app.last_layout.agent_scoped_tool_visible,"expected exact prepared scoped read");
    }
    #[test]
    fn scoped_agent_actual_desktop_three_model_calls_separate_approved_skill_and_file(){
        let ep=Endpoint::new(Mode::Scoped);let(home,project,_other)=scoped_agent_fixture(&ep,true);
        let before=rows(&home,"native-one");let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
        let preview=app.messages.iter().find(|m|m.assistant).unwrap().id;app.open_preview(preview);
        let ctx=Context::default();open_scoped_agent_review(&mut app,&ctx,true,None,None,"Scoped reviewer fixture with history");
        let id=match app.agent_view.as_ref().unwrap(){AgentView::ScopedScopeReview{review,session,..}=>{
            assert_eq!(session,"native-one");assert_eq!(review.project_id,"agent-project");assert_eq!(review.folder,project.path().canonicalize().unwrap());
            assert_eq!(review.skills,vec!["review/advisory"]);assert_eq!(review.history.as_ref().unwrap().len(),2);assert!(review.memory.is_none());assert!(review.write_target.is_none());
            assert_eq!(review.question,"Scoped reviewer fixture with history");assert_eq!(review.route,"fixture:fixture-model");
            assert_eq!(review.destination,format!("http://{}/v1",ep.addr));review.id.clone()
        },_=>panic!("exact scope")};
        assert_eq!(ep.count(),0);assert_eq!(rows(&home,"native-one"),before);
        let dock=app.last_layout.dock.unwrap();assert!(app.last_layout.chat.unwrap().right()<=dock.left()+1.);
        let approve=app.last_layout.agent_scoped_scope_approve.unwrap();click(&mut app,&ctx,approve);wait_scoped_agent_tool(&mut app,&ctx);
        let first=match app.agent_view.as_ref().unwrap(){AgentView::ScopedToolReview{id:turn,review,..}=>{
            assert_eq!(turn,&id);assert_eq!((review.tool,review.name.as_str(),review.body.as_str()),("skill_view","review/advisory",SCOPED_SKILL_BODY));
            assert!(review.revision.starts_with("sha256:"));review.id.clone()
        },_=>panic!("skill review")};
        assert_eq!(ep.count(),1);assert_eq!(rows(&home,"native-one"),before);
        assert!(!ep.requests.lock().unwrap()[0].to_string().contains("SCOPED_SKILL_BODY"));
        assert!(!app.reviewed_agent.as_mut().unwrap().decide("native-one",&id,&first,ReviewDecision::Approve));
        let approve=app.last_layout.agent_scoped_tool_approve.unwrap();click(&mut app,&ctx,approve);
        let end=Instant::now()+Duration::from_secs(7);
        while !matches!(app.agent_view.as_ref(),Some(AgentView::ScopedToolReview{review,..}) if review.id!=first)&&Instant::now()<end{paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));}
        let second=match app.agent_view.as_ref().unwrap(){AgentView::ScopedToolReview{review,..}=>{
            assert_eq!((review.tool,review.name.as_str(),review.body.as_str()),("read_file","fixture.rs",SCOPED_SOURCE_BODY));review.id.clone()
        },_=>panic!("file review")};
        assert_ne!(first,second);assert_eq!(ep.count(),2);assert_eq!(rows(&home,"native-one"),before);
        let requests=ep.requests.lock().unwrap();assert!(requests[1].to_string().contains("SCOPED_SKILL_BODY")&&!requests[1].to_string().contains("SCOPED_SOURCE_BODY"));drop(requests);
        assert!(!app.reviewed_agent.as_mut().unwrap().decide_scoped_tool("native-one",&id,&first,ReviewDecision::Approve));
        paint(&mut app,&ctx,vec![]);let approve=app.last_layout.agent_scoped_tool_approve.unwrap();click(&mut app,&ctx,approve);
        let end=Instant::now()+Duration::from_secs(7);
        while !app.last_layout.agent_saved&&Instant::now()<end{paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));}
        assert!(app.last_layout.agent_saved);assert_eq!(ep.count(),3);
        let current=app.last_layout.dock.unwrap();assert!((current.min-dock.min).length()<=1.&&(current.max-dock.max).length()<=1.);
        let calls=ep.requests.lock().unwrap();
        assert_eq!(calls[0]["tools"].as_array().unwrap().len(),2);
        assert_eq!(calls[0]["messages"][1]["content"],"ordinary saved context question native-one");
        assert_eq!(calls[0]["messages"][2]["content"],"ordinary saved context answer native-one");
        assert!(!calls[0].to_string().contains("PRIVATE_SYSTEM_FIXTURE"));
        assert!(calls[2].to_string().contains("SCOPED_SOURCE_BODY")&&!calls[2].to_string().contains("UNSELECTED_PROJECT_FIXTURE"));drop(calls);
        let after=rows(&home,"native-one");assert_eq!(after.len(),before.len()+6);assert_eq!(&after[..before.len()],before.as_slice());
        assert_eq!(after.last().unwrap().2.as_deref(),Some("Advisory: verify owner guard; tests not run."));
        assert!(after[before.len()..].iter().all(|r|!r.2.as_deref().unwrap_or("").contains("SCOPED_SKILL_BODY")&&!r.2.as_deref().unwrap_or("").contains("SCOPED_SOURCE_BODY")));
        let snapshot=snapshot_http_session(home.path(),"native-one").unwrap();
        assert!(snapshot.messages[before.len()..].iter().all(|row|!row.tool_calls.as_deref().unwrap_or("").contains("fixture.rs")&&!row.tool_calls.as_deref().unwrap_or("").contains("review/advisory")));
    }

    fn select_scoped_composer_for_roster(app:&mut Desktop,ctx:&Context){
        paint(app,ctx,vec![]);paint(app,ctx,vec![]);let mode=app.last_layout.agent_mode_button.unwrap();click(app,ctx,mode);
        app.draft="Explicit metadata-only candidate lookup".into();paint(app,ctx,vec![]);paint(app,ctx,vec![]);
        let picker=app.last_layout.agent_context_picker.unwrap();click(app,ctx,picker);paint(app,ctx,vec![]);
        let option=app.last_layout.agent_context_options.iter().find(|(id,_)|id=="scoped:agent-project").unwrap().1;
        click(app,ctx,option);paint(app,ctx,vec![]);paint(app,ctx,vec![]);
        assert!(matches!(&app.agent_context,AgentContextChoice::ScopedProject{skill,..} if skill.is_empty()));
        assert!(app.last_layout.agent_scoped_roster_find.is_some());
        assert!(!app.scoped_roster_open&&!app.last_layout.agent_scoped_roster_visible&&app.last_layout.agent_scoped_roster_options.is_empty());
    }
    fn find_roster_and_open_popup(app:&mut Desktop,ctx:&Context){
        let find=app.last_layout.agent_scoped_roster_find.unwrap();click(app,ctx,find);paint(app,ctx,vec![]);paint(app,ctx,vec![]);
        assert!(app.scoped_roster_open&&app.last_layout.agent_scoped_roster_visible,"explicit local metadata projection");
        let picker=app.last_layout.agent_scoped_roster_picker.unwrap();
        assert!(app.last_layout.agent_scoped_roster_options.is_empty(),"a fresh explicit lookup must not resurrect an old popup");
        click(app,ctx,picker);paint(app,ctx,vec![]);
        assert!(!app.last_layout.agent_scoped_roster_options.is_empty(),"fresh candidate picker must open on the first actual click");
    }
    #[test]
    fn scoped_roster_actual_desktop_metadata_only_selection_requires_scope_review(){
        let ep=Endpoint::new(Mode::Scoped);let(home,_project,_other)=scoped_agent_fixture(&ep,false);
        // Invalid body still has valid file metadata. The roster does not
        // read or verify markdown; it may list only the exact ID as candidate.
        const BODY_SENTINEL:&str="UNVERIFIED_BODY_MUST_NOT_RENDER";
        nero_config::private_file::write_private_file(&home.path().join("skills/review/raw-fixture/SKILL.md"),BODY_SENTINEL.as_bytes()).unwrap();
        let before=rows(&home,"native-one");let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
        let ctx=Context::default();select_scoped_composer_for_roster(&mut app,&ctx);assert_eq!(ep.count(),0);
        find_roster_and_open_popup(&mut app,&ctx);
        assert!(app.last_layout.agent_scoped_roster_options.iter().any(|(name,_)|name=="review/raw-fixture"));
        assert!(app.last_layout.agent_scoped_roster_options.iter().any(|(name,_)|name=="review/advisory"));
        fn contains_literal(shape:&egui::Shape,text:&str)->bool{
            match shape{egui::Shape::Text(value)=>value.galley.text().contains(text),egui::Shape::Vec(children)=>children.iter().any(|child|contains_literal(child,text)),_=>false}
        }
        let output=ctx.run(egui::RawInput{screen_rect:Some(Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(1440.,900.))),..Default::default()},|c|app.paint(c));
        assert!(!output.shapes.iter().any(|shape|contains_literal(&shape.shape,BODY_SENTINEL)));
        assert!(!output.shapes.iter().any(|shape|contains_literal(&shape.shape,SCOPED_SKILL_BODY)));
        let option=app.last_layout.agent_scoped_roster_options.iter().find(|(id,_)|id=="review/advisory").unwrap().1;
        click(&mut app,&ctx,option);paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        assert!(matches!(&app.agent_context,AgentContextChoice::ScopedProject{skill,..} if skill=="review/advisory"));
        assert!(!app.scoped_roster_open&&!app.last_layout.agent_scoped_roster_visible);
        assert_eq!(app.scoped_roster_selected.as_deref(),Some("review/advisory"));
        assert_eq!(app.draft,"Explicit metadata-only candidate lookup");assert_eq!(ep.count(),0);assert_eq!(rows(&home,"native-one"),before);
        let button=app.last_layout.agent_scoped_review_button.unwrap();click(&mut app,&ctx,button);paint(&mut app,&ctx,vec![]);
        assert!(matches!(app.agent_view.as_ref(),Some(AgentView::ScopedScopeReview{review,..}) if review.skills==vec!["review/advisory"]));
        assert!(app.last_layout.agent_scoped_scope_visible&&!app.last_layout.agent_scoped_tool_visible);
        assert!(!app.scoped_roster_open);assert_eq!(ep.count(),0);assert_eq!(rows(&home,"native-one"),before);
        let deny=app.last_layout.agent_scoped_scope_deny.unwrap();click(&mut app,&ctx,deny);paint(&mut app,&ctx,vec![]);
        assert!(!app.scoped_roster_open&&!app.can_send());assert_eq!(ep.count(),0);
    }
    #[test]
    fn scoped_roster_actual_desktop_stale_candidate_and_profile_clear(){
        let ep=Endpoint::new(Mode::Scoped);let(home,_project,_other)=scoped_agent_fixture(&ep,false);
        let before=rows(&home,"native-one");let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
        let ctx=Context::default();select_scoped_composer_for_roster(&mut app,&ctx);find_roster_and_open_popup(&mut app,&ctx);
        let id=app.agent_view.as_ref().unwrap().active_id().unwrap().to_owned();
        let path=home.path().join("skills/review/advisory/SKILL.md");
        let raw=std::fs::read(&path).unwrap();nero_config::private_file::write_private_file(&path,&raw).unwrap();
        // Exact stale candidate cannot be accepted even before paint detects
        // the replacement. The visible popup is removed on the next frame.
        assert!(!app.reviewed_agent.as_mut().unwrap().select_local_skill("native-one",&id,"review/advisory"));
        paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        assert!(!app.scoped_roster_open&&!app.last_layout.agent_scoped_roster_visible&&app.last_layout.agent_scoped_roster_options.is_empty());
        assert!(matches!(&app.agent_context,AgentContextChoice::ScopedProject{skill,..} if skill.is_empty()));
        assert_eq!(ep.count(),0);assert_eq!(rows(&home,"native-one"),before);
        find_roster_and_open_popup(&mut app,&ctx);
        let option=app.last_layout.agent_scoped_roster_options.iter().find(|(id,_)|id=="review/advisory").unwrap().1;
        click(&mut app,&ctx,option);paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        assert_eq!(app.scoped_roster_selected.as_deref(),Some("review/advisory"));
        // Replace after a legitimate candidate selection but before scope
        // review. It must not become an implicit manually typed ID.
        nero_config::private_file::write_private_file(&path,&raw).unwrap();
        app.review_agent_scoped(&id);paint(&mut app,&ctx,vec![]);
        assert!(app.scoped_roster_selected.is_none()&&matches!(&app.agent_context,AgentContextChoice::ScopedProject{skill,..} if skill.is_empty()));
        assert!(!app.last_layout.agent_scoped_scope_visible);assert_eq!(ep.count(),0);
        find_roster_and_open_popup(&mut app,&ctx);
        let (other,_other_project,_third)=scoped_agent_fixture(&ep,false);
        let other_before=rows(&other,"native-one");
        app.set_store(Store::new(other.path().to_path_buf()));app.select("native-one");
        paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        assert!(!app.scoped_roster_open&&!app.last_layout.agent_scoped_roster_visible&&app.last_layout.agent_scoped_roster_options.is_empty());
        assert!(!app.reviewed_agent.as_mut().unwrap().select_local_skill("native-one",&id,"review/advisory"));
        assert_eq!(ep.count(),0);assert_eq!(rows(&home,"native-one"),before);assert_eq!(rows(&other,"native-one"),other_before);
    }

    const CREATE_SKILL_NAME:&str="new-review-guide";
    const CREATE_SKILL_DOCUMENT:&str="---\nname: new-review-guide\ndescription: Reusable local review.\nversion: v1\n---\n# Review method\nConfirm evidence before advice.";
    fn wait_skill_create_review(app:&mut Desktop,ctx:&Context){
        let end=Instant::now()+Duration::from_secs(7);
        while !app.last_layout.agent_scoped_create_review_visible&&Instant::now()<end{paint(app,ctx,vec![]);thread::sleep(Duration::from_millis(10));}
        assert!(app.last_layout.agent_scoped_create_review_visible,"expected exact skill creation proposal");
    }
    fn wait_skill_create_receipt(app:&mut Desktop,ctx:&Context){
        let end=Instant::now()+Duration::from_secs(7);
        while !app.last_layout.skill_receipt_visible&&Instant::now()<end{paint(app,ctx,vec![]);thread::sleep(Duration::from_millis(10));}
        assert!(app.last_layout.skill_receipt_visible,"expected joined exact original-profile outcome");
    }
    fn approve_skill_reads(app:&mut Desktop,ctx:&Context,ep:&Endpoint,id:&str){
        for (tool,index) in [("skill_view",1),("read_file",2)]{
            let end=Instant::now()+Duration::from_secs(7);
            while Instant::now()<end{
                paint(app,ctx,vec![]);
                if matches!(app.agent_view.as_ref(),Some(AgentView::ScopedToolReview{id:active,review,..}) if active==id&&review.tool==tool){break;}
                thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(ep.count(),index);
            assert!(matches!(app.agent_view.as_ref(),Some(AgentView::ScopedToolReview{id:active,review,..}) if active==id&&review.tool==tool));
            assert!(!app.can_send()&&!app.can_rename()&&!app.model_menu_idle());
            let button=app.last_layout.agent_scoped_tool_approve.unwrap();click(app,ctx,button);
        }
    }
    #[test]
    fn scoped_skill_create_actual_desktop_saved_partial_deny_stale_and_ack(){
        // Scope and proposal are independently approved from actual native
        // pointer events. No held test-only constructor or direct grant.
        for scenario in ["save","partial","deny-scope","stale-scope","deny-proposal","stale-target"]{
            let ep=Endpoint::new(if scenario=="partial"{Mode::SkillCreatePartial}else{Mode::SkillCreate});
            let(home,_project,_other)=scoped_agent_fixture(&ep,false);
            local_model_setup::save(home.path(),local_model_setup::review_conversation_default(home.path(),ConversationChoice::AgentDefault).unwrap()).unwrap();
            let before=rows(&home,"native-one");
            let path=home.path().join("skills").join(CREATE_SKILL_NAME).join("SKILL.md");
            let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");let ctx=Context::default();
            open_scoped_agent_review_kind(&mut app,&ctx,false,None,None,Some(CREATE_SKILL_NAME),"Skill create fixture");
            assert_eq!(ep.count(),0);assert!(!path.exists()&&!app.skill_receipts.blocked());
            let id=match app.agent_view.as_ref().unwrap(){
                AgentView::ScopedSkillCreateScopeReview{review,..}=>{
                    assert_eq!(review.create_skill.as_deref(),Some(CREATE_SKILL_NAME));assert!(review.create_revision.is_some()&&review.write_target.is_none());review.id.clone()
                },_=>panic!("distinct creation scope")
            };
            assert!(app.last_layout.agent_scoped_create_scope_visible);
            assert!(!app.reviewed_agent.as_mut().unwrap().decide_scoped("native-one",&id,ReviewDecision::Approve));
            if scenario=="stale-scope"{
                let snapshot=snapshot_http_session(home.path(),"native-one").unwrap();
                nero_agent::session_scope::append_http_turn(home.path(),"native-one",&snapshot.identity,&snapshot.revision,"Changed question","Changed answer",None).unwrap();
                let changed=rows(&home,"native-one");
                app.decide_agent_skill_create_scope(&id,ReviewDecision::Approve);paint(&mut app,&ctx,vec![]);
                assert_eq!(ep.count(),0);assert!(!path.exists()&&!app.skill_receipts.blocked()&&!app.last_layout.agent_scoped_create_scope_visible&&!app.can_send());
                assert_eq!(rows(&home,"native-one"),changed);continue;
            }
            if scenario=="deny-scope"{
                let button=app.last_layout.agent_scoped_scope_deny.unwrap();click(&mut app,&ctx,button);paint(&mut app,&ctx,vec![]);
                assert_eq!(ep.count(),0);assert!(!path.exists()&&!app.skill_receipts.blocked()&&!app.can_send());
                assert_eq!(rows(&home,"native-one"),before);continue;
            }
            let button=app.last_layout.agent_scoped_scope_approve.unwrap();click(&mut app,&ctx,button);
            approve_skill_reads(&mut app,&ctx,&ep,&id);wait_skill_create_review(&mut app,&ctx);
            assert_eq!(ep.count(),3);assert!(!path.exists());assert_eq!(rows(&home,"native-one"),before);
            let review_id=match app.agent_view.as_ref().unwrap(){AgentView::ScopedSkillCreateReview{id:active,review,..}=>{
                assert_eq!(active,&id);assert_eq!(review.name,CREATE_SKILL_NAME);assert_eq!(review.document,CREATE_SKILL_DOCUMENT);assert_eq!(review.question,"Skill create fixture");review.id.clone()
            },_=>panic!("distinct literal creation proposal")};
            assert!(!app.reviewed_agent.as_mut().unwrap().decide_scoped_tool("native-one",&id,&review_id,ReviewDecision::Approve));
            assert!(!app.reviewed_agent.as_mut().unwrap().decide("native-one",&id,&review_id,ReviewDecision::Approve));
            assert!(!app.reviewed_agent.as_mut().unwrap().decide_scoped_memory_write("native-one",&id,&review_id,ReviewDecision::Approve));
            let publish=matches!(scenario,"save"|"partial");
            if scenario=="stale-target"{
                std::fs::create_dir(path.parent().unwrap()).unwrap();
                app.decide_agent_skill_create(&id,&review_id,ReviewDecision::Approve);
            }else{
                let button=if publish{app.last_layout.agent_scoped_create_approve.unwrap()}else{app.last_layout.agent_scoped_create_deny.unwrap()};
                click(&mut app,&ctx,button);
            }
            wait_skill_create_receipt(&mut app,&ctx);
            assert_eq!(ep.count(),if publish{4}else{3});
            let projection=app.skill_receipts.projection(home.path()).unwrap();
            assert_eq!(projection.publication==SkillTerminalPublication::Saved,publish);
            assert_eq!(projection.chat_saved,scenario=="save");
            assert_eq!(app.last_layout.skill_receipt_chat_saved,Some(scenario=="save"));
            if publish{
                assert_eq!(std::fs::read(&path).unwrap(),CREATE_SKILL_DOCUMENT.as_bytes());
                let calls=ep.requests.lock().unwrap();assert_eq!(calls[0]["tools"].as_array().unwrap().len(),3);
                let tool=calls[3]["messages"].as_array().unwrap().last().unwrap();
                let receipt:Value=serde_json::from_str(tool["content"].as_str().unwrap()).unwrap();
                assert_eq!(receipt,serde_json::json!({"status":"saved","name":CREATE_SKILL_NAME}));
            }else{assert!(!path.exists());}
            if scenario=="save"{
                let after=rows(&home,"native-one");assert_eq!(&after[..before.len()],before.as_slice());
                assert_eq!(after.last().unwrap().2.as_deref(),Some("Reusable method saved; tests not run."));
                assert!(after[before.len()..].iter().all(|row|!row.2.as_deref().unwrap_or("").contains(CREATE_SKILL_DOCUMENT)));
            }else{assert_eq!(rows(&home,"native-one"),before);}
            assert!(app.skill_receipts.blocked()&&!app.can_send()&&!app.may_edit_model());
            assert!(!app.acknowledge_skill_receipt("wrong-id"));
            let ack=app.last_layout.skill_receipt_ack.unwrap();click(&mut app,&ctx,ack);paint(&mut app,&ctx,vec![]);
            assert!(!app.skill_receipts.blocked()&&!app.last_layout.skill_receipt_visible);
        }
    }
    fn click_at(app:&mut Desktop,ctx:&Context,size:egui::Vec2,rect:Rect){
        let pos=rect.center();
        paint_at(app,ctx,size,vec![egui::Event::PointerMoved(pos)]);
        paint_at(app,ctx,size,vec![egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed:true,modifiers:egui::Modifiers::NONE}]);
        paint_at(app,ctx,size,vec![egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed:false,modifiers:egui::Modifiers::NONE}]);
    }
    fn assert_creation_review_geometry(app:&Desktop,size:egui::Vec2,proposal:bool)->(Rect,Rect,Rect){assert_skill_mutation_review_geometry(app,size,proposal,false)}
    fn assert_skill_mutation_review_geometry(app:&Desktop,size:egui::Vec2,proposal:bool,patch:bool)->(Rect,Rect,Rect){
        let layout=&app.last_layout;
        assert!(match (proposal,patch){(true,true)=>layout.agent_scoped_patch_review_visible,(false,true)=>layout.agent_scoped_patch_scope_visible,(true,false)=>layout.agent_scoped_create_review_visible,(false,false)=>layout.agent_scoped_create_scope_visible});
        let body=layout.agent_scoped_create_review_body.expect("actual clipped review body");
        let (approve,deny)=if proposal{if patch{(layout.agent_scoped_patch_approve.unwrap(),layout.agent_scoped_patch_deny.unwrap())}else{(layout.agent_scoped_create_approve.unwrap(),layout.agent_scoped_create_deny.unwrap())}}
            else{(layout.agent_scoped_scope_approve.unwrap(),layout.agent_scoped_scope_deny.unwrap())};
        let cancel=layout.agent_exit_button.unwrap();
        let chat=layout.chat.unwrap().intersect(Rect::from_min_size(egui::Pos2::ZERO,size));
        for (name,rect) in [("review body",body),("Approve",approve),("Deny",deny),("Cancel",cancel)]{
            assert!(chat.expand(1.).contains_rect(rect)&&rect.height()>=16.&&rect.width()>=24.,
                "review widget must be reachable: size={size:?} proposal={proposal} {name}={rect:?} chat={chat:?}");
        }
        assert!(body.max.y<=approve.min.y+1.&&body.max.y<=deny.min.y+1.,"scrolling review must not cover decision controls");
        assert!(!approve.intersects(deny)&&cancel.min.y>=approve.max.y-1.&&cancel.min.y>=deny.max.y-1.);
        assert!(layout.agent_scoped_create_review_extent>body.height()+1.,"fixture must exercise genuine overflow");
        assert!(!app.can_send()&&!app.can_rename());
        (body,approve,deny)
    }
    #[test]
    fn scoped_skill_create_actual_desktop_narrow_short_review_scroll_and_buttons(){
        let ep=Endpoint::new(Mode::SkillCreate);let(home,_project,_other)=scoped_agent_fixture(&ep,false);
        local_model_setup::save(home.path(),local_model_setup::review_conversation_default(home.path(),ConversationChoice::AgentDefault).unwrap()).unwrap();
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");let ctx=Context::default();
        // Open actual Details and typed scope on the wide window, then
        // resize the same pending review. Neither restoration nor resizing
        // can approve, reissue or dispatch it.
        open_scoped_agent_review_kind(&mut app,&ctx,false,None,None,Some(CREATE_SKILL_NAME),"Skill create fixture");
        let id=app.agent_view.as_ref().unwrap().active_id().unwrap().to_owned();
        for size in [egui::vec2(1024.,700.),egui::vec2(850.,600.)]{
            paint_at(&mut app,&ctx,size,vec![]);paint_at(&mut app,&ctx,size,vec![]);
            let (body,_,_)=assert_creation_review_geometry(&app,size,false);
            let offset=app.last_layout.agent_scoped_create_review_offset;
            paint_at(&mut app,&ctx,size,vec![egui::Event::PointerMoved(body.center()),egui::Event::MouseWheel{unit:egui::MouseWheelUnit::Point,delta:egui::vec2(0.,if offset>3.{1000.}else{-1000.}),modifiers:egui::Modifiers::NONE}]);
            for _ in 0..4{paint_at(&mut app,&ctx,size,vec![]);}
            assert!((app.last_layout.agent_scoped_create_review_offset-offset).abs()>1.,"scope body must actually scroll at {size:?}");
            assert_creation_review_geometry(&app,size,false);assert_eq!(ep.count(),0);
        }
        let size=egui::vec2(850.,600.);
        let (_,approve,_)=assert_creation_review_geometry(&app,size,false);click_at(&mut app,&ctx,size,approve);
        // Existing wide helper still checks separately typed own reads;
        // it cannot approve creation and the new document remains absent.
        approve_skill_reads(&mut app,&ctx,&ep,&id);wait_skill_create_review(&mut app,&ctx);
        let path=home.path().join("skills").join(CREATE_SKILL_NAME).join("SKILL.md");
        for size in [egui::vec2(1024.,700.),egui::vec2(850.,600.)]{
            paint_at(&mut app,&ctx,size,vec![]);paint_at(&mut app,&ctx,size,vec![]);
            let (body,_,_)=assert_creation_review_geometry(&app,size,true);
            let offset=app.last_layout.agent_scoped_create_review_offset;
            paint_at(&mut app,&ctx,size,vec![egui::Event::PointerMoved(body.center()),egui::Event::MouseWheel{unit:egui::MouseWheelUnit::Point,delta:egui::vec2(0.,if offset>3.{1000.}else{-1000.}),modifiers:egui::Modifiers::NONE}]);
            for _ in 0..4{paint_at(&mut app,&ctx,size,vec![]);}
            assert!((app.last_layout.agent_scoped_create_review_offset-offset).abs()>1.,"literal body must actually scroll at {size:?}");
            assert_creation_review_geometry(&app,size,true);assert_eq!(ep.count(),3);assert!(!path.exists());
        }
        let (_,_,deny)=assert_creation_review_geometry(&app,size,true);click_at(&mut app,&ctx,size,deny);
        wait_skill_create_receipt(&mut app,&ctx);
        assert_eq!(ep.count(),3);assert!(!path.exists());
        assert!(app.skill_receipts.projection(home.path()).unwrap().publication==SkillTerminalPublication::NotPublished);
    }
    #[test]
    fn scoped_skill_create_default_send_has_no_create_grant(){
        let ep=Endpoint::new(Mode::SkillCreate);let(home,_project,_other)=scoped_agent_fixture(&ep,false);
        local_model_setup::save(home.path(),local_model_setup::review_conversation_default(home.path(),ConversationChoice::AgentDefault).unwrap()).unwrap();
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");let ctx=Context::default();
        app.draft="Question about creating a skill without explicit scope".into();paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        assert!(app.last_layout.default_agent_composer&&app.last_layout.agent_mode_button.is_none()&&app.last_layout.agent_scoped_create_option.is_none());
        let button=app.last_layout.send_button.unwrap();click(&mut app,&ctx,button);
        let end=Instant::now()+Duration::from_secs(7);
        while !rows(&home,"native-one").last().is_some_and(|row|row.2.as_deref()==Some("No creation grant; ordinary reply."))&&Instant::now()<end{paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));}
        assert_eq!(ep.count(),1);
        assert_eq!(rows(&home,"native-one").last().unwrap().2.as_deref(),Some("No creation grant; ordinary reply."));
        assert!(!ep.requests.lock().unwrap()[0]["tools"].as_array().unwrap().iter().any(|t|t["function"]["name"]=="skill_manage"));
        assert!(!home.path().join("skills").join(CREATE_SKILL_NAME).exists()&&!app.skill_receipts.blocked());
    }

    const PATCH_SKILL_NAME:&str="patch-review-guide";
    const PATCH_SKILL_BEFORE:&str="Confirm observed evidence.";
    const PATCH_SKILL_AFTER:&str="Verify observed evidence.";
    const PATCH_SKILL_DOC:&str="---\nname: patch-review-guide\ndescription: Reviewed local method.\nversion: v1\n---\n\n# Review\nConfirm observed evidence.\nKeep the source unchanged.";
    fn native_patch_skill_fixture(ep:&Endpoint)->(tempfile::TempDir,tempfile::TempDir,tempfile::TempDir,std::path::PathBuf){
        let(home,project,other)=scoped_agent_fixture(ep,false);
        let dir=home.path().join("skills").join(PATCH_SKILL_NAME);
        std::fs::create_dir(&dir).unwrap();
        #[cfg(unix)]{use std::os::unix::fs::PermissionsExt;std::fs::set_permissions(&dir,std::fs::Permissions::from_mode(0o700)).unwrap();}
        let path=dir.join("SKILL.md");nero_config::private_file::write_private_file(&path,PATCH_SKILL_DOC.as_bytes()).unwrap();
        local_model_setup::save(home.path(),local_model_setup::review_conversation_default(home.path(),ConversationChoice::AgentDefault).unwrap()).unwrap();
        (home,project,other,path)
    }
    fn wait_skill_patch_proposal(app:&mut Desktop,ctx:&Context){
        let deadline=Instant::now()+Duration::from_secs(7);
        while !app.last_layout.agent_scoped_patch_review_visible&&Instant::now()<deadline{paint(app,ctx,vec![]);thread::sleep(Duration::from_millis(10));}
        assert!(app.last_layout.agent_scoped_patch_review_visible,"expected distinct exact skill edit proposal");
    }
    fn native_patch_narrow_scroll(app:&mut Desktop,ctx:&Context,proposal:bool,ep:&Endpoint,path:&std::path::Path){
        for size in [egui::vec2(1024.,700.),egui::vec2(850.,600.)]{
            paint_at(app,ctx,size,vec![]);paint_at(app,ctx,size,vec![]);
            let (body,_,_)=assert_skill_mutation_review_geometry(app,size,proposal,true);
            let offset=app.last_layout.agent_scoped_create_review_offset;
            paint_at(app,ctx,size,vec![egui::Event::PointerMoved(body.center()),egui::Event::MouseWheel{unit:egui::MouseWheelUnit::Point,delta:egui::vec2(0.,if offset>3.{1000.}else{-1000.}),modifiers:egui::Modifiers::NONE}]);
            for _ in 0..4{paint_at(app,ctx,size,vec![]);}
            assert!((app.last_layout.agent_scoped_create_review_offset-offset).abs()>1.,"literal review must actually scroll");
            assert_skill_mutation_review_geometry(app,size,proposal,true);
            assert_eq!(ep.count(),if proposal{2}else{0});assert_eq!(std::fs::read_to_string(path).unwrap(),PATCH_SKILL_DOC);
        }
    }
    #[test]
    fn scoped_skill_patch_actual_desktop_exact_reviews_saved_without_chat_and_denials(){
        for scenario in ["save","save-profile-switch","deny-scope","stale-scope","deny-read","deny-proposal","stale-target"]{
            let ep=Endpoint::new(Mode::SkillPatch);let(home,_project,_other,path)=native_patch_skill_fixture(&ep);
            let before=rows(&home,"native-one");
            let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");let ctx=Context::default();
            open_scoped_agent_review_mutation(&mut app,&ctx,false,None,None,None,true,"Skill patch fixture");
            assert_eq!(ep.count(),0);assert_eq!(std::fs::read_to_string(&path).unwrap(),PATCH_SKILL_DOC);
            let id=match app.agent_view.as_ref().unwrap(){AgentView::ScopedSkillPatchScopeReview{review,..}=>{
                assert_eq!(review.patch_skill.as_deref(),Some(PATCH_SKILL_NAME));assert_eq!(review.skills,vec![PATCH_SKILL_NAME]);
                assert!(review.patch_revision.is_some()&&review.create_skill.is_none()&&review.write_target.is_none());review.id.clone()
            },_=>panic!("exact patch scope")};
            assert!(app.last_layout.agent_scoped_patch_scope_visible&&!app.skill_receipts.blocked());
            assert!(!app.reviewed_agent.as_mut().unwrap().decide_scoped("native-one",&id,ReviewDecision::Approve));
            assert!(!app.reviewed_agent.as_mut().unwrap().decide_skill_create_scope("native-one",&id,ReviewDecision::Approve));
            if scenario=="stale-scope"{
                let snapshot=snapshot_http_session(home.path(),"native-one").unwrap();
                nero_agent::session_scope::append_http_turn(home.path(),"native-one",&snapshot.identity,&snapshot.revision,"Changed question","Changed answer",None).unwrap();
                let changed=rows(&home,"native-one");app.decide_agent_skill_patch_scope(&id,ReviewDecision::Approve);paint(&mut app,&ctx,vec![]);
                assert_eq!(ep.count(),0);assert!(!app.skill_receipts.blocked()&&!app.last_layout.agent_scoped_patch_scope_visible&&!app.can_send());assert_eq!(rows(&home,"native-one"),changed);continue;
            }
            if scenario=="deny-scope"{
                let button=app.last_layout.agent_scoped_scope_deny.unwrap();click(&mut app,&ctx,button);paint(&mut app,&ctx,vec![]);
                assert_eq!(ep.count(),0);assert!(!app.skill_receipts.blocked()&&!app.can_send());assert_eq!(rows(&home,"native-one"),before);continue;
            }
            if scenario=="save"{
                native_patch_narrow_scroll(&mut app,&ctx,false,&ep,&path);
                let size=egui::vec2(850.,600.);let (_,approve,_)=assert_skill_mutation_review_geometry(&app,size,false,true);click_at(&mut app,&ctx,size,approve);
            }else{let button=app.last_layout.agent_scoped_scope_approve.unwrap();click(&mut app,&ctx,button);}
            wait_scoped_agent_tool(&mut app,&ctx);
            assert_eq!(ep.count(),1);assert_eq!(std::fs::read_to_string(&path).unwrap(),PATCH_SKILL_DOC);
            let read_id=match app.agent_view.as_ref().unwrap(){AgentView::ScopedToolReview{id:active,review,..}=>{
                assert_eq!(active,&id);assert_eq!(review.name,PATCH_SKILL_NAME);assert!(review.body.contains(PATCH_SKILL_BEFORE));review.id.clone()
            },_=>panic!("separate exact old-body read")};
            assert!(!app.reviewed_agent.as_mut().unwrap().decide_scoped_skill_patch("native-one",&id,&read_id,ReviewDecision::Approve));
            assert!(!app.can_send()&&!app.can_rename()&&!app.may_edit_model());
            if scenario=="deny-read"{
                let button=app.last_layout.agent_scoped_tool_deny.unwrap();click(&mut app,&ctx,button);
            }else{
                let button=app.last_layout.agent_scoped_tool_approve.unwrap();click(&mut app,&ctx,button);wait_skill_patch_proposal(&mut app,&ctx);
                assert_eq!(ep.count(),2);assert_eq!(std::fs::read_to_string(&path).unwrap(),PATCH_SKILL_DOC);assert_eq!(rows(&home,"native-one"),before);
                let review_id=match app.agent_view.as_ref().unwrap(){AgentView::ScopedSkillPatchReview{id:active,review,..}=>{
                    assert_eq!(active,&id);assert_eq!(review.name,PATCH_SKILL_NAME);assert_eq!(review.before,PATCH_SKILL_DOC);
                    assert_eq!(review.after,PATCH_SKILL_DOC.replace(PATCH_SKILL_BEFORE,PATCH_SKILL_AFTER));assert_ne!(review.baseline_revision,review.candidate_revision);
                    assert_eq!(review.old_literal,PATCH_SKILL_BEFORE);assert_eq!(review.new_literal,PATCH_SKILL_AFTER);review.id.clone()
                },_=>panic!("distinct full before/after proposal")};
                assert!(!app.reviewed_agent.as_mut().unwrap().decide_scoped_tool("native-one",&id,&review_id,ReviewDecision::Approve));
                assert!(!app.reviewed_agent.as_mut().unwrap().decide_scoped_skill_create("native-one",&id,&review_id,ReviewDecision::Approve));
                assert!(!app.reviewed_agent.as_mut().unwrap().decide_scoped_memory_write("native-one",&id,&review_id,ReviewDecision::Approve));
                assert!(!app.reviewed_agent.as_mut().unwrap().decide("native-one",&id,&review_id,ReviewDecision::Approve));
                if scenario=="stale-target"{
                    nero_config::private_file::write_private_file(&path,PATCH_SKILL_DOC.as_bytes()).unwrap();
                    app.decide_agent_skill_patch(&id,&review_id,ReviewDecision::Approve);
                }else if scenario=="save"{
                    native_patch_narrow_scroll(&mut app,&ctx,true,&ep,&path);
                    let size=egui::vec2(850.,600.);let (_,approve,_)=assert_skill_mutation_review_geometry(&app,size,true,true);click_at(&mut app,&ctx,size,approve);
                }else{
                    let button=if scenario=="save-profile-switch"{app.last_layout.agent_scoped_patch_approve.unwrap()}else{app.last_layout.agent_scoped_patch_deny.unwrap()};click(&mut app,&ctx,button);
                }
            }
            wait_skill_create_receipt(&mut app,&ctx);paint(&mut app,&ctx,vec![]);
            let saved=scenario.starts_with("save");
            let calls=if scenario=="deny-read"{1}else{2};
            assert_eq!(ep.count(),calls,"patch never requests a final model response");
            let receipt=app.skill_receipts.patch_projection(home.path()).unwrap();
            assert!(receipt.publication==if saved{SkillTerminalPublication::Saved}else{SkillTerminalPublication::NotPublished});
            assert!(!receipt.chat_saved&&app.last_layout.skill_patch_receipt_visible);assert_eq!(app.last_layout.skill_receipt_chat_saved,Some(false));
            assert_eq!(std::fs::read_to_string(&path).unwrap(),if saved{PATCH_SKILL_DOC.replace(PATCH_SKILL_BEFORE,PATCH_SKILL_AFTER)}else{PATCH_SKILL_DOC.into()});
            assert_eq!(rows(&home,"native-one"),before,"no patch response or raw ledger persisted");
            assert!(app.agent_view.is_none()&&!app.can_send()&&!app.may_edit_model());
            assert!(!app.acknowledge_skill_receipt(&receipt.id)&&app.skill_receipts.projection(home.path()).is_none());
            assert!(!app.acknowledge_skill_patch_receipt("wrong-id"));
            if scenario=="save"{
                // Even after worker join the unacknowledged typed skill
                // outcome blocks timing review/save in actual Settings.
                let config_path=home.path().join("config.yaml");let config=std::fs::read(&config_path).unwrap();
                app.open_settings();paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
                assert!(app.last_layout.skill_patch_receipt_visible&&!app.may_edit_model());
                app.review_timing_setting(AgentTimingChoice::ReadOnlySlow);assert!(app.model_review.is_none());
                // A manually retained old exact review cannot bypass the
                // owner inbox gate at the actual save/reload methods.
                let review=local_model_setup::review_agent_timing(home.path(),AgentTimingChoice::ReadOnlySlow).unwrap();
                app.model_review=Some((app.profile_generation,app.view_generation,review));app.save_local_model();
                assert_eq!(std::fs::read(&config_path).unwrap(),config);assert_eq!(ep.count(),calls);
                app.model_review=None;
            }
            if scenario=="save-profile-switch"{
                let foreign=home_for_foreign_skill_fixture(&ep);
                app.set_store(Store::new(foreign.path().to_path_buf()));app.select("native-one");paint(&mut app,&ctx,vec![]);
                assert!(app.skill_receipts.blocked()&&!app.last_layout.skill_patch_receipt_visible&&!app.acknowledge_skill_patch_receipt(&receipt.id));
                app.set_store(Store::new(home.path().to_path_buf()));app.select("native-one");paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
                assert!(app.last_layout.skill_patch_receipt_visible);
            }
            let ack=app.last_layout.skill_receipt_ack.unwrap();click(&mut app,&ctx,ack);paint(&mut app,&ctx,vec![]);
            assert!(!app.skill_receipts.blocked()&&!app.last_layout.skill_patch_receipt_visible);
            assert_eq!(ep.count(),calls);
        }
    }
    #[test]
    fn scoped_skill_patch_no_edit_final_chat_visible_and_typed_acked(){
        const ANSWER:&str="No instruction change needed; reviewed advisory saved.";
        fn has_text(shape:&egui::Shape,text:&str)->bool{
            match shape{egui::Shape::Text(value)=>value.galley.text().contains(text),egui::Shape::Vec(children)=>children.iter().any(|child|has_text(child,text)),_=>false}
        }
        for read in [false,true]{
            let ep=Endpoint::new(if read{Mode::SkillPatchReadOnlyReply}else{Mode::SkillPatchNoEdit});
            let(home,_project,_other,path)=native_patch_skill_fixture(&ep);
            let before=rows(&home,"native-one");
            let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");let ctx=Context::default();
            open_scoped_agent_review_mutation(&mut app,&ctx,false,None,None,None,true,"Skill patch fixture advisory without edit");
            assert_eq!(ep.count(),0);
            let approve=app.last_layout.agent_scoped_scope_approve.unwrap();click(&mut app,&ctx,approve);
            if read{
                wait_scoped_agent_tool(&mut app,&ctx);assert_eq!(ep.count(),1);
                assert!(matches!(app.agent_view.as_ref(),Some(AgentView::ScopedToolReview{review,..}) if review.name==PATCH_SKILL_NAME));
                let approve=app.last_layout.agent_scoped_tool_approve.unwrap();click(&mut app,&ctx,approve);
            }
            wait_skill_create_receipt(&mut app,&ctx);paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
            let calls=if read{2}else{1};assert_eq!(ep.count(),calls);
            let receipt=app.skill_receipts.patch_projection(home.path()).expect("typed patch outcome");
            assert!(receipt.publication==SkillTerminalPublication::NotPublished&&receipt.chat_saved);
            assert!(app.last_layout.skill_patch_receipt_visible&&app.last_layout.skill_receipt_chat_saved==Some(true));
            assert_eq!(std::fs::read_to_string(&path).unwrap(),PATCH_SKILL_DOC);
            let after=rows(&home,"native-one");assert_eq!(&after[..before.len()],before.as_slice());
            assert_eq!(after.len(),before.len()+if read{4}else{2});assert_eq!(after.last().unwrap().2.as_deref(),Some(ANSWER));
            // Actual exact committed-chat reload must populate the visible
            // selected conversation, not only the database or receipt.
            assert!(app.agent_view.is_none()&&app.messages.last().is_some_and(|message|message.assistant&&message.text==ANSWER));
            let output=ctx.run(egui::RawInput{screen_rect:Some(Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(1440.,900.))),..Default::default()},|c|app.paint(c));
            assert!(output.shapes.iter().any(|shape|has_text(&shape.shape,"No skill edit was published. Chat save confirmed.")));
            assert!(output.shapes.iter().any(|shape|has_text(&shape.shape,ANSWER)));
            assert!(!output.shapes.iter().any(|shape|has_text(&shape.shape,"without a saved chat reply")));
            assert!(!app.can_send()&&!app.may_edit_model()&&!app.acknowledge_skill_receipt(&receipt.id));
            let ack=app.last_layout.skill_receipt_ack.unwrap();click(&mut app,&ctx,ack);paint(&mut app,&ctx,vec![]);
            assert!(!app.skill_receipts.blocked()&&!app.acknowledge_skill_patch_receipt(&receipt.id));assert_eq!(ep.count(),calls);
            assert!(app.messages.last().is_some_and(|message|message.text==ANSWER));assert_eq!(rows(&home,"native-one"),after);
        }
    }
    #[test]
    fn scoped_skill_patch_default_send_has_no_patch_grant(){
        let ep=Endpoint::new(Mode::SkillPatch);let(home,_project,_other,path)=native_patch_skill_fixture(&ep);
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");let ctx=Context::default();
        app.draft="Please improve my existing skill".into();paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        assert!(app.last_layout.default_agent_composer&&app.last_layout.agent_mode_button.is_none()&&app.last_layout.agent_scoped_patch_option.is_none());
        let button=app.last_layout.send_button.unwrap();click(&mut app,&ctx,button);
        let end=Instant::now()+Duration::from_secs(7);
        while !rows(&home,"native-one").last().is_some_and(|row|row.2.as_deref()==Some("No patch grant; ordinary reply."))&&Instant::now()<end{paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));}
        assert_eq!(ep.count(),1);assert_eq!(rows(&home,"native-one").last().unwrap().2.as_deref(),Some("No patch grant; ordinary reply."));
        assert!(!ep.requests.lock().unwrap()[0]["tools"].as_array().unwrap().iter().any(|t|t["function"]["name"]=="skill_manage"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(),PATCH_SKILL_DOC);assert!(!app.skill_receipts.blocked());
    }

    const NATIVE_SELECTED_NAMES:[&str;3]=["fixture.rs","src/other.rs","src/lib/helper.rs"];
    const NATIVE_SELECTED_BODIES:[&str;3]=["// Native selected A.","// Native selected B.","// Native selected C."];
    fn native_selected_files_fixture(ep:&Endpoint)->(tempfile::TempDir,tempfile::TempDir,tempfile::TempDir){
        let(home,project,other)=scoped_agent_fixture(ep,false);
        std::fs::create_dir(project.path().join("src")).unwrap();std::fs::create_dir(project.path().join("src/lib")).unwrap();
        for (name,body) in NATIVE_SELECTED_NAMES.iter().zip(NATIVE_SELECTED_BODIES){std::fs::write(project.path().join(name),body).unwrap();}
        std::fs::write(project.path().join("other.rs"),"UNSELECTED_NATIVE_SELECTED_FIXTURE").unwrap();
        local_model_setup::save(home.path(),local_model_setup::review_conversation_default(home.path(),ConversationChoice::AgentDefault).unwrap()).unwrap();
        (home,project,other)
    }
    fn wait_native_selected_read(app:&mut Desktop,ctx:&Context,id:&str,index:usize)->String{
        let deadline=Instant::now()+Duration::from_secs(7);
        loop{
            paint(app,ctx,vec![]);
            if let Some(AgentView::SelectedFilesToolReview{id:active,review,files,..})=app.agent_view.as_ref(){
                if review.name==NATIVE_SELECTED_NAMES[index]{
                    assert_eq!(active,id);assert_eq!(review.body,NATIVE_SELECTED_BODIES[index]);assert!(files.iter().any(|f|f.path()==review.name));
                    assert!(app.last_layout.agent_selected_files_tool_visible&&!app.last_layout.agent_scoped_tool_visible);
                    return review.id.clone();
                }
            }
            assert!(Instant::now()<deadline,"expected exact selected read {index}");thread::sleep(Duration::from_millis(10));
        }
    }
    fn assert_selected_file_review_geometry(app:&Desktop,size:egui::Vec2,scope:bool){
        let layout=&app.last_layout;
        assert!(if scope{layout.agent_selected_files_scope_visible}else{layout.agent_selected_files_tool_visible});
        let body=layout.agent_scoped_create_review_body.unwrap();
        let (approve,deny)=if scope{(layout.agent_scoped_scope_approve.unwrap(),layout.agent_scoped_scope_deny.unwrap())}
            else{(layout.agent_selected_files_tool_approve.unwrap(),layout.agent_selected_files_tool_deny.unwrap())};
        let cancel=layout.agent_exit_button.unwrap();
        let chat=layout.chat.unwrap().intersect(Rect::from_min_size(egui::Pos2::ZERO,size));
        for rect in [body,approve,deny,cancel]{assert!(chat.expand(1.).contains_rect(rect)&&rect.width()>=24.&&rect.height()>=16.,"selected file review controls reachable at {size:?}: {rect:?}");}
        assert!(body.max.y<=approve.min.y+1.&&body.max.y<=deny.min.y+1.&&!approve.intersects(deny));
    }
    fn scroll_selected_file_review(app:&mut Desktop,ctx:&Context,scope:bool){
        for size in [egui::vec2(1024.,700.),egui::vec2(850.,600.)]{
            paint_at(app,ctx,size,vec![]);paint_at(app,ctx,size,vec![]);assert_selected_file_review_geometry(app,size,scope);
            let body=app.last_layout.agent_scoped_create_review_body.unwrap();
            let offset=app.last_layout.agent_scoped_create_review_offset;
            assert!(app.last_layout.agent_scoped_create_review_extent>body.height()+1.);
            paint_at(app,ctx,size,vec![egui::Event::PointerMoved(body.center()),egui::Event::MouseWheel{unit:egui::MouseWheelUnit::Point,delta:egui::vec2(0.,if offset>3.{1000.}else{-1000.}),modifiers:egui::Modifiers::NONE}]);
            for _ in 0..4{paint_at(app,ctx,size,vec![]);}
            assert!((app.last_layout.agent_scoped_create_review_offset-offset).abs()>1.);
            assert_selected_file_review_geometry(app,size,scope);
        }
    }
    #[test]
    fn selected_files_actual_desktop_exact_paths_each_read_and_no_partial_chat(){
        for scenario in ["full","two","deny-scope","stale-scope","deny-read","stale-future","wrong","early"]{
            let ep=Endpoint::new(match scenario{"wrong"=>Mode::SelectedFilesWrongPath,"early"=>Mode::SelectedFilesEarly,_=>Mode::SelectedFiles});
            let(home,project,_other)=native_selected_files_fixture(&ep);let initial=snapshot_http_session(home.path(),"native-one").unwrap();
            let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");let ctx=Context::default();
            let names=if scenario=="two"{&NATIVE_SELECTED_NAMES[..2]}else{&NATIVE_SELECTED_NAMES[..]};
            open_scoped_agent_details(&mut app,&ctx,false,None,None,None,false,Some(names),"Selected files fixture");
            let id=match app.agent_view.as_ref().unwrap(){AgentView::SelectedFilesScopeReview{review,..}=>{
                assert_eq!(review.folder,project.path().canonicalize().unwrap());assert_eq!(review.skills,vec!["review/advisory"]);
                assert_eq!(review.selected_files.as_ref().unwrap().iter().map(|file|file.path()).collect::<Vec<_>>(),names);
                assert_eq!(review.selected_files.as_ref().unwrap().iter().map(|file|file.bytes()).collect::<Vec<_>>(),NATIVE_SELECTED_BODIES[..names.len()].iter().map(|body|body.len() as u64).collect::<Vec<_>>());
                assert!(review.create_skill.is_none()&&review.patch_skill.is_none()&&review.write_target.is_none());review.id.clone()
            },_=>panic!("distinct exact selected file scope")};
            assert_eq!(ep.count(),0);assert!(!app.reviewed_agent.as_mut().unwrap().decide_scoped("native-one",&id,ReviewDecision::Approve));
            assert!(!app.reviewed_agent.as_mut().unwrap().decide_skill_create_scope("native-one",&id,ReviewDecision::Approve));
            assert!(!app.reviewed_agent.as_mut().unwrap().decide_skill_patch_scope("native-one",&id,ReviewDecision::Approve));
            if scenario=="deny-scope"{
                let button=app.last_layout.agent_scoped_scope_deny.unwrap();click(&mut app,&ctx,button);paint(&mut app,&ctx,vec![]);
                assert_eq!(ep.count(),0);assert!(!app.can_send());assert_eq!(snapshot_http_session(home.path(),"native-one").unwrap().revision,initial.revision);continue;
            }
            if scenario=="stale-scope"{
                std::fs::write(project.path().join(NATIVE_SELECTED_NAMES[1]),"Changed selected source").unwrap();
                app.decide_agent_selected_files_scope(&id,ReviewDecision::Approve);paint(&mut app,&ctx,vec![]);
                assert_eq!(ep.count(),0);assert!(!app.last_layout.agent_selected_files_scope_visible&&!app.can_send());
                assert_eq!(snapshot_http_session(home.path(),"native-one").unwrap().revision,initial.revision);continue;
            }
            if scenario=="full"{
                scroll_selected_file_review(&mut app,&ctx,true);
                let button=app.last_layout.agent_scoped_scope_approve.unwrap();click_at(&mut app,&ctx,egui::vec2(850.,600.),button);
            }else{let button=app.last_layout.agent_scoped_scope_approve.unwrap();click(&mut app,&ctx,button);}
            let mut expected=1;
            if scenario!="wrong"{
                let mut prior:Option<String>=None;
                for (step,index) in [1usize,0,2][..names.len()].iter().copied().enumerate(){
                    let review_id=wait_native_selected_read(&mut app,&ctx,&id,index);assert_eq!(ep.count(),step+1);
                    assert_eq!(snapshot_http_session(home.path(),"native-one").unwrap().revision,initial.revision,"no partial chat before all approvals");
                    assert!(!app.can_send()&&!app.can_rename()&&!app.model_menu_idle());
                    assert!(!app.reviewed_agent.as_mut().unwrap().decide_scoped_tool("native-one",&id,&review_id,ReviewDecision::Approve));
                    assert!(!app.reviewed_agent.as_mut().unwrap().decide("native-one",&id,&review_id,ReviewDecision::Approve));
                    if let Some(old)=prior.take(){app.decide_agent_selected_files_tool(&id,&old,ReviewDecision::Approve);assert_eq!(ep.count(),step+1);}
                    if step==1&&scenario=="deny-read"{
                        let button=app.last_layout.agent_selected_files_tool_deny.unwrap();click(&mut app,&ctx,button);expected=2;break;
                    }
                    if step==1&&scenario=="stale-future"{
                        std::fs::write(project.path().join(NATIVE_SELECTED_NAMES[2]),"Changed future file").unwrap();
                        app.decide_agent_selected_files_tool(&id,&review_id,ReviewDecision::Approve);expected=2;break;
                    }
                    if scenario=="full"&&step==0{
                        scroll_selected_file_review(&mut app,&ctx,false);
                        let button=app.last_layout.agent_selected_files_tool_approve.unwrap();click_at(&mut app,&ctx,egui::vec2(850.,600.),button);
                    }else{let button=app.last_layout.agent_selected_files_tool_approve.unwrap();click(&mut app,&ctx,button);}
                    expected=step+2;prior=Some(review_id);if scenario=="early"{break;}
                }
            }
            let end=Instant::now()+Duration::from_secs(7);
            while app.reviewed_agent.as_mut().is_some_and(|agent|agent.busy())&&Instant::now()<end{paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));}
            paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
            assert_eq!(ep.count(),expected);
            let final_state=snapshot_http_session(home.path(),"native-one").unwrap();
            if matches!(scenario,"full"|"two"){
                assert!(app.agent_view.is_none()&&app.messages.last().is_some_and(|message|message.text=="Selected files reviewed; no code changed or tests run."));
                assert_eq!(final_state.messages.len(),initial.messages.len()+2+2*names.len());
                for row in &final_state.messages[initial.messages.len()..]{
                    for text in NATIVE_SELECTED_NAMES.iter().chain(NATIVE_SELECTED_BODIES.iter()){
                        assert!(!row.content.as_deref().unwrap_or("").contains(*text)&&!row.tool_calls.as_deref().unwrap_or("").contains(*text));
                    }
                }
                let calls=ep.requests.lock().unwrap();
                assert_eq!(calls[0]["tools"].as_array().unwrap().len(),2);
                for (i,index) in [1usize,0,2][..names.len()].iter().copied().enumerate(){
                    let tool=calls[i+1]["messages"].as_array().unwrap().last().unwrap();
                    let result:Value=serde_json::from_str(tool["content"].as_str().unwrap()).unwrap();
                    assert_eq!(result["name"],NATIVE_SELECTED_NAMES[index]);assert_eq!(result["content"],NATIVE_SELECTED_BODIES[index]);
                    assert!(!calls[i+1].to_string().contains("UNSELECTED_NATIVE_SELECTED_FIXTURE"));
                }
            }else{assert_eq!(final_state.revision,initial.revision,"no partial save {scenario}");assert!(!app.last_layout.agent_selected_files_tool_visible);}
        }
    }
    #[test]
    fn selected_files_default_send_has_no_multi_file_grant(){
        let ep=Endpoint::new(Mode::SelectedFiles);let(home,_project,_other)=native_selected_files_fixture(&ep);
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");let ctx=Context::default();
        app.draft="Compare project files without an explicit selected scope".into();paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        assert!(app.last_layout.default_agent_composer&&app.last_layout.agent_mode_button.is_none()&&app.last_layout.agent_selected_files_option.is_none());
        let button=app.last_layout.send_button.unwrap();click(&mut app,&ctx,button);
        let deadline=Instant::now()+Duration::from_secs(7);
        while !rows(&home,"native-one").last().is_some_and(|r|r.2.as_deref()==Some("No multi-file grant; ordinary reply."))&&Instant::now()<deadline{paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));}
        assert_eq!(ep.count(),1);assert_eq!(rows(&home,"native-one").last().unwrap().2.as_deref(),Some("No multi-file grant; ordinary reply."));
        assert!(!ep.requests.lock().unwrap()[0]["tools"].as_array().unwrap().iter().any(|t|t["function"]["name"]=="read_file"));
        let bad=["../outside.rs","src/main.rs",""].map(str::to_string);assert!(selected_file_paths(&bad).is_none());
        let duplicate=["src/main.rs","src/main.rs",""].map(str::to_string);assert!(selected_file_paths(&duplicate).is_none());
    }

    const MEMORY_WRITE_ENTRY:&str="Use verified owner access evidence in future.";
    fn wait_memory_write_review(app:&mut Desktop,ctx:&Context){
        let end=Instant::now()+Duration::from_secs(7);
        while !app.last_layout.agent_scoped_write_review_visible&&Instant::now()<end{paint(app,ctx,vec![]);thread::sleep(Duration::from_millis(10));}
        assert!(app.last_layout.agent_scoped_write_review_visible,"expected exact addition review");
    }
    fn wait_memory_receipt(app:&mut Desktop,ctx:&Context){
        let end=Instant::now()+Duration::from_secs(7);
        while !app.last_layout.memory_receipt_visible&&Instant::now()<end{paint(app,ctx,vec![]);thread::sleep(Duration::from_millis(10));}
        assert!(app.last_layout.memory_receipt_visible,"expected original-profile terminal memory result");
    }
    #[test]
    fn scoped_memory_add_actual_desktop_saved_or_partial_requires_distinct_approval_and_ack(){
        use nero_config::curated_memory::{CuratedMemory,Target};
        for partial in [false,true]{
            let ep=Endpoint::new(if partial{Mode::MemoryWritePartial}else{Mode::MemoryWrite});let(home,_project,_other)=scoped_agent_fixture(&ep,false);
            let _other_profile=memory_context_fixture(&home);let before=rows(&home,"native-one");
            let notes=CuratedMemory::new(home.path().canonicalize().unwrap());let original=notes.reviewed_snapshot(Target::Memory).unwrap();
            let write_revision=notes.memory_add_baseline(Target::Memory).unwrap().revision().to_owned();
            let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
            let ctx=Context::default();open_scoped_agent_review(&mut app,&ctx,false,Some(Target::User),Some(Target::Memory),"Memory write fixture");
            let id=match app.agent_view.as_ref().unwrap(){AgentView::ScopedScopeReview{review,..}=>{
                assert_eq!(review.write_target,Some(Target::Memory));assert_eq!(review.write_revision.as_deref(),Some(write_revision.as_str()));
                assert_eq!(review.memory.as_ref().unwrap().target,Target::User);review.id.clone()
            },_=>panic!("scope review")};
            assert!(app.last_layout.agent_scoped_write_scope_visible);assert_eq!(ep.count(),0);assert_eq!(rows(&home,"native-one"),before);
            fn has_text(shape:&egui::Shape,text:&str)->bool{
                match shape{egui::Shape::Text(value)=>value.galley.text().contains(text),egui::Shape::Vec(children)=>children.iter().any(|child|has_text(child,text)),_=>false}
            }
            let output=ctx.run(egui::RawInput{screen_rect:Some(Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(1440.,900.))),..Default::default()},|c|app.paint(c));
            assert!(output.shapes.iter().any(|s|has_text(&s.shape,"Review exact project scope and memory addition proposal permission")));
            assert!(output.shapes.iter().any(|s|has_text(&s.shape,SCOPED_MEMORY_WRITE_SCOPE_DISCLOSURE)));
            assert!(!output.shapes.iter().any(|s|has_text(&s.shape,"Review exact read-only project scope")||has_text(&s.shape,SCOPED_SCOPE_DISCLOSURE)));

            let approve=app.last_layout.agent_scoped_scope_approve.unwrap();click(&mut app,&ctx,approve);wait_memory_write_review(&mut app,&ctx);
            let review_id=match app.agent_view.as_ref().unwrap(){AgentView::ScopedMemoryWriteReview{id:active,review,..}=>{
                assert_eq!(active,&id);assert_eq!(review.target,Target::Memory);assert_eq!(review.entry,MEMORY_WRITE_ENTRY);assert_eq!(review.question,"Memory write fixture");review.id.clone()
            },_=>panic!("addition review")};
            assert_eq!(ep.count(),1);assert_eq!(rows(&home,"native-one"),before);
            assert_eq!(notes.reviewed_snapshot(Target::Memory).unwrap().body(),original.body());
            assert!(!app.reviewed_agent.as_mut().unwrap().decide_scoped_tool("native-one",&id,&review_id,ReviewDecision::Approve));
            assert!(!app.reviewed_agent.as_mut().unwrap().decide("native-one",&id,&review_id,ReviewDecision::Approve));
            let approve=app.last_layout.agent_scoped_write_approve.unwrap();click(&mut app,&ctx,approve);wait_memory_receipt(&mut app,&ctx);
            assert_eq!(ep.count(),2);assert_eq!(app.last_layout.memory_receipt_status,Some("Saved"));assert_eq!(app.last_layout.memory_receipt_chat_saved,Some(!partial));
            assert!(notes.reviewed_snapshot(Target::Memory).unwrap().body().contains(MEMORY_WRITE_ENTRY));
            assert_eq!(notes.reviewed_snapshot(Target::User).unwrap().body(),USER_NOTES);
            assert!(app.draft.is_empty()&&app.agent_sent_draft.is_none()&&app.memory_write_blocked());
            let after=rows(&home,"native-one");
            if partial{assert_eq!(after,before);}else{
                assert_eq!(after.len(),before.len()+4);assert_eq!(after.last().unwrap().2.as_deref(),Some("Memory addition saved."));
                assert!(after[before.len()..].iter().all(|row|!row.2.as_deref().unwrap_or("").contains(MEMORY_WRITE_ENTRY)));
            }
            let calls=ep.requests.lock().unwrap();let last=calls[1]["messages"].as_array().unwrap().last().unwrap();
            let receipt:Value=serde_json::from_str(last["content"].as_str().unwrap()).unwrap();assert_eq!(receipt,serde_json::json!({"status":"saved","target":"memory"}));drop(calls);
            // Normal close must not drop the process-lifetime receipt.
            let mut input=egui::RawInput{screen_rect:Some(Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(1440.,900.))),..Default::default()};
            input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().events.push(egui::ViewportEvent::Close);
            let result=ctx.run(input,|c|app.paint(c));
            assert!(app.last_layout.memory_close_blocked&&result.viewport_output[&egui::ViewportId::ROOT].commands.iter().any(|c|matches!(c,egui::ViewportCommand::CancelClose)));
            // Settings are reachable for receipt acknowledgment but must
            // not change/reload configuration until that exact ack.
            app.open_settings();paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
            assert!(app.last_layout.memory_receipt_visible&&!app.may_edit_model());
            let path=home.path().join("config.yaml");let config_before=std::fs::read(&path).unwrap();
            app.model_name="fixture-model:latest".into();app.model_port=ep.addr.port().to_string();
            app.review_local_model();assert!(app.model_review.is_none());
            let review=local_model_setup::review(home.path(),&app.model_name,ep.addr.port()).unwrap();
            app.model_review=Some((app.profile_generation,app.view_generation,review));
            app.save_local_model();assert_eq!(std::fs::read(&path).unwrap(),config_before);
            assert!(app.model_notice.unwrap().contains("Acknowledge the pending memory result"));
            app.model_reload_required=true;app.reload_local_model();
            assert!(app.model_reload_required&&app.model_notice.unwrap().contains("before reloading settings"));
            app.model_reload_required=false;app.model_review=None;
            let ack=app.last_layout.memory_receipt_ack.unwrap();click(&mut app,&ctx,ack);paint(&mut app,&ctx,vec![]);
            assert!(!app.last_layout.memory_receipt_visible&&!app.memory_write_blocked()&&app.may_edit_model());
            app.review_local_model();assert!(app.model_review.is_some());app.save_local_model();
            assert!(app.model_reload_required&&app.model_saved.is_some());app.reload_local_model();
            assert!(!app.model_reload_required&&app.text_context.is_some());assert_eq!(ep.count(),2);assert_eq!(rows(&home,"native-one"),after);
        }
    }

    // Direct controller fixture also exercises the native app-owned receipt gate.
    fn start_held_native_skill_scope(app:&mut Desktop,ctx:&Context)->String{
        app.refresh();app.select("native-one");
        app.prepare_agent();
        let ready=app.agent_view.as_ref().and_then(|view|view.active_id()).unwrap().to_owned();
        let reviewed=app.reviewed_agent.as_mut().unwrap().review_scoped_with_skill_create(
            "native-one",&ready,"agent-project",vec!["review/advisory".into()],
            "Held skill receipt owner fixture".into(),false,None,"new-review-guide".into()).unwrap();
        assert!(!app.skill_receipts.blocked());
        assert!(app.reviewed_agent.as_mut().unwrap().decide_skill_create_scope("native-one",&reviewed.id,ReviewDecision::Approve));
        app.agent_view=app.reviewed_agent.as_mut().and_then(|a|a.view("native-one"));
        assert!(app.skill_receipts.blocked());
        paint(app,ctx,vec![]);
        reviewed.id.clone()
    }
    #[test]
    fn held_native_skill_receipt_inbox_owner_blocks_other_admissions_and_acknowledges_original(){
        let ep=Endpoint::new(Mode::Scoped);let(home,_project,_other)=scoped_agent_fixture(&ep,false);
        let outside=Endpoint::new(Mode::Success);let foreign=home_for_foreign_skill_fixture(&outside);
        let foreign_config=std::fs::read(foreign.path().join("config.yaml")).unwrap();
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
        let ctx=Context::default();
        let id=start_held_native_skill_scope(&mut app,&ctx);
        wait_scoped_agent_tool(&mut app,&ctx);
        assert!(app.reviewed_agent.as_ref().unwrap().owns_active_skill_create("native-one",&id));
        assert!(!app.reviewed_agent.as_ref().unwrap().owns_active_skill_create("native-two",&id));
        assert!(!app.can_send()&&!app.can_rename()&&!app.can_start_utc()&&!app.model_menu_idle());
        // The own exact held read is a continuation, not an unrelated new
        // operation. Generic mismatched ID must still not relay.
        let review_id=match app.agent_view.as_ref().unwrap(){AgentView::ScopedToolReview{review,..}=>review.id.clone(),_=>panic!("held scoped read")};
        app.decide_agent_scoped_tool("wrong-operation",&review_id,ReviewDecision::Approve);
        assert_eq!(ep.count(),1);
        app.decide_agent_scoped_tool(&id,&review_id,ReviewDecision::Approve);
        wait_scoped_agent_tool(&mut app,&ctx);
        let until=Instant::now()+Duration::from_secs(7);
        while ep.count()<2&&Instant::now()<until{paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));}
        assert_eq!(ep.count(),2);
        app.set_store(Store::new(foreign.path().to_path_buf()));app.select("native-one");
        let until=Instant::now()+Duration::from_secs(7);
        while app.skill_receipts.projection(home.path()).is_none()&&Instant::now()<until{paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));}
        let receipt=app.skill_receipts.projection(home.path()).expect("joined original-profile terminal proof");
        assert!(receipt.publication==SkillTerminalPublication::NotPublished&&!receipt.chat_saved);
        assert!(app.skill_receipts.projection(foreign.path()).is_none()&&!app.last_layout.skill_receipt_visible);
        assert!(app.reviewed_agent.is_none()&&app.text_context.is_none()&&app.utc_pilot.is_none());
        assert!(!app.acknowledge_skill_receipt(&receipt.id)&&app.skill_receipts.blocked());
        app.draft="Unauthorised other send".into();app.start_send(&ctx);app.start_utc(&ctx,utc_worker::Mode::Capture);
        app.prepare_agent();app.open_rename();assert!(app.rename_review.is_none());
        let count=app.sessions.len();app.create();assert_eq!(app.sessions.len(),count);
        app.open_settings();paint(&mut app,&ctx,vec![]);assert!(!app.may_edit_model());
        app.model_name="other-model".into();app.model_port=outside.addr.port().to_string();
        app.review_local_model();assert!(app.model_review.is_none());
        app.save_local_model();app.reload_local_model();
        assert_eq!(std::fs::read(foreign.path().join("config.yaml")).unwrap(),foreign_config);
        assert_eq!(outside.count(),0);assert_eq!(ep.count(),2);
        let mut input=egui::RawInput{screen_rect:Some(Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(1440.,900.))),..Default::default()};
        input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().events.push(egui::ViewportEvent::Close);
        let output=ctx.run(input,|c|app.paint(c));
        assert!(app.last_layout.skill_close_blocked&&output.viewport_output[&egui::ViewportId::ROOT].commands.iter().any(|c|matches!(c,egui::ViewportCommand::CancelClose)));
        app.set_store(Store::new(home.path().to_path_buf()));app.select("native-two");paint(&mut app,&ctx,vec![]);
        assert!(app.last_layout.skill_receipt_visible&&app.reviewed_agent.is_none()); // historical receipt independent of active host
        assert!(!app.acknowledge_skill_receipt("wrong-operation"));
        let ack=app.last_layout.skill_receipt_ack.unwrap();click(&mut app,&ctx,ack);paint(&mut app,&ctx,vec![]);
        assert!(!app.skill_receipts.blocked()&&!app.last_layout.skill_receipt_visible);
        app.refresh();paint(&mut app,&ctx,vec![]);assert!(app.text_context.is_some()&&app.reviewed_agent.is_some());
        assert_eq!(ep.count(),2);assert_eq!(outside.count(),0);
        assert!(!home.path().join("skills/new-review-guide/SKILL.md").exists());
    }
    fn home_for_foreign_skill_fixture(ep:&Endpoint)->tempfile::TempDir{home(ep,"foreign held inbox fixture")}
    #[test]
    fn held_native_skill_receipt_inbox_survives_app_drop_with_retained_handle(){
        let ep=Endpoint::new(Mode::Scoped);let(home,_project,_other)=scoped_agent_fixture(&ep,false);
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));let ctx=Context::default();
        start_held_native_skill_scope(&mut app,&ctx);wait_scoped_agent_tool(&mut app,&ctx);
        let handle=app.skill_receipts.clone();
        assert!(handle.blocked());drop(app);
        let receipt=handle.projection(home.path()).expect("controller Drop joins and publishes terminal evidence");
        assert!(receipt.publication==SkillTerminalPublication::NotPublished&&!receipt.chat_saved);
        assert!(handle.blocked()&&handle.acknowledge(home.path(),&receipt.id));
        assert!(!handle.blocked());assert_eq!(ep.count(),1);
    }

    #[test]
    fn agent_default_actual_desktop_memory_receipt_blocks_send_until_exact_ack(){
        use nero_config::curated_memory::Target;
        for partial in [false,true]{
            let ep=Endpoint::new(if partial{Mode::MemoryWritePartial}else{Mode::MemoryWrite});let(home,_project,_other)=scoped_agent_fixture(&ep,partial);
            let _notes=memory_context_fixture(&home);
            local_model_setup::save(home.path(),local_model_setup::review_conversation_default(home.path(),ConversationChoice::AgentDefault).unwrap()).unwrap();
            let before=rows(&home,"native-one");
            let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
            let ctx=Context::default();
            open_scoped_agent_review(&mut app,&ctx,partial,None,Some(Target::Memory),"Memory write fixture");
            let approve=app.last_layout.agent_scoped_scope_approve.unwrap();click(&mut app,&ctx,approve);wait_memory_write_review(&mut app,&ctx);
            let approve=app.last_layout.agent_scoped_write_approve.unwrap();click(&mut app,&ctx,approve);wait_memory_receipt(&mut app,&ctx);
            assert_eq!(ep.count(),2);assert_eq!(app.last_layout.memory_receipt_status,Some("Saved"));assert_eq!(app.last_layout.memory_receipt_chat_saved,Some(!partial));
            let after=rows(&home,"native-one");assert_eq!(after.len(),before.len()+if partial{0}else{4});
            // Reopening the same exact profile/conversation is not an ack.
            app.select("native-one");paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
            app.draft="No send before acknowledgment".into();paint(&mut app,&ctx,vec![]);
            assert!(app.last_layout.memory_receipt_visible&&app.default_composer.is_none()&&!app.can_send()&&app.last_layout.agent_mode_button.is_none());
            let send=app.last_layout.send_button.unwrap();click(&mut app,&ctx,send);
            // Even an opaque host ticket supplied by a stale event must not
            // bypass the surface's retained terminal receipt.
            let snapshot=snapshot_http_session(home.path(),"native-one").unwrap();
            app.default_composer=app.reviewed_agent.as_mut().and_then(|a|a.conversation_default_composer("native-one",&snapshot));
            assert!(!app.can_send());app.start_send(&ctx);
            assert!(app.default_composer.is_none()&&app.composer.is_none());
            assert_eq!(ep.count(),2);assert_eq!(rows(&home,"native-one"),after);
            assert!(!app.acknowledge_memory_receipt("wrong-receipt"));
            paint(&mut app,&ctx,vec![]);let ack=app.last_layout.memory_receipt_ack.unwrap();click(&mut app,&ctx,ack);paint(&mut app,&ctx,vec![]);
            assert!(!app.last_layout.memory_receipt_visible&&!app.memory_write_blocked());
            assert!(app.default_composer.as_ref().is_some_and(|c|c.review_history==partial)&&app.can_send()&&app.composer.is_none());
            assert_eq!(app.draft,"No send before acknowledgment");assert_eq!(ep.count(),2);assert_eq!(rows(&home,"native-one"),after);
        }
    }

    #[test]
    fn scoped_memory_add_actual_desktop_receipt_survives_profile_switch_after_publication(){
        use nero_config::curated_memory::{CuratedMemory,Target};
        let ep=Endpoint::new(Mode::MemoryWriteBlocked);let(home,_project,_other)=scoped_agent_fixture(&ep,false);
        let _other_profile=memory_context_fixture(&home);let before=rows(&home,"native-one");
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
        let ctx=Context::default();open_scoped_agent_review(&mut app,&ctx,false,None,Some(Target::Memory),"Memory write fixture");
        let approve=app.last_layout.agent_scoped_scope_approve.unwrap();click(&mut app,&ctx,approve);wait_memory_write_review(&mut app,&ctx);
        let approve=app.last_layout.agent_scoped_write_approve.unwrap();click(&mut app,&ctx,approve);
        let until=Instant::now()+Duration::from_secs(7);
        while ep.count()<2&&Instant::now()<until{paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));}
        assert_eq!(ep.count(),2);assert!(CuratedMemory::new(home.path().canonicalize().unwrap()).reviewed_snapshot(Target::Memory).unwrap().body().contains(MEMORY_WRITE_ENTRY));
        let(other,_project,_third)=scoped_agent_fixture(&ep,false);let _notes=memory_context_fixture(&other);let other_before=rows(&other,"native-one");
        app.set_store(Store::new(other.path().to_path_buf()));app.select("native-one");ep.finish();
        let end=Instant::now()+Duration::from_secs(7);while app.memory_receipts.is_empty()&&Instant::now()<end{paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));}
        assert_eq!(app.memory_receipts.len(),1);paint(&mut app,&ctx,vec![]);
        assert!(!app.last_layout.memory_receipt_visible&&app.memory_write_blocked());
        let projection=app.memory_receipts[0].for_profile(home.path()).unwrap();
        assert!(projection.publication==MemoryTerminalPublication::Saved&&!projection.chat_saved);
        assert!(!app.acknowledge_memory_receipt(&projection.id));assert_eq!(rows(&other,"native-one"),other_before);
        assert!(app.draft.is_empty()&&app.agent_sent_draft.is_none());
        app.set_store(Store::new(home.path().to_path_buf()));app.select("native-two");paint(&mut app,&ctx,vec![]);
        assert!(app.last_layout.memory_receipt_visible&&app.last_layout.memory_receipt_status==Some("Saved")&&app.last_layout.memory_receipt_chat_saved==Some(false));
        let ack=app.last_layout.memory_receipt_ack.unwrap();click(&mut app,&ctx,ack);paint(&mut app,&ctx,vec![]);
        assert!(!app.memory_write_blocked()&&app.memory_receipts.is_empty());assert_eq!(rows(&home,"native-one"),before);
        assert_eq!(ep.count(),2);
    }

    #[test]
    fn scoped_memory_add_actual_desktop_denial_or_stale_target_not_published(){
        use nero_config::curated_memory::{CuratedMemory,Target,Edit};
        for stale in [false,true]{
            let ep=Endpoint::new(Mode::MemoryWrite);let(home,_project,_other)=scoped_agent_fixture(&ep,false);
            let _other_profile=memory_context_fixture(&home);let before=rows(&home,"native-one");
            let notes=CuratedMemory::new(home.path().canonicalize().unwrap());
            let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
            let ctx=Context::default();open_scoped_agent_review(&mut app,&ctx,false,None,Some(Target::Memory),"Memory write fixture");
            let approve=app.last_layout.agent_scoped_scope_approve.unwrap();click(&mut app,&ctx,approve);wait_memory_write_review(&mut app,&ctx);
            let (id,review_id)=match app.agent_view.as_ref().unwrap(){AgentView::ScopedMemoryWriteReview{id,review,..}=>(id.clone(),review.id.clone()),_=>panic!("review")};
            if stale{
                notes.edit(Target::Memory,Edit::Add("Owner changed target before decision")).unwrap();
                app.decide_agent_memory_write(&id,&review_id,ReviewDecision::Approve);
            }else{let deny=app.last_layout.agent_scoped_write_deny.unwrap();click(&mut app,&ctx,deny);}
            wait_memory_receipt(&mut app,&ctx);
            assert_eq!(app.last_layout.memory_receipt_status,Some("Not published"));assert_eq!(app.last_layout.memory_receipt_chat_saved,Some(false));
            assert!(!notes.reviewed_snapshot(Target::Memory).unwrap().body().contains(MEMORY_WRITE_ENTRY));assert_eq!(rows(&home,"native-one"),before);assert_eq!(ep.count(),1);
            assert!(app.draft.is_empty()&&app.memory_write_blocked());
            let ack=app.last_layout.memory_receipt_ack.unwrap();click(&mut app,&ctx,ack);paint(&mut app,&ctx,vec![]);
            assert!(!app.memory_write_blocked());assert_eq!(ep.count(),1);
        }
    }

    #[test]
    fn scoped_composite_actual_desktop_exact_history_and_selected_memory_then_separate_reads(){
        use nero_config::curated_memory::Target;
        for target in [Target::Memory,Target::User]{
            let ep=Endpoint::new(Mode::Scoped);let(home,_project,_other)=scoped_agent_fixture(&ep,true);
            let _other_profile=memory_context_fixture(&home);let before=rows(&home,"native-one");
            let notes=nero_config::curated_memory::CuratedMemory::new(home.path().canonicalize().unwrap());
            let notes_before=[notes.reviewed_snapshot(Target::Memory).unwrap(),notes.reviewed_snapshot(Target::User).unwrap()];
            let (selected,unselected,key)=if target==Target::Memory{(MEMORY_NOTES,USER_NOTES,"memory")}else{(USER_NOTES,MEMORY_NOTES,"user")};
            let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
            let preview=app.messages.iter().find(|m|m.assistant).unwrap().id;app.open_preview(preview);
            let ctx=Context::default();open_scoped_agent_review(&mut app,&ctx,true,Some(target),None,"Scoped composite question");
            assert!(app.last_layout.agent_scoped_memory_review_visible);assert_eq!(ep.count(),0);assert_eq!(rows(&home,"native-one"),before);
            let id=match app.agent_view.as_ref().unwrap(){AgentView::ScopedScopeReview{review,session,..}=>{
                let memory=review.memory.as_ref().unwrap();assert_eq!(session,"native-one");assert_eq!(memory.target,target);
                assert_eq!(memory.body,selected);assert!(memory.revision.starts_with("sha256:"));
                assert_eq!(review.history.as_ref().unwrap().len(),2);assert_eq!(review.skills,vec!["review/advisory"]);
                assert_eq!(review.question,"Scoped composite question");assert_eq!(review.destination,format!("http://{}/v1",ep.addr));review.id.clone()
            },_=>panic!("exact composite review")};
            let dock=app.last_layout.dock.unwrap();assert!(app.last_layout.chat.unwrap().right()<=dock.left()+1.);
            let approve=app.last_layout.agent_scoped_scope_approve.unwrap();click(&mut app,&ctx,approve);wait_scoped_agent_tool(&mut app,&ctx);
            let first=match app.agent_view.as_ref().unwrap(){AgentView::ScopedToolReview{id:active,review,..}=>{
                assert_eq!(active,&id);assert_eq!((review.tool,review.name.as_str(),review.body.as_str()),("skill_view","review/advisory",SCOPED_SKILL_BODY));review.id.clone()
            },_=>panic!("skill review")};
            assert_eq!(ep.count(),1);assert_eq!(rows(&home,"native-one"),before);
            {
                let requests=ep.requests.lock().unwrap();let messages=requests[0]["messages"].as_array().unwrap();
                assert_eq!(requests[0]["tools"].as_array().unwrap().len(),2);
                assert_eq!(messages.len(),5);assert_eq!(messages[1]["content"],"ordinary saved context question native-one");
                assert_eq!(messages[2]["content"],"ordinary saved context answer native-one");
                let advisory=messages[3]["content"].as_str().unwrap();assert!(advisory.starts_with(&format!("Owner-reviewed persistent profile memory: {key}"))&&advisory.contains(selected));
                assert_eq!(messages[4]["content"],"Scoped composite question");
                let sent=requests[0].to_string();assert!(!sent.contains(unselected)&&!sent.contains("PRIVATE_OTHER_PROFILE_MEMORY")&&!sent.contains("PRIVATE_SYSTEM_FIXTURE")&&!sent.contains(SCOPED_SKILL_BODY)&&!sent.contains(SCOPED_SOURCE_BODY));
            }
            let approve=app.last_layout.agent_scoped_tool_approve.unwrap();click(&mut app,&ctx,approve);
            let end=Instant::now()+Duration::from_secs(7);
            while !matches!(app.agent_view.as_ref(),Some(AgentView::ScopedToolReview{review,..}) if review.id!=first)&&Instant::now()<end{paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));}
            let second=match app.agent_view.as_ref().unwrap(){AgentView::ScopedToolReview{review,..}=>{
                assert_eq!((review.tool,review.name.as_str(),review.body.as_str()),("read_file","fixture.rs",SCOPED_SOURCE_BODY));review.id.clone()
            },_=>panic!("file review")};
            assert_ne!(first,second);assert_eq!(ep.count(),2);assert_eq!(rows(&home,"native-one"),before);
            {let requests=ep.requests.lock().unwrap();let sent=requests[1].to_string();assert!(sent.contains(SCOPED_SKILL_BODY)&&!sent.contains(SCOPED_SOURCE_BODY)&&!sent.contains(unselected));}
            assert!(!app.reviewed_agent.as_mut().unwrap().decide_scoped_tool("native-one",&id,&first,ReviewDecision::Approve));
            paint(&mut app,&ctx,vec![]);let approve=app.last_layout.agent_scoped_tool_approve.unwrap();click(&mut app,&ctx,approve);
            let end=Instant::now()+Duration::from_secs(7);
            while !app.last_layout.agent_saved&&Instant::now()<end{paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));}
            assert!(app.last_layout.agent_saved);assert_eq!(ep.count(),3);
            let current=app.last_layout.dock.unwrap();assert!((current.min-dock.min).length()<=1.&&(current.max-dock.max).length()<=1.);
            {let requests=ep.requests.lock().unwrap();let sent=requests[2].to_string();assert!(sent.contains(SCOPED_SOURCE_BODY)&&sent.contains(selected)&&!sent.contains(unselected)&&!sent.contains("UNSELECTED_PROJECT_FIXTURE"));}
            let after=rows(&home,"native-one");assert_eq!(after.len(),before.len()+6);assert_eq!(&after[..before.len()],before.as_slice());
            assert_eq!(after.last().unwrap().2.as_deref(),Some("Advisory: verify owner guard; tests not run."));
            assert_eq!(after[before.len()].2.as_deref(),Some("Scoped composite question"));
            assert!(after[before.len()..].iter().all(|r|{let body=r.2.as_deref().unwrap_or("");!body.contains(selected)&&!body.contains(unselected)&&!body.contains(SCOPED_SKILL_BODY)&&!body.contains(SCOPED_SOURCE_BODY)}));
            // No memory tool is advertised and persistent notes remain exact.
            for (target,before) in [Target::Memory,Target::User].into_iter().zip(notes_before.iter()){
                let after=notes.reviewed_snapshot(target).unwrap();
                assert_eq!(after.body(),before.body());assert_eq!(after.revision(),before.revision());
            }
        }
    }

    #[test]
    fn scoped_composite_actual_desktop_stale_memory_or_profile_refuses_next_relay(){
        use nero_config::curated_memory::Target;
        for kind in 0..4{
            let ep=Endpoint::new(Mode::Scoped);let(home,_project,_other)=scoped_agent_fixture(&ep,true);
            let _other_profile=memory_context_fixture(&home);let before=rows(&home,"native-one");
            let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
            let ctx=Context::default();open_scoped_agent_review(&mut app,&ctx,true,Some(Target::Memory),None,"Scoped composite stale fixture");
            let id=app.agent_view.as_ref().unwrap().active_id().unwrap().to_owned();
            let edit_memory=||{
                // Even same-byte physical replacement invalidates the exact
                // selected note reviewed by the owner.
                let path=home.path().join("memories/MEMORY.md");let body=std::fs::read(&path).unwrap();
                nero_config::private_file::write_private_file(&path,&body).unwrap();
            };
            let edit_profile=||{let path=home.path().join("config.yaml");let config=std::fs::read_to_string(&path).unwrap().replace("fixture-model","different-model");nero_config::private_file::write_private_file(&path,config.as_bytes()).unwrap();};
            if kind<2{
                if kind==0{edit_memory();}else{edit_profile();}
                // Simulate the actual owner click before a scheduled paint
                // notices selected note/profile changed.
                app.decide_agent_scoped(&id,ReviewDecision::Approve);paint(&mut app,&ctx,vec![]);
                assert!(!app.last_layout.agent_scoped_scope_visible&&!app.last_layout.agent_scoped_memory_review_visible&&!app.can_send());
                assert_eq!(ep.count(),0);assert_eq!(rows(&home,"native-one"),before);
            }else{
                let approve=app.last_layout.agent_scoped_scope_approve.unwrap();click(&mut app,&ctx,approve);wait_scoped_agent_tool(&mut app,&ctx);
                let review_id=match app.agent_view.as_ref().unwrap(){AgentView::ScopedToolReview{review,..}=>review.id.clone(),_=>panic!("read")};
                if kind==2{edit_memory();}else{edit_profile();}
                app.decide_agent_scoped_tool(&id,&review_id,ReviewDecision::Approve);
                let end=Instant::now()+Duration::from_secs(7);
                while app.reviewed_agent.as_mut().is_some_and(|a|a.busy())&&Instant::now()<end{paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));}
                paint(&mut app,&ctx,vec![]);assert!(!app.last_layout.agent_scoped_tool_visible&&!app.can_send());
                assert_eq!(ep.count(),1);assert_eq!(rows(&home,"native-one"),before);
            }
        }
    }

    #[test]
    fn scoped_agent_actual_desktop_deny_stale_scope_or_read_and_traversal_refuse_output(){
        for kind in 0..6{
            let ep=Endpoint::new(Mode::Scoped);let(home,project,_other)=scoped_agent_fixture(&ep,false);
            let before=rows(&home,"native-one");let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
            let ctx=Context::default();open_scoped_agent_review(&mut app,&ctx,false,None,None,if kind==4{"Scoped traversal fixture"}else{"Scoped reviewer fixture"});
            let id=app.agent_view.as_ref().unwrap().active_id().unwrap().to_owned();
            if kind==0{let deny=app.last_layout.agent_scoped_scope_deny.unwrap();click(&mut app,&ctx,deny);paint(&mut app,&ctx,vec![]);
                assert!(app.agent_view.is_none()&&!app.can_send());assert_eq!(ep.count(),0);assert_eq!(rows(&home,"native-one"),before);continue;}
            if kind==1{nero_agent::session_scope::delete_http_session(home.path(),"native-one").unwrap();nero_agent::session_scope::create_http_session(home.path(),"native-one","Replacement",None).unwrap();
                app.decide_agent_scoped(&id,ReviewDecision::Approve);paint(&mut app,&ctx,vec![]);
                assert!(!app.last_layout.agent_scoped_scope_visible&&!app.can_send());assert_eq!(ep.count(),0);continue;}
            let approve=app.last_layout.agent_scoped_scope_approve.unwrap();click(&mut app,&ctx,approve);
            if kind==4{
                let end=Instant::now()+Duration::from_secs(7);
                while !matches!(app.agent_view,Some(AgentView::Failed{..}))&&Instant::now()<end{paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));}
                assert!(matches!(app.agent_view,Some(AgentView::Failed{..})));assert!(!app.last_layout.agent_scoped_tool_visible);
            }else{
                wait_scoped_agent_tool(&mut app,&ctx);
                let review_id=match app.agent_view.as_ref().unwrap(){AgentView::ScopedToolReview{review,..}=>review.id.clone(),_=>panic!("read")};
                if kind==2{let deny=app.last_layout.agent_scoped_tool_deny.unwrap();click(&mut app,&ctx,deny);}
                else if kind==5{let exit=app.last_layout.agent_exit_button.unwrap();click(&mut app,&ctx,exit);}
                else{write_advisory_skill(&home,"# Changed scoped skill");std::fs::write(project.path().join("fixture.rs"),"Changed source").unwrap();app.decide_agent_scoped_tool(&id,&review_id,ReviewDecision::Approve);}
                let end=Instant::now()+Duration::from_secs(7);
                while app.reviewed_agent.as_mut().is_some_and(|a|a.busy())&&Instant::now()<end{paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));}
                paint(&mut app,&ctx,vec![]);assert!(!app.last_layout.agent_scoped_tool_visible);assert!(!app.can_send());
            }
            assert_eq!(ep.count(),1);assert_eq!(rows(&home,"native-one"),before);
        }
    }

    #[test]
    fn reviewed_history_actual_desktop_settings_continue_and_deny(){
        let ep=Endpoint::new(Mode::SkillAdvisory);let(home,_project)=reviewed_agent_home(&ep);
        // Fixture's unrelated dangling tool row is malformed, not replayable.
        // Keep the hidden system row to prove it is omitted.
        rusqlite::Connection::open(home.path().join("sessions.db")).unwrap().execute(
            "DELETE FROM messages WHERE session_id='native-one' AND role='tool'",[]).unwrap();
        let before=rows(&home,"native-one");
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
        let ctx=Context::default();app.open_settings();paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        assert_eq!(app.history_setting_status,Some(false));let review=app.last_layout.history_setting_review_button.unwrap();click(&mut app,&ctx,review);
        paint(&mut app,&ctx,vec![]);assert_eq!(app.model_review.as_ref().unwrap().2.history_enabled(),Some(true));
        assert_eq!(ep.count(),0);assert_eq!(local_model_setup::history_mode_status(home.path()),Some(false));
        let save=app.last_layout.model_save_button.unwrap();click(&mut app,&ctx,save);
        assert!(app.model_reload_required&&app.reviewed_agent.is_none());assert_eq!(ep.count(),0);
        paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);let reload=app.last_layout.model_reload_button.unwrap();click(&mut app,&ctx,reload);
        paint(&mut app,&ctx,vec![]);let mode=app.last_layout.agent_mode_button.unwrap();click(&mut app,&ctx,mode);
        assert_eq!(app.agent_context,AgentContextChoice::History);let preview=app.messages.iter().find(|m|m.assistant).unwrap().id;app.open_preview(preview);
        for turn in 0..2{
            app.draft=format!("Follow-up {turn}");paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
            let review=app.last_layout.agent_history_review_button.unwrap();click(&mut app,&ctx,review);paint(&mut app,&ctx,vec![]);
            assert!(app.last_layout.agent_history_review_visible);assert_eq!(ep.count(),turn);
            let id=match app.agent_view.as_ref().unwrap(){AgentView::HistoryReview{review,session,..}=>{
                assert_eq!(session,"native-one");assert_eq!(review.history.len(),2+turn*2);
                assert_eq!(review.question,format!("Follow-up {turn}"));assert_eq!(review.route,"fixture:fixture-model");
                assert!(review.history.iter().all(|m|matches!(m.role,nero_core::MessageRole::User|nero_core::MessageRole::Assistant)));
                review.id.clone()
            },_=>panic!("exact history review")};
            assert_eq!(rows(&home,"native-one").len(),before.len()+turn*2);assert!(!app.can_send());
            let dock=app.last_layout.dock.unwrap();assert!(app.last_layout.chat.unwrap().right()<=dock.left()+1.);
            let approve=app.last_layout.agent_history_approve_button.unwrap();click(&mut app,&ctx,approve);
            let end=Instant::now()+Duration::from_secs(7);
            while !app.last_layout.agent_saved&&Instant::now()<end{paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));}
            assert!(app.last_layout.agent_saved&&app.last_layout.agent_history_review_button.is_some());assert_eq!(ep.count(),turn+1);
            assert_eq!(app.agent_context,AgentContextChoice::History);
            assert!(!app.reviewed_agent.as_mut().unwrap().decide_history("native-one",&id,ReviewDecision::Approve));
            assert_eq!(rows(&home,"native-one").len(),before.len()+(turn+1)*2);
        }
        let calls=ep.requests.lock().unwrap();
        let messages=calls[1]["messages"].as_array().unwrap();
        assert_eq!(messages.len(),6);assert_eq!(messages[1]["content"],"ordinary saved context question native-one");
        assert_eq!(messages[4]["content"],"Advisory: unconditional access needs owner review. Tests not run.");
        assert_eq!(messages[5]["content"],"Follow-up 1");assert!(!calls[1].to_string().contains("PRIVATE_SYSTEM_FIXTURE"));drop(calls);
        app.draft="Denied follow-up".into();paint(&mut app,&ctx,vec![]);
        let review=app.last_layout.agent_history_review_button.unwrap();click(&mut app,&ctx,review);paint(&mut app,&ctx,vec![]);
        let deny=app.last_layout.agent_history_deny_button.unwrap();click(&mut app,&ctx,deny);paint(&mut app,&ctx,vec![]);
        assert!(app.agent_view.is_none()&&!app.can_send()&&app.composer.is_none());assert_eq!(app.draft,"Denied follow-up");assert_eq!(ep.count(),2);
        app.open_settings();paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        let review=app.last_layout.history_setting_review_button.unwrap();click(&mut app,&ctx,review);paint(&mut app,&ctx,vec![]);
        assert_eq!(app.model_review.as_ref().unwrap().2.history_enabled(),Some(false));
        let save=app.last_layout.model_save_button.unwrap();click(&mut app,&ctx,save);
        assert_eq!(local_model_setup::history_mode_status(home.path()),Some(false));assert_eq!(ep.count(),2);
    }

    #[test]
    fn reviewed_history_actual_desktop_stale_ready_or_saved_conversion_refuses_replacement(){
        for saved in [false,true]{
            let ep=Endpoint::new(Mode::SkillAdvisory);let(home,_project)=reviewed_agent_home(&ep);
            rusqlite::Connection::open(home.path().join("sessions.db")).unwrap().execute("DELETE FROM messages WHERE session_id='native-one' AND role='tool'",[]).unwrap();
            local_model_setup::save(home.path(),local_model_setup::review_history_mode(home.path(),true).unwrap()).unwrap();
            let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");let ctx=Context::default();app.prepare_agent();
            if saved{
                app.draft="Initial exact history".into();let id=app.agent_view.as_ref().unwrap().active_id().unwrap().to_owned();
                app.review_agent_history(&id);let id=app.agent_view.as_ref().unwrap().active_id().unwrap().to_owned();
                app.decide_agent_history(&id,ReviewDecision::Approve);
                let end=Instant::now()+Duration::from_secs(7);
                while !app.last_layout.agent_saved&&Instant::now()<end{paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));}
                assert!(app.last_layout.agent_saved);
            }
            let id=app.agent_view.as_ref().unwrap().active_id().unwrap().to_owned();
            let sent=ep.count();app.draft="Original unsent question".into();
            nero_agent::session_scope::delete_http_session(home.path(),"native-one").unwrap();
            nero_agent::session_scope::create_http_session(home.path(),"native-one","Replacement",None).unwrap();
            let snapshot=snapshot_http_session(home.path(),"native-one").unwrap();
            nero_agent::session_scope::append_http_turn(home.path(),"native-one",&snapshot.identity,&snapshot.revision,"Replacement question","Replacement answer",None).unwrap();
            // Directly invoke the actual owner action before the next paint;
            // it must not convert the original intent to the replacement.
            app.review_agent_history(&id);paint(&mut app,&ctx,vec![]);
            assert!(!app.last_layout.agent_history_review_visible&&!app.can_send());
            assert!(!matches!(app.agent_view,Some(AgentView::HistoryReview{..})));
            assert!(!app.reviewed_agent.as_mut().unwrap().decide_history("native-one",&id,ReviewDecision::Approve));
            assert_eq!(ep.count(),sent);assert_eq!(rows(&home,"native-one").len(),2);
        }
    }

    #[test]
    fn reviewed_history_actual_desktop_stale_projection_refuses_send(){
        let ep=Endpoint::new(Mode::SkillAdvisory);let(home,_project)=reviewed_agent_home(&ep);
        rusqlite::Connection::open(home.path().join("sessions.db")).unwrap().execute("DELETE FROM messages WHERE session_id='native-one' AND role='tool'",[]).unwrap();
        local_model_setup::save(home.path(),local_model_setup::review_history_mode(home.path(),true).unwrap()).unwrap();
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
        let ctx=Context::default();app.prepare_agent();app.draft="Review before sending".into();
        paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);let review=app.last_layout.agent_history_review_button.unwrap();click(&mut app,&ctx,review);
        paint(&mut app,&ctx,vec![]);let id=app.agent_view.as_ref().unwrap().active_id().unwrap().to_owned();
        let snapshot=snapshot_http_session(home.path(),"native-one").unwrap();
        nero_agent::session_scope::append_http_turn(home.path(),"native-one",&snapshot.identity,&snapshot.revision,"New question","New answer",None).unwrap();
        paint(&mut app,&ctx,vec![]);
        assert!(!app.last_layout.agent_history_review_visible&&app.agent_view.is_none()&&!app.can_send());
        assert!(!app.reviewed_agent.as_mut().unwrap().decide_history("native-one",&id,ReviewDecision::Approve));assert_eq!(ep.count(),0);
    }

    #[test]
    fn agent_default_actual_desktop_settings_send_and_followup_without_mode_button(){
        let ep=Endpoint::new(Mode::SkillAdvisory);let(home,_project)=reviewed_agent_home(&ep);
        let initial=std::fs::read(home.path().join("config.yaml")).unwrap();
        let before=rows(&home,"native-one");let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));
        app.select("native-one");app.draft="Agent default question".into();
        let ctx=Context::default();paint(&mut app,&ctx,vec![]);assert!(app.last_layout.agent_mode_button.is_some());
        app.open_settings();paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        let choice=app.last_layout.conversation_mode_choices.iter().find(|(choice,_)|*choice==ConversationChoice::AgentDefault).unwrap().1;
        click(&mut app,&ctx,choice);paint(&mut app,&ctx,vec![]);
        assert_eq!(app.model_review.as_ref().unwrap().2.conversation_choice(),Some(ConversationChoice::AgentDefault));
        assert_eq!(std::fs::read(home.path().join("config.yaml")).unwrap(),initial);assert_eq!(ep.count(),0);
        let save=app.last_layout.model_save_button.unwrap();click(&mut app,&ctx,save);
        assert!(app.model_reload_required&&app.default_composer.is_none()&&app.composer.is_none());
        paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        let reload=app.last_layout.model_reload_button.unwrap();click(&mut app,&ctx,reload);
        for _ in 0..2{paint(&mut app,&ctx,vec![]);}
        assert_eq!(app.conversation_mode,Some(ConversationMode::AgentDefault));assert_eq!(app.draft,"Agent default question");
        assert!(app.last_layout.default_agent_composer&&app.last_layout.agent_mode_button.is_none()&&app.can_send()&&app.composer.is_none());
        assert_eq!(app.last_layout.composer_model_label.as_deref(),Some("fixture-model"));assert_eq!(ep.count(),0);
        for (n,question) in ["Agent default question","Second explicit question"].into_iter().enumerate(){
            app.draft=question.into();paint(&mut app,&ctx,vec![]);
            let ticket=app.default_composer.as_ref().unwrap().ticket.clone();
            let send=app.last_layout.send_button.unwrap();click(&mut app,&ctx,send);
            let until=Instant::now()+Duration::from_secs(7);
            while (app.default_composer.is_none()||app.agent_view.is_some())&&Instant::now()<until{paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));}
            assert!(app.default_composer.is_some()&&app.agent_view.is_none(),"saved exact reply returns to main composer");
            assert_ne!(app.default_composer.as_ref().unwrap().ticket,ticket);
            assert_eq!(ep.count(),n+1);assert!(app.last_layout.agent_mode_button.is_none()&&app.composer.is_none());
            let calls=ep.requests.lock().unwrap();
            let messages=calls[n]["messages"].as_array().unwrap();
            assert_eq!(messages.len(),2);assert_eq!(messages.last().unwrap()["content"],question);
            assert_eq!(messages.last().unwrap()["role"],"user");drop(calls);
        }
        let after=rows(&home,"native-one");
        assert_eq!(after.len(),before.len()+4);assert_eq!(&after[..before.len()],before.as_slice());
        app.open_settings();paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        let choice=app.last_layout.conversation_mode_choices.iter().find(|(choice,_)|*choice==ConversationChoice::ChatOnly).unwrap().1;
        click(&mut app,&ctx,choice);paint(&mut app,&ctx,vec![]);
        let save=app.last_layout.model_save_button.unwrap();click(&mut app,&ctx,save);paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        let reload=app.last_layout.model_reload_button.unwrap();click(&mut app,&ctx,reload);paint(&mut app,&ctx,vec![]);
        assert_eq!(app.conversation_mode,Some(ConversationMode::ChatOnly));assert!(app.default_composer.is_none()&&app.composer.is_some()&&app.last_layout.agent_mode_button.is_none());
        assert_eq!(ep.count(),2);
    }
    #[test]
    fn agent_default_actual_desktop_stale_ticket_and_history_require_review(){
        let ep=Endpoint::new(Mode::SkillAdvisory);let(home,_project)=reviewed_agent_home(&ep);
        rusqlite::Connection::open(home.path().join("sessions.db")).unwrap().execute("DELETE FROM messages WHERE session_id='native-one' AND role='tool'",[]).unwrap();
        local_model_setup::save(home.path(),local_model_setup::review_conversation_default(home.path(),ConversationChoice::AgentDefault).unwrap()).unwrap();
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");app.draft="Never send stale question".into();
        let ctx=Context::default();paint(&mut app,&ctx,vec![]);
        assert!(app.can_send()&&app.default_composer.is_some());
        let snapshot=snapshot_http_session(home.path(),"native-one").unwrap();
        nero_agent::session_scope::append_http_turn(home.path(),"native-one",&snapshot.identity,&snapshot.revision,"Changed question","Changed answer",None).unwrap();
        let before=rows(&home,"native-one");
        app.start_send(&ctx);paint(&mut app,&ctx,vec![]);
        assert!(app.default_composer.is_none()&&app.composer.is_none()&&!app.can_send()&&app.draft=="Never send stale question");assert_eq!(ep.count(),0);
        app.select("native-one");paint(&mut app,&ctx,vec![]);assert!(app.can_send());
        // Changing history invalidates the old question-only ticket. A
        // newly loaded valid preference changes main Send into review.
        local_model_setup::save(home.path(),local_model_setup::review_history_mode(home.path(),true).unwrap()).unwrap();
        app.start_send(&ctx);paint(&mut app,&ctx,vec![]);assert!(!app.can_send());assert_eq!(ep.count(),0);
        app.refresh();paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        assert!(app.default_composer.as_ref().is_some_and(|c|c.review_history)&&app.composer.is_none()&&app.last_layout.agent_mode_button.is_none()&&app.can_send());
        assert_eq!(app.draft,"Never send stale question");
        let details=app.last_layout.composer_details.unwrap();click(&mut app,&ctx,details);paint(&mut app,&ctx,vec![]);
        let review=app.last_layout.default_agent_context_review.unwrap();click(&mut app,&ctx,review);paint(&mut app,&ctx,vec![]);
        assert!(matches!(app.agent_view,Some(AgentView::Ready{history_enabled:true,..}))&&app.agent_context==AgentContextChoice::History);
        assert_eq!(ep.count(),0);assert_eq!(rows(&home,"native-one"),before);
        let review=app.last_layout.agent_history_review_button.unwrap();click(&mut app,&ctx,review);paint(&mut app,&ctx,vec![]);
        assert!(app.last_layout.agent_history_review_visible);let deny=app.last_layout.agent_history_deny_button.unwrap();click(&mut app,&ctx,deny);
        paint(&mut app,&ctx,vec![]);assert_eq!(ep.count(),0);assert!(!app.can_send()&&app.composer.is_none());
        // Same exact default route, stale explicit history metadata. It
        // cannot be silently treated as history-off or enter Details.
        let path=home.path().join("config.yaml");let valid=std::fs::read_to_string(&path).unwrap();
        let (prefix,history)=valid.split_once("native_reviewed_history:").unwrap();
        let changed=format!("{prefix}native_reviewed_history:{}",history.replacen("  model: fixture-model","  model: stale-model",1));
        assert_ne!(changed,valid);
        nero_config::private_file::write_private_file(&path,changed.as_bytes()).unwrap();
        assert!(local_model_setup::stale_history_preference(home.path()));
        app.refresh();paint(&mut app,&ctx,vec![]);
        assert_eq!(app.conversation_mode,Some(ConversationMode::AgentDefault));
        assert!(app.default_composer.is_none()&&app.default_context_entry.is_none()&&!app.can_send()&&app.composer.is_none());
        assert_eq!(ep.count(),0);
        nero_config::private_file::write_private_file(&path,valid.as_bytes()).unwrap();
        // Explicit choice's bound route is changed externally. No text
        // fallback on subsequent refresh, and no legacy Agent mode control.
        let path=home.path().join("config.yaml");let changed=std::fs::read_to_string(&path).unwrap().replace("model: fixture:fixture-model","model: fixture:changed-model");
        // YAML serializers may quote the route; replace only exact top-level model line.
        let changed=changed.lines().map(|line|if line.starts_with("model:"){ "model: fixture:changed-model" }else{line}).collect::<Vec<_>>().join("\n")+"\n";
        nero_config::private_file::write_private_file(&path,changed.as_bytes()).unwrap();
        app.refresh();paint(&mut app,&ctx,vec![]);
        assert_eq!(app.conversation_mode,Some(ConversationMode::ReviewRequired));assert!(app.composer.is_none()&&app.default_composer.is_none()&&!app.can_send()&&app.last_layout.agent_mode_button.is_none());
        assert_eq!(ep.count(),0);assert_eq!(rows(&home,"native-one"),before);
    }

    #[test]
    fn agent_default_actual_desktop_history_main_send_requires_new_exact_review_each_turn(){
        let ep=Endpoint::new(Mode::SkillAdvisory);let(home,_project)=reviewed_agent_home(&ep);
        rusqlite::Connection::open(home.path().join("sessions.db")).unwrap().execute("DELETE FROM messages WHERE session_id='native-one' AND role='tool'",[]).unwrap();
        local_model_setup::save(home.path(),local_model_setup::review_conversation_default(home.path(),ConversationChoice::AgentDefault).unwrap()).unwrap();
        local_model_setup::save(home.path(),local_model_setup::review_history_mode(home.path(),true).unwrap()).unwrap();
        let before=rows(&home,"native-one");let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
        let ctx=Context::default();paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        assert!(app.default_composer.as_ref().is_some_and(|c|c.review_history)&&app.last_layout.agent_mode_button.is_none()&&app.composer.is_none());
        for (n,question) in ["First reviewed follow-up","Second reviewed follow-up"].into_iter().enumerate(){
            app.draft=question.into();paint(&mut app,&ctx,vec![]);
            let prior=rows(&home,"native-one");
            let expected:Vec<_>=app.messages.iter().map(|m|(if m.assistant{"assistant"}else{"user"},m.text.clone())).collect();
            let old_ticket=app.default_composer.as_ref().unwrap().ticket.clone();
            assert!(app.can_send());let send=app.last_layout.send_button.unwrap();click(&mut app,&ctx,send);paint(&mut app,&ctx,vec![]);
            assert!(app.last_layout.agent_history_review_visible&&app.last_layout.agent_mode_button.is_none()&&!app.can_send());
            assert_eq!(app.draft,question);assert_eq!(ep.count(),n);assert_eq!(rows(&home,"native-one"),prior);
            let review_id=match app.agent_view.as_ref().unwrap(){
                AgentView::HistoryReview{review,session,..}=>{
                    assert_eq!(session,"native-one");assert_eq!(review.question,question);assert_eq!(review.route,"fixture:fixture-model");
                    assert_eq!(review.destination,format!("http://{}/v1",ep.addr));
                    assert_eq!(review.history.len(),expected.len());
                    for (message,(role,content)) in review.history.iter().zip(&expected){
                        assert_eq!(message.role,if *role=="user"{nero_core::MessageRole::User}else{nero_core::MessageRole::Assistant});
                        assert_eq!(message.content.as_deref(),Some(content.as_str()));
                    }
                    review.id.clone()
                },_=>panic!("expected exact main history review")
            };
            assert!(!app.reviewed_agent.as_mut().unwrap().decide_skill("native-one",&review_id,ReviewDecision::Approve));
            assert!(!app.reviewed_agent.as_mut().unwrap().submit_default_conversation("native-one",&old_ticket,question.into()));
            assert_eq!(ep.count(),n);
            let approve=app.last_layout.agent_history_approve_button.unwrap();click(&mut app,&ctx,approve);
            let until=Instant::now()+Duration::from_secs(7);
            while (app.default_composer.is_none()||app.agent_view.is_some())&&Instant::now()<until{paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));}
            assert!(app.default_composer.as_ref().is_some_and(|c|c.review_history&&c.ticket!=old_ticket)&&app.agent_view.is_none());
            assert!(app.last_layout.agent_mode_button.is_none()&&app.composer.is_none());assert_eq!(ep.count(),n+1);
            let requests=ep.requests.lock().unwrap();let wire=requests[n]["messages"].as_array().unwrap();
            assert_eq!(wire.len(),expected.len()+2);
            for (msg,(role,content)) in wire[1..].iter().zip(&expected){assert_eq!(msg["role"],*role);assert_eq!(msg["content"],content.as_str());}
            assert_eq!(wire.last().unwrap()["content"],question);drop(requests);
            let after=rows(&home,"native-one");assert_eq!(after.len(),prior.len()+2);assert_eq!(&after[..prior.len()],prior.as_slice());
        }
        let after=rows(&home,"native-one");assert_eq!(after.len(),before.len()+4);
        app.draft="Denied next follow-up".into();paint(&mut app,&ctx,vec![]);
        let send=app.last_layout.send_button.unwrap();click(&mut app,&ctx,send);paint(&mut app,&ctx,vec![]);
        assert!(app.last_layout.agent_history_review_visible);let deny=app.last_layout.agent_history_deny_button.unwrap();click(&mut app,&ctx,deny);paint(&mut app,&ctx,vec![]);
        assert!(app.agent_view.is_none()&&app.default_composer.is_none()&&app.composer.is_none()&&!app.can_send());
        assert_eq!(app.draft,"Denied next follow-up");assert_eq!(ep.count(),2);assert_eq!(rows(&home,"native-one"),after);
    }

    #[test]
    fn agent_default_actual_desktop_pending_scope_change_hides_old_question(){
        let ep=Endpoint::new(Mode::Blocked);let(home,_project)=reviewed_agent_home(&ep);
        local_model_setup::save(home.path(),local_model_setup::review_conversation_default(home.path(),ConversationChoice::AgentDefault).unwrap()).unwrap();
        let before=rows(&home,"native-one");let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
        app.draft="Original exact pending question".into();let ctx=Context::default();
        for _ in 0..2{paint(&mut app,&ctx,vec![]);}
        let send=app.last_layout.send_button.unwrap();click(&mut app,&ctx,send);
        let until=Instant::now()+Duration::from_secs(5);
        while ep.count()<1&&Instant::now()<until{paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));}
        assert_eq!(ep.count(),1);paint(&mut app,&ctx,vec![]);
        assert!(app.default_pending_scope.is_some()&&app.last_layout.pending_message_rect.is_some());
        // Deliberately violate normal scoped writer in synthetic fixture to
        // simulate unexpected external same-ID revision replacement.
        rusqlite::Connection::open(home.path().join("sessions.db")).unwrap().execute("UPDATE sessions SET title='Externally changed scope' WHERE id='native-one'",[]).unwrap();
        paint(&mut app,&ctx,vec![]);
        assert!(app.default_pending_scope.is_none()&&app.agent_sent_draft.is_none()&&app.last_layout.pending_message_rect.is_none());
        ep.finish();
        let until=Instant::now()+Duration::from_secs(7);
        while !matches!(app.agent_view,Some(AgentView::Failed{..}))&&Instant::now()<until{paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));}
        assert!(matches!(app.agent_view,Some(AgentView::Failed{..})));assert!(app.draft.is_empty()&&!app.can_send());
        assert_eq!(ep.count(),1);assert_eq!(rows(&home,"native-one"),before);
    }

    #[test]
    fn agent_setting_actual_desktop_enable_disable_requires_exact_reload(){
        let ep=Endpoint::new(Mode::ReviewedAgent);
        let(home,_project)=reviewed_agent_home(&ep);
        let path=home.path().join("config.yaml");
        let initial=std::fs::read_to_string(&path).unwrap().replace("native_reviewed_agent: true","native_reviewed_agent: false");
        nero_config::private_file::write_private_file(&path,initial.as_bytes()).unwrap();
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
        let ctx=Context::default();paint(&mut app,&ctx,vec![]);assert!(app.last_layout.agent_mode_button.is_none());
        for enabled in [true,false]{
            app.open_settings();paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
            assert_eq!(app.agent_setting_status,Some(!enabled));
            let before=std::fs::read(&path).unwrap();
            let button=app.last_layout.agent_setting_review_button.unwrap();click(&mut app,&ctx,button);
            paint(&mut app,&ctx,vec![]);assert_eq!(app.model_review.as_ref().unwrap().2.agent_enabled(),Some(enabled));
            assert_eq!(std::fs::read(&path).unwrap(),before);assert_eq!(ep.count(),0);
            let save=app.last_layout.model_save_button.unwrap();click(&mut app,&ctx,save);
            assert!(app.model_reload_required&&app.model_saved.is_some()&&app.reviewed_agent.is_none()&&app.text_context.is_none());
            assert_eq!(local_model_setup::agent_mode_status(home.path()),Some(enabled));assert_eq!(ep.count(),0);
            paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
            let reload=app.last_layout.model_reload_button.unwrap();click(&mut app,&ctx,reload);
            paint(&mut app,&ctx,vec![]);assert!(!app.model_reload_required&&app.last_layout.composer_enabled);
            assert_eq!(app.last_layout.agent_mode_button.is_some(),enabled);assert_eq!(ep.count(),0);
        }
    }

    #[test]
    fn actual_compact_model_pill_uses_configured_model_and_existing_settings(){
        let ep=Endpoint::new(Mode::Blocked);let home=home(&ep,"real composer pill");
        let before=rows(&home,"native-one");let config=std::fs::read(home.path().join("config.yaml")).unwrap();
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
        let ctx=Context::default();app.dark=Some(true);
        fn check(app:&Desktop){
            let proof=&app.last_layout;let frame=proof.composer_rect.unwrap();let editor=proof.composer_editor.unwrap();
            let model=proof.composer_model_pill.unwrap();let send=proof.send_button.unwrap();let chat=proof.chat.unwrap();
            eprintln!("geometry chat={chat:?} frame={frame:?} editor={editor:?} model={model:?} send={send:?}");
            assert!(frame.contains_rect(model)&&frame.contains_rect(send)&&frame.contains_rect(editor));
            assert!(chat.contains_rect(frame),"composer outside available chat {chat:?} {frame:?}");
            assert!((send.width()-28.).abs()<=1.&&(send.height()-28.).abs()<=1.);
            assert!((model.height()-28.).abs()<=1.&&model.width()<=133.);
            assert!(model.right()<=send.left()+1.&&(model.center().y-send.center().y).abs()<=1.);
            assert!(send.right()>=frame.right()-12.&&editor.bottom()<=model.top()+1.);
            assert!(editor.height()<=101.,"bounded scrolling editor {editor:?}");
            assert_eq!(proof.configure_model,Some(model));
        }
        app.draft="Keep this unsent draft".into();
        for _ in 0..2{paint(&mut app,&ctx,vec![]);}
        check(&app);assert_eq!(app.last_layout.composer_model_label.as_deref(),Some("local-desktop"));
        assert_eq!(ep.count(),0);assert_eq!(rows(&home,"native-one"),before);
        let pill=app.last_layout.composer_model_pill.unwrap();click(&mut app,&ctx,pill);paint(&mut app,&ctx,vec![]);
        assert!(app.last_layout.model_menu_visible&&!app.show_settings);
        let manual=app.last_layout.model_menu_manual.unwrap();click(&mut app,&ctx,manual);
        assert!(app.show_settings&&app.model_review.is_none());
        assert_eq!(app.drafts.get("native-one").map(String::as_str),Some("Keep this unsent draft"));
        assert_eq!(std::fs::read(home.path().join("config.yaml")).unwrap(),config);assert_eq!(ep.count(),0);
        app.select("native-one");assert_eq!(app.draft,"Keep this unsent draft");
        for _ in 0..2{paint(&mut app,&ctx,vec![]);}
        let send=app.last_layout.send_button.unwrap();click(&mut app,&ctx,send);
        assert!(app.pending.is_some());paint(&mut app,&ctx,vec![]);
        assert_eq!(app.last_layout.composer_model_label.as_deref(),Some("Sending…"));
        assert!(!app.can_send());check(&app);
        let pill=app.last_layout.composer_model_pill.unwrap();click(&mut app,&ctx,pill);
        assert!(!app.show_settings&&app.pending.is_some(),"no model navigation during a pending request");
        let send=app.last_layout.send_button.unwrap();click(&mut app,&ctx,send);
        let until=Instant::now()+Duration::from_secs(5);
        while ep.count()==0&&Instant::now()<until{paint(&mut app,&ctx,vec![]);thread::sleep(Duration::from_millis(10));}
        assert_eq!(ep.count(),1);ep.finish();await_turn(&mut app,&ctx);
        assert_eq!(rows(&home,"native-one").len(),before.len()+2);assert_eq!(ep.count(),1);
        assert_eq!(app.last_layout.composer_model_label.as_deref(),Some("local-desktop"));
        // Narrow and long draft still keep both bottom-right controls
        // accessible, and the editor remains scroll bounded.
        app.draft="A long line of synthetic text to wrap in the compact editor. ".repeat(100);
        for width in [1280.,765.,375.]{
            for _ in 0..2{
                let output=ctx.run(egui::RawInput{screen_rect:Some(Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(width,900.))),..Default::default()},|c|app.paint(c));
                assert!(!output.shapes.is_empty());
            }
            check(&app);
        }
        assert_eq!(ep.count(),1);assert_eq!(std::fs::read(home.path().join("config.yaml")).unwrap(),config);
        // No loaded composer does not masquerade as a configured model.
        app.composer=None;paint(&mut app,&ctx,vec![]);
        assert_eq!(app.last_layout.composer_model_label.as_deref(),Some("Configure model"));assert!(!app.can_send());
    }

    fn configured_model_fixture(ep:&Endpoint,alternate:&Endpoint)->(tempfile::TempDir,tempfile::TempDir){
        let(home,project)=reviewed_agent_home(ep);
        let config=format!("model: 'fixture:fixture-model'\nnative_reviewed_agent: true\nllm_providers:\n  fixture:\n    base_url: 'http://{}/v1'\n    model: 'fixture-model'\n  alternate:\n    base_url: 'http://{}/v1'\n    model: 'alternate-model'\n  hidden:\n    base_url: 'http://{}/v1'\n    model: 'hidden-model'\n    api_key: 'FIXTURE_PRIVATE_KEY'\n",ep.addr,alternate.addr,ep.addr);
        nero_config::private_file::write_private_file(&home.path().join("config.yaml"),config.as_bytes()).unwrap();
        (home,project)
    }

    #[test]
    fn actual_configured_model_menu_review_save_reload_and_no_implicit_route(){
        let ep=Endpoint::new(Mode::SkillAdvisory);let alternate=Endpoint::new(Mode::Success);
        let(home,_project)=configured_model_fixture(&ep,&alternate);
        local_model_setup::save(home.path(),local_model_setup::review_conversation_default(home.path(),ConversationChoice::AgentDefault).unwrap()).unwrap();
        local_model_setup::save(home.path(),local_model_setup::review_history_mode(home.path(),true).unwrap()).unwrap();
        let path=home.path().join("config.yaml");let initial=std::fs::read(&path).unwrap();let before=rows(&home,"native-one");
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");app.draft="Draft across model selection".into();
        let ctx=Context::default();paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        assert_eq!(app.last_layout.composer_model_label.as_deref(),Some("fixture-model"));assert!(app.can_send());
        let pill=app.last_layout.composer_model_pill.unwrap();click(&mut app,&ctx,pill);paint(&mut app,&ctx,vec![]);
        assert!(app.last_layout.model_menu_visible&&app.model_menu.is_some()&&!app.show_settings&&!app.can_send());
        assert_eq!(app.last_layout.model_menu_rows.iter().map(|(route,selected,_)|(route.as_str(),*selected)).collect::<Vec<_>>(),
            vec![("alternate:alternate-model",false),("fixture:fixture-model",true)]);
        let current=app.last_layout.model_menu_rows.iter().find(|(_,selected,_)|*selected).unwrap().2;
        click(&mut app,&ctx,current);paint(&mut app,&ctx,vec![]);
        assert!(!app.show_settings&&app.model_review.is_none());assert_eq!(ep.count()+alternate.count(),0);
        // Disabled current selection cannot begin a review; reopen the menu
        // only if the native popup closed after that actual click.
        if !app.last_layout.model_menu_visible{
            let pill=app.last_layout.composer_model_pill.unwrap();click(&mut app,&ctx,pill);paint(&mut app,&ctx,vec![]);
        }
        let option=app.last_layout.model_menu_rows.iter().find(|(name,_,_)|name=="alternate:alternate-model").unwrap().2;
        click(&mut app,&ctx,option);paint(&mut app,&ctx,vec![]);
        assert!(app.show_settings&&app.last_layout.model_review_visible&&app.model_menu.is_none());
        let review=&app.model_review.as_ref().unwrap().2;
        assert!(review.configured_route());assert_eq!(review.route(),"alternate:alternate-model");
        assert_eq!(review.endpoint(),format!("http://{}/v1",alternate.addr));
        assert_eq!(app.drafts.get("native-one").map(String::as_str),Some("Draft across model selection"));
        assert_eq!(std::fs::read(&path).unwrap(),initial);assert_eq!(ep.count()+alternate.count(),0);
        let save=app.last_layout.model_save_button.unwrap();click(&mut app,&ctx,save);paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        assert!(app.model_reload_required&&app.composer.is_none()&&app.default_composer.is_none());assert_eq!(ep.count()+alternate.count(),0);
        let changed=std::fs::read_to_string(&path).unwrap();assert!(changed.contains("alternate:alternate-model")&&changed.contains("FIXTURE_PRIVATE_KEY"));
        assert_eq!(local_model_setup::conversation_mode_status(home.path()),Some(ConversationMode::ReviewRequired));
        let reload=app.last_layout.model_reload_button.unwrap();click(&mut app,&ctx,reload);paint(&mut app,&ctx,vec![]);
        assert!(app.composer.is_none()&&app.default_composer.is_none()&&!app.can_send());
        assert_eq!(app.draft,"Draft across model selection");
        assert_eq!(ep.count()+alternate.count(),0);assert_eq!(rows(&home,"native-one"),before);
        // An exact new conversation choice is separately reviewed after route
        // change. For this fixture choose text-only to verify real send to
        // the newly selected local model, with no fallback to old endpoint.
        app.open_settings();paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        let choice=app.last_layout.conversation_mode_choices.iter().find(|(choice,_)|*choice==ConversationChoice::ChatOnly).unwrap().1;
        click(&mut app,&ctx,choice);paint(&mut app,&ctx,vec![]);
        let save=app.last_layout.model_save_button.unwrap();click(&mut app,&ctx,save);paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        let reload=app.last_layout.model_reload_button.unwrap();click(&mut app,&ctx,reload);paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        assert_eq!(app.last_layout.composer_model_label.as_deref(),Some("alternate-model"));assert!(app.can_send());
        assert_eq!(app.draft,"Draft across model selection");assert_eq!(ep.count()+alternate.count(),0);
        let send=app.last_layout.send_button.unwrap();click(&mut app,&ctx,send);await_turn(&mut app,&ctx);
        assert_eq!(ep.count(),0);assert_eq!(alternate.count(),1);
        assert_eq!(alternate.requests.lock().unwrap()[0]["model"],"alternate-model");assert_eq!(rows(&home,"native-one").len(),before.len()+2);
    }

    #[test]
    fn actual_configured_model_menu_rejects_stale_config_and_foreign_profile(){
        let ep=Endpoint::new(Mode::Success);let alternate=Endpoint::new(Mode::Success);
        let(home,_project)=configured_model_fixture(&ep,&alternate);
        let(other,_project)=configured_model_fixture(&ep,&alternate);
        let path=home.path().join("config.yaml");let original=std::fs::read(&path).unwrap();
        let foreign=std::fs::read(other.path().join("config.yaml")).unwrap();
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");app.draft="Original draft".into();
        let ctx=Context::default();paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        let pill=app.last_layout.composer_model_pill.unwrap();click(&mut app,&ctx,pill);paint(&mut app,&ctx,vec![]);
        assert!(app.last_layout.model_menu_visible);
        // Same-byte replacement invalidates the old physical config roster.
        nero_config::private_file::write_private_file(&path,&original).unwrap();
        app.choose_configured_model("alternate:alternate-model");paint(&mut app,&ctx,vec![]);
        assert!(app.model_menu.is_none()&&!app.last_layout.model_menu_visible&&!app.show_settings&&app.model_review.is_none());
        assert_eq!(app.draft,"Original draft");assert_eq!(std::fs::read(&path).unwrap(),original);assert_eq!(ep.count()+alternate.count(),0);
        app.refresh();paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        let pill=app.last_layout.composer_model_pill.unwrap();click(&mut app,&ctx,pill);paint(&mut app,&ctx,vec![]);
        assert!(app.last_layout.model_menu_visible);
        app.set_store(Store::new(other.path().to_path_buf()));app.select("native-one");
        app.choose_configured_model("alternate:alternate-model");paint(&mut app,&ctx,vec![]);
        assert!(app.model_menu.is_none()&&!app.last_layout.model_menu_visible&&!app.show_settings&&app.model_review.is_none());
        assert_eq!(std::fs::read(other.path().join("config.yaml")).unwrap(),foreign);assert_eq!(ep.count()+alternate.count(),0);
    }

    #[test]
    fn actual_configured_model_review_revalidates_original_session_and_config_before_paint_and_save(){
        for case in ["history-revision","same-id-replaced","physical-db","same-byte-config"]{
            for direct_save in [false,true]{
                let ep=Endpoint::new(Mode::Success);let alternate=Endpoint::new(Mode::Success);
                let(home,_project)=configured_model_fixture(&ep,&alternate);
                let path=home.path().join("config.yaml");let original=std::fs::read(&path).unwrap();
                let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
                app.draft="Keep exact unsent draft".into();let ctx=Context::default();paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
                let pill=app.last_layout.composer_model_pill.unwrap();click(&mut app,&ctx,pill);paint(&mut app,&ctx,vec![]);
                let row=app.last_layout.model_menu_rows.iter().find(|(route,_,_)|route=="alternate:alternate-model").unwrap().2;
                click(&mut app,&ctx,row);paint(&mut app,&ctx,vec![]);
                assert!(app.show_settings&&app.last_layout.model_review_visible&&app.configured_review_scope.is_some());
                assert!(app.model_review.as_ref().unwrap().2.still_current(home.path()));
                assert_eq!(app.drafts.get("native-one").map(String::as_str),Some("Keep exact unsent draft"));
                let snapshot=snapshot_http_session(home.path(),"native-one").unwrap();
                match case{
                    "history-revision"=>{nero_agent::session_scope::append_http_turn(home.path(),"native-one",&snapshot.identity,&snapshot.revision,"External user","External answer",None).unwrap();}
                    "same-id-replaced"=>{
                        nero_agent::session_scope::delete_http_session(home.path(),"native-one").unwrap();
                        nero_agent::session_scope::create_http_session(home.path(),"native-one","Replacement",None).unwrap();
                        let current=snapshot_http_session(home.path(),"native-one").unwrap();
                        nero_agent::session_scope::append_http_turn(home.path(),"native-one",&current.identity,&current.revision,"Different user","Different answer",None).unwrap();
                    }
                    "physical-db"=>{
                        use std::os::unix::fs::PermissionsExt;
                        let db=home.path().join("sessions.db");let copy=home.path().join("replacement.sqlite");
                        {let conn=rusqlite::Connection::open(&db).unwrap();conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").unwrap();}
                        std::fs::copy(&db,&copy).unwrap();std::fs::set_permissions(&copy,std::fs::Permissions::from_mode(0o600)).unwrap();
                        std::fs::rename(&copy,&db).unwrap();
                        let current=snapshot_http_session(home.path(),"native-one").unwrap();
                        assert!(current.identity!=snapshot.identity);
                    }
                    "same-byte-config"=>{
                        nero_config::private_file::write_private_file(&path,&original).unwrap();
                        assert!(!app.model_review.as_ref().unwrap().2.still_current(home.path()));
                    }
                    _=>unreachable!(),
                }
                let rows_before=rows(&home,"native-one");
                if direct_save{app.save_local_model();}
                // Even without a direct save, the next paint must not expose
                // the now-obsolete selected configured route review.
                let output=ctx.run(egui::RawInput{screen_rect:Some(Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(1440.,900.))),..Default::default()},|c|app.paint(c));
                fn contains(shape:&egui::Shape,text:&str)->bool{
                    match shape{egui::Shape::Text(value)=>value.galley.text().contains(text),egui::Shape::Vec(children)=>children.iter().any(|s|contains(s,text)),_=>false}
                }
                assert!(!output.shapes.iter().any(|s|contains(&s.shape,"alternate:alternate-model")),"stale configured review literal: {case}");
                assert!(app.model_review.is_none()&&app.configured_review_scope.is_none()&&!app.last_layout.model_review_visible&&app.last_layout.model_save_button.is_none());
                app.save_local_model();assert_eq!(std::fs::read(&path).unwrap(),original);
                assert_eq!(app.drafts.get("native-one").map(String::as_str),Some("Keep exact unsent draft"));
                assert_eq!(ep.count()+alternate.count(),0);assert_eq!(rows(&home,"native-one"),rows_before);
                assert!(!app.model_reload_required&&app.model_saved.is_none());
            }
        }
    }

    fn timing_config_fixture(ep:&Endpoint)->(tempfile::TempDir,tempfile::TempDir){
        let(home,project)=reviewed_agent_home(ep);
        let path=home.path().join("config.yaml");
        let mut raw=std::fs::read_to_string(&path).unwrap();raw.push_str("\nlocal_fixture_extension:\n  opaque: keep-this-value\n");
        nero_config::private_file::write_private_file(&path,raw.as_bytes()).unwrap();
        local_model_setup::save(home.path(),local_model_setup::review_conversation_default(home.path(),ConversationChoice::AgentDefault).unwrap()).unwrap();
        (home,project)
    }
    fn timing_other_yaml(home:&tempfile::TempDir)->Vec<String>{
        // The fixture was already emitted by the normalized reviewed
        // config writer. Remove only this known top-level timing block;
        // compare every other serialized line, including unknown fields.
        let raw=std::fs::read_to_string(home.path().join("config.yaml")).unwrap();
        let mut in_timing=false;let mut kept=Vec::new();
        for line in raw.lines(){
            if line.starts_with("native_reviewed_timing:"){in_timing=true;continue;}
            if in_timing&&line.starts_with(' '){continue;}
            in_timing=false;kept.push(line.to_owned());
        }
        kept
    }
    fn timing_click_choice(app:&mut Desktop,ctx:&Context,choice:AgentTimingChoice,size:egui::Vec2){
        paint_at(app,ctx,size,vec![]);paint_at(app,ctx,size,vec![]);
        let control=app.last_layout.timing_setting_choices.iter().find(|(candidate,_)|*candidate==choice).unwrap().1;
        assert!(Rect::from_min_size(egui::Pos2::ZERO,size).contains_rect(control),"timing setting control must be reachable");
        click_at(app,ctx,size,control);paint_at(app,ctx,size,vec![]);
        assert!(app.last_layout.timing_setting_review_visible&&app.model_review.as_ref().is_some_and(|(_,_,review)|review.timing_choice()==Some(choice)));
    }
    #[test]
    fn agent_timing_actual_desktop_review_cancel_save_reload_and_clear(){
        let ep=Endpoint::new(Mode::SkillAdvisory);let(home,_project)=timing_config_fixture(&ep);
        let path=home.path().join("config.yaml");let before=rows(&home,"native-one");let initial=std::fs::read(&path).unwrap();let unrelated=timing_other_yaml(&home);
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
        app.draft="Retained timing setting draft".into();
        let ctx=Context::default();let size=egui::vec2(1440.,1200.);
        app.open_settings();timing_click_choice(&mut app,&ctx,AgentTimingChoice::ReadOnlySlow,size);
        assert_eq!(std::fs::read(&path).unwrap(),initial);assert_eq!(ep.count(),0);
        let cancel=app.last_layout.timing_setting_cancel.unwrap();click_at(&mut app,&ctx,size,cancel);paint_at(&mut app,&ctx,size,vec![]);
        assert!(app.model_review.is_none()&&!app.model_reload_required);
        assert_eq!(std::fs::read(&path).unwrap(),initial);
        timing_click_choice(&mut app,&ctx,AgentTimingChoice::ReadOnlySlow,size);
        let save=app.last_layout.model_save_button.unwrap();click_at(&mut app,&ctx,size,save);paint_at(&mut app,&ctx,size,vec![]);
        assert!(app.model_reload_required&&app.model_saved.is_some()&&app.default_composer.is_none()&&app.composer.is_none());
        assert_eq!(local_model_setup::agent_timing_status(home.path()),Some(AgentTimingMode::ReadOnlySlow));
        assert_eq!(timing_other_yaml(&home),unrelated);assert_eq!(ep.count(),0);
        app.refresh();paint_at(&mut app,&ctx,size,vec![]);paint_at(&mut app,&ctx,size,vec![]);
        assert!(app.model_reload_required&&!app.can_send(),"refresh must not silently reload");
        let reload=app.last_layout.model_reload_button.unwrap();click_at(&mut app,&ctx,size,reload);paint_at(&mut app,&ctx,size,vec![]);
        assert!(!app.model_reload_required&&!app.show_settings&&app.draft=="Retained timing setting draft");
        assert!(app.reviewed_agent.as_ref().is_some_and(|host|host.destination().is_some())&&app.default_composer.is_some()&&app.can_send(),"explicit reload restores exact reviewed Agent composer");
        assert!(app.last_layout.agent_mode_button.is_none()&&app.last_layout.timing_setting_choices.is_empty());
        assert_eq!(ep.count(),0);
        // Explicit Standard clears only timing metadata after review/save/reload.
        app.open_settings();timing_click_choice(&mut app,&ctx,AgentTimingChoice::Standard,size);
        let save=app.last_layout.model_save_button.unwrap();click_at(&mut app,&ctx,size,save);paint_at(&mut app,&ctx,size,vec![]);
        assert!(app.model_reload_required);
        assert_eq!(local_model_setup::agent_timing_status(home.path()),Some(AgentTimingMode::Standard));assert_eq!(timing_other_yaml(&home),unrelated);
        let reload=app.last_layout.model_reload_button.unwrap();click_at(&mut app,&ctx,size,reload);paint_at(&mut app,&ctx,size,vec![]);
        assert!(!app.model_reload_required&&app.draft=="Retained timing setting draft");
        assert!(app.reviewed_agent.as_ref().is_some_and(|host|host.destination().is_some())&&app.default_composer.is_some()&&app.can_send(),"explicit reload restores exact reviewed Agent composer");
        assert_eq!(ep.count(),0);assert_eq!(rows(&home,"native-one"),before);
    }

    #[test]
    fn agent_timing_actual_desktop_stale_review_and_explicit_stale_clear_fail_closed(){
        let ep=Endpoint::new(Mode::SkillAdvisory);let(home,_project)=timing_config_fixture(&ep);
        let path=home.path().join("config.yaml");
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");app.draft="Keep timing draft".into();
        let ctx=Context::default();let size=egui::vec2(1440.,1200.);app.open_settings();
        for paint_first in [true,false]{
            timing_click_choice(&mut app,&ctx,AgentTimingChoice::ReadOnlySlow,size);
            let raw=std::fs::read(&path).unwrap();nero_config::private_file::write_private_file(&path,&raw).unwrap(); // same byte replacement
            if paint_first{paint_at(&mut app,&ctx,size,vec![]);}else{app.save_local_model();paint_at(&mut app,&ctx,size,vec![]);}
            assert!(app.model_review.is_none()&&!app.last_layout.timing_setting_review_visible&&app.model_saved.is_none());
            assert_eq!(std::fs::read(&path).unwrap(),raw);assert_eq!(ep.count(),0);
        }
        // Create a valid saved slow preference, then change an unrelated
        // config property. It is ReviewRequired rather than Standard.
        local_model_setup::save(home.path(),local_model_setup::review_agent_timing(home.path(),AgentTimingChoice::ReadOnlySlow).unwrap()).unwrap();
        let existing=std::fs::read_to_string(&path).unwrap();
        let changed=existing.replace("keep-this-value","new-owner-value");assert_ne!(changed,existing);
        nero_config::private_file::write_private_file(&path,changed.as_bytes()).unwrap();
        paint_at(&mut app,&ctx,size,vec![]);assert_eq!(app.last_layout.timing_setting_status,Some(AgentTimingMode::ReviewRequired));
        let unrelated=timing_other_yaml(&home);
        timing_click_choice(&mut app,&ctx,AgentTimingChoice::Standard,size);
        let save=app.last_layout.model_save_button.unwrap();click_at(&mut app,&ctx,size,save);paint_at(&mut app,&ctx,size,vec![]);
        assert!(app.model_reload_required);assert_eq!(local_model_setup::agent_timing_status(home.path()),Some(AgentTimingMode::Standard));assert_eq!(timing_other_yaml(&home),unrelated);
        let reload=app.last_layout.model_reload_button.unwrap();click_at(&mut app,&ctx,size,reload);paint_at(&mut app,&ctx,size,vec![]);
        assert!(!app.model_reload_required&&app.draft=="Keep timing draft");
        assert!(app.reviewed_agent.as_ref().is_some_and(|host|host.destination().is_some())&&app.default_composer.is_some()&&app.can_send(),"explicit reload restores exact reviewed Agent composer");
        // Invalid timing metadata is not silently converted to Standard.
        let malformed=std::fs::read_to_string(&path).unwrap()+"\nnative_reviewed_timing: not-a-reviewed-preference\n";
        nero_config::private_file::write_private_file(&path,malformed.as_bytes()).unwrap();
        let raw=std::fs::read(&path).unwrap();
        app.open_settings();paint_at(&mut app,&ctx,size,vec![]);
        assert!(app.last_layout.timing_setting_status.is_none()&&app.last_layout.timing_setting_choices.is_empty());
        app.review_timing_setting(AgentTimingChoice::Standard);assert!(app.model_review.is_none());
        app.save_local_model();assert_eq!(std::fs::read(&path).unwrap(),raw);assert_eq!(ep.count(),0);
    }

    #[test]
    fn local_model_setup_actual_review_save_reload_and_explicit_chat_send(){
        let ep=Endpoint::new(Mode::Success);let home=home(&ep,"local model setup fixture");
        let path=home.path().join("config.yaml");let initial=std::fs::read(&path).unwrap();
        let before=rows(&home,"native-one");
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
        app.draft="Preserved setup draft".into();
        let ctx=Context::default();paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        let configure=app.last_layout.configure_model.expect("configured chat has real model settings access");
        click(&mut app,&ctx,configure);paint(&mut app,&ctx,vec![]);
        assert!(app.last_layout.model_menu_visible&&!app.show_settings);
        let manual=app.last_layout.model_menu_manual.unwrap();click(&mut app,&ctx,manual);assert!(app.show_settings);
        app.model_name="qwen3.5:0.8b".into();app.model_port=ep.addr.port().to_string();
        paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        let review=app.last_layout.model_review_button.unwrap();click(&mut app,&ctx,review);
        paint(&mut app,&ctx,vec![]);assert!(app.last_layout.model_review_visible);
        assert_eq!(std::fs::read(&path).unwrap(),initial);assert_eq!(ep.count(),0);
        let save=app.last_layout.model_save_button.unwrap();click(&mut app,&ctx,save);
        assert!(app.model_reload_required&&app.model_saved.is_some()&&app.text_context.is_none()&&app.composer.is_none());
        assert_eq!(ep.count(),0);assert_eq!(rows(&home,"native-one"),before);
        let stored=std::fs::read_to_string(&path).unwrap();
        assert!(stored.contains("nero-local:qwen3.5:0.8b"));assert!(stored.contains("synthetic-not-a-real-key"));
        assert!(stored.contains("fixture:"));
        // Ordinary navigation/refresh is not an implicit reload.
        app.refresh();paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        assert!(app.model_reload_required&&!app.last_layout.composer_enabled&&app.composer.is_none());
        let reload=app.last_layout.model_reload_button.unwrap();click(&mut app,&ctx,reload);
        paint(&mut app,&ctx,vec![]);assert!(!app.model_reload_required&&app.last_layout.composer_enabled);
        assert!(app.composer.as_ref().unwrap().destination.contains("nero-local:qwen3.5:0.8b"));
        assert_eq!(app.draft,"Preserved setup draft");assert_eq!(ep.count(),0);
        let send=app.last_layout.send_button.unwrap();click(&mut app,&ctx,send);await_turn(&mut app,&ctx);
        assert_eq!(ep.count(),1);
        assert_eq!(ep.requests.lock().unwrap()[0]["model"],"qwen3.5:0.8b");
        assert!(!ep.headers.lock().unwrap()[0].to_ascii_lowercase().contains("authorization:"));
        let after=rows(&home,"native-one");
        assert_eq!(after.len(),before.len()+2);
        assert_eq!(&after[..before.len()],before.as_slice());
    }

    #[test]
    fn local_model_setup_stale_review_and_profile_switch_cannot_save(){
        let ep=Endpoint::new(Mode::Success);let original_home=home(&ep,"stale fixture");
        let path=original_home.path().join("config.yaml");
        let mut app=Desktop::from_store(Store::new(original_home.path().to_path_buf()));app.select("native-one");
        app.open_settings();app.model_name="model:latest".into();app.model_port=ep.addr.port().to_string();
        app.review_local_model();assert!(app.model_review.is_some());
        let changed=std::fs::read_to_string(&path).unwrap()+"\n# changed after review\n";
        nero_config::private_file::write_private_file(&path,changed.as_bytes()).unwrap();
        app.save_local_model();
        assert!(app.model_reload_required&&app.model_saved.is_none()&&app.composer.is_none());
        assert_eq!(std::fs::read(&path).unwrap(),changed.as_bytes());assert_eq!(ep.count(),0);
        app.review_local_model();assert!(app.model_review.is_some());
        let second=home(&ep,"another fixture");let second_bytes=std::fs::read(second.path().join("config.yaml")).unwrap();
        app.set_store(Store::new(second.path().to_path_buf()));
        assert!(app.model_review.is_none());app.save_local_model();
        assert_eq!(std::fs::read(second.path().join("config.yaml")).unwrap(),second_bytes);assert_eq!(ep.count(),0);
    }

    #[test]
    fn conversation_first_geometry_keeps_empty_composer_centered_and_panels_independent() {
        let ep=Endpoint::new(Mode::Success);
        let home=home(&ep,"layout fixture");
        nero_agent::session_scope::create_http_session(home.path(),"empty-layout","New chat",None).unwrap();
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));
        app.select("empty-layout");
        let ctx=Context::default();
        paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        fn check_column(proof:&LayoutProof){
            let chat=proof.chat.unwrap();let column=proof.conversation_column.unwrap();let composer=proof.composer_rect.unwrap();
            assert!(column.width()<=721., "text column exceeds readable max: {column:?}");
            assert!((column.center().x-chat.center().x).abs()<=2., "column not centered: {column:?} vs {chat:?}");
            assert!(composer.width()<=721.&&composer.left()>=chat.left()&&composer.right()<=chat.right(), "composer exceeds available chat: {composer:?}");
            assert!((composer.center().x-column.center().x).abs()<=3., "composer not centered in column");
            assert!(proof.composer_details.is_some());
        }
        check_column(&app.last_layout);
        let empty=app.last_layout.empty_prompt.unwrap();let composer=app.last_layout.composer_rect.unwrap();
        assert!(composer.top()>=empty.bottom()&&composer.top()-empty.bottom()<=48.);
        let chat=app.last_layout.chat.unwrap();
        assert!((empty.center().y-chat.center().y).abs()<chat.height()*0.30);
        assert!(app.last_layout.rename_button.is_some()&&app.last_layout.composer_enabled);
        assert_eq!(app.last_layout.response_mode,Some(ResponseMode::Single));
        app.select("native-one");
        let preview=app.messages.iter().find(|m|m.assistant).unwrap().id;
        app.open_preview(preview);app.draft="Unsent layout fixture".into();
        let original_title=app.selected.as_ref().unwrap().title.clone();
        app.selected.as_mut().unwrap().title="A very long conversation title without truncation ".repeat(12);
        paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        check_column(&app.last_layout);
        assert!(app.last_layout.empty_prompt.is_none());
        let dock=app.last_layout.dock.unwrap();let chat=app.last_layout.chat.unwrap();
        assert!(chat.right()<=dock.left()+1.);
        app.overlay_open=true;paint(&mut app,&ctx,vec![]);
        let overlay=app.last_layout.overlay.unwrap();
        assert!(overlay.intersects(chat)&&overlay.right()<=dock.left()+1.);
        check_column(&app.last_layout);
        assert_eq!(app.tabs.active,Some(preview));assert_eq!(app.draft,"Unsent layout fixture");
        // Compact and large desktop surfaces use the same bounded column.
        app.close_workspace();app.tabs.open.clear();app.tabs.active=None;
        app.selected.as_mut().unwrap().title=original_title;
        for width in [640.,2000.]{
            let ctx=Context::default();
            for _ in 0..2{
                let raw=egui::RawInput{screen_rect:Some(Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(width,900.))),..Default::default()};
                assert!(!ctx.run(raw,|ctx|app.paint(ctx)).shapes.is_empty());
            }
            check_column(&app.last_layout);
        }
        assert_eq!(ep.count(),0);
    }

    #[test]
    fn desktop_utc_owner_pilot_paint_exact_approve_no_history_or_forwarding(){
        let ep=Endpoint::new(Mode::UtcProposal);
        let home=utc_home(&ep);
        let before=rows(&home,"native-one");
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
        let preview=app.messages.iter().find(|m|m.assistant).unwrap().id;
        app.open_preview(preview);app.draft="Keep this draft".into();
        let ctx=Context::default();paint(&mut app,&ctx,vec![]);
        // Let egui settle its first-frame scroll/content rounding before
        // recording panel geometry; remaining sub-point fractional edges
        // must not be mistaken for a displaced independent panel.
        paint(&mut app,&ctx,vec![]);
        fn assert_same_panel(actual:Option<Rect>, expected:Option<Rect>){
            let actual=actual.expect("panel must remain present");
            let expected=expected.expect("baseline panel must be present");
            let edges=[actual.left()-expected.left(),actual.right()-expected.right(),
                actual.top()-expected.top(),actual.bottom()-expected.bottom()];
            assert!(edges.iter().all(|d|d.abs()<=1.0),"panel shifted: {actual:?} vs {expected:?}");
        }
        assert!(app.last_layout.utc_visible&&app.last_layout.utc_start.is_some());
        assert!(app.last_layout.utc_reply_start.is_none());
        assert!(app.can_send()&&app.can_rename());
        assert_eq!(ep.count(),0);
        let layout=app.last_layout.clone();
        let start=app.last_layout.utc_start.unwrap();click(&mut app,&ctx,start);
        ep.wait_for_request();
        await_utc_review(&mut app,&ctx);
        assert!(app.utc_turn.is_some()&&!app.can_send()&&!app.can_rename());
        assert_eq!(rows(&home,"native-one"),before);
        // A completed provider response leaves the owner review and worker
        // runtime alive; normal chat/dock are not replaced by a fake answer.
        for _ in 0..3{thread::sleep(Duration::from_millis(100));paint(&mut app,&ctx,vec![]);}
        assert!(app.last_layout.utc_review_pending);
        assert_same_panel(app.last_layout.chat,layout.chat);assert_same_panel(app.last_layout.dock,layout.dock);
        assert_eq!(app.tabs.active,Some(preview));assert_eq!(app.draft,"Keep this draft");
        app.overlay_open=true;paint(&mut app,&ctx,vec![]);
        assert!(app.last_layout.overlay.is_some());
        let chat=app.last_layout.chat.unwrap();
        let dock=app.last_layout.dock.unwrap();
        let overlay=app.last_layout.overlay.unwrap();
        assert!(chat.intersects(overlay)&&overlay.right()<=dock.left()+1.0);
        assert!(chat.right()<=dock.left()+1.0);
        assert_same_panel(app.last_layout.chat,layout.chat);assert_same_panel(app.last_layout.dock,layout.dock);
        // Close the independent overlay before clicking a central card.
        app.close_workspace();paint(&mut app,&ctx,vec![]);
        let lower=chrono::Utc::now();
        let approve=app.last_layout.utc_approve.unwrap();click(&mut app,&ctx,approve);
        await_utc_close(&mut app,&ctx);
        let upper=chrono::Utc::now();
        let Some(DesktopUtcOutcome::Captured{timestamp_utc,meaning})=&app.utc_outcome else{panic!("expected owner clock capture");};
        let stamp=chrono::DateTime::parse_from_rfc3339(timestamp_utc).unwrap().with_timezone(&chrono::Utc);
        assert!(stamp>=lower&&stamp<=upper);
        assert!(meaning.contains("no result forwarded"));
        assert!(app.last_layout.utc_captured&&app.can_send()&&app.can_rename());
        assert_eq!(app.draft,"Keep this draft");assert_eq!(app.tabs.active,Some(preview));
        assert_eq!(rows(&home,"native-one"),before);assert_eq!(ep.count(),1);
        let requests=ep.requests.lock().unwrap();let request=&requests[0];
        assert_eq!(request["messages"],serde_json::json!([{"role":"user","content":"What is the current UTC date and time? Request the defined UTC time function exactly once."}]));
        assert_eq!(request["tools"].as_array().unwrap().len(),1);
        assert_eq!(request["tools"][0]["function"]["name"],"native_utc_time");
        assert!(!request.to_string().contains("Keep this draft")&&!request.to_string().contains("PRIVATE_TOOL_FIXTURE"));
        assert!(!ep.headers.lock().unwrap()[0].to_ascii_lowercase().contains("authorization:"));
    }

    #[test]
    fn desktop_utc_reply_two_exact_clicks_literal_text_no_history_and_independent_geometry(){
        let ep=Endpoint::new(Mode::UtcReply);let home=utc_reply_home(&ep);
        let before=rows(&home,"native-one");
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
        let preview=app.messages.iter().find(|m|m.assistant).unwrap().id;
        app.open_preview(preview);app.draft="Keep private unsent draft".into();
        let ctx=Context::default();paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        let geometry=app.last_layout.clone();
        assert_eq!(ep.count(),0);assert!(geometry.utc_start.is_some()&&geometry.utc_reply_start.is_some());
        click(&mut app,&ctx,geometry.utc_reply_start.unwrap());
        await_utc_review(&mut app,&ctx);
        assert_eq!(ep.count(),1);assert!(!app.can_send()&&!app.can_rename());
        assert!(app.last_layout.utc_forward_approve.is_none());
        let approve=app.last_layout.utc_approve.unwrap();click(&mut app,&ctx,approve);
        await_utc_forward(&mut app,&ctx);
        assert_eq!(ep.count(),1,"clock capture alone must not forward");
        assert!(!app.can_send()&&!app.can_rename());
        assert!(app.last_layout.utc_approve.is_none());
        let forward=app.utc_turn.as_ref().unwrap().forward.as_ref().unwrap();
        let timestamp=forward.timestamp_utc.clone();let destination=forward.destination.clone();
        assert!(chrono::DateTime::parse_from_rfc3339(&timestamp).is_ok());
        assert!(destination.contains(&ep.addr.to_string()));
        for _ in 0..3{thread::sleep(Duration::from_millis(100));paint(&mut app,&ctx,vec![]);}
        assert_eq!(ep.count(),1);assert!(app.last_layout.utc_forward_pending);
        for (actual,expected) in [(app.last_layout.chat,geometry.chat),(app.last_layout.dock,geometry.dock)]{
            let a=actual.unwrap();let e=expected.unwrap();
            assert!([a.left()-e.left(),a.right()-e.right(),a.top()-e.top(),a.bottom()-e.bottom()].iter().all(|x|x.abs()<=1.0));
        }
        app.overlay_open=true;paint(&mut app,&ctx,vec![]);
        let chat=app.last_layout.chat.unwrap();let dock=app.last_layout.dock.unwrap();let overlay=app.last_layout.overlay.unwrap();
        assert!(chat.intersects(overlay)&&overlay.right()<=dock.left()+1.0&&chat.right()<=dock.left()+1.0);
        app.close_workspace();paint(&mut app,&ctx,vec![]);
        let approve=app.last_layout.utc_forward_approve.unwrap();click(&mut app,&ctx,approve);
        await_utc_close(&mut app,&ctx);
        assert!(app.last_layout.utc_reply_answer&&app.can_send()&&app.can_rename());
        let receipt=app.utc_reply_receipt.as_ref().unwrap();
        assert_eq!(receipt.timestamp,timestamp);assert_eq!(receipt.destination,destination);
        let DesktopUtcReplyOutcome::TextProposal{text,meaning}=&receipt.outcome else{panic!("expected literal text proposal");};
        assert_eq!(text,"Synthetic <b>literal</b> [link](https://invalid.example)");assert!(meaning.contains("no additional tool call"));
        assert_eq!(app.draft,"Keep private unsent draft");assert_eq!(app.tabs.active,Some(preview));
        assert_eq!(rows(&home,"native-one"),before);assert_eq!(ep.count(),2);
        {
            let requests=ep.requests.lock().unwrap();let initial=&requests[0];let second=&requests[1];
            assert_eq!(initial["messages"].as_array().unwrap().len(),1);
            assert_eq!(second["messages"][0],initial["messages"][0]);
            assert_eq!(second["messages"][1]["tool_calls"][0]["id"],"PRIVATE_UTC_MODEL_CALL");
            assert_eq!(second["messages"][1]["tool_calls"][0]["function"]["arguments"],"{}");
            assert_eq!(second["messages"][2],serde_json::json!({"role":"tool","tool_call_id":"PRIVATE_UTC_MODEL_CALL","content":timestamp}));
            assert_eq!(second["messages"].as_array().unwrap().len(),3);assert!(second.get("tools").is_none());
            assert!(!second.to_string().contains("Keep private unsent draft")&&!second.to_string().contains("PRIVATE_TOOL_FIXTURE"));
        }
        assert!(ep.headers.lock().unwrap().iter().all(|h|!h.to_ascii_lowercase().contains("authorization:")));
        let conn=rusqlite::Connection::open(home.path().join("sessions.db")).unwrap();
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM nero_native_turn_claims",[],|row|row.get::<_,i64>(0)).unwrap(),0);
        conn.execute("UPDATE sessions SET title='Synthetic changed title' WHERE id='native-one'",[]).unwrap();
        paint(&mut app,&ctx,vec![]);
        assert!(!app.last_layout.utc_reply_answer&&app.utc_reply_receipt.is_none());
    }

    #[test]
    fn desktop_utc_reply_denial_expiry_switch_and_approved_cancel(){
        for action in ["deny_read","deny_forward","cancel","expire","switch","profile","stale","revision","forward_cancel","forward_close"]{
            let blocked=matches!(action,"forward_cancel"|"forward_close");
            let ep=Endpoint::new(if blocked{Mode::UtcReplyBlocked}else{Mode::UtcReply});
            let home=utc_reply_home(&ep);let before=rows(&home,"native-one");
            let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
            let ctx=Context::default();paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
            let launch=app.last_layout.utc_reply_start.unwrap();click(&mut app,&ctx,launch);
            assert!(app.utc_turn.is_some(),"synthetic launch must start worker; scenario={action}, requests={}, notice_present={}",ep.count(),app.utc_notice.is_some());
            await_utc_review_diagnostic(&mut app,&ctx,Some((action,&ep)));
            let other=if action=="profile"{Some(utc_reply_home(&ep))}else{None};
            if action=="deny_read"{
                let deny=app.last_layout.utc_deny.unwrap();click(&mut app,&ctx,deny);
            }else{
                let approve=app.last_layout.utc_approve.unwrap();click(&mut app,&ctx,approve);
                await_utc_forward(&mut app,&ctx);assert_eq!(ep.count(),1);
                match action{
                    "deny_forward"=>{let deny=app.last_layout.utc_forward_deny.unwrap();click(&mut app,&ctx,deny);}
                    "cancel"=>{let cancel=app.last_layout.utc_cancel.unwrap();click(&mut app,&ctx,cancel);}
                    "expire"=>{let conn=rusqlite::Connection::open(home.path().join("sessions.db")).unwrap();conn.execute("UPDATE nero_native_turn_claims SET expires_at=0 WHERE session_id='native-one'",[]).unwrap();}
                    "switch"=>app.select("native-two"),
                    "profile"=>app.set_store(Store::new(other.as_ref().unwrap().path().to_path_buf())),
                    "stale"=>{let path=home.path().join("config.yaml");let changed=std::fs::read_to_string(&path).unwrap()+"\n";nero_config::private_file::write_private_file(&path,changed.as_bytes()).unwrap();}
                    "revision"=>{let conn=rusqlite::Connection::open(home.path().join("sessions.db")).unwrap();conn.execute("UPDATE sessions SET title='Synthetic changed title' WHERE id='native-one'",[]).unwrap();}
                    "forward_cancel"|"forward_close"=>{
                        let approve=app.last_layout.utc_forward_approve.unwrap();click(&mut app,&ctx,approve);
                        let deadline=Instant::now()+Duration::from_secs(5);
                        while ep.count()<2&&Instant::now()<deadline{thread::sleep(Duration::from_millis(10));}
                        assert_eq!(ep.count(),2);assert!(!app.can_send()&&!app.can_rename());
                        if action=="forward_close"{
                            drop(app);ep.finish();
                            let conn=rusqlite::Connection::open(home.path().join("sessions.db")).unwrap();
                            assert_eq!(conn.query_row("SELECT COUNT(*) FROM nero_native_turn_claims",[],|row|row.get::<_,i64>(0)).unwrap(),0);
                            assert_eq!(rows(&home,"native-one"),before);continue;
                        }
                        app.cancel_utc();ep.finish();
                    }
                    _=>unreachable!(),
                }
            }
            await_utc_close(&mut app,&ctx);
            assert!(!app.last_layout.utc_reply_answer&&!app.last_layout.utc_forward_pending);
            if action=="deny_forward"{assert!(matches!(&app.utc_reply_receipt.as_ref().unwrap().outcome,DesktopUtcReplyOutcome::Denied));}
            else{assert!(app.utc_reply_receipt.is_none());}
            if action=="forward_cancel"{assert!(app.utc_notice.is_some_and(|n|n.contains("may already have been attempted")));}
            assert_eq!(ep.count(),if blocked{2}else{1});assert_eq!(rows(&home,"native-one"),before);
            let conn=rusqlite::Connection::open(home.path().join("sessions.db")).unwrap();
            assert_eq!(conn.query_row("SELECT COUNT(*) FROM nero_native_turn_claims",[],|row|row.get::<_,i64>(0)).unwrap(),0);
        }
    }
    #[test]
    fn desktop_utc_owner_deny_cancel_expire_and_stale_view(){
        for action in ["deny","cancel","expire","switch","profile","stale","revision"]{
            let ep=Endpoint::new(if matches!(action,"switch"|"profile"){Mode::UtcBlocked}else{Mode::UtcProposal});
            let home=utc_home(&ep);let before=rows(&home,"native-one");
            let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
            let ctx=Context::default();paint(&mut app,&ctx,vec![]);
            let start=app.last_layout.utc_start.unwrap();click(&mut app,&ctx,start);ep.wait_for_request();
            let other_home=if action=="profile"{Some(utc_home(&ep))}else{None};
            if matches!(action,"switch"|"profile") {
                if let Some(other)=&other_home{
                    app.set_store(Store::new(other.path().to_path_buf()));
                }else{app.select("native-two");}
                assert!(app.utc_turn.is_some()&&!app.can_send()&&!app.can_rename());
                ep.finish();
            } else {
                await_utc_review(&mut app,&ctx);
                match action{
                    "deny"=>{let rect=app.last_layout.utc_deny.unwrap();click(&mut app,&ctx,rect);}
                    "cancel"=>{let rect=app.last_layout.utc_cancel.unwrap();click(&mut app,&ctx,rect);}
                    "expire"=>{
                        let conn=rusqlite::Connection::open(home.path().join("sessions.db")).unwrap();
                        conn.execute("UPDATE nero_native_turn_claims SET expires_at=0 WHERE session_id='native-one'",[]).unwrap();
                    }
                    "revision"=>{
                        // Out-of-band fixture mutation bypasses normal owner
                        // rename (which is correctly disabled during the pilot).
                        let conn=rusqlite::Connection::open(home.path().join("sessions.db")).unwrap();
                        conn.execute("UPDATE sessions SET title='Synthetic changed title' WHERE id='native-one'",[]).unwrap();
                    }
                    "stale"=>{
                        let path=home.path().join("config.yaml");
                        let changed=std::fs::read_to_string(&path).unwrap()+"\n";
                        nero_config::private_file::write_private_file(&path,changed.as_bytes()).unwrap();
                    }
                    _=>unreachable!(),
                }
            }
            await_utc_close(&mut app,&ctx);
            assert!(!app.last_layout.utc_captured&&!app.last_layout.utc_review_pending);
            if action=="deny"{assert!(matches!(app.utc_outcome.as_ref(),Some(DesktopUtcOutcome::Denied)));}
            else{assert!(app.utc_outcome.is_none());}
            if action=="stale"{assert!(!app.last_layout.utc_visible&&app.last_layout.utc_start.is_none()&&app.utc_pilot.is_none());}
            assert_eq!(rows(&home,"native-one"),before);assert_eq!(ep.count(),1);
            let conn=rusqlite::Connection::open(home.path().join("sessions.db")).unwrap();
            assert_eq!(conn.query_row("SELECT COUNT(*) FROM nero_native_turn_claims",[],|row|row.get::<_,i64>(0)).unwrap(),0);
            assert!(app.can_rename());
        }
    }
    #[test]
    fn desktop_utc_app_close_joins_blocked_request_and_releases_claim(){
        let ep=Endpoint::new(Mode::UtcBlocked);
        let home=utc_home(&ep);let before=rows(&home,"native-one");
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
        let ctx=Context::default();paint(&mut app,&ctx,vec![]);
        let start=app.last_layout.utc_start.unwrap();click(&mut app,&ctx,start);ep.wait_for_request();
        drop(app); // synchronous cancellation and join, not detached execution
        ep.finish();
        assert_eq!(rows(&home,"native-one"),before);assert_eq!(ep.count(),1);
        let conn=rusqlite::Connection::open(home.path().join("sessions.db")).unwrap();
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM nero_native_turn_claims",[],|row|row.get::<_,i64>(0)).unwrap(),0);
    }

    #[test]
    fn desktop_utc_stale_profile_hides_card_and_clears_ephemeral_result(){
        let ep=Endpoint::new(Mode::UtcProposal);
        let home=utc_home(&ep);
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
        let ctx=Context::default();paint(&mut app,&ctx,vec![]);
        assert!(app.last_layout.utc_visible&&app.last_layout.utc_start.is_some());
        // Real successful pilot, then make the loaded private stamp stale.
        let start=app.last_layout.utc_start.unwrap();click(&mut app,&ctx,start);ep.wait_for_request();
        await_utc_review(&mut app,&ctx);
        let approve=app.last_layout.utc_approve.unwrap();click(&mut app,&ctx,approve);
        await_utc_close(&mut app,&ctx);
        assert!(app.last_layout.utc_captured);
        let before=rows(&home,"native-one");
        let config=home.path().join("config.yaml");
        let updated=std::fs::read_to_string(&config).unwrap()+"\n";
        nero_config::private_file::write_private_file(&config,updated.as_bytes()).unwrap();
        paint(&mut app,&ctx,vec![]);
        assert!(!app.last_layout.utc_visible&&app.last_layout.utc_start.is_none()&&!app.last_layout.utc_captured);
        assert!(app.utc_pilot.is_none()&&app.utc_outcome.is_none()&&!app.can_start_utc());
        app.start_utc(&ctx,utc_worker::Mode::Capture);paint(&mut app,&ctx,vec![]);
        assert_eq!(ep.count(),1);assert_eq!(rows(&home,"native-one"),before);
        // Even an eligible profile that has never clicked Start is hidden
        // immediately on a stale metadata stamp, without calling a provider.
        let idle=utc_home(&ep);
        app.set_store(Store::new(idle.path().to_path_buf()));app.select("native-one");paint(&mut app,&ctx,vec![]);
        assert!(app.last_layout.utc_visible);
        let path=idle.path().join("config.yaml");
        let updated=std::fs::read_to_string(&path).unwrap()+"\n";
        nero_config::private_file::write_private_file(&path,updated.as_bytes()).unwrap();
        paint(&mut app,&ctx,vec![]);
        assert!(!app.last_layout.utc_visible&&app.utc_pilot.is_none());
        assert_eq!(ep.count(),1);
    }

    #[test]
    fn desktop_utc_default_off_and_keyed_opt_in_have_no_launch(){
        let ep=Endpoint::new(Mode::UtcProposal);
        let home=home(&ep,"not opted in");
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
        let ctx=Context::default();paint(&mut app,&ctx,vec![]);
        assert!(!app.last_layout.utc_visible&&app.last_layout.utc_start.is_none());
        let file=home.path().join("config.yaml");
        let existing=std::fs::read_to_string(&file).unwrap();
        nero_config::private_file::write_private_file(&file,format!("{existing}native_utc_pilot: true\n").as_bytes()).unwrap();
        app.refresh();app.select("native-one");paint(&mut app,&ctx,vec![]);
        assert!(!app.last_layout.utc_visible&&app.last_layout.utc_start.is_none());
        assert_eq!(ep.count(),0);
    }

    #[test]
    fn selected_response_mode_paint_follows_private_config_without_model_call() {
        let ep=Endpoint::new(Mode::Success);
        let home=home(&ep,"mode");
        let configured=home.path().join("config.yaml");
        let saved=std::fs::read_to_string(&configured).unwrap();
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));
        app.select("native-one");
        let preview=app.messages.iter().find(|m|m.assistant).unwrap().id;
        app.open_preview(preview);
        let ctx=Context::default();
        paint(&mut app,&ctx,vec![]);
        assert_eq!(app.last_layout.response_mode,Some(ResponseMode::Single));
        let before=app.last_layout.clone();
        app.overlay_open=true;paint(&mut app,&ctx,vec![]);
        assert_eq!(app.last_layout.response_mode,Some(ResponseMode::Single));
        assert_eq!(app.last_layout.chat,before.chat);assert_eq!(app.last_layout.dock,before.dock);
        assert!(app.last_layout.overlay.is_some());
        // Model config changes invalidate the old selected context. Merely
        // selecting the chat again must not relabel it with an unreviewed mode.
        nero_config::private_file::write_private_file(&configured,
            format!("{saved}streaming:\n  enabled: true\n").as_bytes()).unwrap();
        app.select("native-one");paint(&mut app,&ctx,vec![]);
        assert!(app.last_layout.response_mode.is_none());
        assert!(!app.last_layout.composer_enabled);
        app.refresh();app.select("native-one");app.open_preview(preview);
        paint(&mut app,&ctx,vec![]);
        assert_eq!(app.last_layout.response_mode,Some(ResponseMode::Streamed));
        assert!(app.last_layout.composer_enabled&&app.last_layout.dock.is_some());
        app.go_overview();paint(&mut app,&ctx,vec![]);
        assert!(app.last_layout.response_mode.is_none());
        assert_eq!(ep.count(),0,"mode projection must not send model requests");
    }

    #[test]
    fn actual_painted_send_button_and_synthetic_text_model_persist_same_session() {
        let ep = Endpoint::new(Mode::Success);
        let home = home(&ep, "first");
        let mut app = Desktop::from_store(Store::new(home.path().to_path_buf()));
        app.select("native-one");
        let before = rows(&home, "native-one");
        let preview_id = before.iter().find(|m| m.1 == "assistant").unwrap().0;
        app.open_preview(preview_id);
        app.draft = "Explicit desktop question".into();
        let ctx = Context::default();
        paint(&mut app, &ctx, vec![]);
        assert!(app.last_layout.composer_enabled);
        assert!(app.last_layout.dock.is_some());
        assert_eq!(ep.count(), 0, "paint/selection must never call the model");
        let click_pos = app.last_layout.send_button.unwrap().center();
        // Explicit interaction with painted icon, not a direct test-only send.
        paint(
            &mut app,
            &ctx,
            vec![
                egui::Event::PointerMoved(click_pos),
                egui::Event::PointerButton {
                    pos: click_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        paint(
            &mut app,
            &ctx,
            vec![egui::Event::PointerButton {
                pos: click_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        ep.wait_for_request();
        await_turn(&mut app, &ctx);
        let after = rows(&home, "native-one");
        assert_eq!(&after[..before.len()], &before);
        assert_eq!(after.len(), before.len() + 2);
        assert_eq!(
            after[before.len()].2.as_deref(),
            Some("Explicit desktop question")
        );
        assert_eq!(
            after.last().unwrap().2.as_deref(),
            Some("Synthetic desktop reply")
        );
        assert!(app
            .messages
            .iter()
            .any(|m| m.assistant && m.text == "Synthetic desktop reply"));
        assert!(app.draft.is_empty());
        assert_eq!(app.tabs.open, vec![preview_id]);
        assert!(app.last_layout.dock.is_some());
        let req = ep.requests.lock().unwrap()[0].clone();
        let headers = ep.headers.lock().unwrap()[0].to_lowercase();
        assert!(headers.starts_with("post /v1/chat/completions "));
        assert!(headers.contains("authorization: bearer synthetic-not-a-real-key"));
        assert_eq!(req["model"], "local-desktop");
        assert!(req.get("tools").is_none());
        assert_eq!(req["messages"].as_array().unwrap().len(), 3);
        let serialized = req.to_string();
        assert!(
            !serialized.contains("PRIVATE_TOOL_FIXTURE")
                && !serialized.contains("PRIVATE_SYSTEM_FIXTURE")
        );
        assert_eq!(ep.count(), 1);
    }

    #[test]
    fn actual_native_delayed_first_reply_paints_pending_then_committed_and_reopens(){
        let ep=Endpoint::new(Mode::Blocked);let home=home(&ep,"initial fixture");
        // Installed preview uses keyless local, complete-response mode.
        let config=format!("model: 'fixture:local-desktop'\nllm_providers:\n  fixture:\n    base_url: 'http://{}/v1'\nstreaming:\n  enabled: false\n",ep.addr);
        nero_config::private_file::write_private_file(&home.path().join("config.yaml"),config.as_bytes()).unwrap();
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.create();
        let id=app.selected.as_ref().unwrap().id.clone();
        let ctx=Context::default();app.draft="First message while model is thinking".into();
        paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        assert!(app.last_layout.empty_prompt.is_some());
        let send=app.last_layout.send_button.unwrap();click(&mut app,&ctx,send);
        ep.wait_for_request();
        paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        let clip=app.last_layout.transcript_viewport.unwrap();
        assert!(app.last_layout.empty_prompt.is_none()&&app.last_layout.sending);
        assert!(clip.contains_rect(app.last_layout.pending_message_rect.unwrap()));
        assert!(clip.contains_rect(app.last_layout.pending_status_rect.unwrap()));
        assert!(app.last_layout.latest_assistant_rect.is_none()&&app.messages.is_empty()&&rows(&home,&id).is_empty());
        // Real outstanding provider request, not a speculative durable row.
        thread::sleep(Duration::from_secs(2));paint(&mut app,&ctx,vec![]);
        assert!(app.pending.as_ref().unwrap().started.elapsed()>=Duration::from_secs(2));
        assert!(app.last_layout.pending_status_rect.is_some()&&rows(&home,&id).is_empty());
        ep.finish();await_turn(&mut app,&ctx);paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        let clip=app.last_layout.transcript_viewport.unwrap();
        assert!(clip.contains_rect(app.last_layout.latest_assistant_rect.unwrap()));
        assert!(app.last_layout.transcript_at_bottom&&!app.last_layout.sending&&app.last_layout.pending_message_rect.is_none()&&app.last_layout.pending_status_rect.is_none());
        assert_eq!(app.messages.last().unwrap().text,"Synthetic desktop reply");
        assert_eq!(rows(&home,&id).len(),2);assert_eq!(ep.count(),1);
        let mut reopened=Desktop::from_store(Store::new(home.path().to_path_buf()));reopened.select(&id);
        let reopened_ctx=Context::default();paint(&mut reopened,&reopened_ctx,vec![]);paint(&mut reopened,&reopened_ctx,vec![]);
        assert!(reopened.last_layout.transcript_viewport.unwrap().contains_rect(reopened.last_layout.latest_assistant_rect.unwrap()));
        assert_eq!(reopened.messages.last().unwrap().text,"Synthetic desktop reply");assert_eq!(ep.count(),1);
    }

    #[test]
    fn actual_native_long_transcript_follows_reply_but_respects_scrolled_owner_and_latest_button(){
        let ep=Endpoint::new(Mode::Blocked);let home=home(&ep,"long fixture");
        for i in 0..12{
            let snapshot=snapshot_http_session(home.path(),"native-one").unwrap();
            let q=format!("Earlier question {i}");
            let a=format!("Earlier answer {i} {}", "Line of earlier history.\n".repeat(5));
            nero_agent::session_scope::append_http_turn(home.path(),"native-one",&snapshot.identity,&snapshot.revision,&q,&a,None).unwrap();
        }
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
        let ctx=Context::default();for _ in 0..3{paint(&mut app,&ctx,vec![]);}
        assert!(app.last_layout.transcript_at_bottom&&app.last_layout.transcript_offset>100.);
        app.draft="Latest long conversation question".into();paint(&mut app,&ctx,vec![]);
        let send=app.last_layout.send_button.unwrap();click(&mut app,&ctx,send);ep.wait_for_request();
        for _ in 0..3{paint(&mut app,&ctx,vec![]);}
        assert!(app.last_layout.transcript_at_bottom&&app.last_layout.transcript_viewport.unwrap().contains_rect(app.last_layout.pending_status_rect.unwrap()));
        let pos=app.last_layout.transcript_viewport.unwrap().center();
        paint(&mut app,&ctx,vec![egui::Event::PointerMoved(pos),egui::Event::MouseWheel{unit:egui::MouseWheelUnit::Point,delta:egui::vec2(0.,800.),modifiers:egui::Modifiers::NONE}]);
        for _ in 0..3{paint(&mut app,&ctx,vec![]);}
        assert!(!app.last_layout.transcript_at_bottom);
        ep.finish();await_turn(&mut app,&ctx);for _ in 0..3{paint(&mut app,&ctx,vec![]);}
        assert!(!app.last_layout.transcript_at_bottom,"must respect owner scrolling away");
        let jump=app.last_layout.jump_latest_button.unwrap();click(&mut app,&ctx,jump);
        for _ in 0..3{paint(&mut app,&ctx,vec![]);}
        assert!(app.last_layout.transcript_at_bottom&&app.last_layout.transcript_viewport.unwrap().contains_rect(app.last_layout.latest_assistant_rect.unwrap()),
            "bottom={} offset={} viewport={:?} latest={:?} jump={:?}",app.last_layout.transcript_at_bottom,app.last_layout.transcript_offset,
            app.last_layout.transcript_viewport,app.last_layout.latest_assistant_rect,app.last_layout.jump_latest_button);
        assert_eq!(app.messages.last().unwrap().text,"Synthetic desktop reply");assert_eq!(ep.count(),1);
        app.select("native-two");paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
        assert_eq!(app.last_layout.transcript_offset,0.);assert!(app.last_layout.pending_message_rect.is_none());
    }

    #[test]
    fn late_result_after_sidebar_switch_stays_in_original_session() {
        let ep = Endpoint::new(Mode::Blocked);
        let home = home(&ep, "first");
        let mut app = Desktop::from_store(Store::new(home.path().to_path_buf()));
        app.select("native-one");
        app.draft = "Send to first".into();
        let a = rows(&home, "native-one");
        let b = rows(&home, "native-two");
        let ctx = Context::default();
        app.start_send(&ctx);
        ep.wait_for_request();
        paint(&mut app, &ctx, vec![]);
        assert!(app.last_layout.sending);
        app.select("native-two");paint(&mut app,&ctx,vec![]);
        assert!(app.last_layout.pending_message_rect.is_none()&&app.last_layout.pending_status_rect.is_none());
        app.draft = "New conversation draft".into();
        let before_preview = app.messages.iter().find(|m| m.assistant).unwrap().id;
        app.open_preview(before_preview);
        ep.finish();
        await_turn(&mut app, &ctx);
        assert_eq!(app.selected.as_ref().unwrap().id, "native-two");
        assert_eq!(app.draft, "New conversation draft");
        assert_eq!(app.tabs.open, vec![before_preview]);
        assert!(!app
            .messages
            .iter()
            .any(|m| m.text == "Synthetic desktop reply"));
        assert_eq!(rows(&home, "native-two"), b);
        assert_eq!(rows(&home, "native-one").len(), a.len() + 2);
        assert!(app.background_notice.is_some());
        assert_eq!(ep.count(), 1);
    }

    #[test]
    fn actual_native_late_reply_reloads_exact_current_session_after_refresh_or_return(){
        for refresh in [true,false]{
            let ep=Endpoint::new(Mode::Blocked);let home=home(&ep,"return fixture");
            let before=rows(&home,"native-one");let other=rows(&home,"native-two");
            let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
            let ctx=Context::default();app.draft="Question before returning".into();app.start_send(&ctx);ep.wait_for_request();
            if refresh{app.refresh();}else{app.select("native-two");paint(&mut app,&ctx,vec![]);assert!(app.last_layout.pending_message_rect.is_none());app.select("native-one");}
            let preview=app.messages.iter().find(|m|m.assistant).unwrap().id;app.open_preview(preview);
            app.draft="New draft after returning".into();
            ep.finish();await_turn(&mut app,&ctx);paint(&mut app,&ctx,vec![]);paint(&mut app,&ctx,vec![]);
            assert_eq!(app.selected.as_ref().unwrap().id,"native-one");
            assert_eq!(app.messages.last().unwrap().text,"Synthetic desktop reply");
            assert!(app.last_layout.transcript_viewport.unwrap().contains_rect(app.last_layout.latest_assistant_rect.unwrap()));
            assert_eq!(app.draft,"New draft after returning");assert_eq!(app.tabs.open,vec![preview]);assert!(app.can_send());
            assert_eq!(rows(&home,"native-one").len(),before.len()+2);assert_eq!(rows(&home,"native-two"),other);assert_eq!(ep.count(),1);
        }
    }

    #[test]
    fn actual_native_committed_receipt_refuses_replaced_same_id_before_display(){
        let ep=Endpoint::new(Mode::Blocked);let home=home(&ep,"receipt fixture");
        let before=rows(&home,"native-one");
        let mut app=Desktop::from_store(Store::new(home.path().to_path_buf()));app.select("native-one");
        let ctx=Context::default();app.draft="Original question".into();app.start_send(&ctx);ep.wait_for_request();ep.finish();
        // Leave the worker's success unread until the exact committed row is
        // replaced by a different selected conversation at the same ID.
        let deadline=Instant::now()+Duration::from_secs(6);
        while rows(&home,"native-one").len()==before.len()&&Instant::now()<deadline{thread::sleep(Duration::from_millis(10));}
        assert_eq!(rows(&home,"native-one").len(),before.len()+2);
        loop{
            match nero_agent::session_scope::delete_http_session(home.path(),"native-one"){
                Ok(_)=>break,
                Err(nero_agent::session_scope::ScopeError::Conflict) if Instant::now()<deadline=>thread::sleep(Duration::from_millis(10)),
                _=>panic!("expected released native claim before replacing synthetic session"),
            }
        }
        nero_agent::session_scope::create_http_session(home.path(),"native-one","Replacement",None).unwrap();
        let snapshot=snapshot_http_session(home.path(),"native-one").unwrap();
        nero_agent::session_scope::append_http_turn(home.path(),"native-one",&snapshot.identity,&snapshot.revision,"Replacement question","Replacement answer",None).unwrap();
        app.select("native-one");app.draft="Replacement draft".into();
        let replacement=rows(&home,"native-one");await_turn(&mut app,&ctx);paint(&mut app,&ctx,vec![]);
        assert_eq!(app.selected.as_ref().unwrap().title,"Replacement");assert_eq!(app.draft,"Replacement draft");
        assert_eq!(app.messages.last().unwrap().text,"Replacement answer");assert!(app.messages.iter().all(|m|m.text!="Synthetic desktop reply"));
        assert_eq!(rows(&home,"native-one"),replacement);assert_ne!(app.notice.as_deref(),Some("Text response saved."));assert_eq!(ep.count(),1);
    }

    #[test]
    fn profile_switch_cancels_old_turn_without_touching_new_profile() {
        let ep = Endpoint::new(Mode::Blocked);
        let old = home(&ep, "old profile");
        let other = home(&ep, "new profile");
        let mut app = Desktop::from_store(Store::new(old.path().to_path_buf()));
        app.select("native-one");
        app.draft = "Do not move my turn across profiles".into();
        let old_before = rows(&old, "native-one");
        let new_before = rows(&other, "native-one");
        let ctx = Context::default();
        app.start_send(&ctx);
        ep.wait_for_request();
        app.set_store(Store::new(other.path().to_path_buf()));
        app.select("native-one");
        let new_preview = app.messages.iter().find(|m| m.assistant).unwrap().id;
        app.open_preview(new_preview);
        ep.finish();
        await_turn(&mut app, &ctx);
        assert_eq!(rows(&old, "native-one"), old_before);
        assert_eq!(rows(&other, "native-one"), new_before);
        assert!(app.messages.iter().all(|m| m.text.contains("new profile")));
        assert_eq!(app.tabs.open, vec![new_preview]);
        assert!(app.draft.is_empty());
        assert_eq!(ep.count(), 1);
    }

    #[test]
    fn failure_restores_draft_without_model_error_or_false_success() {
        let ep = Endpoint::new(Mode::Failure);
        let home = home(&ep, "failure");
        let before = rows(&home, "native-one");
        let mut app = Desktop::from_store(Store::new(home.path().to_path_buf()));
        app.select("native-one");
        app.draft = "My recoverable draft".into();
        let ctx = Context::default();
        app.start_send(&ctx);
        ep.wait_for_request();
        await_turn(&mut app, &ctx);
        assert_eq!(rows(&home, "native-one"), before);
        assert_eq!(app.draft, "My recoverable draft");
        assert!(app
            .notice
            .as_deref()
            .unwrap()
            .contains("No messages were saved"));
        assert!(!app
            .notice
            .as_deref()
            .unwrap()
            .contains("SYNTHETIC_PRIVATE_PROVIDER_FAILURE"));
        assert!(
            app.can_send(),
            "retry requires fresh explicit user interaction"
        );
        assert_eq!(ep.count(), 1, "no automatic retry");
    }
    #[test]
    fn desktop_private_configuration_required_without_changing_file_mode() {
        use std::os::unix::fs::PermissionsExt;
        let ep = Endpoint::new(Mode::Success);
        let home = home(&ep, "private profile");
        let config = home.path().join("config.yaml");
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o644)).unwrap();
        let store = Store::new(home.path().to_path_buf());
        let failure = match NativeTextContext::from_explicit_profile(home.path().to_path_buf()) {
            Ok(_) => panic!("public config accepted"),
            Err(failure) => failure,
        };
        assert!(failure
            .message
            .contains("private, owner-controlled profile"));
        assert!(store.text_context().is_none());
        assert_eq!(
            std::fs::metadata(&config).unwrap().permissions().mode() & 0o777,
            0o644
        );
        assert_eq!(ep.count(), 0);
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(store.text_context().is_some());
    }

    #[test]
    fn stale_profile_file_refuses_before_provider_call() {
        let ep = Endpoint::new(Mode::Success);
        let home = home(&ep, "stale");
        let before = rows(&home, "native-one");
        let mut app = Desktop::from_store(Store::new(home.path().to_path_buf()));
        app.select("native-one");
        app.draft = "Do not send after config change".into();
        assert!(app.can_send());
        // New config file contents invalidate the exact loaded context/ticket.
        std::fs::write(home.path().join("config.yaml"), "model: changed:other").unwrap();
        let ctx = Context::default();
        app.start_send(&ctx);
        await_turn(&mut app, &ctx);
        assert_eq!(ep.count(), 0);
        assert_eq!(rows(&home, "native-one"), before);
        assert_eq!(app.draft, "Do not send after config change");
        assert!(!app.can_send());
    }

    #[test]
    fn closing_desktop_cancels_not_yet_persisted_turn() {
        let ep = Endpoint::new(Mode::Blocked);
        let home = home(&ep, "close");
        let before = rows(&home, "native-one");
        let mut app = Desktop::from_store(Store::new(home.path().to_path_buf()));
        app.select("native-one");
        app.draft = "Cancel on close".into();
        app.start_send(&Context::default());
        ep.wait_for_request();
        let cancel = app.pending.as_ref().unwrap().cancel.clone();
        drop(app);
        assert!(cancel.load(Ordering::Acquire));
        ep.finish();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let conn = rusqlite::Connection::open(home.path().join("sessions.db")).unwrap();
            let claims: i64 = conn
                .query_row("SELECT COUNT(*) FROM nero_native_turn_claims", [], |r| {
                    r.get(0)
                })
                .unwrap();
            if claims == 0 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "cancelled turn claim must be released"
            );
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(rows(&home, "native-one"), before);
        assert_eq!(ep.count(), 1);
    }
}
