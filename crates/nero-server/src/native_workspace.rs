//! Shared native conversation workspace renderer. No remote assets, scripts,
//! raw HTML payloads, credentials, or filesystem reads. Only server-selected
//! conversation records can enter a preview; caller-supplied IDs are not data.
use nero_agent::approval_broker::ApprovalReview;
use nero_config::project_registry::{ProjectEntry,ProjectEntryKind,ReviewedProjectText};
use crate::native_tasks::TaskView;
use crate::native_settings::NativeSettings;
use crate::native_rename::RenameFormView;
use crate::native_skill_compat::{DescriptionView, SkillView};
use std::fmt::Write;

pub const THEME: &str = include_str!("native_theme.css");
pub const MAX_OPEN_TABS: usize = 8;

#[derive(Clone, Debug)]
pub struct Session {
    pub id: String,
    pub title: String,
}

#[derive(Clone, Debug)]
pub struct VisibleMessage {
    pub id: i64,
    pub assistant: bool,
    pub text: String,
}

#[derive(Clone, Debug, Default)]
pub struct PreviewTabs {
    pub open: Vec<i64>,
    pub active: Option<i64>,
}

impl PreviewTabs {
    /// Resolve untrusted query state against the exact same conversation's
    /// visible assistant messages. User/foreign/stale IDs are never previewed.
    pub fn resolve(messages: &[VisibleMessage], requested: &[i64], active: Option<i64>) -> Self {
        let mut open = Vec::new();
        for &id in requested.iter().take(MAX_OPEN_TABS) {
            if !open.contains(&id)
                && messages
                    .iter()
                    .any(|m| m.id == id && m.assistant && !m.text.trim().is_empty())
            {
                open.push(id);
            }
        }
        let active = active
            .filter(|id| open.contains(id))
            .or_else(|| open.last().copied());
        Self { open, active }
    }
    pub fn add(&self, id: i64) -> Self {
        let mut open = self.open.clone();
        if !open.contains(&id) {
            if open.len() == MAX_OPEN_TABS {
                open.remove(0);
            }
            open.push(id);
        }
        Self {
            open,
            active: Some(id),
        }
    }
    pub fn close(&self, id: i64) -> Self {
        let mut open = self.open.clone();
        open.retain(|v| *v != id);
        let active = self
            .active
            .filter(|id| open.contains(id))
            .or_else(|| open.last().copied());
        Self { open, active }
    }
    pub fn href(&self, session_id: &str) -> String {
        // Callers use only canonical checked IDs; escape the result in markup.
        let mut out = format!("/native/chat/{session_id}");
        if !self.open.is_empty() {
            let ids: Vec<_> = self.open.iter().map(i64::to_string).collect();
            let _ = write!(out, "?tabs={}", ids.join(","));
            if let Some(active) = self.active {
                let _ = write!(out, "&active={active}");
            }
        }
        out
    }
}

pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

pub fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn title(text: &str) -> String {
    let compact = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let value: String = compact.chars().take(52).collect();
    if compact.chars().count() > 52 {
        format!("{value}…")
    } else if value.is_empty() {
        "Saved answer".into()
    } else {
        value
    }
}

fn icon(name: &str) -> String {
    let points: &[&str] = match name {
        "sidebar" => &["3,5 21,5 21,19 3,19 3,5", "9,5 9,19"],
        "preview" => &["3,5 21,5 21,19 3,19 3,5", "15,5 15,19"],
        "plus" => &["12,5 12,19", "5,12 19,12"],
        "new" => &[
            "13,4 4,4 4,20 20,20 20,11",
            "11,13 11,10 18,3 21,6 14,13 11,13",
        ],
        "search" => &[
            "16,10 15,6 12,4 8,4 5,6 4,10 5,14 8,16 12,16 15,14 16,10",
            "15,15 21,21",
        ],
        "projects" => &["3,7 3,5 10,5 12,8 21,8 21,19 3,19 3,7"],
        "plugins" => &[
            "8,3 8,8",
            "16,3 16,8",
            "5,8 19,8 19,13 16,17 8,17 5,13 5,8",
            "12,17 12,21",
        ],
        "overview" => &[
            "3,3 10,3 10,10 3,10 3,3",
            "14,3 21,3 21,10 14,10 14,3",
            "3,14 10,14 10,21 3,21 3,14",
            "14,14 21,14 21,21 14,21 14,14",
        ],
        "document" => &[
            "5,3 15,3 19,7 19,21 5,21 5,3",
            "15,3 15,7 19,7",
            "8,11 16,11",
            "8,15 16,15",
            "8,18 13,18",
        ],
        "usage" => &["3,3 3,21 21,21", "7,17 7,12", "12,17 12,8", "17,17 17,4"],
        "learning" => &[
            "3,5 8,4 12,7 16,4 21,5 21,19 16,18 12,21 8,18 3,19 3,5",
            "12,7 12,21",
        ],
        "schedule" => &[
            "3,6 21,6 21,21 3,21 3,6",
            "7,3 7,9",
            "17,3 17,9",
            "3,11 21,11",
            "8,15 11,18 16,13",
        ],
        "review" => &[
            "12,3 20,6 20,13 16,18 12,21 8,18 4,13 4,6 12,3",
            "8,12 11,15 16,9",
        ],
        "activity" => &["2,12 6,12 9,5 14,19 17,12 22,12"],
        "monitoring" => &[
            "3,4 21,4 21,17 3,17 3,4",
            "8,21 16,21",
            "12,17 12,21",
            "5,11 8,11 10,7 13,14 15,10 19,10",
        ],
        "skills" => &["12,3 14,9 21,12 14,15 12,21 10,15 3,12 10,9 12,3"],
        "settings" => &[
            "4,6 20,6",
            "7,3 7,9",
            "4,12 20,12",
            "16,9 16,15",
            "4,18 20,18",
            "10,15 10,21",
        ],
        "close" => &["6,6 18,18", "6,18 18,6"],
        "send" => &["12,20 12,4", "5,11 12,4 19,11"],
        "chevron" => &["7,10 12,15 17,10"],
        _ => &[],
    };
    let mut out = String::from(
        r#"<svg class="workspace-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false">"#,
    );
    for p in points {
        let _ = write!(out, r#"<polyline points="{p}"/>"#);
    }
    out.push_str("</svg>");
    out
}

#[derive(Clone,Copy)]
enum AvatarState{Local,Ready,Working,Review,Cancelling,Failed}
impl AvatarState{
    fn label(self)->&'static str{match self{
        Self::Local=>"Selected local profile",Self::Ready=>"Ready for message",
        Self::Working=>"Reviewed Agent turn running",Self::Review=>"Owner review required",
        Self::Cancelling=>"Finishing cancellation",Self::Failed=>"Turn did not complete",
    }}
    fn class(self)->&'static str{match self{
        Self::Local=>"local",Self::Ready=>"ready",Self::Working=>"working",
        Self::Review=>"review",Self::Cancelling=>"cancelling",Self::Failed=>"failed",
    }}
    fn from_view(data:&ProfileSummary,composer:Option<&ChatComposer>,review:Option<&ApprovalReview>)->Self{
        use crate::reviewed_agent_ui::AgentView;
        if review.is_some()||data.memory_receipt.is_some()||data.skill_receipt.is_some()||data.skill_patch_receipt.is_some(){return Self::Review;}
        match &data.reviewed_agent_view{
            Some(AgentView::Running{..})=>Self::Working,
            Some(AgentView::Cancelling{..}|AgentView::ClosingPrior)=>Self::Cancelling,
            Some(AgentView::Failed{..})=>Self::Failed,
            Some(AgentView::Ready{..})=>Self::Ready,
            Some(AgentView::Saved{..})=>Self::Local,
            Some(AgentView::HistoryReview{..}|AgentView::SelectedFilesScopeReview{..}|AgentView::SelectedFilesToolReview{..}
                |AgentView::ScopedScopeReview{..}|AgentView::ScopedSkillPatchScopeReview{..}|AgentView::ScopedSkillPatchReview{..}
                |AgentView::ScopedSkillCreateScopeReview{..}|AgentView::ScopedSkillCreateReview{..}|AgentView::ScopedMemoryWriteReview{..}
                |AgentView::ScopedToolReview{..}|AgentView::MemoryContextReview{..}|AgentView::ProjectContextReview{..}
                |AgentView::SkillReview{..}|AgentView::Review{..})=>Self::Review,
            #[cfg(unix)]
            Some(AgentView::ProfileHistoryReview{..})=>Self::Review,
            None if composer.is_some()||data.default_agent_composer.is_some()=>Self::Ready,
            None=>Self::Local,
        }
    }
}
fn avatar(state:AvatarState,class:&str)->String{
    // Stable original face. Only an actual projected Running turn receives
    // motion; the icon never claims presence or computer/worker isolation.
    let eyes=if matches!(state,AvatarState::Review){
        r#"<circle cx="10" cy="13" r="2.4" class="nero-face-eye"/><circle cx="22" cy="13" r="3.1" class="nero-face-eye"/>"#
    }else{
        r#"<rect x="8" y="10" width="5" height="6" rx="2.5" class="nero-face-eye"/><rect x="19" y="10" width="5" height="6" rx="2.5" class="nero-face-eye"/>"#
    };
    let mouth=if matches!(state,AvatarState::Working){
        r#"<g class="nero-thinking"><circle cx="12" cy="21" r="1.4"/><circle cx="16" cy="21" r="1.4"/><circle cx="20" cy="21" r="1.4"/></g>"#
    }else if matches!(state,AvatarState::Review){
        r#"<circle cx="16" cy="21" r="1.8" class="nero-face-eye"/>"#
    }else{r#"<path d="M13 20q3 3 6 0" class="nero-face-mouth"/>"#};
    format!(r#"<span class="nero-avatar {class} avatar-{}" role="img" aria-label="Nero: {}" title="{}"><svg viewBox="0 0 32 32" aria-hidden="true" focusable="false"><path d="M16 5V2.5" class="nero-face-antenna"/><circle cx="16" cy="2.5" r="1.5" class="nero-face-eye"/><rect x="3.5" y="5.5" width="25" height="23" rx="9" class="nero-face-shell"/>{eyes}{mouth}</svg></span>"#,state.class(),state.label(),state.label())
}
fn quick_link(out:&mut String,href:&str,label:&str,name:&str,current:bool){
    let current=if current{r#" aria-current="page""#}else{""};
    let _=write!(out,r#"<a class="quick-link" href="{}" aria-label="{}" title="{}"{}>{}</a>"#,escape(href),escape(label),escape(label),current,icon(name));
}
fn link(out: &mut String, href: &str, label: &str, name: &str, current: bool) {
    let current = if current {
        r#" aria-current="page""#
    } else {
        ""
    };
    let _ = write!(
        out,
        r#"<a href="{}" aria-label="{}" title="{}"{}>{}<span>{}</span></a>"#,
        escape(href),
        escape(label),
        escape(label),
        current,
        icon(name),
        escape(label)
    );
}
/// Shared actual navigation context. The desktop has inline search and creates
/// chats directly; only the browser renders those as separate pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavigationPage<'a> {
    Overview,
    New,
    Search,
    Settings,
    Conversation(&'a str),
}
impl<'a> NavigationPage<'a> {
    pub fn session(self) -> Option<&'a str> {
        match self { Self::Conversation(id)=>Some(id), _=>None }
    }
}

fn sidebar(sessions:&[Session],page:NavigationPage<'_>,has_preview:bool,review_pending:bool,state:AvatarState)->String{
    let selected=page.session();
    let mut out=format!(
        r#"<aside class="sidebar"><div class="sidebar-nav"><label class="compact-menu"><input type="checkbox" aria-label="Show workspace navigation"><span>{}</span><span>Menu</span></label><nav aria-label="Workspace navigation"><a class="profile-card" href="/native" aria-label="Nero workspace overview" title="Nero workspace overview"{}>{}<span class="profile-card-name">Nero</span><span class="profile-card-sub">Selected local profile</span></a><div class="nav-group">Chats</div>"#,
        icon("sidebar"),if page==NavigationPage::Overview{r#" aria-current="page""#}else{""},avatar(state,"profile-avatar")
    );
    for s in sessions.iter().filter(|s|valid_session_id(&s.id)){
        let current=if selected==Some(s.id.as_str()){r#" aria-current="page""#}else{""};
        let _=write!(out,r#"<a class="session-row" href="/native/chat/{}" aria-label="{}" title="{}"{}>{}<span>{}</span></a>"#,
            escape(&s.id),escape(&s.title),escape(&s.title),current,icon("document"),escape(&s.title));
    }
    if sessions.is_empty(){out.push_str(r#"<p class="sidebar-empty">No chats yet</p>"#);}
    if review_pending{link(&mut out,"#native-review","Review inbox","review",false);}
    out.push_str(r#"<details class="sidebar-workspace"><summary aria-label="Workspace controls">"#);
    out.push_str(&icon("projects"));out.push_str(r#"<span>Workspace</span>"#);out.push_str(&icon("chevron"));
    out.push_str("</summary>");out.push_str(&layout_controls(has_preview));out.push_str("</details>");
    out.push_str(r#"<div class="sidebar-foot">"#);
    link(&mut out,"/native/settings","Settings","settings",page==NavigationPage::Settings);
    out.push_str(r#"<small>Local workspace</small></div></nav></div></aside>"#);
    out
}

// Scriptless, local presentation controls. They do not submit requests,
// save profile settings, select an agent, or change any reviewed scope.
fn layout_controls(has_preview:bool)->String{
    let mut out=format!(r#"<details class="workspace-layout"><summary aria-label="Panel layout" title="Panel layout">{}<span class="layout-label">Layout</span></summary><div class="layout-menu"><fieldset><legend>Sidebar width</legend>"#,icon("settings"));
    for (value,label) in [("compact","Compact"),("default","Default"),("wide","Wide")]{
        let checked=if value=="default"{" checked"}else{""};
        let _=write!(out,r#"<label><input type="radio" name="sidebar-width" value="{value}"{checked}>{label}</label>"#);
    }
    out.push_str("</fieldset>");
    if has_preview{
        out.push_str(r#"<fieldset class="preview-width-options"><legend>Preview width</legend>"#);
        for (value,label) in [("compact","Compact"),("default","Default"),("wide","Wide")]{
            let checked=if value=="default"{" checked"}else{""};
            let _=write!(out,r#"<label><input type="radio" name="preview-width" value="{value}"{checked}>{label}</label>"#);
        }
        out.push_str("</fieldset>");
    }
    out.push_str(r#"<small>Applies to this page only. Changes no saved settings.</small></div></details>"#);
    out
}
fn shell(sessions: &[Session], page: NavigationPage<'_>, body: &str, dock: Option<&str>) -> String {
    shell_with_header(sessions,page,body,dock,None,None,None,false,AvatarState::Local)
}
fn shell_with_header(sessions:&[Session],page:NavigationPage<'_>,body:&str,dock:Option<&str>,chat_header:Option<&str>,workspace:Option<&str>,preview_control:Option<&str>,review_pending:bool,status:AvatarState)->String{
    let mut out=String::from(r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Nero</title><style>"#);
    out.push_str(THEME);
    out.push_str(r#"</style></head><body><div class="shell chat-shell"><header class="workspace-header" aria-label="Nero workspace header"><div class="workspace-brand"><strong>Nero</strong><nav class="sidebar-quick-actions" aria-label="Quick conversation actions">"#);
    quick_link(&mut out,"/native/search","Search chats","search",page==NavigationPage::Search);
    quick_link(&mut out,"/native/chat/new","New chat","plus",page==NavigationPage::New);
    out.push_str(r#"</nav><label class="desktop-nav-toggle" title="Toggle sidebar"><input type="checkbox" aria-label="Toggle sidebar"><span>"#);
    out.push_str(&icon("sidebar"));out.push_str(r#"</span></label></div><div class="workspace-header-main">"#);
    if let Some(title)=chat_header{out.push_str(title);}
    if let Some(preview)=preview_control{out.push_str(preview);}
    if let Some(workspace)=workspace{out.push_str(workspace);}
    out.push_str("</div></header>");
    out.push_str(&sidebar(sessions,page,dock.is_some(),review_pending,status));
    out.push_str(body);
    if let Some(dock)=dock{out.push_str(dock);}
    out.push_str("</div></body></html>");
    out
}

/// Read-only loaded settings. Deliberately not a raw config dump.
#[derive(Clone, Default)]
pub struct ProfileSummary {
    pub available_tools: usize,
    pub model_configured: bool,
    pub scheduler_connected: bool,
    pub(crate) utc_pilot_available: bool,
    pub(crate) utc_reply_available: bool,
    pub(crate) model_setup_available:bool,
    pub(crate) model_restart_required:bool,
    pub(crate) model_picker:Option<crate::native_model_setup_web::ModelPickerView>,
    pub(crate) restored_draft:Option<crate::native_model_setup_web::DraftView>,
    pub(crate) reviewed_agent_available:bool,
    pub(crate) reviewed_agent_view:Option<crate::reviewed_agent_ui::AgentView>,
    pub(crate) default_agent_composer:Option<crate::native_chat::reviewed_agent::DefaultAgentComposer>,
    pub(crate) profile_policy_present:bool,
    pub(crate) default_context_entry:Option<String>,
    pub(crate) agent_default:bool,
    pub(crate) conversation_block:Option<&'static str>,
    pub(crate) local_skill_candidates:Option<crate::reviewed_agent_ui::LocalSkillCandidates>,
    pub(crate) skill_patch_receipt:Option<crate::native_chat::reviewed_agent::ScopedSkillReceiptProjection>,
    pub(crate) skill_receipt:Option<crate::native_chat::reviewed_agent::ScopedSkillReceiptProjection>,
    pub(crate) memory_receipt:Option<crate::native_chat::reviewed_agent::ScopedMemoryReceiptProjection>,
    pub effective: Option<NativeSettings>,
    pub(crate) rename:Option<RenameFormView>,
    pub(crate) skill_compat:Option<SkillView>,
}

fn summary(summary: &ProfileSummary) -> String {
    format!(
        r#"<p class="muted">Read-only loaded profile</p><div class="scroll"><table><tbody><tr><th scope="row">Registered tools</th><td>{}</td></tr><tr><th scope="row">Model configured</th><td>{}</td></tr><tr><th scope="row">Schedule store configured (not execution health)</th><td>{}</td></tr></tbody></table></div>"#,
        summary.available_tools,
        if summary.model_configured {
            "Yes"
        } else {
            "No"
        },
        if summary.scheduler_connected {
            "Yes"
        } else {
            "No"
        }
    )
}

fn effective_settings(data:&NativeSettings)->String {
    let mut out=String::new();
    let _=write!(out,r#"<h3>Native text model</h3><div class="scroll"><table><tbody><tr><th scope="row">Provider</th><td>{}</td></tr><tr><th scope="row">Model</th><td>{}</td></tr></tbody></table></div><p class="muted">{}</p><h3>Local skill policy</h3><p class="muted">{}</p>"#,escape(&data.provider),escape(&data.model),escape(data.model_note),escape(data.policy_note));
    for (label,entries) in [("Enabled", &data.enabled),("Disabled", &data.disabled)] {
        let _=write!(out,r#"<h4>{label} policy entries ({})</h4>"#,entries.len());
        if entries.is_empty(){out.push_str("<p>None displayed.</p>");}
        else {out.push_str("<ul>");for name in entries{let _=write!(out,"<li>{}</li>",escape(name));}out.push_str("</ul>");}
    }
    if data.withheld!=0{let _=write!(out,r#"<p class="muted">{} qualified or sensitive-looking entries withheld.</p>"#,data.withheld);}
    out
}

fn skill_compatibility(view:&SkillView,base:&str,clear:&str)->String{
    let mut out=String::from(r#"<section class="skill-compat"><h3>Skill compatibility</h3><p class="muted">Selected local metadata only. Description is a separate explicit read-only review. No body display, install, activation or execution.</p>"#);
    match view{
        SkillView::Start{token}=>{
            let _=write!(out,r#"<form method="post" action="{}/skills/load"><input type="hidden" name="skill_token" value="{}"><button type="submit">Load skill compatibility</button></form>"#,escape(base),escape(token));
        }
        SkillView::Choose{token,choices}=>{
            let _=write!(out,r#"<p>Configured names allowed by saved local policy (not installed inventory). Select or enter an exact bare local skill name.</p><form method="post" action="{}/skills/select"><input type="hidden" name="skill_token" value="{}"><label for="skill-compat-name">Local skill name</label><input id="skill-compat-name" name="name" list="skill-compat-names" maxlength="64" required><datalist id="skill-compat-names">"#,escape(base),escape(token));
            for name in choices{let _=write!(out,r#"<option value="{}"></option>"#,escape(name));}
            out.push_str(r#"</datalist><button type="submit">Review selected metadata</button></form>"#);
            if choices.is_empty(){out.push_str("<p>No safe configured names displayed. A known bare local name may be entered if permitted by policy.</p>");}
        }
        SkillView::Report{report,description}=>{
            let _=write!(out,r#"<p>Skill: <strong>{}</strong></p><p><strong>{}</strong></p><p>Declared requirement categories: {}</p><ul class="compat-counts">"#,escape(&report.name),escape(report.status),report.declarations);
            for (label,count) in &report.counts{let _=write!(out,r#"<li>{}: {count}</li>"#,escape(label));}
            out.push_str(r#"</ul><p class="muted">Metadata snapshot only, not a compatibility verdict or installed/active claim. No linked file content, environment, installed commands, plugins or execution inspected.</p><h4>Advisory source lint</h4>"#);
            let _=write!(out,r#"<p>Advisory findings: {}</p>"#,report.advisory_lint.finding_count);
            if report.advisory_lint.findings.is_empty(){out.push_str("<p>No findings in this limited source check.</p>");}
            else {
                out.push_str(r#"<ul class="compat-counts">"#);
                for finding in &report.advisory_lint.findings{
                    let _=write!(out,r#"<li>{} · {}: {}</li>"#,escape(finding.severity),escape(finding.label),finding.count);
                }
                out.push_str("</ul>");
            }
            out.push_str(r#"<p class="muted">Advisory source checks only, not a safety verdict or compatibility guarantee. No linked file review, installation, execution or automatic edits.</p>"#);
            match description{
                DescriptionView::Choice{token}=>{
                    let _=write!(out,r#"<form method="post" action="{}/skills/description"><input type="hidden" name="description_token" value="{}"><button type="submit">Review description (read only)</button></form>"#,escape(base),escape(token));
                }
                DescriptionView::Reviewed(description)=>{
                    let _=write!(out,r#"<section class="skill-description"><h4>Reviewed description (read only)</h4><p>{}</p><p class="muted">Description characters: {} · Suggested budget: {}</p><p class="muted">Separate saved-description snapshot, not an edit or activation. No skill body or raw revision displayed.</p></section>"#,escape(&description.text),description.characters,description.suggested_budget);
                }
            }
        }
    }
    if !matches!(view,SkillView::Start{..}){let _=write!(out,r#"<p><a href="{}">Clear skill review</a></p>"#,escape(clear));}
    out.push_str("</section>");out
}

/// Already-scoped server-owned display data only; never raw file authority.
pub struct FilesChoice { pub token: String, pub id: String, pub name: String }
pub enum FilesView {
    Start { token: String },
    Choose { choices: Vec<FilesChoice> },
    Review { token: String, session: String, project: String, folder: String },
    Entries { entries: Vec<ProjectEntry> },
}

fn files_card(session: &str,tabs:&PreviewTabs,view: Option<&FilesView>) -> String {
    let mut out=String::from("<h3>Project files</h3>");
    let action = |step:&str| format!("/native/chat/{}/files/{}",escape(session),step);
    let clear = escape(&tabs.href(session));
    if view.is_some() {
        let _=write!(out,r#"<p><a href="{}">Open reviewed text file</a></p><p class="muted">Opens a separate read-only review; its result appears in the preview dock. Unsent text is not saved.</p>"#,escape(&tabs.href(session).replacen(&format!("/native/chat/{session}"),&format!("/native/chat/{session}/project-text"),1)));
    }
    match view {
        None => out.push_str("<p class=\"muted\">No reviewed project folder loaded.</p>"),
        Some(FilesView::Start {token}) => {
            let _ = write!(out,r#"<p class="muted">No reviewed project folder loaded.</p><form method="post" action="{}"><input type="hidden" name="token" value="{}"><button type="submit">Choose registered project</button></form>"#,action("choose"),escape(token));
        }
        Some(FilesView::Choose {choices}) => {
            out.push_str("<p>Choose a registered project for this conversation.</p>");
            if choices.is_empty() {out.push_str("<p>No ready registered project folders. Register a project in the owner CLI first.</p>");}
            for choice in choices {
                let _ = write!(out,r#"<form method="post" action="{}"><input type="hidden" name="token" value="{}"><button type="submit">{} ({})</button></form>"#,action("review"),escape(&choice.token),escape(&choice.name),escape(&choice.id));
            }
            let _=write!(out,r#"<p><a href="{clear}">Clear / close Files</a></p>"#);
        }
        Some(FilesView::Review {token,session:review_session,project,folder}) => {
            let _=write!(out,r#"<p>Review this exact folder for this conversation:</p><p>Conversation: <strong>{}</strong></p><p>Project: <strong>{}</strong></p><p class="files-folder">{}</p><p class="muted">Immediate safe names and types only. No file contents or execution.</p><form method="post" action="{}"><input type="hidden" name="token" value="{}"><button type="submit">Confirm metadata review</button></form><p><a href="{clear}">Cancel / clear</a></p>"#,escape(review_session),escape(project),escape(folder),action("confirm"),escape(token));
        }
        Some(FilesView::Entries {entries}) => {
            out.push_str(r#"<p class="muted">Reviewed names only · display expires in 60 seconds.</p><div class="files-result">"#);
            if entries.is_empty(){out.push_str("<p>No safe entries found.</p>");}
            for entry in entries {
                let name=match entry.kind {ProjectEntryKind::File=>"document",ProjectEntryKind::Directory=>"projects"};
                let _=write!(out,r#"<div class="files-entry">{}<span>{}</span></div>"#,icon(name),escape(&entry.name));
            }
            let _=write!(out,r#"</div><p><a href="{clear}">Clear / choose again</a></p>"#);
        }
    }
    out
}

fn activity_card(session:&str,tabs:&PreviewTabs,view:Option<&TaskView>) -> String {
    let mut out=String::from(r#"<h3>Project tasks</h3><p class="muted">Owner planning board · read only. No worker execution or live run status.</p>"#);
    let clear=escape(&tabs.href(session));
    let action=|step:&str|format!("/native/chat/{}/tasks/{}",escape(session),step);
    match view {
        None=>out.push_str("<p>No selected project.</p>"),
        Some(TaskView::Start{token})=>{
            let _=write!(out,r#"<p>No selected project.</p><form method="post" action="{}"><input type="hidden" name="token" value="{}"><button type="submit">Choose project tasks</button></form>"#,action("choose"),escape(token));
        }
        Some(TaskView::Choose{choices})=>{
            out.push_str("<p>Choose a registered project for this conversation.</p>");
            if choices.is_empty(){out.push_str("<p>No ready registered projects.</p>");}
            for item in choices{
                let _=write!(out,r#"<form method="post" action="{}"><input type="hidden" name="token" value="{}"><button type="submit">{} ({})</button></form>"#,action("select"),escape(&item.token),escape(&item.choice.name),escape(&item.choice.id));
            }
            let _=write!(out,r#"<p><a href="{clear}">Clear project selection</a></p>"#);
        }
        Some(TaskView::Snapshot(data))=>{
            let _=write!(out,r#"<p>Project: <strong>{}</strong> ({})</p><p class="muted">Snapshot of the owner-recorded planning board. Not a live status feed.</p>"#,escape(&data.project_name),escape(&data.project_id));
            if data.rows.is_empty(){out.push_str("<p>No planning records for this project.</p>");}
            if data.rows.iter().any(|row|row.candidate.is_some()){
                out.push_str(r#"<p class="muted">Candidate identities are saved owner records, not proof of worker execution, test results or merge approval. Current Git state has not been checked here.</p>"#);
            }
            for row in &data.rows{
                let _=write!(out,r#"<article class="task-row"><strong>{}</strong><p class="muted">{} · {} · {} dependencies</p><p class="task-state">{}</p>"#,escape(&row.title),escape(&row.id),escape(row.role),row.dependency_count,escape(row.state));
                if let Some(candidate)=&row.candidate{
                    let _=write!(out,r#"<div class="task-candidate"><strong>{}</strong><code>{}</code>"#,escape(candidate.label),escape(&candidate.commit));
                    if let Some(source)=&candidate.source{
                        let _=write!(out,r#"<p class="muted">{}</p>"#,escape(source));
                    }
                    out.push_str("</div>");
                }
                if let Some(evidence)=&row.candidate_evidence{
                    let _=write!(out,r#"<section class="task-candidate-evidence"><h4>Candidate evidence inventory</h4><p>Candidate source revision: {}</p><p><strong>{}</strong></p>"#,evidence.developer_revision,escape(evidence.status()));
                    for role in [&evidence.tester,&evidence.reviewer]{
                        let _=write!(out,r#"<div class="task-role-evidence"><strong>{}</strong>"#,escape(role.label));
                        for line in role.count_lines(){let _=write!(out,r#"<p>{}</p>"#,escape(&line));}
                        out.push_str("</div>");
                    }
                    out.push_str(r#"<p class="muted">Owner-recorded evidence only. Actual tests, runtime isolation, release readiness and permission to execute or merge are not verified or granted.</p></section>"#);
                }
                out.push_str("</article>");
            }
            let _=write!(out,r#"<p><a href="{clear}">Clear / choose another project</a></p>"#);
        }
    }
    out
}
fn overlay(summary_data: &ProfileSummary,selected: &str,tabs:&PreviewTabs,files:Option<&FilesView>,tasks:Option<&TaskView>,state:AvatarState) -> String {
    let files_active=files.is_some_and(|f|!matches!(f,FilesView::Start{..}));
    let tasks_active=tasks.is_some_and(|t|!matches!(t,TaskView::Start{..}));
    let settings_active=summary_data.effective.is_some();
    // While a separate description read is pending/displayed, force explicit
    // close/clear navigation instead of CSS-only hiding of sensitive text.
    let description_active=matches!(summary_data.skill_compat.as_ref(),Some(SkillView::Report{..}));
    let mut out = format!(
        r#"<details class="workspace-drawer agent-popover{}"{}><summary aria-label="Toggle agent Activity, Files and Customize" title="Agent workspace">{}</summary><aside class="agent-flyout" aria-label="Agent workspace"><div class="workspace-panel-header"><a class="workspace-close" href="{}" aria-label="Close workspace and clear loaded views" aria-describedby="workspace-close-note">{}<span>Close workspace</span></a><small id="workspace-close-note">Reloads chat; unsent text is not saved.</small></div><div class="workspace-body workspace-tabs"><div class="agent-identity">{}<strong>Nero</strong><p class="muted">{}</p></div><div class="workspace-tabbar" role="group" aria-label="Workspace sections">"#,
        if files_active {" files-active"} else if description_active {" description-active"} else {""}, if files_active || tasks_active || settings_active {" open"} else {""}, icon("activity"), escape(&tabs.href(selected)), icon("close"),avatar(state,"overlay-avatar"),state.label()
    );
    for (value, label, name) in [
        ("activity", "Activity", "activity"),
        ("files", "Files", "projects"),
        ("customize", "Customize", "settings"),
    ] {
        let checked = if (settings_active && value=="customize") || (!settings_active && files_active && value=="files") || (!settings_active && !files_active && value=="activity") { " checked" } else { "" };
        let _ = write!(
            out,
            r#"<label><input type="radio" name="workspace-view" value="{value}"{checked}>{}<span>{label}</span></label>"#,
            icon(name)
        );
    }
    out.push_str("</div>");
    if description_active {out.push_str(r#"<p class="muted">Close workspace or clear the review before changing sections.</p>"#);}
    out.push_str(r#"<section class="workspace-tab activity-tab">"#);
    out.push_str(&activity_card(selected,tabs,tasks));
    out.push_str(r#"</section><section class="workspace-tab files-tab">"#);
    out.push_str(&files_card(selected,tabs,files));
    out.push_str(r#"</section><section class="workspace-tab customize-tab"><div class="workspace-body"><div class="workspace-title"><h2>Selected profile</h2></div>"#);
    out.push_str(&summary(summary_data));
    if let Some(data)=&summary_data.effective {
        out.push_str(&effective_settings(data));
        if let Some(skill)=&summary_data.skill_compat{
            let base=format!("/native/chat/{selected}/settings");
            let clear=tabs.href(selected).replacen(&format!("/native/chat/{selected}"),&base,1);
            out.push_str(&skill_compatibility(skill,&base,&clear));
        }
        let _=write!(out,r#"<p><a href="{}">Clear settings summary</a></p>"#,escape(&tabs.href(selected)));
    } else {
        let href=tabs.href(selected).replacen(&format!("/native/chat/{selected}"),&format!("/native/chat/{selected}/settings"),1);
        let _=write!(out,r#"<p><a href="{}">Load selected profile settings</a></p>"#,escape(&href));
    }
    out.push_str("</div></section></div></aside></details>");
    out
}

fn tab_dock(session: &str, messages: &[VisibleMessage], tabs: &PreviewTabs, artifact:Option<&ReviewedProjectText>) -> String {
    let mut out = String::from(
        r#"<aside class="artifact-dock" aria-label="Saved answer preview"><div class="artifact-tabs"><div class="artifact-tab-scroll" role="group" aria-label="Open previews" tabindex="0">"#,
    );
    for id in &tabs.open {
        let Some(msg) = messages.iter().find(|m| m.id == *id && m.assistant) else {
            continue;
        };
        let active = artifact.is_none()&&tabs.active == Some(*id);
        let select = PreviewTabs {
            open: tabs.open.clone(),
            active: Some(*id),
        };
        let state_class = if active { " is-active" } else { "" };
        let current = if active {
            r#" aria-current="page""#
        } else {
            ""
        };
        let label = escape(&title(&msg.text));
        let _ = write!(
            out,
            r#"<div class="artifact-tab-pill{state_class}"><a class="artifact-tab" href="{}" title="{label}"{current}>{}<span>{label}</span></a><a class="artifact-close" href="{}" aria-label="Close {label}" title="Close preview">{}</a></div>"#,
            escape(&select.href(session)),
            icon("document"),
            escape(&tabs.close(*id).href(session)),
            icon("close")
        );
    }
    if let Some(file)=artifact{
        let label=escape(file.name());
        let _=write!(out,r#"<div class="artifact-tab-pill is-active"><span class="artifact-tab" aria-current="page" title="{label}">{}<span>{label}</span></span><a class="artifact-close" href="{}" aria-label="Close {label}" title="Close reviewed file">{}</a></div>"#,icon("document"),escape(&tabs.href(session)),icon("close"));
    }
    out.push_str(r#"</div><details class="artifact-add"><summary aria-label="Add saved answer preview" title="Add preview">+</summary><div class="artifact-picker"><strong>Saved answers</strong>"#);
    let mut has_choices = false;
    for msg in messages
        .iter()
        .filter(|m| m.assistant && !m.text.trim().is_empty() && !tabs.open.contains(&m.id))
    {
        has_choices = true;
        let _ = write!(
            out,
            r#"<a href="{}">{}<span>{}</span></a>"#,
            escape(&tabs.add(msg.id).href(session)),
            icon("document"),
            escape(&title(&msg.text))
        );
    }
    if !has_choices {
        out.push_str("<p>No other saved answers in this conversation.</p>");
    }
    let _=write!(out,r#"<a href="{}">{}<span>Review a local file</span></a>"#,escape(&tabs.href(session).replacen(&format!("/native/chat/{session}"),&format!("/native/chat/{session}/project-text"),1)),icon("document"));
    out.push_str("</div></details></div>");
    if let Some(file)=artifact{
        let _=write!(out,r#"<h2>{}</h2><p class="muted">One-shot reviewed local {} snapshot · read only. This browser page does not live-update or hide previously displayed text on expiry. Closing, refreshing or switching tabs requires a new file review. No model or conversation history.</p>"#,escape(file.name()),if crate::artifact_markdown::markdown_name(file.name()){"Markdown"}else{"text"});
        if crate::artifact_markdown::markdown_name(file.name()){
            let _=write!(out,r#"<article class="artifact-markdown">{}</article><details class="artifact-raw"><summary>Raw text</summary><pre id="reviewed-project-text">{}</pre></details>"#,crate::artifact_markdown::html(file.text()),escape(file.text()));
        }else{
            let _=write!(out,r#"<pre id="reviewed-project-text" class="artifact-text">{}</pre>"#,escape(file.text()));
        }
    }else if let Some(msg) = messages
        .iter()
        .find(|m| Some(m.id) == tabs.active && m.assistant)
    {
        let _ = write!(
            out,
            r#"<h2>{}</h2><p class="muted">Saved conversation answer · read only</p><pre class="artifact-text">{}</pre>"#,
            escape(&title(&msg.text)),
            escape(&msg.text)
        );
    }
    out.push_str("</aside>");
    out
}

/// The requested model response transport, not a live delivery state.
/// Both native surfaces display only a complete, successfully saved answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResponseMode {
    Single,
    Streamed,
}
impl ResponseMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Single => "Single model response · shown only after complete",
            Self::Streamed => "Streamed model response · shown only after complete (no live token display)",
        }
    }
}
/// Server-issued one-use text-send ticket and user-facing configured destination.
pub struct ChatComposer {
    pub ticket: String,
    /// Exact model from the same validated immutable provider as the ticket.
    pub model: String,
    pub destination: String,
    pub response_mode: ResponseMode,
}

impl ChatComposer {
    /// Exact selected model name for both native composers. No catalog,
    /// credential, runtime provider probe or mutable model preference.
    pub fn model_label(&self)->Option<&str>{
        (!self.model.is_empty()).then_some(self.model.as_str())
    }
}
/// The pill is intentionally a link only when the existing reviewed model
/// settings route is available. Otherwise it is a static model label; no
/// fake chevron/action or arbitrary model selection is offered.
fn composer_model_pill(model:Option<&str>,setup_available:bool,restart_required:bool)->String{
    let label=model.unwrap_or(if restart_required{"Model needs reload"}else if setup_available{"Configure model"}else{"Model not connected"});
    if setup_available{
        let action=if model.is_some(){format!("Configured model: {label}. Open reviewed model settings.")}else{"Open reviewed model settings".into()};
        format!(r#"<a class="composer-model-pill model-setup-link" href="/native/settings/model" aria-label="{}" aria-describedby="native-model-draft-warning" title="{}"><span>{}</span>{}</a>"#,escape(&action),escape(&action),escape(label),icon("chevron"))
    }else{
        format!(r#"<span class="composer-model-pill" title="{}"> <span>{}</span></span>"#,escape(label),escape(label))
    }
}

/// Explicit local draft-navigation submitters use the actual chat textarea,
/// but override action to the dedicated typed local endpoint, never Send.
fn configured_model_pill(model:Option<&str>,data:&ProfileSummary,session:&str)->String{
    let Some(picker)=&data.model_picker else{return composer_model_pill(model,data.model_setup_available,data.model_restart_required);};
    let Some(label)=model else{return composer_model_pill(model,data.model_setup_available,data.model_restart_required);};
    let mut out=format!(r#"<details class="composer-model-menu"><summary class="composer-model-pill" aria-label="Configured model: {}. Choose configured local model." aria-describedby="native-model-draft-warning" title="Choose configured local model"><span>{}</span>{}</summary><div class="composer-model-options"><p>Configured local models</p>"#,escape(label),escape(label),icon("chevron"));
    for row in &picker.entries{
        if row.selected{
            let _=write!(out,r#"<span class="configured-model-row selected" aria-current="true"><span>{}</span><small>{}</small><span aria-label="Current model">✓</span></span>"#,escape(&row.model),escape(&row.route));
        }else{
            let _=write!(out,r#"<button class="configured-model-row" type="submit" formaction="/native/chat/{}/model-picker/navigate" formmethod="post" formnovalidate name="draft_action" value="{}/route/{}"><span>{}</span><small>{}</small></button>"#,escape(session),escape(&picker.ticket),escape(&row.route),escape(&row.model),escape(&row.route));
        }
    }
    for (action,label) in [("model","Review another local model…"),("providers","Manage providers &amp; models…")] {
        let _=write!(out,r#"<button class="configured-model-settings" type="submit" formaction="/native/chat/{}/model-picker/navigate" formmethod="post" formnovalidate name="draft_action" value="{}/{}" aria-describedby="native-model-draft-warning">{}</button>"#,escape(session),escape(&picker.ticket),action,label);
    }
    out.push_str("</div></details>");out
}

pub fn render_chat(
    sessions: &[Session],
    selected: &Session,
    messages: &[VisibleMessage],
    requested: &[i64],
    active: Option<i64>,
    data: &ProfileSummary,
) -> String {
    render_chat_with_composer(sessions, selected, messages, requested, active, data, None)
}

pub fn render_chat_with_composer(
    sessions: &[Session],
    selected: &Session,
    messages: &[VisibleMessage],
    requested: &[i64],
    active: Option<i64>,
    data: &ProfileSummary,
    composer: Option<&ChatComposer>,
) -> String {
    render_chat_with_review(
        sessions, selected, messages, requested, active, data, composer, None,
    )
}

pub fn render_chat_with_review(
    sessions: &[Session],
    selected: &Session,
    messages: &[VisibleMessage],
    requested: &[i64],
    active: Option<i64>,
    data: &ProfileSummary,
    composer: Option<&ChatComposer>,
    review: Option<&ApprovalReview>,
) -> String {
    render_chat_with_files(sessions,selected,messages,requested,active,data,composer,review,None)
}
pub fn render_chat_with_files(
    sessions:&[Session],selected:&Session,messages:&[VisibleMessage],requested:&[i64],active:Option<i64>,
    data:&ProfileSummary,composer:Option<&ChatComposer>,review:Option<&ApprovalReview>,files:Option<&FilesView>,
) -> String {
    render_chat_with_panels(sessions,selected,messages,requested,active,data,composer,review,files,None)
}
pub(crate) fn render_chat_with_panels(
    sessions:&[Session],selected:&Session,messages:&[VisibleMessage],requested:&[i64],active:Option<i64>,
    data:&ProfileSummary,composer:Option<&ChatComposer>,review:Option<&ApprovalReview>,files:Option<&FilesView>,tasks:Option<&TaskView>,
) -> String {
    render_chat_with_panels_artifact(sessions,selected,messages,requested,active,data,composer,review,files,tasks,None)
}
pub(crate) fn render_chat_with_panels_artifact(
    sessions:&[Session],selected:&Session,messages:&[VisibleMessage],requested:&[i64],active:Option<i64>,
    data:&ProfileSummary,composer:Option<&ChatComposer>,review:Option<&ApprovalReview>,files:Option<&FilesView>,tasks:Option<&TaskView>,
    artifact:Option<&ReviewedProjectText>,
)->String{
    assert!(valid_session_id(&selected.id));
    let tabs = PreviewTabs::resolve(messages, requested, active);
    let state=AvatarState::from_view(data,composer,review);
    let mut chat_header=String::new();
    let _=write!(chat_header,r#"<div class="chat-header"><div class="selected-identity">{}<div class="selected-identity-text"><span class="selected-profile-name">Nero</span><h1 title="{}">{}</h1></div>"#,avatar(state,"header-avatar"),escape(&selected.title),escape(&selected.title));
    if let Some(rename)=&data.rename{
        let _=write!(chat_header,r#"<details class="native-rename"><summary aria-label="Rename conversation" title="Rename conversation">{}<span class="visually-hidden">Rename conversation</span></summary><div class="rename-menu"><form method="post" action="/native/chat/{}/rename"><input type="hidden" name="rename_ticket" value="{}"><label for="rename-title">New title</label><input id="rename-title" name="title" value="{}" maxlength="100" required>"#,icon("new"),escape(&selected.id),escape(&rename.ticket),escape(&rename.initial_title));
        if !tabs.open.is_empty(){
            let ids=tabs.open.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
            let _=write!(chat_header,r#"<input type="hidden" name="tabs" value="{}">"#,escape(&ids));
            if let Some(active)=tabs.active{let _=write!(chat_header,r#"<input type="hidden" name="active" value="{active}">"#);}
        }
        let _=write!(chat_header,r#"<button type="submit">Save title</button><a href="{}">Cancel</a></form><p class="muted">Title only · messages and timestamps remain unchanged. Review expires in 2 minutes.</p></div></details>"#,escape(&tabs.href(&selected.id)));
    }
    chat_header.push_str("</div></div>");
    let workspace=overlay(data,&selected.id,&tabs,files,tasks,state);
    // Toggling this dock is ordinary reviewed-view navigation. Never invent
    // a browser tab, fetch a URL or retain an unreviewed external artifact.
    let preview_control=if !tabs.open.is_empty()||artifact.is_some(){
        Some(format!(r#"<a class="header-preview-control is-open" href="{}" aria-label="Close preview dock" title="Close preview dock; unsent text is not saved">{}</a>"#,escape(&PreviewTabs::default().href(&selected.id)),icon("preview")))
    }else{
        messages.iter().rev().find(|m|m.assistant&&!m.text.trim().is_empty()).map(|m|
            format!(r#"<a class="header-preview-control" href="{}" aria-label="Open latest saved answer preview" title="Open saved answer preview; unsent text is not saved">{}</a>"#,escape(&tabs.add(m.id).href(&selected.id)),icon("preview")))
    };
    let mut content=String::from(r#"<main id="main-content" class="chat-view">"#);
    if data.utc_pilot_available && composer.is_some() && review.is_none(){
        let _=write!(content,r#"<div class="native-utc-entry"><a href="/native/chat/{}/utc" class="native-utc-link" aria-describedby="native-utc-note">{}<span>Local UTC pilot</span></a><small id="native-utc-note">Separate opt-in page for one fixed UTC question. Leaves this view; unsent text is not saved.</small></div>"#,escape(&selected.id),icon("schedule"));
    }
    if data.utc_reply_available && composer.is_some() && review.is_none(){
        let _=write!(content,r#"<div class="native-utc-entry"><a href="/native/chat/{}/utc/reply" class="native-utc-link" aria-describedby="native-utc-reply-note">{}<span>Local UTC + reply pilot</span></a><small id="native-utc-reply-note">Separate opt-in page. A second explicit approval sends the captured time to the same local endpoint; no chat history saved. Leaves this view; unsent text is not saved.</small></div>"#,escape(&selected.id),icon("schedule"));
    }
    content.push_str(r#"<div class="chat-stream">"#);
    for msg in messages.iter() {
        let role = if msg.assistant { "assistant" } else { "user" };
        let who = if msg.assistant { "Nero" } else { "You" };
        let _ = write!(
            content,
            r#"<article class="card message message-{role}" aria-label="{who}">{role_label}<pre>{}</pre>"#,
            escape(&msg.text),
            role_label=if msg.assistant{"<strong>Nero</strong>"}else{""}
        );
        if msg.assistant && !msg.text.trim().is_empty() {
            let _ = write!(
                content,
                r#"<a class="message-preview" href="{}" aria-label="Preview saved answer">{}<span>Preview</span></a>"#,
                escape(&tabs.add(msg.id).href(&selected.id)),
                icon("document")
            );
        }
        content.push_str("</article>");
    }
    if messages.is_empty() {
        content.push_str(r#"<div class="chat-landing"><h2>What can I help with?</h2></div>"#)
    }
    content.push_str(&review_card(&selected.id, &tabs, review));
    content.push_str(r#"</div><div class="composer-wrap">"#);
    if let Some(receipt)=&data.memory_receipt{
        use crate::native_chat::reviewed_agent::MemoryTerminalPublication;
        use crate::reviewed_agent_ui::{MEMORY_RECEIPT_LIFETIME,MEMORY_RECEIPT_PARTIAL};
        let target=memory_target_label(receipt.target);
        let status=match receipt.publication{
            MemoryTerminalPublication::Saved=>"Persistent note addition saved.",
            MemoryTerminalPublication::NotPublished=>"No persistent note addition was published.",
            MemoryTerminalPublication::Uncertain=>"Persistent note publication is uncertain. Inspect the selected notes before any further addition.",
        };
        let partial=receipt.publication==MemoryTerminalPublication::Uncertain||(receipt.publication==MemoryTerminalPublication::Saved&&!receipt.chat_saved);
        let _=write!(content,r#"<section class="agent-inline-review" aria-label="Persistent note operation receipt"><strong>{}</strong><p>Target: {}. {} A saved addition is not undone by cancellation. {}</p><p>{} Acknowledge this outcome before another write or model settings save.</p><form method="post" action="/native/chat/{}/agent/memory-receipt-ack"><input type="hidden" name="receipt_id" value="{}">{}<button type="submit">Acknowledge memory outcome</button></form></section>"#,escape(status),escape(target),if receipt.chat_saved{"Chat completion confirmed."}else{"Chat completion not confirmed."},if partial{escape(MEMORY_RECEIPT_PARTIAL)}else{String::new()},escape(MEMORY_RECEIPT_LIFETIME),escape(&selected.id),escape(&receipt.id),agent_preview_fields(&tabs));
    }
    if let Some(receipt)=&data.skill_receipt{
        use crate::native_chat::reviewed_agent::SkillTerminalPublication;
        use crate::reviewed_agent_ui::{SKILL_RECEIPT_LIFETIME,SKILL_RECEIPT_PARTIAL};
        let status=match receipt.publication{
            SkillTerminalPublication::Saved=>"Reusable skill saved.",
            SkillTerminalPublication::NotPublished=>"No reusable skill was published.",
            SkillTerminalPublication::Uncertain=>"Reusable skill publication is uncertain.",
        };
        let partial=receipt.publication==SkillTerminalPublication::Uncertain||(receipt.publication==SkillTerminalPublication::Saved&&!receipt.chat_saved);
        let _=write!(content,r#"<section class="agent-inline-review" aria-label="Reusable skill operation receipt"><strong>{}</strong><p>Skill: {}. {} A saved skill is not undone by cancellation. {}</p><p>{} Acknowledge before any new send or settings change.</p><form method="post" action="/native/chat/{}/agent/skill-receipt-ack"><input type="hidden" name="receipt_id" value="{}">{}<button type="submit">Acknowledge skill outcome</button></form></section>"#,escape(status),escape(&receipt.name),if receipt.chat_saved{"Chat completion confirmed."}else{"Chat completion not confirmed."},if partial{escape(SKILL_RECEIPT_PARTIAL)}else{String::new()},escape(SKILL_RECEIPT_LIFETIME),escape(&selected.id),escape(&receipt.id),agent_preview_fields(&tabs));
    }
    if let Some(receipt)=&data.skill_patch_receipt{
        use crate::native_chat::reviewed_agent::SkillTerminalPublication;
        use crate::reviewed_agent_ui::{SKILL_RECEIPT_LIFETIME,SKILL_PATCH_RECEIPT_PARTIAL};
        let status=match receipt.publication{
            SkillTerminalPublication::Saved=>"Skill enhancement saved.",
            SkillTerminalPublication::NotPublished=>"No skill enhancement was published.",
            SkillTerminalPublication::Uncertain=>"Skill enhancement publication is uncertain.",
        };
        let inspect=receipt.publication!=SkillTerminalPublication::NotPublished;
        let _=write!(content,r#"<section class="agent-inline-review" aria-label="Skill enhancement operation receipt"><strong>{}</strong><p>Skill: {}. {} A saved change is not undone by cancellation. {}</p><p>{} Acknowledge before another send or settings change.</p><form method="post" action="/native/chat/{}/agent/skill-patch-receipt-ack"><input type="hidden" name="receipt_id" value="{}">{}<button type="submit">Acknowledge skill enhancement outcome</button></form></section>"#,escape(status),escape(&receipt.name),if receipt.chat_saved{"Chat completion confirmed."}else{"Chat not completed. The patch turn ends without another model request or chat save."},if inspect{escape(SKILL_PATCH_RECEIPT_PARTIAL)}else{String::new()},escape(SKILL_RECEIPT_LIFETIME),escape(&selected.id),escape(&receipt.id),agent_preview_fields(&tabs));
    }
    if let Some(agent)=&data.reviewed_agent_view{
        content.push_str(&reviewed_agent_composer(&selected.id,&tabs,agent,data.local_skill_candidates.as_ref(),data.agent_default));
    }else if let Some(display)=&data.default_agent_composer{
        let _=write!(content,r#"<form class="chat-composer text-composer" method="post" action="/native/chat/{}/agent/default-send"><input type="hidden" name="default_ticket" value="{}">{}<label for="native-message">Message Nero</label><textarea id="native-message" name="text" required maxlength="8192" aria-describedby="native-destination native-sharing" placeholder="Message Nero">
{}</textarea><div class="text-composer-actions">"#,escape(&selected.id),escape(&display.ticket),agent_preview_fields(&tabs),escape(data.restored_draft.as_ref().map(|d|d.text.as_str()).unwrap_or("")));
        let _=write!(content,r#"<button type="submit" aria-label="Send message">{}<span>Send</span></button>"#,icon("send"));
        content.push_str(&configured_model_pill(Some(&display.model),data,&selected.id));
        let sharing=match (display.profile_context,display.review_history){
            (true,true)=>"Reviewed profile context enabled. Send checks exact saved identity, notes and candidate skill names (metadata only; body and eligibility are not verified), then opens the exact prior visible conversation and question for separate history approval. Nothing is sent before that decision.",
            (true,false)=>"Reviewed profile context enabled. Send checks the exact unchanged identity, notes and candidate skill names (metadata only; body and eligibility are not verified) that you reviewed in Settings, then sends them with this question. No prior history.",
            (false,true)=>"Send opens exact prior visible conversation history and question for review. No model request until you separately approve that transfer.",
            (false,false)=>"This question only, no prior conversation history.",
        };
        let limits=if display.profile_context{"The local model may relay requests and echo reviewed context in its saved reply. Aggregate project counts require separate approval. No skill body, general file access, command execution or memory writes."}else{"The local model may relay requests; aggregate project counts require separate approval. No general file, command, or memory access."};
        let _=write!(content,r#"</div></form><p class="composer-status" id="native-destination">Reviewed local assistant · <strong>{}</strong></p><p class="composer-status" id="native-sharing">{} {}</p>"#,escape(&display.destination),escape(sharing),escape(limits));
    } else if let Some(composer) = composer.filter(|_| review.is_none()) {
        let _ = write!(
            content,
            r#"<form class="chat-composer text-composer" method="post" action="/native/chat/{}/send"><input type="hidden" name="ticket" value="{}">"#,
            escape(&selected.id),
            escape(&composer.ticket)
        );
        if !tabs.open.is_empty() {
            let ids = tabs
                .open
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let _ = write!(
                content,
                r#"<input type="hidden" name="tabs" value="{}">"#,
                escape(&ids)
            );
            if let Some(active) = tabs.active {
                let _ = write!(
                    content,
                    r#"<input type="hidden" name="active" value="{active}">"#
                );
            }
        }
        let _=write!(content,r#"<label for="native-message">Message Nero</label><textarea id="native-message" name="text" required maxlength="8192" aria-describedby="native-destination native-sharing" placeholder="Message Nero">
{}</textarea><div class="text-composer-actions">"#,escape(data.restored_draft.as_ref().map(|d|d.text.as_str()).unwrap_or("")));
        content.push_str(r#"<button type="submit" aria-label="Send text message">"#);
        content.push_str(&icon("send"));content.push_str("<span>Send</span></button>");
        content.push_str(&configured_model_pill(composer.model_label(),data,&selected.id));
        let _ = write!(
            content,
            r#"</div></form><p class="composer-status" id="native-destination">Text-only mode · <strong>{}</strong></p><details class="composer-details"><summary><span id="native-sharing">Shares this message and up to 50 recent messages.</span> <span class="details-label">Details</span></summary><p>Sending shares this message and up to 50 recent visible text messages (48 KiB prior context) with this configured model. Tools, files, browser, memory and system prompts are not connected to this mode.</p>"#,
            escape(&composer.destination)
        );
        let _=write!(content,r#"<p class="composer-note response-mode">{}</p></details>"#,escape(composer.response_mode.label()));
    } else if review.is_some() {
        content.push_str(r#"<p class="composer-note">Resolve the pending review before sending another text message.</p>"#);
    } else if let Some(reason)=data.conversation_block{
        content.push_str(r#"<div class="chat-composer text-composer"><label for="unavailable-composer">Message Nero</label><textarea id="unavailable-composer" disabled placeholder="Review conversation settings before sending"></textarea><div class="text-composer-actions">"#);
        content.push_str(&composer_model_pill(None,data.model_setup_available,data.model_restart_required));
        let _=write!(content,r#"<button disabled aria-label="Send (unavailable)">{}<span>Send</span></button></div></div><p class="composer-status" role="status">{}</p>"#,icon("send"),escape(reason));
        if data.model_setup_available{content.push_str(r#"<p class="composer-status" id="native-model-draft-warning">Model pill opens Settings; unsent text is not saved.</p>"#);}
    } else {
        content.push_str(r#"<div class="chat-composer text-composer"><label for="unavailable-composer">Message Nero</label><textarea id="unavailable-composer" disabled placeholder="Connect a model to send messages"></textarea><div class="text-composer-actions">"#);
        content.push_str(&composer_model_pill(None,data.model_setup_available,data.model_restart_required));
        content.push_str(r#"<button disabled aria-label="Send (not connected)">"#);
        content.push_str(&icon("send"));
        content.push_str(r#"<span>Send</span></button></div></div><details class="composer-details"><summary>Model not connected · Read-only chat <span class="details-label">Details</span></summary><p>Read-only restoration mode. Configure an explicit supported OpenAI-compatible provider and model in a private profile (directory 0700, sensitive files 0600) to enable text sending. Tool execution remains disabled.</p></details>"#);
    }
    if let Some(draft)=&data.restored_draft{
        let _=write!(content,r#"<p class="composer-status" role="status">Restored unsent text for this exact conversation. Local only; expires after 30 minutes. Edits are not automatically saved.</p><form method="post" action="/native/chat/{}/model-picker/discard-draft"><input type="hidden" name="draft_id" value="{}"><button type="submit">Discard retained draft</button></form>"#,escape(&selected.id),escape(&draft.id));
    }
    if let Some(ticket)=&data.default_context_entry{
        if data.profile_policy_present{
            content.push_str(r#"<p class="composer-status">Details opens a separate explicit one-turn scope; it does not automatically include the stored profile context.</p>"#);
        }
        let _=write!(content,r#"<details class="composer-details"><summary>Details</summary><p>Deliberately review one selected context before sending. Opening prepares no selected skill, file, memory or prior-conversation attachment and makes no model request. Reloads this page; unsent text is not saved.</p><form method="post" action="/native/chat/{}/agent/default-context"><input type="hidden" name="context_ticket" value="{}">{}<button type="submit">Review selected context or history</button></form></details>"#,escape(&selected.id),escape(ticket),agent_preview_fields(&tabs));
    }
    if data.reviewed_agent_available&&!data.agent_default&&data.reviewed_agent_view.is_none()&&review.is_none(){
        let _=write!(content,r#"<form method="post" action="/native/chat/{}/agent/prepare" class="agent-mode-selector">{}<button type="submit">Agent mode</button><span>Reviewed local agent with limited scoped tools.</span></form>"#,escape(&selected.id),agent_preview_fields(&tabs));
    }
    if data.model_restart_required {
        content.push_str(r#"<p class="composer-status" role="status">Restart the local Nero server to use saved model settings. Native sending is disabled until restart.</p>"#);
    }
    if data.model_setup_available&&data.reviewed_agent_view.is_none()&&data.conversation_block.is_none() {
        if review.is_some(){
            // Pending review has no ordinary composer. Preserve the existing
            // admitted model-settings link and its navigation disclosure.
            content.push_str(r#"<p class="composer-status"><a href="/native/settings/model" class="model-setup-link">Configure model</a> <span>Opens Settings; unsent text is not saved.</span></p>"#);
        }else if data.model_picker.is_some(){
            content.push_str(r#"<p class="composer-status" id="native-model-draft-warning">Model selection keeps unsent text locally for up to 30 minutes and opens reviewed Settings. Return without saving to restore this exact conversation. Saving settings or restarting may discard unsent text; copy it before saving or restarting. No model request is made.</p>"#);
        }else{
            content.push_str(r#"<p class="composer-status" id="native-model-draft-warning">Model pill opens Settings; unsent text is not saved.</p>"#);
        }
    }
    content.push_str("</div></main>");
    let dock = if tabs.open.is_empty()&&artifact.is_none() {
        None
    } else {
        Some(tab_dock(&selected.id, messages, &tabs,artifact))
    };
    shell_with_header(sessions,NavigationPage::Conversation(&selected.id),&content,dock.as_deref(),Some(&chat_header),Some(&workspace),preview_control.as_deref(),review.is_some(),state)
}

fn agent_preview_fields(tabs:&PreviewTabs)->String{
    let mut out=String::new();
    if !tabs.open.is_empty(){
        let ids=tabs.open.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
        let _=write!(out,r#"<input type="hidden" name="tabs" value="{}">"#,escape(&ids));
        if let Some(active)=tabs.active{let _=write!(out,r#"<input type="hidden" name="active" value="{active}">"#);}
    }
    out
}
fn memory_target_label(target:nero_config::curated_memory::Target)->&'static str{
    match target{nero_config::curated_memory::Target::Memory=>"Memory notes (MEMORY.md)",nero_config::curated_memory::Target::User=>"User notes (USER.md)"}
}
fn reviewed_agent_composer(session:&str,tabs:&PreviewTabs,view:&crate::reviewed_agent_ui::AgentView,local_skills:Option<&crate::reviewed_agent_ui::LocalSkillCandidates>,agent_default:bool)->String{
    use crate::reviewed_agent_ui::{AgentView,DISCLOSURE,SKILL_DISCLOSURE,PROJECT_CONTEXT_DISCLOSURE,MEMORY_CONTEXT_DISCLOSURE,HISTORY_DISCLOSURE,SCOPED_SCOPE_DISCLOSURE,SCOPED_TOOL_DISCLOSURE,SCOPED_MEMORY_WRITE_SCOPE_DISCLOSURE,SCOPED_MEMORY_WRITE_DISCLOSURE,SCOPED_SKILL_CREATE_SCOPE_DISCLOSURE,SCOPED_SKILL_CREATE_DISCLOSURE,SCOPED_SKILL_PATCH_SCOPE_DISCLOSURE,SCOPED_SKILL_PATCH_DISCLOSURE,SELECTED_FILES_SCOPE_DISCLOSURE};
    let session=escape(session);let fields=agent_preview_fields(tabs);
    let mut out=String::from(if agent_default{r#"<section class="reviewed-agent-composer"><header><strong>Assistant response and review</strong></header>"#}else{r#"<section class="reviewed-agent-composer"><header><strong>Agent mode</strong><span>Reviewed local agent</span></header>"#});
    let refresh=|label:&str|format!(r#"<a href="{}">{}</a>"#,escape(&tabs.href(&session)),escape(label));
    match view{
        AgentView::Ready{id,destination,project_ids,history_enabled}|AgentView::Saved{id,destination,project_ids,history_enabled,..}=>{
            if matches!(view,AgentView::Saved{..}){out.push_str("<p>Agent reply saved to this conversation.</p>");}
            // An explicit default context entry is review-only. The ordinary
            // Default Send remains in the separate main composer.
            let mut options=if agent_default{
                if *history_enabled{String::from(r#"<option value="history" selected>Conversation history</option><option value="skill">Reusable skill</option>"#)}
                else{String::from(r#"<option value="skill" selected>Reusable skill</option>"#)}
            }else if *history_enabled{String::from(r#"<option value="history" selected>Conversation history</option><option value="none">No prior conversation</option><option value="skill">Reusable skill</option>"#)}
                else{String::from(r#"<option value="none" selected>+ Add context (none)</option><option value="skill">Reusable skill</option>"#)};
            if !project_ids.is_empty(){
                options.push_str(r#"<optgroup label="Projects">"#);
                for project in project_ids{let _=write!(options,r#"<option value="project:{}">{}</option>"#,escape(project),escape(project));}
                options.push_str("</optgroup>");
                options.push_str(r#"<optgroup label="Scoped project review">"#);
                for project in project_ids{
                    let _=write!(options,r#"<option value="scope:{}">Review: {}</option>"#,escape(project),escape(project));
                    if *history_enabled{let _=write!(options,r#"<option value="scope-history:{}">Review with history: {}</option>"#,escape(project),escape(project));}
                }
                options.push_str("</optgroup>");
            }
            options.push_str(r#"<optgroup label="Persistent notes"><option value="memory">Memory notes (MEMORY.md)</option><option value="user">User notes (USER.md)</option></optgroup>"#);
            let send=format!(r#"<button class="agent-send-action" type="submit" name="action" value="send" aria-label="Send question without added context">{}<span>Send</span></button>"#,icon("send"));
            let review=r#"<button class="agent-review-action" type="submit" name="action" value="review">Review</button>"#;
            // For scriptless fallback browsers without :has, present the
            // default context's correct action first. Wrong combinations
            // (including implicit Enter) still fail closed on the server.
            let actions=if agent_default{review.to_owned()}else if *history_enabled{format!("{review}{send}")}else{format!("{send}{review}")};
            let selected=local_skills.and_then(|r|r.selected.as_deref());
            let skill_field=selected.map(|id|format!(r#"<input id="agent-skill-id" name="skill_id" value="{}" readonly><input type="hidden" name="roster_selection" value="{}"><small>Selected local metadata only; choose reusable skill or scoped project review. Clear the local selection to type an exact ID.</small>"#,escape(id),escape(id)))
                .unwrap_or_else(||String::from(r#"<input id="agent-skill-id" name="skill_id" maxlength="256" placeholder="review/advisory" autocomplete="off"><small>Required for reusable skill or scoped project review. Clear it before choosing another context.</small>"#));
            let _=write!(out,r#"<p class="composer-status">Local model: <strong>{}</strong></p><p class="agent-disclosure">{}</p><form class="chat-composer compact-agent-composer" action="/native/chat/{}/agent/compose" method="post"><input type="hidden" name="agent_id" value="{}">{}<div class="agent-context-bar"><label for="agent-context">Add context (one only)</label><select id="agent-context" name="context">{}</select></div><div class="agent-skill-field"><label for="agent-skill-id">Exact reusable skill ID</label>{}</div><div class="agent-scope-memory"><label for="agent-scope-memory">Optional scoped persistent notes (read only)</label><select id="agent-scope-memory" name="memory_context"><option value="none" selected>No persistent notes</option><option value="memory">Memory notes (MEMORY.md)</option><option value="user">User notes (USER.md)</option></select><small>Select only for scoped project review. Clear before choosing another context.</small></div><div class="agent-scope-memory"><label for="agent-memory-write">Optional proposed note addition</label><select id="agent-memory-write" name="memory_write"><option value="none" selected>No note addition</option><option value="memory">Propose addition to Memory notes</option><option value="user">Propose addition to User notes</option></select><small>Scoped project review only. A different target from any selected read notes; requires separate literal write approval. Clear before choosing another context.</small></div>{}<label for="agent-question">Message Nero in Agent mode</label><textarea id="agent-question" name="question" maxlength="8192" placeholder="Message Nero" required></textarea><div class="agent-composer-actions">{}</div><small class="agent-context-note">Review selected context before sending; its text may appear in the saved reply.</small></form><details class="agent-mode-details"><summary>About Agent mode</summary><p>{}</p></details>"#,escape(destination),if *history_enabled{"Review conversation history before sending. Scoped project review can include explicitly reviewed history. Local service may relay requests. Replies are saved; tool reads require separate approval."}else{"No saved chat history. Local service may relay requests. Replies are saved; tool reads require separate approval."},session,escape(id),fields,options,skill_field,if agent_default{r#"<div class="agent-scope-memory"><label for="agent-create-skill">Optional new reusable skill name</label><input id="agent-create-skill" name="create_skill" maxlength="64" placeholder="New bare name"><small>Scoped project review only, not with a proposed note addition. Creation requires a separate full document approval; no automatic use.</small></div><div class="agent-scope-memory"><label for="agent-improve-skill">Improve selected existing skill</label><select id="agent-improve-skill" name="improve_skill"><option value="none" selected>No enhancement</option><option value="selected">Propose one enhancement to selected skill</option></select><small>Choose one existing portable root skill ID in scoped project review. Not with new skill creation or note addition. Separate literal before and after review; the turn ends after the attempt, without a saved chat reply.</small></div><fieldset class="agent-scope-memory"><legend>Review selected project files (optional)</legend><label for="selected-file-a">Exact relative path 1</label><input id="selected-file-a" name="selected_file_a" maxlength="384" placeholder="src/main.rs"><label for="selected-file-b">Exact relative path 2</label><input id="selected-file-b" name="selected_file_b" maxlength="384" placeholder="src/helper.rs"><label for="selected-file-c">Exact relative path 3 (optional)</label><input id="selected-file-c" name="selected_file_c" maxlength="384" placeholder="README.md"><small>For scoped project review, enter two or three distinct exact paths, up to three components each, 16 KiB per file and 32 KiB combined. Choose one reusable skill ID; each file body needs separate approval. No discovery, writes or note additions. Leave these blank to use the original scope.</small></fieldset>"#}else{""},actions,escape(DISCLOSURE));
            let _=write!(out,r#"<form class="agent-mode-selector" method="post" action="/native/chat/{}/agent/find-local-skills"><input type="hidden" name="agent_id" value="{}">{}<button type="submit">Find local skills</button><span>Metadata only. Unsent web text is not saved.</span></form>"#,session,escape(id),fields);
            if let Some(roster)=local_skills{
                out.push_str(r#"<section class="agent-inline-review" aria-label="Local skill candidates"><strong>Local skill candidates (metadata only)</strong><p>Body, declared identity and readiness unverified. Selecting fills an exact ID but does not read or approve skill content.</p>"#);
                if roster.ids.is_empty(){out.push_str("<p>No eligible metadata candidates.</p>");}
                else{
                    let _=write!(out,r#"<form method="post" action="/native/chat/{}/agent/select-local-skill"><input type="hidden" name="agent_id" value="{}">{}<label for="local-skill-candidate">Candidate ID</label><select id="local-skill-candidate" name="skill_id">"#,session,escape(id),fields);
                    for candidate in &roster.ids{let _=write!(out,r#"<option value="{}"{}>{}</option>"#,escape(candidate),if selected==Some(candidate.as_str()){" selected"}else{""},escape(candidate));}
                    out.push_str("</select><button type=\"submit\">Use candidate ID</button></form>");
                }
                let _=write!(out,r#"<form method="post" action="/native/chat/{}/agent/clear-local-skills"><input type="hidden" name="agent_id" value="{}">{}<button type="submit">Clear local skills</button></form></section>"#,session,escape(id),fields);
            }
        }
        AgentView::SkillReview{review,session:chosen,..}=>{
            let _=write!(out,r#"<section class="agent-inline-review agent-skill-review"><h3>Review exact skill and question</h3><p>{}</p><dl><dt>Conversation</dt><dd>{}</dd><dt>Skill ID</dt><dd>{}</dd><dt>Declared version</dt><dd>{}</dd><dt>Revision</dt><dd>{}</dd><dt>Model route</dt><dd>{}</dd><dt>Destination</dt><dd>{}</dd></dl><h4>Exact question</h4><div class="agent-skill-literal" tabindex="0" aria-label="Exact question">{}</div><h4>Full skill body</h4><div class="agent-skill-literal" tabindex="0" aria-label="Full reviewed skill body">{}</div><p>One-use owner review, expires within 60 seconds. Nothing has been sent yet.</p><form method="post" action="/native/chat/{}/agent/skill-decision"><input type="hidden" name="agent_id" value="{}">{}<button type="submit" name="decision" value="approve_skill_context">Approve sending exact skill and question</button><button type="submit" name="decision" value="deny_skill_context">Deny</button></form></section>"#,escape(SKILL_DISCLOSURE),escape(chosen),escape(&review.skill_id),escape(review.declared_version.as_deref().unwrap_or("Not specified")),escape(&review.revision),escape(&review.route),escape(&review.destination),escape(&review.question),escape(&review.body),session,escape(&review.id),fields);
        }
        AgentView::ProjectContextReview{review,session:chosen,..}=>{
            let _=write!(out,r#"<section class="agent-inline-review agent-skill-review"><h3>Review exact project context and question</h3><p>{}</p><dl><dt>Conversation</dt><dd>{}</dd><dt>Project ID</dt><dd>{}</dd><dt>Registered folder</dt><dd>{}</dd><dt>Instruction file</dt><dd>{}</dd><dt>Revision</dt><dd>{}</dd><dt>Model route</dt><dd>{}</dd><dt>Destination</dt><dd>{}</dd></dl><h4>Exact question</h4><div class="agent-skill-literal" tabindex="0" aria-label="Exact question">{}</div><h4>Full project context</h4><div class="agent-skill-literal" tabindex="0" aria-label="Full reviewed project context">{}</div><p>One-use owner review, expires within 60 seconds. Nothing has been sent yet.</p><form method="post" action="/native/chat/{}/agent/project-context-decision"><input type="hidden" name="agent_id" value="{}">{}<button type="submit" name="decision" value="approve_project_context">Approve sending exact project context and question</button><button type="submit" name="decision" value="deny_project_context">Deny</button></form></section>"#,escape(PROJECT_CONTEXT_DISCLOSURE),escape(chosen),escape(&review.project_id),escape(&review.folder.to_string_lossy()),escape(&review.filename),escape(&review.revision),escape(&review.route),escape(&review.destination),escape(&review.question),escape(&review.body),session,escape(&review.id),fields);
        }
        AgentView::MemoryContextReview{review,session:chosen,..}=>{
            let target=match review.target{nero_config::curated_memory::Target::Memory=>"Memory notes (MEMORY.md)",nero_config::curated_memory::Target::User=>"User notes (USER.md)"};
            let _=write!(out,r#"<section class="agent-inline-review agent-skill-review"><h3>Review exact memory and question</h3><p>{}</p><dl><dt>Conversation</dt><dd>{}</dd><dt>Memory target</dt><dd>{}</dd><dt>Revision</dt><dd>{}</dd><dt>Model route</dt><dd>{}</dd><dt>Destination</dt><dd>{}</dd></dl><h4>Exact question</h4><div class="agent-skill-literal" tabindex="0" aria-label="Exact question">{}</div><h4>Full reviewed memory</h4><div class="agent-skill-literal" tabindex="0" aria-label="Full reviewed memory">{}</div><p>One-use owner review, expires within 60 seconds. Nothing has been sent yet.</p><form method="post" action="/native/chat/{}/agent/memory-context-decision"><input type="hidden" name="agent_id" value="{}">{}<button type="submit" name="decision" value="approve_memory_context">Approve sending exact memory and question</button><button type="submit" name="decision" value="deny_memory_context">Deny</button></form></section>"#,escape(MEMORY_CONTEXT_DISCLOSURE),escape(chosen),escape(target),escape(&review.revision),escape(&review.route),escape(&review.destination),escape(&review.question),escape(&review.body),session,escape(&review.id),fields);
        }
        #[cfg(unix)]
        AgentView::ProfileHistoryReview{review,session:chosen,..}=>{
            let _=write!(out,r#"<section class="agent-inline-review agent-skill-review"><h3>Review exact history with saved profile context</h3><p>Your unchanged owner-reviewed profile context is included. Only these visible history messages and the exact question may accompany it. No extra tool authority, no skill bodies; the local model may relay or echo approved content into its saved reply. Aggregate project counts need separate approval.</p><dl><dt>Conversation</dt><dd>{}</dd><dt>Route</dt><dd>{}</dd><dt>Destination</dt><dd>{}</dd></dl><h4>Previously reviewed exact profile context</h4><div class="agent-skill-literal" tabindex="0">{}</div><h4>Prior visible messages ({})</h4><div class="agent-skill-literal" tabindex="0">"#,escape(chosen),escape(&review.route),escape(&review.destination),escape(&review.prompt),review.history.len());
            for message in &review.history{
                let role=match message.role{nero_core::MessageRole::User=>"You",nero_core::MessageRole::Assistant=>"Nero",_=>""};
                let _=write!(out,"<p><strong>{}</strong></p><div>{}</div>",role,escape(message.content.as_deref().unwrap_or("")));
            }
            let _=write!(out,r#"</div><h4>Exact question</h4><div class="agent-skill-literal" tabindex="0">{}</div><p>One-use review. Nothing has been sent yet.</p><form method="post" action="/native/chat/{}/agent/history-decision"><input type="hidden" name="agent_id" value="{}">{}<button type="submit" name="decision" value="approve_profile_history">Approve history and question with reviewed profile</button><button type="submit" name="decision" value="deny_profile_history">Deny</button></form></section>"#,escape(&review.question),session,escape(&review.id),fields);
        }
        AgentView::HistoryReview{review,session:chosen,..}=>{
            let _=write!(out,r#"<section class="agent-inline-review agent-skill-review"><h3>Review exact conversation history and question</h3><p>{}</p><dl><dt>Conversation</dt><dd>{}</dd><dt>Model route</dt><dd>{}</dd><dt>Destination</dt><dd>{}</dd></dl><h4>Prior visible messages ({})</h4><div class="agent-skill-literal" tabindex="0" aria-label="Full reviewed conversation history">"#,escape(HISTORY_DISCLOSURE),escape(chosen),escape(&review.route),escape(&review.destination),review.history.len());
            for message in &review.history{
                let role=match message.role{nero_core::MessageRole::User=>"You",nero_core::MessageRole::Assistant=>"Nero",_=>""};
                let _=write!(out,r#"<p><strong>{}</strong></p><div>{}</div>"#,role,escape(message.content.as_deref().unwrap_or("")));
            }
            let _=write!(out,r#"</div><h4>Exact question</h4><div class="agent-skill-literal" tabindex="0" aria-label="Exact question">{}</div><p>One-use owner review, expires within 60 seconds. Nothing has been sent yet.</p><form method="post" action="/native/chat/{}/agent/history-decision"><input type="hidden" name="agent_id" value="{}">{}<button type="submit" name="decision" value="approve_history">Approve sending exact history and question</button><button type="submit" name="decision" value="deny_history">Deny</button></form></section>"#,escape(&review.question),session,escape(&review.id),fields);
        }
        AgentView::SelectedFilesScopeReview{review,session:chosen,..}|AgentView::ScopedScopeReview{review,session:chosen,..}|AgentView::ScopedSkillCreateScopeReview{review,session:chosen,..}|AgentView::ScopedSkillPatchScopeReview{review,session:chosen,..}=>{
            let _=write!(out,r#"<section class="agent-inline-review agent-skill-review"><h3>Review selected project scope and question</h3><p>{}</p><dl><dt>Conversation</dt><dd>{}</dd><dt>Project ID</dt><dd>{}</dd><dt>Registered folder</dt><dd>{}</dd><dt>Selected portable skill IDs</dt><dd>{}</dd><dt>Model route</dt><dd>{}</dd><dt>Destination</dt><dd>{}</dd></dl>"#,escape(if review.selected_files.is_some(){SELECTED_FILES_SCOPE_DISCLOSURE}else if review.patch_skill.is_some(){SCOPED_SKILL_PATCH_SCOPE_DISCLOSURE}else if review.create_skill.is_some(){SCOPED_SKILL_CREATE_SCOPE_DISCLOSURE}else if review.write_target.is_some(){SCOPED_MEMORY_WRITE_SCOPE_DISCLOSURE}else{SCOPED_SCOPE_DISCLOSURE}),escape(chosen),escape(&review.project_id),escape(&review.folder.to_string_lossy()),escape(&review.skills.join(", ")),escape(&review.route),escape(&review.destination));
            if let Some(history)=&review.history{
                let _=write!(out,r#"<h4>Prior visible messages ({})</h4><div class="agent-skill-literal" tabindex="0" aria-label="Full reviewed conversation history">"#,history.len());
                for message in history{
                    let role=match message.role{nero_core::MessageRole::User=>"You",nero_core::MessageRole::Assistant=>"Nero",_=>""};
                    let _=write!(out,r#"<p><strong>{}</strong></p><div>{}</div>"#,role,escape(message.content.as_deref().unwrap_or("")));
                }
                out.push_str("</div>");
            }else{out.push_str("<p>No prior conversation will be sent.</p>");}
            if let Some(memory)=&review.memory{
                let target=match memory.target{nero_config::curated_memory::Target::Memory=>"Memory notes (MEMORY.md)",nero_config::curated_memory::Target::User=>"User notes (USER.md)"};
                let _=write!(out,r#"<h4>Full reviewed scoped persistent notes</h4><dl><dt>Target</dt><dd>{}</dd><dt>Revision</dt><dd>{}</dd></dl><div class="agent-skill-literal" tabindex="0" aria-label="Full reviewed scoped persistent notes">{}</div>"#,escape(target),escape(&memory.revision),escape(&memory.body));
            }else{out.push_str("<p>No persistent notes will be sent.</p>");}
            if let Some(target)=review.write_target{
                let _=write!(out,r#"<p>One proposed addition only. Target: {}. Baseline revision: {}. Nothing may be saved until separate approval.</p>"#,escape(memory_target_label(target)),escape(review.write_revision.as_deref().unwrap_or("")));
            }
            if let Some(name)=&review.create_skill{
                let _=write!(out,r#"<p>One proposed new reusable skill: {}. Baseline revision: {}. Nothing is written until separate literal document approval.</p>"#,escape(name),escape(review.create_revision.as_deref().unwrap_or("")));
            }
            if let Some(name)=&review.patch_skill{
                let _=write!(out,r#"<p>One proposed enhancement to existing skill: {}. Baseline revision: {}. Nothing is changed until separate literal approval.</p>"#,escape(name),escape(review.patch_revision.as_deref().unwrap_or("")));
            }
            if let Some(files)=&review.selected_files{
                let total:u64=files.iter().map(|f|f.bytes()).sum();
                let _=write!(out,r#"<h4>Exact selected project files ({} bytes combined)</h4><ul>"#,total);
                for file in files{let _=write!(out,r#"<li>{} · {} bytes</li>"#,escape(file.path()),file.bytes());}
                out.push_str("</ul><p>All selected files must be separately approved before the final chat save. Limit 16 KiB each and 32 KiB combined. No file bodies have been read here.</p>");
            }
            let (route,approve,deny)=if review.selected_files.is_some(){("selected-files-scope-decision","approve_selected_files_scope","deny_selected_files_scope")}else if review.patch_skill.is_some(){("skill-patch-scope-decision","approve_skill_patch_scope","deny_skill_patch_scope")}else if review.create_skill.is_some(){("skill-create-scope-decision","approve_skill_create_scope","deny_skill_create_scope")}else{("scoped-decision","approve_scoped","deny_scoped")};
            let _=write!(out,r#"<h4>Exact question</h4><div class="agent-skill-literal" tabindex="0" aria-label="Exact question">{}</div><p>One-use owner review, expires within 60 seconds. Nothing has been sent yet.</p><form method="post" action="/native/chat/{}/agent/{}"><input type="hidden" name="agent_id" value="{}">{}<button type="submit" name="decision" value="{}">Approve scope and start</button><button type="submit" name="decision" value="{}">Deny</button></form></section>"#,escape(&review.question),session,route,escape(&review.id),fields,approve,deny);
        }
        AgentView::ScopedSkillPatchReview{id,destination,review}=>{
            let _=write!(out,r#"<section class="agent-inline-review agent-skill-review"><h3>Review exact skill enhancement</h3><p>{}</p><dl><dt>Existing skill</dt><dd>{}</dd><dt>Baseline revision</dt><dd>{}</dd><dt>Candidate revision</dt><dd>{}</dd><dt>Destination</dt><dd>{}</dd><dt>Model route</dt><dd>{}</dd></dl><h4>Exact question</h4><div class="agent-skill-literal">{}</div><h4>Full original SKILL.md</h4><div class="agent-skill-literal" tabindex="0" aria-label="Full original skill document">{}</div><h4>Full candidate SKILL.md</h4><div class="agent-skill-literal" tabindex="0" aria-label="Full candidate skill document">{}</div><h4>Exact old literal</h4><div class="agent-skill-literal">{}</div><h4>Exact replacement literal</h4><div class="agent-skill-literal">{}</div><form method="post" action="/native/chat/{}/agent/scoped-skill-patch-decision"><input type="hidden" name="agent_id" value="{}"><input type="hidden" name="review_id" value="{}">{}<button type="submit" name="decision" value="approve_skill_patch">Save exact skill enhancement</button><button type="submit" name="decision" value="deny_skill_patch">Deny and stop turn</button></form></section>"#,escape(SCOPED_SKILL_PATCH_DISCLOSURE),escape(&review.name),escape(&review.baseline_revision),escape(&review.candidate_revision),escape(&review.destination),escape(destination),escape(&review.question),escape(&review.before),escape(&review.after),escape(&review.old_literal),escape(&review.new_literal),session,escape(id),escape(&review.id),fields);
        }
        AgentView::ScopedSkillCreateReview{id,destination,review}=>{
            let _=write!(out,r#"<section class="agent-inline-review agent-skill-review"><h3>Review exact reusable skill document</h3><p>{}</p><dl><dt>New skill</dt><dd>{}</dd><dt>Candidate revision</dt><dd>{}</dd><dt>Destination</dt><dd>{}</dd><dt>Model route</dt><dd>{}</dd></dl><h4>Exact question</h4><div class="agent-skill-literal">{}</div><h4>Full proposed SKILL.md</h4><div class="agent-skill-literal" tabindex="0" aria-label="Full proposed skill document">{}</div><form method="post" action="/native/chat/{}/agent/scoped-skill-create-decision"><input type="hidden" name="agent_id" value="{}"><input type="hidden" name="review_id" value="{}">{}<button type="submit" name="decision" value="approve_skill_create">Create exact reusable skill</button><button type="submit" name="decision" value="deny_skill_create">Deny and stop turn</button></form></section>"#,escape(SCOPED_SKILL_CREATE_DISCLOSURE),escape(&review.name),escape(&review.revision),escape(&review.destination),escape(destination),escape(&review.question),escape(&review.document),session,escape(id),escape(&review.id),fields);
        }
        AgentView::ScopedMemoryWriteReview{id,destination,review}=>{
            let _=write!(out,r#"<section class="agent-inline-review agent-skill-review"><h3>Review exact persistent note addition</h3><p>{}</p><dl><dt>Target</dt><dd>{}</dd><dt>Baseline revision</dt><dd>{}</dd><dt>Destination</dt><dd>{}</dd><dt>Model route</dt><dd>{}</dd></dl><h4>Exact question</h4><div class="agent-skill-literal" tabindex="0" aria-label="Exact question">{}</div><h4>Full proposed addition</h4><div class="agent-skill-literal" tabindex="0" aria-label="Full proposed addition">{}</div><form method="post" action="/native/chat/{}/agent/scoped-memory-write-decision"><input type="hidden" name="agent_id" value="{}"><input type="hidden" name="review_id" value="{}">{}<button type="submit" name="decision" value="approve_memory_add">Save exact addition</button><button type="submit" name="decision" value="deny_memory_add">Deny and stop turn</button></form></section>"#,escape(SCOPED_MEMORY_WRITE_DISCLOSURE),escape(memory_target_label(review.target)),escape(&review.revision),escape(&review.destination),escape(destination),escape(&review.question),escape(&review.entry),session,escape(id),escape(&review.id),fields);
        }
        AgentView::SelectedFilesToolReview{id,destination,review,files}=>{
            let _=write!(out,r#"<section class="agent-inline-review agent-skill-review"><h3>{}</h3><p>{}</p><p>Every one of the {} selected files requires its own exact approval before final save. This grants no further file or mutation access.</p><dl><dt>Tool</dt><dd>{}</dd><dt>Selected name</dt><dd>{}</dd><dt>Revision</dt><dd>{}</dd><dt>Destination</dt><dd>{}</dd><dt>Model</dt><dd>{}</dd></dl><h4>Full reviewed body</h4><div class="agent-skill-literal" tabindex="0" aria-label="Full reviewed selected content">{}</div><form method="post" action="/native/chat/{}/agent/selected-files-tool-decision"><input type="hidden" name="agent_id" value="{}"><input type="hidden" name="review_id" value="{}">{}<button type="submit" name="decision" value="approve_selected_file_content">Send exact reviewed content to local model</button><button type="submit" name="decision" value="deny_selected_file_content">Deny and stop turn</button></form></section>"#,if review.tool=="read_file"{"Review exact selected file content"}else{"Review exact selected skill content"},escape(SCOPED_TOOL_DISCLOSURE),files.len(),escape(review.tool),escape(&review.name),escape(&review.revision),escape(&review.destination),escape(destination),escape(&review.body),session,escape(id),escape(&review.id),fields);
        }
        AgentView::ScopedToolReview{id,destination,review}=>{
            let _=write!(out,r#"<section class="agent-inline-review agent-skill-review"><h3>Review exact tool content</h3><p>{}</p><dl><dt>Tool</dt><dd>{}</dd><dt>Selected name</dt><dd>{}</dd><dt>Revision</dt><dd>{}</dd><dt>Destination</dt><dd>{}</dd><dt>Model</dt><dd>{}</dd></dl><h4>Full reviewed body</h4><div class="agent-skill-literal" tabindex="0" aria-label="Full reviewed tool content">{}</div><form method="post" action="/native/chat/{}/agent/scoped-tool-decision"><input type="hidden" name="agent_id" value="{}"><input type="hidden" name="review_id" value="{}">{}<button type="submit" name="decision" value="approve_scoped_content">Send exact content to local model</button><button type="submit" name="decision" value="deny_scoped_content">Deny and stop turn</button></form></section>"#,escape(SCOPED_TOOL_DISCLOSURE),escape(review.tool),escape(&review.name),escape(&review.revision),escape(&review.destination),escape(destination),escape(&review.body),session,escape(id),escape(&review.id),fields);
        }
        AgentView::Running{destination,..}=>{
            let _=write!(out,r#"<p>Agent is working on the submitted question.</p><p class="composer-status">Model: {}</p>{}"#,escape(destination),refresh("Refresh agent status"));
        }
        AgentView::Review{id,destination,review}=>{
            let _=write!(out,r#"<div class="agent-inline-review"><h3>{}</h3><p>{}</p><p class="composer-status">Destination: {}</p><p>Approval sends the reviewed aggregate counts to this model. No project names or file contents.</p><form method="post" action="/native/chat/{}/agent/decide"><input type="hidden" name="agent_id" value="{}"><input type="hidden" name="review_id" value="{}">{}{}<button type="submit" name="decision" value="deny">Deny</button></form></div>"#,escape(review.tool),escape(review.scope),escape(destination),session,escape(id),escape(&review.id),fields,if review.may_approve{r#"<button type="submit" name="decision" value="approve_project_counts">Approve reading and sending project counts</button>"#}else{""});
        }
        AgentView::Cancelling{..}|AgentView::ClosingPrior=>{
            let _=write!(out,r#"<p>Closing the previous agent turn. Wait for it to finish before sending another message.</p>{}"#,refresh("Refresh agent status"));
        }
        AgentView::Failed{..}=>out.push_str("<p>Agent turn did not report a completed save of the chat. Inspect the conversation and any memory or reusable skill outcome. The local model may have received the question or previously approved content.</p>"),
    }
    if let Some(id)=view.active_id(){
        let label=if agent_default{match view{AgentView::Running{..}|AgentView::Review{..}|AgentView::ScopedToolReview{..}|AgentView::SelectedFilesToolReview{..}|AgentView::ScopedMemoryWriteReview{..}|AgentView::ScopedSkillCreateReview{..}|AgentView::ScopedSkillPatchReview{..}|AgentView::Cancelling{..}=>"Cancel response",_=>"Close response"}}else{match view{AgentView::Running{..}|AgentView::Review{..}|AgentView::ScopedToolReview{..}|AgentView::ScopedMemoryWriteReview{..}|AgentView::Cancelling{..}=>"Cancel agent and return to text",_=>"Return to text mode"}};
        let _=write!(out,r#"<form method="post" action="/native/chat/{}/agent/exit"><input type="hidden" name="agent_id" value="{}">{}<button type="submit">{label}</button></form>"#,session,escape(id),fields);
    }
    out.push_str("</section>");out
}
fn review_card(id: &str, tabs: &PreviewTabs, review: Option<&ApprovalReview>) -> String {
    let mut out = String::from(if review.is_some() {
        r#"<details open id="native-review" class="card native-review" aria-label="Review inbox"><summary>Review inbox · Pending</summary>"#
    } else {
        r#"<details id="native-review" class="card native-review" aria-label="Review inbox"><summary>Review inbox</summary>"#
    });
    if let Some(review) = review {
        let _ = write!(
            out,
            r#"<p>One pending host-owned request for this conversation.</p><p><strong>{}</strong></p><p>{}</p><p class="muted">Reference: {}. Only this exact call can be reviewed. Expires within 60 seconds.</p><form method="post" action="/native/chat/{}/approval"><input type="hidden" name="review_id" value="{}">"#,
            escape(review.tool),
            escape(review.scope),
            escape(&review.id),
            escape(id),
            escape(&review.id)
        );
        if !tabs.open.is_empty() {
            let ids = tabs
                .open
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let _ = write!(
                out,
                r#"<input type="hidden" name="tabs" value="{}">"#,
                escape(&ids)
            );
            if let Some(active) = tabs.active {
                let _ = write!(
                    out,
                    r#"<input type="hidden" name="active" value="{active}">"#
                );
            }
        }
        if review.may_approve {
            out.push_str(
                r#"<button type="submit" name="decision" value="approve">Approve once</button>"#,
            );
        } else {
            out.push_str(r#"<button disabled>Approval unavailable</button>"#);
        }
        out.push_str(r#"<button type="submit" name="decision" value="deny">Deny</button></form><p class="muted">This records a host decision only. Native text chat does not run tools.</p>"#);
    } else {
        out.push_str(r#"<p class="muted">No pending review. Native text-only chat does not request tool approval.</p>"#);
    }
    out.push_str("</details>");
    out
}

pub fn render_overview(sessions: &[Session], data: &ProfileSummary) -> String {
    let content = format!(
        r#"<main id="main-content"><div class="topline"><span class="eyebrow">Overview</span><span class="local-badge">Local profile</span></div><h1>Nero workspace</h1><p class="muted">Native local interface. Only saved HTTP conversations are displayed.</p><div class="row"><article class="card"><span class="muted">Recent conversations</span><div class="value">{}</div></article><article class="card"><span class="muted">Registered tools</span><div class="value">{}</div></article></div><p class="muted">Use the sidebar to start or find a conversation.</p></main>"#,
        sessions.len(),
        data.available_tools
    );
    shell(sessions, NavigationPage::Overview, &content, None)
}

pub fn render_new(sessions: &[Session]) -> String {
    shell(
        sessions,
        NavigationPage::New,
        r#"<main id="main-content" class="chat-view"><div class="chat-landing"><h1>New conversation</h1><p class="muted">Creates an empty native conversation locally. No model or tool calls.</p><form action="/native/chat/new" method="post"><label for="new-title">Title</label> <input id="new-title" name="title" maxlength="100" required value="New chat"><button type="submit">Create conversation</button></form></div></main>"#,
        None,
    )
}
/// Presentation only. This never grants a tool, provider, configuration or
/// profile permission. Actual routes select the category explicitly rather
/// than inspecting body HTML or client-supplied route/model fields.
#[derive(Clone,Copy,Debug,Default,PartialEq,Eq,serde::Deserialize)]
#[serde(rename_all="snake_case")]
pub(crate) enum SettingsCategory{
    #[default] General,Models,Agents,Memory,Permissions,Connections,Workspaces,Usage,
}
impl SettingsCategory{
    fn title(self)->&'static str{match self{
        Self::General=>"General",Self::Models=>"Models & Providers",Self::Agents=>"Agents",
        Self::Memory=>"Memory & Skills",Self::Permissions=>"Permissions",Self::Connections=>"Connections",
        Self::Workspaces=>"Workspaces",Self::Usage=>"Usage",
    }}
    fn icon(self)->&'static str{match self{
        Self::General=>"settings",Self::Models=>"monitoring",Self::Agents=>"activity",
        Self::Memory=>"learning",Self::Permissions=>"review",Self::Connections=>"plugins",
        Self::Workspaces=>"projects",Self::Usage=>"usage",
    }}
    fn href(self,model_available:bool)->&'static str{match self{
        Self::General=>"/native/settings?section=general",
        Self::Models if model_available=>"/native/settings/providers",
        Self::Models=>"/native/settings?section=models",
        Self::Agents if model_available=>"/native/settings/model?section=agents",
        Self::Agents=>"/native/settings?section=agents",
        Self::Memory=>"/native/settings?section=memory",
        Self::Permissions=>"/native/settings?section=permissions",
        Self::Connections=>"/native/settings?section=connections",
        Self::Workspaces=>"/native/settings?section=workspaces",
        Self::Usage=>"/native/settings?section=usage",
    }}
}
fn settings_frame(sessions:&[Session],category:SettingsCategory,model_available:bool,content:&str)->String{
    let mut out=String::from(r#"<main id="main-content" class="settings-page"><section class="settings-window" aria-label="Settings"><nav class="settings-category-nav" aria-label="Settings categories"><h1>Settings</h1>"#);
    for choice in [SettingsCategory::General,SettingsCategory::Models,SettingsCategory::Agents,SettingsCategory::Memory,
        SettingsCategory::Permissions,SettingsCategory::Connections,SettingsCategory::Workspaces,SettingsCategory::Usage]{
        link(&mut out,choice.href(model_available),choice.title(),choice.icon(),choice==category);
    }
    out.push_str(r#"<small class="settings-local">Selected local profile</small></nav><section class="settings-content">"#);
    let _=write!(out,r#"<header class="settings-content-header"><h2>{}</h2><a href="/native" title="Back to conversations; unsent text is not automatically saved" aria-label="Back to conversations">{}
<span>Conversations</span></a></header><div class="settings-content-body">"#,escape(category.title()),icon("close"));
    out.push_str(content);
    out.push_str("</div></section></section></main>");
    shell(sessions,NavigationPage::Settings,&out,None)
}
/// Compatibility entry for existing direct /native/settings consumers. New
/// category links intentionally choose the smaller General or Memory view.
pub fn render_settings(sessions:&[Session],data:&ProfileSummary)->String{
    render_settings_category(sessions,data,SettingsCategory::General,true)
}
pub(crate) fn render_settings_category(sessions:&[Session],data:&ProfileSummary,category:SettingsCategory,legacy_all:bool)->String{
    let mut details=String::new();
    if data.model_restart_required{
        details.push_str(r#"<p role="status" class="muted">Saved model settings require a local Nero server restart. Native and legacy model sending remains disabled until restart.</p>"#);
    }
    match category{
        SettingsCategory::General=>{
            details.push_str(r#"<section class="card settings-card"><h3>Local profile</h3>"#);
            details.push_str(&summary(data));
            details.push_str(r#"</section><section class="card settings-card"><h3>Appearance</h3><p>The interface follows the system light or dark appearance.</p><p class="muted">No separate saved appearance preference is available in this view.</p></section>"#);
            // Preserve the original direct route's selected owner metadata and
            // exact compatibility controls. Fresh category navigation uses the
            // Memory & Skills page. Only the unreviewed Start view may be
            // collapsed; an actual review is always rendered in its own frame.
            if legacy_all{
                if data.model_setup_available{
                    details.push_str(r#"<section class="card settings-card"><h3>Model setup</h3><p>Configure the exact name of an installed Ollama model and optional reviewed Agent mode without using a terminal.</p><a class="model-setup-link" href="/native/settings/model">Configure local model and Agent mode</a><p><a class="model-setup-link" href="/native/settings/providers">Providers &amp; models</a></p></section>"#);
                }
                details.push_str(r#"<details class="card legacy-settings-details"><summary>Selected profile details</summary>"#);
                if let Some(effective)=&data.effective{details.push_str(&effective_settings(effective));}
                if let Some(skill)=&data.skill_compat{details.push_str(&skill_compatibility(skill,"/native/settings","/native/settings?section=memory"));}
                details.push_str("</details>");
            }
        }
        SettingsCategory::Models=>{
            details.push_str(r#"<section class="card settings-card"><h3>Model setup</h3><p>Configure a supported local endpoint and model only through reviewed Settings.</p>"#);
            if data.model_setup_available{
                details.push_str(r#"<p><a href="/native/settings/providers">Manage providers &amp; models</a></p><p><a href="/native/settings/model?section=models">Review local model</a></p>"#);
            }else{details.push_str(r#"<p class="muted">Model setup is unavailable for this selected listener.</p>"#);}
            details.push_str("</section>");
        }
        SettingsCategory::Agents=>{
            details.push_str(r#"<section class="card settings-card"><h3>Selected Nero assistant</h3><p>Only the current selected local profile is available in this interface. Persistent bot creation, switching and independent worker execution are not available here.</p>"#);
            if data.model_setup_available{
                details.push_str(r#"<p><a href="/native/settings/model?section=agents">Review Agent and response preferences</a></p>"#);
            }else{details.push_str(r#"<p class="muted">Reviewed Agent settings are unavailable for this selected listener.</p>"#);}
            details.push_str("</section>");
        }
        SettingsCategory::Memory=>{
            details.push_str(r#"<section class="card settings-card"><h3>Conversation context</h3><p>History, notes and skill content require their existing exact scope and review. No automatic skill activation or memory import is available here.</p>"#);
            if data.model_setup_available{details.push_str(r#"<p><a href="/native/settings/model?section=memory">Review conversation history and profile context</a></p>"#);}
            details.push_str("</section>");
            if let Some(effective)=&data.effective{details.push_str(r#"<section class="card settings-card">"#);details.push_str(&effective_settings(effective));details.push_str("</section>");}
            if let Some(skill)=&data.skill_compat{details.push_str(&skill_compatibility(skill,"/native/settings","/native/settings?section=memory"));}
        }
        SettingsCategory::Permissions=>details.push_str(r#"<section class="card settings-card"><h3>Owner reviews</h3><p>Each supported sensitive action is reviewed in its selected conversation. The Settings page does not grant file, command, network, memory-write, skill or worker permissions. No global auto-approval switch is available.</p><p><a href="/native">Choose a conversation</a></p></section>"#),
        SettingsCategory::Connections=>{
            details.push_str(r#"<section class="card settings-card"><h3>Configured model endpoints</h3><p>Local model endpoints can be managed without a connection or model request. Other device, messaging and account connections are not available in this interface.</p>"#);
            if data.model_setup_available{details.push_str(r#"<p><a href="/native/settings/providers">Manage providers &amp; models</a></p>"#);}
            details.push_str("</section>");
        }
        SettingsCategory::Workspaces=>details.push_str(r#"<section class="card settings-card"><h3>Selected project workspace</h3><p>Use a conversation's Activity, Files and reviewed context to inspect explicitly registered project metadata. Global project creation, workflow execution and isolated workers are not available here.</p><p><a href="/native">Choose a conversation</a></p></section>"#),
        SettingsCategory::Usage=>{
            details.push_str(r#"<section class="card settings-card"><h3>Loaded profile metadata</h3>"#);
            details.push_str(&summary(data));
            details.push_str(r#"<p class="muted">Live per-provider usage, costs and worker execution accounting are not connected to this view.</p></section>"#);
        }
    }
    settings_frame(sessions,category,data.model_setup_available,&details)
}
pub(crate) fn render_model_setup(sessions:&[Session],body:&str,category:SettingsCategory)->String{
    settings_frame(sessions,category,true,body)
}
pub fn render_search(sessions: &[Session], matching: &[Session], query: &str) -> String {
    let mut content = format!(
        r#"<main id="main-content"><h1>Search conversations</h1><form class="search-form" action="/native/search" method="get"><label for="search-input">Title</label><input id="search-input" name="q" maxlength="100" value="{}" required><button type="submit">Search</button></form><p class="muted">Title search only · up to 100 matches in this profile. Message contents are not searched.</p><ul class="session-list">"#,
        escape(query)
    );
    for session in matching.iter().filter(|s| valid_session_id(&s.id)) {
        let _ = write!(
            content,
            r#"<li><a href="/native/chat/{}">{}</a></li>"#,
            escape(&session.id),
            escape(&session.title)
        );
    }
    if query.is_empty() {
        content.push_str("<li>Enter a title to search saved local conversations.</li>");
    } else if matching.is_empty() {
        content.push_str("<li>No matching native conversations.</li>");
    }
    content.push_str("</ul></main>");
    shell(sessions, NavigationPage::Search, &content, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> Vec<VisibleMessage> {
        vec![
            VisibleMessage {
                id: 1,
                assistant: false,
                text: "private input".into(),
            },
            VisibleMessage {
                id: 2,
                assistant: true,
                text: "<script>alert(1)</script>".into(),
            },
            VisibleMessage {
                id: 3,
                assistant: true,
                text: "Another saved answer".into(),
            },
        ]
    }
    #[test]
    fn tab_scope_and_state_transitions() {
        let m = fixture();
        let tabs = PreviewTabs::resolve(&m, &[1, 2, 2, 999, 3], Some(1));
        assert_eq!(tabs.open, vec![2, 3]);
        assert_eq!(tabs.active, Some(3));
        assert_eq!(tabs.close(3).active, Some(2));
        assert!(tabs.close(2).close(3).open.is_empty());
        assert_eq!(tabs.close(2).add(2).open, vec![3, 2]);
        assert_eq!(
            tabs.href("session-1"),
            "/native/chat/session-1?tabs=2,3&active=3"
        );
    }
    #[test]
    fn rendered_layout_and_escape() {
        let m = fixture();
        let s = Session {
            id: "session-1".into(),
            title: "<unsafe title>".into(),
        };
        let html = render_chat(
            &[s.clone()],
            &s,
            &m,
            &[2],
            Some(2),
            &ProfileSummary::default(),
        );
        assert!(html.contains(r#"<aside class="artifact-dock""#));
        assert!(html.contains(r#"<details class="workspace-drawer agent-popover""#));
        assert!(html.contains(r#"class="artifact-tab-pill is-active""#));
        assert!(html.contains(r#"class="artifact-close""#));
        assert!(html.contains(r#"class="artifact-add""#));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(!html.contains("<script>"));
        assert!(!html.contains("Workspace preview"));
        assert!(html.contains("read only"));
        assert!(html.contains("tabs=2,3&amp;active=3"));
        let blocked = render_chat(
            &[s.clone()],
            &s,
            &m,
            &[1, 999],
            Some(1),
            &ProfileSummary::default(),
        );
        assert!(!blocked.contains(r#"<aside class="artifact-dock""#));
        assert!(!valid_session_id("../foreign"));
    }
    #[test]
    fn compact_workspace_header_and_pinned_add_keep_eight_real_tabs(){
        let session=Session{id:"session-1".into(),title:"A <selected> conversation".into()};
        let messages=(1..=10).map(|id|VisibleMessage{id,assistant:true,text:format!("Saved answer number {id} with a longer title for overflow")}).collect::<Vec<_>>();
        let requested=(1..=8).collect::<Vec<_>>();
        let html=render_chat(&[session.clone()],&session,&messages,&requested,Some(4),&ProfileSummary::default());
        let body=html.split_once("</style></head>").unwrap().1;
        let header=body.split_once(r#"<header class="workspace-header""#).unwrap().1.split_once("</header>").unwrap().0;
        assert_eq!(body.matches(r#"class="workspace-header""#).count(),1);
        assert_eq!(body.matches(r#"class="chat-header""#).count(),1);
        assert!(header.contains(r#"<h1 title="A &lt;selected&gt; conversation">A &lt;selected&gt; conversation</h1>"#));
        assert!(header.contains(r#"aria-label="Toggle sidebar""#)&&header.contains(r#"aria-label="Search chats""#)&&header.contains(r#"aria-label="New chat""#));
        // Layout remains real page-local controls, but lives in the single
        // sidebar Workspace disclosure rather than duplicate header chrome.
        let sidebar=body.split_once(r#"<aside class="sidebar">"#).unwrap().1.split_once("</aside>").unwrap().0;
        assert!(!header.contains("Sidebar width")&&!header.contains("Preview width"));
        assert!(sidebar.contains(r#"class="sidebar-workspace""#)&&sidebar.contains("Sidebar width")&&sidebar.contains("Preview width"));
        assert_eq!(sidebar.matches(r#"name="sidebar-width""#).count(),3);
        assert_eq!(sidebar.matches(r#"name="preview-width""#).count(),3);
        assert!(sidebar.contains(r#"name="sidebar-width" value="default" checked"#)&&sidebar.contains(r#"name="preview-width" value="default" checked"#));
        assert!(header.contains(r#"aria-label="Close preview dock""#));
        assert!(header.contains(r#"aria-label="Toggle agent Activity, Files and Customize""#));
        assert!(body.find(r#"<aside class="sidebar""#).unwrap()>body.find("</header>").unwrap());
        let main=body.split_once(r#"<main id="main-content""#).unwrap().1.split_once("</main>").unwrap().0;
        assert!(!main.contains(r#"class="chat-header""#)&&!main.contains(r#"class="workspace-drawer agent-popover""#));
        let tabs=body.split_once(r#"<div class="artifact-tabs">"#).unwrap().1.split_once(r#"<details class="artifact-add">"#).unwrap();
        assert!(tabs.0.starts_with(r#"<div class="artifact-tab-scroll" role="group" aria-label="Open previews" tabindex="0">"#));
        assert!(tabs.0.ends_with("</div></div>")&&!tabs.0.contains("Add saved answer preview"));
        assert_eq!(tabs.0.matches(r#"class="artifact-tab-pill"#).count(),8);
        assert_eq!(tabs.0.matches(r#"class="artifact-tab-pill is-active""#).count(),1);
        assert_eq!(tabs.0.matches(r#"class="artifact-close""#).count(),8);
        assert!(tabs.1.contains(r#"aria-label="Add saved answer preview""#)&&tabs.1.contains("Saved answer number 9"));
        assert!(html.contains("--workspace-header-height:40px")&&html.contains("--chat-min:348px")&&html.contains(".artifact-tab-scroll{display:flex")&&html.contains("overflow-x:auto"));
        assert!(!body.contains("<script")&&!body.contains("onclick=")&&!body.contains("Workspace preview"));
        let no_preview=render_chat(&[session.clone()],&session,&messages,&[],None,&ProfileSummary::default());
        let no_preview=no_preview.split_once("</style></head>").unwrap().1;
        assert!(!no_preview.contains(r#"name="preview-width""#)&&!no_preview.contains(r#"class="artifact-add""#));
    }
    #[test]
    fn v5_settings_category_frame_keeps_real_links_and_no_fake_controls(){
        let data=ProfileSummary::default();
        let limited=render_settings_category(&[],&data,SettingsCategory::Connections,false);
        let body=limited.split_once("</style></head>").unwrap().1;
        let category=body.split_once(r#"<nav class="settings-category-nav" aria-label="Settings categories">"#).unwrap().1.split_once("</nav>").unwrap().0;
        assert_eq!(category.matches("aria-current=\"page\"").count(),1);
        assert_eq!(category.matches("<a ").count(),8);
        assert!(category.contains(r#"href="/native/settings?section=models""#)&&category.contains(r#"href="/native/settings?section=agents""#));
        assert!(!category.contains("/native/settings/providers")&&!body.contains("<form")&&!body.contains("<script"));
        assert!(body.contains("Other device, messaging and account connections are not available")&&body.contains(r#"aria-label="Back to conversations""#));
        let mut ready=ProfileSummary::default();ready.model_setup_available=true;
        let memory=render_settings_category(&[],&ready,SettingsCategory::Memory,false);
        let body=memory.split_once("</style></head>").unwrap().1;
        let category=body.split_once(r#"<nav class="settings-category-nav""#).unwrap().1.split_once("</nav>").unwrap().0;
        assert!(category.contains(r#"href="/native/settings/providers""#)&&category.contains(r#"href="/native/settings/model?section=agents""#));
        assert!(body.contains(r#"href="/native/settings/model?section=memory""#));
        // Trusted existing form content passes through unchanged; the frame
        // must not clone, parse, transform or expose it in another section.
        let form=r#"<form method="post" action="/native/settings/model/save"><input type="hidden" name="model_save_token" value="synthetic-token"><button type="submit">Review</button></form>"#;
        let framed=render_model_setup(&[],form,SettingsCategory::Agents);
        assert_eq!(framed.matches(form).count(),1);
        assert!(framed.contains(r#"href="/native/settings/model?section=agents" aria-label="Agents" title="Agents" aria-current="page""#));
    }
    #[test]
    fn v5_current_profile_avatar_never_invents_worker_state_or_browser(){
        let session=Session{id:"session-1".into(),title:"Selected private chat".into()};
        let messages=fixture();
        let mut data=ProfileSummary::default();
        let render=|data:&ProfileSummary|render_chat(&[session.clone()],&session,&messages,&[],None,data);
        let idle=render(&data);let body=idle.split_once("</style></head>").unwrap().1;
        assert!(body.contains(r#"class="nero-avatar profile-avatar avatar-local""#)
            &&body.contains(r#"aria-label="Nero: Selected local profile""#)
            &&!body.contains(r#"class="nero-avatar header-avatar avatar-working""#));
        assert!(body.contains(r#"class="profile-card" href="/native""#)
            &&body.contains(r#"class="session-row" href="/native/chat/session-1""#));
        assert_eq!(body.matches(r#"aria-label="Settings""#).count(),1);
        assert!(body.contains(r#"href="/native/chat/session-1?tabs=3&amp;active=3" aria-label="Open latest saved answer preview""#));
        assert!(!body.contains("New bot")&&!body.contains("Browser tab")&&!body.contains(r##"href="#native-review" aria-label="Review inbox""##));
        // Render projection test only: actual HTTP Agent lifecycle assertions
        // exercise independently sourced Running/Review and terminal views.
        data.reviewed_agent_view=Some(crate::reviewed_agent_ui::AgentView::Running{id:"fixture-id".into(),destination:"fixture local model".into()});
        let running=render(&data);let body=running.split_once("</style></head>").unwrap().1;
        assert!(body.contains(r#"class="nero-avatar header-avatar avatar-working""#)&&body.contains("Reviewed Agent turn running")&&body.contains("nero-thinking"));
        assert!(running.contains("prefers-reduced-motion:reduce"));
        data.reviewed_agent_view=Some(crate::reviewed_agent_ui::AgentView::Cancelling{id:"fixture-id".into()});
        let cancelling=render(&data);let body=cancelling.split_once("</style></head>").unwrap().1;
        assert!(body.contains(r#"class="nero-avatar header-avatar avatar-cancelling""#)&&!body.contains(r#"class="nero-avatar header-avatar avatar-working""#));
        let empty=render_chat(&[session.clone()],&session,&[],&[],None,&ProfileSummary::default());
        assert!(!empty.split_once("</style></head>").unwrap().1.contains("Open latest saved answer preview"));
    }
    #[test]
    fn text_composer_is_explicit_and_escaped() {
        let messages = fixture();
        let session = Session {
            id: "session-1".into(),
            title: "fixture".into(),
        };
        let composer = ChatComposer {
            ticket: "synthetic-ticket".into(),
            model: "<configured model>".into(),
            destination: "http://127.0.0.1:9000 · <configured model>".into(),
            response_mode: ResponseMode::Streamed,
        };
        let html = render_chat_with_composer(
            &[session.clone()],
            &session,
            &messages,
            &[2],
            Some(2),
            &ProfileSummary::default(),
            Some(&composer),
        );
        assert!(html.contains(r#"method="post" action="/native/chat/session-1/send""#));
        assert!(html.contains(r#"name="ticket" value="synthetic-ticket""#));
        assert!(html.contains(r#"name="tabs" value="2""#));
        assert!(html.contains(r#"name="active" value="2""#));
        assert!(html.contains("&lt;configured model&gt;"));
        assert!(!html.contains("<configured model>"));
        assert!(html.contains("Tools, files, browser, memory and system prompts are not connected"));
        assert!(!html.contains("Read-only restoration mode"));
        assert!(html.contains(ResponseMode::Streamed.label()));
        assert!(!html.contains(ResponseMode::Single.label()));
    }
    #[test]
    fn actual_model_pill_is_exact_and_only_links_to_existing_setup_when_admitted(){
        let messages=fixture();let session=Session{id:"session-1".into(),title:"Fixture".into()};
        let composer=ChatComposer{ticket:"synthetic-ticket".into(),model:"<configured model>".into(),destination:"http://127.0.0.1:9000 · custom:<configured model>".into(),response_mode:ResponseMode::Single};
        assert_eq!(composer.model_label(),Some("<configured model>"));
        let render=|data:&ProfileSummary,composer:Option<&ChatComposer>|render_chat_with_composer(&[session.clone()],&session,&messages,&[],None,data,composer);
        let passive=render(&ProfileSummary::default(),Some(&composer));
        let body=passive.split_once("</style></head>").unwrap().1;
        assert!(body.contains(r#"<span class="composer-model-pill" title="&lt;configured model&gt;">"#));
        assert!(!body.contains(r#"class="composer-model-pill model-setup-link""#)&&!body.contains("<configured model>"));
        let mut admitted=ProfileSummary::default();admitted.model_setup_available=true;
        let linked=render(&admitted,Some(&composer));let body=linked.split_once("</style></head>").unwrap().1;
        let actions=body.split_once(r#"<div class="text-composer-actions">"#).unwrap().1.split_once("</div>").unwrap().0;
        assert!(actions.starts_with(r#"<button type="submit" aria-label="Send text message">"#)&&actions.contains(r#"<a class="composer-model-pill model-setup-link" href="/native/settings/model""#));
        assert!(actions.contains("Configured model: &lt;configured model&gt;")&&actions.contains("&lt;configured model&gt;</span>"));
        assert!(actions.contains(r#"aria-describedby="native-model-draft-warning""#));
        assert!(actions.contains(r#"<button type="submit" aria-label="Send text message">"#));
        assert!(!actions.contains("name=\"model\"")&&!actions.contains("<select")&&!actions.contains("onclick"));
        assert!(body.contains("Model pill opens Settings; unsent text is not saved.")&&body.contains("Text-only mode · <strong>http://127.0.0.1:9000 · custom:&lt;configured model&gt;</strong>"));
        assert_eq!(body.matches("/native/settings/model").count(),1);
        let disabled=render(&admitted,None);let body=disabled.split_once("</style></head>").unwrap().1;
        assert!(body.contains("Configure model")&&body.contains(r#"<button disabled aria-label="Send (not connected)">"#)&&!body.contains("/native/chat/session-1/send"));
        admitted.model_restart_required=true;let restart=render(&admitted,None);
        assert!(restart.contains("Model needs reload")&&restart.contains("Restart the local Nero server to use saved model settings.")&&!restart.contains("/native/chat/session-1/send"));
    }
    #[test]
    fn review_controls_render_only_safe_projection_and_preserve_dock() {
        let session = Session {
            id: "session-1".into(),
            title: "Fixture".into(),
        };
        let messages = fixture();
        let mut review = ApprovalReview {
            id: "synthetic-review".into(),
            tool: "Skills",
            scope: "List available skills (no arguments).",
            may_approve: true,
        };
        let composer = ChatComposer {
            ticket: "synthetic-ticket".into(),
            model: "fixture".into(),
            destination: "Local fixture".into(),
            response_mode: ResponseMode::Single,
        };
        let render = |review: Option<&ApprovalReview>| {
            render_chat_with_review(
                &[session.clone()],
                &session,
                &messages,
                &[2],
                Some(2),
                &ProfileSummary::default(),
                Some(&composer),
                review,
            )
        };
        let empty = render(None);
        assert!(empty.contains("No pending review"));
        assert!(!empty.contains("value=\"approve\""));
        assert!(empty.contains("/native/chat/session-1/send"));
        assert!(empty.contains(ResponseMode::Single.label()));
        let pending = render(Some(&review));
        assert!(pending.contains("/native/chat/session-1/approval"));
        assert!(pending.contains("value=\"approve\""));
        assert!(pending.contains("value=\"deny\""));
        assert!(pending.contains("name=\"tabs\" value=\"2\""));
        assert!(!pending.contains("/native/chat/session-1/send"));
        assert!(!pending.contains(ResponseMode::Single.label()));
        assert!(!pending.contains("synthetic-ticket"));
        review.may_approve = false;
        let blocked = render(Some(&review));
        assert!(!blocked.contains("value=\"approve\""));
        assert!(blocked.contains("Approval unavailable"));
        assert!(blocked.contains("value=\"deny\""));
    }
}
