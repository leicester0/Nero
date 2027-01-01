//! Dedicated owner-reviewed local model setup. The listener config and agent
//! service are immutable, so saving never reloads or restarts the process.
//! Same native direct-loopback/origin guard wraps these routes. No model call,
//! key input, ambient fallback or arbitrary host/profile path is accepted.
use crate::{
    native_chat::{profile_stamp,ProfileStamp},
    native_web,
    native_workspace::{escape,SettingsCategory},
    HttpServerState,
};
use axum::{
    extract::{Form,Path,Query,State},
    http::StatusCode,
    response::{IntoResponse,Response},
    routing::{get,post},
    Router,
};
use nero_agent::session_scope::{open_existing_http_db,snapshot_http_session,HttpSessionSnapshot,SessionDbIdentity};
use nero_config::local_model_setup::{self,ConfiguredModelCandidate,ConfiguredModelSelection,LocalModelReview,SetupError};
use serde::Deserialize;
use nero_config::{config::{ConversationChoice,AgentTimingChoice},local_model_setup::{ConversationMode,AgentTimingMode}};
use std::time::{Duration,Instant};

mod providers;
#[cfg(unix)]
mod profile_policy;

const TTL:Duration=Duration::from_secs(120);
const DRAFT_TTL:Duration=Duration::from_secs(30*60);
#[derive(Clone,PartialEq,Eq)]
struct Scope {
    profile:ProfileStamp,
    db:SessionDbIdentity,
}
impl Scope{
    fn current(state:&HttpServerState)->Option<Self>{
        let profile=profile_stamp(&state.nero_home).ok()?;
        let (_,db)=open_existing_http_db(&state.nero_home,false).ok()?;
        if profile_stamp(&state.nero_home).ok()?!=profile{return None;}
        Some(Self{profile,db})
    }
}
enum Phase{
    Intent,
    Save(LocalModelReview),
    ProviderIntent(nero_config::provider_model_setup::ProviderSelection),
    ProviderSave(nero_config::provider_model_setup::ProviderReview),
    #[cfg(unix)]
    ProfileContextSave(nero_agent::host_reviewed_agent::ProfileContextPolicyReview),
}
struct Pending {
    id:String,
    expires:Instant,
    scope:Scope,
    phase:Phase,
    selected:Option<SelectedChat>,
}
#[derive(Clone)]
struct SelectedChat{session:String,revision:[u8;32]}
impl SelectedChat{
    fn current(&self,state:&HttpServerState,identity:&SessionDbIdentity)->bool{
        snapshot_http_session(&state.nero_home,&self.session).is_ok_and(|s|&s.identity==identity&&s.revision==self.revision)
    }
}
struct Picker{
    id:String,scope:Scope,selected:SelectedChat,agent_ticket:Option<String>,ordinary_ticket:Option<String>,selection:ConfiguredModelSelection,
}
#[derive(Clone)]
pub(crate) struct ModelPickerView{
    pub ticket:String,pub entries:Vec<ConfiguredModelCandidate>,
}
/// Non-persistent, bounded, owner-local unsent text. Never a model prompt,
/// settings field, session message, credential or standalone API.
struct Draft{
    id:String,expires:Instant,scope:Scope,selected:SelectedChat,text:String,
}
#[derive(Clone)]
pub(crate) struct DraftView{pub id:String,pub text:String}
impl Draft{
    fn origin_current(&self,state:&HttpServerState)->bool{
        self.expires>Instant::now()&&self.selected.current(state,&self.scope.db)
            &&Scope::current(state).is_some_and(|scope|scope==self.scope)
    }
    fn matches(&self,state:&HttpServerState,session:&str,snapshot:&HttpSessionSnapshot)->bool{
        self.selected.session==session&&self.selected.revision==snapshot.revision
            &&self.scope.db==snapshot.identity&&self.origin_current(state)
    }
}
#[derive(Default)]
pub(crate) struct Flow{
    selected_db:Option<SessionDbIdentity>,
    pending:Option<Pending>,
    picker:Option<Picker>,
    draft:Option<Draft>,
}
impl Flow{
    pub(crate) fn for_listener(home:&std::path::Path)->Self{
        Self{selected_db:open_existing_http_db(home,false).ok().map(|(_,identity)|identity),..Self::default()}
    }
    fn accepts(&self,id:&str,state:&HttpServerState,save:bool)->bool{
        self.selected_db.is_some()&&self.pending.as_ref().is_some_and(|p|
            p.id==id&&p.expires>Instant::now()&&self.selected_db.as_ref()==Some(&p.scope.db)
                &&matches!((&p.phase,save),(Phase::Intent,false)|(Phase::Save(_),true))
                &&Scope::current(state).is_some_and(|scope|scope==p.scope)
                &&p.selected.as_ref().is_none_or(|selected|selected.current(state,&p.scope.db)))
    }
}
pub(crate) fn available(state:&HttpServerState)->bool{
    state.native_model_setup.lock().is_ok_and(|flow|flow.selected_db.is_some())
}
pub(crate) fn restart_required(state:&HttpServerState)->bool{
    // A poisoned flow cannot establish that sending remains safe.
    state.native_model_setup.lock().is_err()
        || state.model_restart_latch.load(std::sync::atomic::Ordering::Acquire)
}
pub(crate) fn leave_view(state:&HttpServerState){
    if let Ok(mut flow)=state.native_model_setup.lock(){flow.pending=None;flow.picker=None;}
}
pub(crate) fn router()->Router<HttpServerState>{
    let router=Router::new()
        .route("/native/settings/providers",get(providers::page))
        .route("/native/settings/providers/review",post(providers::review))
        .route("/native/settings/providers/save",post(providers::save))
        .route("/native/settings/model",get(page))
        .route("/native/settings/model/review",post(review))
        .route("/native/chat/{session}/model-picker/review",post(review_picker))
        .route("/native/chat/{session}/model-picker/navigate",post(navigate_draft))
        .route("/native/chat/{session}/model-picker/discard-draft",post(discard_draft))
        .route("/native/settings/model/agent-review",post(review_agent))
        .route("/native/settings/model/conversation-review",post(review_conversation))
        .route("/native/settings/model/history-review",post(review_history))
        .route("/native/settings/model/timing-review",post(review_timing))
        .route("/native/settings/model/save",post(save));
    #[cfg(unix)]
    let router=router.route("/native/settings/model/profile-context-review",post(profile_policy::review))
        .route("/native/settings/model/profile-context-save",post(profile_policy::save));
    router
}
fn absent()->Response{(StatusCode::NOT_FOUND,"Local model setup requires the selected local server.").into_response()}
fn conflict()->Response{
    (StatusCode::CONFLICT,"Model review expired, changed or was not accepted. Return to Settings and review again.").into_response()
}
fn error(err:SetupError)->Response{
    let status=match err {
        SetupError::Invalid=>StatusCode::BAD_REQUEST,
        SetupError::Unavailable=>StatusCode::SERVICE_UNAVAILABLE,
        _=>StatusCode::CONFLICT,
    };
    (status,err.message()).into_response()
}
fn token_ok(token:&str)->bool{token.len()==36&&uuid::Uuid::parse_str(token).is_ok()}
fn frame(state:&HttpServerState,content:&str)->Response{
    frame_in(state,content,SettingsCategory::Models)
}
fn frame_in(state:&HttpServerState,content:&str,category:SettingsCategory)->Response{
    match native_web::model_setup_frame(state,content,category){
        Ok(html)=>html.into_response(),
        Err(status)=>(status,"Selected profile settings unavailable.").into_response(),
    }
}
/// Metadata-only selected conversation picker. Never connect to a provider
/// and never accept a draft or model name outside the opaque reviewed roster.
fn picker_admitted(state:&HttpServerState,session:&str,snapshot:&HttpSessionSnapshot,agent_ticket:Option<&str>)->bool{
    if restart_required(state)||!crate::native_mode_admission::agent_start_allowed(state)
        ||!crate::native_reviewed_agent_web::no_pending_memory_receipt(state)
        ||state.native_approvals.review(&state.nero_home,session).is_some(){return false;}
    match agent_ticket{
        Some(ticket)=>crate::native_reviewed_agent_web::default_composer_current(state,session,ticket,snapshot),
        None=>crate::native_reviewed_agent_web::text_mode_allowed(state)&&crate::native_reviewed_agent_web::ordinary_allowed(state),
    }
}
pub(crate) fn model_picker(state:&HttpServerState,session:&str,snapshot:&HttpSessionSnapshot,agent_ticket:Option<&str>,ordinary_ticket:Option<&str>)->Option<ModelPickerView>{
    if agent_ticket.is_some()==ordinary_ticket.is_some()||!picker_admitted(state,session,snapshot,agent_ticket){return None;}
    let scope=Scope::current(state)?;
    if scope.db!=snapshot.identity{return None;}
    let selected=SelectedChat{session:session.into(),revision:snapshot.revision};
    let selection=local_model_setup::configured_models(&state.nero_home).ok()?;
    let entries=selection.entries(&state.nero_home)?.to_vec();
    // Never show a roster as current unless it actually matches the loaded
    // immutable selected route. Existing Settings remains available otherwise.
    if !entries.iter().any(|e|e.selected&&state.config.model.as_deref()==Some(e.route.as_str())){return None;}
    let id=uuid::Uuid::new_v4().to_string();
    let mut flow=state.native_model_setup.lock().ok()?;
    if flow.selected_db.as_ref()!=Some(&scope.db)||flow.pending.is_some()
        ||!selected.current(state,&scope.db)||!selection.still_current(&state.nero_home)
        ||Scope::current(state).is_none_or(|s|s!=scope){return None;}
    flow.picker=Some(Picker{id:id.clone(),scope,selected,agent_ticket:agent_ticket.map(str::to_owned),ordinary_ticket:ordinary_ticket.map(str::to_owned),selection});
    Some(ModelPickerView{ticket:id,entries})
}
pub(crate) fn model_picker_current(state:&HttpServerState,session:&str,snapshot:&HttpSessionSnapshot,view:&ModelPickerView)->bool{
    // Do not call the other admission gates while holding the model flow lock.
    let agent_ticket={
        let Ok(flow)=state.native_model_setup.lock()else{return false;};
        let Some(p)=flow.picker.as_ref().filter(|p|p.id==view.ticket&&p.selected.session==session&&p.selected.revision==snapshot.revision&&p.scope.db==snapshot.identity)else{return false;};
        p.agent_ticket.clone()
    };
    if !picker_admitted(state,session,snapshot,agent_ticket.as_deref()){return false;}
    state.native_model_setup.lock().is_ok_and(|flow|flow.pending.is_none()&&flow.picker.as_ref().is_some_and(|p|
        p.id==view.ticket&&p.selected.session==session&&p.selected.revision==snapshot.revision&&p.scope.db==snapshot.identity
        &&p.selected.current(state,&p.scope.db)&&Scope::current(state).is_some_and(|s|s==p.scope)
        &&p.selection.entries(&state.nero_home)==Some(view.entries.as_slice())))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PickerForm{picker_ticket:String,configured_route:String}
async fn review_picker(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<PickerForm>)->Response{
    review_picker_impl(state,session,form.picker_ticket,Navigation::Route(form.configured_route),None)
}
enum Navigation{Route(String),ModelSettings,Providers}
struct DraftCapture{agent:Option<String>,ordinary:Option<String>,text:String}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DraftForm{
    draft_action:String,default_ticket:Option<String>,ticket:Option<String>,text:String,
    tabs:Option<String>,active:Option<i64>,
}
async fn navigate_draft(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<DraftForm>)->Response{
    if form.default_ticket.is_some()==form.ticket.is_some()||form.text.len()>crate::native_chat::MAX_PROMPT_BYTES
        ||form.text.chars().any(|c|c.is_control()&&!matches!(c,'\n'|'\r'|'\t')){
        return (StatusCode::BAD_REQUEST,"Unsent draft or action was not accepted. No message was sent.").into_response();
    }
    // Preview IDs cannot determine the selected model or form authority.
    if native_web::reviewed_agent_href(&state,&session,form.tabs,form.active).is_err(){return conflict();}
    let Some((id,action))=form.draft_action.split_once('/')else{return conflict();};
    let navigation=match action{
        "model"=>Navigation::ModelSettings,
        "providers"=>Navigation::Providers,
        other if other.starts_with("route/")=>Navigation::Route(other[6..].to_owned()),
        _=>return conflict(),
    };
    review_picker_impl(state,session,id.to_owned(),navigation,Some(DraftCapture{
        agent:form.default_ticket,ordinary:form.ticket,text:form.text,
    }))
}
fn review_picker_impl(state:HttpServerState,session:String,picker_ticket:String,navigation:Navigation,draft:Option<DraftCapture>)->Response{
    if !available(&state)||!token_ok(&picker_ticket){return conflict();}
    let _admission=match crate::native_mode_admission::lock(&state){Ok(g)=>g,Err(response)=>return response};
    let Ok(snapshot)=snapshot_http_session(&state.nero_home,&session)else{return conflict();};
    let agent_ticket={
        let Ok(flow)=state.native_model_setup.lock()else{return conflict();};
        let Some(p)=flow.picker.as_ref().filter(|p|p.id==picker_ticket&&p.selected.session==session&&p.selected.revision==snapshot.revision&&p.scope.db==snapshot.identity)else{return conflict();};
        p.agent_ticket.clone()
    };
    if !picker_admitted(&state,&session,&snapshot,agent_ticket.as_deref()){return conflict();}
    let pending={
        let Ok(mut flow)=state.native_model_setup.lock()else{return conflict();};
        if flow.pending.is_some()||!flow.picker.as_ref().is_some_and(|p|p.id==picker_ticket&&p.selected.session==session&&p.selected.current(&state,&p.scope.db)
            &&flow.selected_db.as_ref()==Some(&p.scope.db)&&Scope::current(&state).is_some_and(|s|s==p.scope)
            &&draft.as_ref().is_none_or(|d|d.agent==p.agent_ticket&&d.ordinary==p.ordinary_ticket)){return conflict();}
        // A different selected conversation may not displace another exact
        // owner's retained draft. Expired drafts are retired, not displayed.
        if flow.draft.as_ref().is_some_and(|d|!d.origin_current(&state)){flow.draft=None;}
        if draft.is_some()&&flow.draft.as_ref().is_some_and(|d|!d.matches(&state,&session,&snapshot)){
            return (StatusCode::CONFLICT,"Another conversation has retained unsent text. Return to that conversation or wait for local expiry; no message was sent.").into_response();
        }
        let Some(p)=flow.picker.take()else{return conflict();};
        p
    };
    let selection_expiry=pending.selection.expires();
    let reviewed=match &navigation{
        Navigation::Route(route)=>match local_model_setup::review_configured_route(&state.nero_home,pending.selection,route){Ok(r)=>Some(r),Err(err)=>return error(err)},
        Navigation::ModelSettings|Navigation::Providers=>{
            if draft.is_none()||!pending.selection.still_current(&state.nero_home){return conflict();}
            None
        }
    };
    if !picker_admitted(&state,&session,&snapshot,agent_ticket.as_deref())||!pending.selected.current(&state,&pending.scope.db){return conflict();}
    let _review=match crate::native_mode_admission::reserve_non_skill_while_locked(&state,&_admission){Ok(lease)=>lease,Err(response)=>return response};
    if let Some(capture)=&draft{
        if let Some(ticket)=&capture.ordinary{
            let Ok(context)=state.native_text.as_ref()else{return conflict();};
            if !crate::native_chat::retire_draft_ticket(context,&session,ticket,&snapshot){return conflict();}
        }
    }
    // Retire only the now-verified idle selected composer, never an active
    // worker. This is now same-window navigation; clear earlier independent
    // view tokens before issuing the new exact model review. The picker has
    // already been consumed, and no pending save is registered yet.
    crate::native_reviewed_agent_web::leave_view(&state);
    crate::native_utc_web::leave_view(&state);
    native_web::clear_panels(&state);
    let draft_captured=draft.as_ref().is_some_and(|d|!d.text.is_empty());
    if let Some(capture)=draft{
        let Ok(mut flow)=state.native_model_setup.lock()else{return conflict();};
        if flow.pending.is_some()||flow.picker.is_some()||selection_expiry<=Instant::now()
            ||!pending.selected.current(&state,&pending.scope.db)
            ||Scope::current(&state).is_none_or(|s|s!=pending.scope)
            ||flow.draft.as_ref().is_some_and(|d|!d.matches(&state,&session,&snapshot)){return conflict();}
        flow.draft=if capture.text.is_empty(){None}else{Some(Draft{id:uuid::Uuid::new_v4().to_string(),
            expires:Instant::now()+DRAFT_TTL,scope:pending.scope.clone(),selected:pending.selected.clone(),text:capture.text})};
    }
    let Some(reviewed)=reviewed else{
        return axum::response::Redirect::to(match navigation{Navigation::ModelSettings=>"/native/settings/model",Navigation::Providers=>"/native/settings/providers",Navigation::Route(_)=>return conflict()}).into_response();
    };
    let id=uuid::Uuid::new_v4().to_string();
    let content=format!(r#"<section class="card model-setup-card"><h2>Review exact configured model change</h2><dl><dt>Model</dt><dd>{}</dd><dt>Default route</dt><dd>{}</dd><dt>Endpoint</dt><dd>{}</dd></dl><p>This selects an already configured local model; no connection or model request has occurred. The local service may relay requests. Save clears the previous reviewed history preference; any existing explicit conversation default needs separate review for the changed route. Other configured providers and unrelated values are preserved. Restart the local Nero server before using the saved selection. {}</p><form method="post" action="/native/settings/model/save"><input type="hidden" name="model_save_token" value="{}"><button type="submit">Save reviewed configured model</button></form><p><a href="/native/chat/{}">Cancel and return to conversation</a> · <a href="/native/settings/model">Configure another model</a></p></section>"#,escape(reviewed.model()),escape(&reviewed.route()),escape(&reviewed.endpoint()),if draft_captured{"Unsent text is held only in this Nero process for this exact conversation. Cancel restores it while the original conversation and settings remain unchanged. Saving settings or restarting may discard it. No draft was sent to a model."}else{"The original chat draft was not submitted or saved. Returning to the conversation may not recover unsent text."},escape(&id),escape(&session));
    let expires=selection_expiry.min(reviewed.expires());
    let Ok(mut flow)=state.native_model_setup.lock()else{return conflict();};
    if flow.pending.is_some()||flow.picker.is_some()||expires<=Instant::now()||!pending.selected.current(&state,&pending.scope.db)
        ||Scope::current(&state).is_none_or(|s|s!=pending.scope){return conflict();}
    if !reviewed.still_current(&state.nero_home){return conflict();}
    flow.pending=Some(Pending{id:id.clone(),expires,scope:pending.scope,phase:Phase::Save(reviewed),selected:Some(pending.selected)});
    drop(flow);
    // Construct the page in memory, then confirm the exact registered review
    // still names the same private config revision and selected conversation.
    // Render/navigation races must not return stale literal route metadata;
    // this is a read-only recheck, not another authorization or renewal.
    let response=frame(&state,&content);
    let Ok(mut flow)=state.native_model_setup.lock()else{return conflict();};
    let current=flow.accepts(&id,&state,true)&&flow.pending.as_ref().is_some_and(|p|
        p.selected.as_ref().is_some_and(|s|s.session==session&&s.current(&state,&p.scope.db))
        &&matches!(&p.phase,Phase::Save(r) if r.configured_route()&&r.still_current(&state.nero_home)));
    if !current{
        if flow.pending.as_ref().is_some_and(|p|p.id==id){flow.pending=None;}
        return conflict();
    }
    response
}
/// Projection only into an editable matching chat, never Settings or a
/// different/replaced session. Check again after rendering exact HTML.
pub(crate) fn draft_view(state:&HttpServerState,session:&str,snapshot:&HttpSessionSnapshot)->Option<DraftView>{
    let mut flow=state.native_model_setup.lock().ok()?;
    if flow.draft.as_ref().is_some_and(|d|!d.origin_current(state)){flow.draft=None;}
    let d=flow.draft.as_ref().filter(|d|d.matches(state,session,snapshot))?;
    Some(DraftView{id:d.id.clone(),text:d.text.clone()})
}
pub(crate) fn draft_current(state:&HttpServerState,session:&str,snapshot:&HttpSessionSnapshot,view:&DraftView)->bool{
    state.native_model_setup.lock().is_ok_and(|flow|flow.draft.as_ref().is_some_and(|d|
        d.id==view.id&&d.text==view.text&&d.matches(state,session,snapshot)))
}
/// Explicit successful turn submission invalidates any matching prior draft.
pub(crate) fn retire_sent_draft(state:&HttpServerState,session:&str,snapshot:&HttpSessionSnapshot){
    if let Ok(mut flow)=state.native_model_setup.lock(){
        if flow.draft.as_ref().is_some_and(|d|d.selected.session==session&&d.selected.revision==snapshot.revision&&d.scope.db==snapshot.identity){
            flow.draft=None;
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DiscardDraftForm{draft_id:String}
async fn discard_draft(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<DiscardDraftForm>)->Response{
    if !token_ok(&form.draft_id)||!crate::native_workspace::valid_session_id(&session){return conflict();}
    let _admission=match crate::native_mode_admission::lock(&state){Ok(g)=>g,Err(response)=>return response};
    let Ok(snapshot)=snapshot_http_session(&state.nero_home,&session)else{return conflict();};
    let Ok(mut flow)=state.native_model_setup.lock()else{return conflict();};
    if !flow.draft.as_ref().is_some_and(|d|d.id==form.draft_id&&d.matches(&state,&session,&snapshot)){return conflict();}
    flow.draft=None;drop(flow);
    axum::response::Redirect::to(&format!("/native/chat/{}",session)).into_response()
}
#[derive(Clone,Copy,PartialEq,Eq,Deserialize)]
#[serde(rename_all="snake_case")]
enum ModelPageSection{Models,Agents,Memory}
#[derive(Deserialize,Default)]
#[serde(deny_unknown_fields)]
struct ModelPageQuery{section:Option<ModelPageSection>}
async fn page(State(state):State<HttpServerState>,Query(query):Query<ModelPageQuery>)->Response{
    if !available(&state){return absent();}
    // Existing unqualified route keeps its original combined owner review
    // options for direct links. Explicit category GET presents only its
    // real controls. Category is presentation, never an authorization.
    let show_models=query.section.is_none_or(|s|s==ModelPageSection::Models);
    let show_agents=query.section.is_none_or(|s|s==ModelPageSection::Agents);
    let show_memory=query.section.is_none_or(|s|s==ModelPageSection::Memory);
    let category=match query.section{
        Some(ModelPageSection::Agents)=>SettingsCategory::Agents,
        Some(ModelPageSection::Memory)=>SettingsCategory::Memory,
        _=>SettingsCategory::Models,
    };
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    // Dedicated view navigation clears old independent review state, but
    // does not authorize another model request or terminate the local server.
    crate::native_reviewed_agent_web::leave_view(&state);
    crate::native_utc_web::leave_view(&state);
    native_web::clear_panels(&state);
    if state.native_skill_receipts.blocked(){
        return frame_in(&state,r#"<section class="card"><h2>Model settings unavailable</h2><p>Acknowledge the pending skill operation in its original private profile before changing or reloading model settings.</p><p><a href="/native">Return to conversations</a></p></section>"#,category);
    }
    let Some(scope)=Scope::current(&state)else{return conflict();};
    let id=uuid::Uuid::new_v4().to_string();
    let mut content=String::new();
    if show_models{
        content.push_str(&format!(
        r#"<section class="card model-setup-card"><h2>Local model</h2><p>Configure an installed Ollama model for this profile. Setup does not connect to the endpoint or send a message.</p><p class="muted">Use the exact on-device model name. Known cloud tags are refused; Nero cannot verify whether a loopback service relays requests elsewhere.</p><form action="/native/settings/model/review" method="post" class="model-setup-form"><input type="hidden" name="model_intent" value="{}"><label for="local-model-name">Ollama model name</label><input id="local-model-name" name="model_name" maxlength="{}" placeholder="e.g. qwen3.5:0.8b" required><label for="local-model-port">Local port</label><input id="local-model-port" name="port" inputmode="numeric" pattern="[0-9]{{1,5}}" maxlength="5" value="{}" required><button type="submit">Review local model</button></form></section>"#,
        escape(&id),local_model_setup::MAX_MODEL_CHARS,local_model_setup::DEFAULT_OLLAMA_PORT
    ));
    content.push_str(r#"<section class="card model-setup-card"><h2>Providers &amp; models</h2><p>Manage several named local providers and their exact model IDs. Model availability is not automatically tested.</p><a class="model-setup-link" href="/native/settings/providers">Manage providers &amp; models</a></section>"#);
    }
    let saved_mode=local_model_setup::conversation_mode_status(&state.nero_home);
    let saved_label=match saved_mode{Some(ConversationMode::AgentDefault)=>"Agent default",Some(ConversationMode::ChatOnly)=>"Chat only",Some(ConversationMode::OnDemand)=>"Legacy Agent on demand",Some(ConversationMode::LegacyChatOnly)=>"Legacy text chat",_=>"Review required or unavailable"};
    if show_agents{
    write_conversation_settings(&mut content,&id,saved_label,local_model_setup::agent_mode_status(&state.nero_home).is_some(),saved_mode);
    if matches!(saved_mode,Some(ConversationMode::LegacyChatOnly|ConversationMode::OnDemand)){if let Some(enabled)=local_model_setup::agent_mode_status(&state.nero_home){
        let (action,label)=if enabled{("disable","Disable Agent mode")}else{("enable","Enable Agent mode")};
        content.push_str(&format!(r#"<section class="card model-setup-card"><h2>Agent mode</h2><p>Saved setting: {}. Optional, limited reviewed project summary. A question-only request omits prior conversation history; an enabled conversation history preference allows exact per-turn review. Only aggregate project counts may be sent after exact owner approval. Successful turns are saved. The configured local endpoint may relay requests elsewhere. No general tool, file, or worker access is enabled.</p><form method="post" action="/native/settings/model/agent-review"><input type="hidden" name="agent_intent" value="{}"><button name="agent_action" value="{}" type="submit">Review: {}</button></form></section>"#,if enabled{"Enabled"}else{"Disabled"},escape(&id),action,label));
    }else{content.push_str(r#"<section class="card model-setup-card"><h2>Agent mode</h2><p>Unavailable for this saved configuration. Agent mode requires a supported keyless local model, single-response transport, and no proxy or smart routing. Configure a compatible local model first.</p></section>"#);}}
    }
    if show_memory{
    let stale_history=local_model_setup::stale_history_preference(&state.nero_home);
    if let Some(enabled)=local_model_setup::history_mode_status(&state.nero_home).or(stale_history.then_some(false)){
        let stale=stale_history;
        let (action,label)=if enabled||stale{("disable","Disable reviewed conversation history")}else{("enable","Enable reviewed conversation history")};
        content.push_str(&format!(r#"<section class="card model-setup-card"><h2>Conversation history</h2><p>Saved preference: {}. Agent chat can continue prior visible conversation using an exact review before every send. This applies only to the configured local model and endpoint; it does not authorize sending history or tools. {} </p><form method="post" action="/native/settings/model/history-review"><input type="hidden" name="history_intent" value="{}"><button name="history_action" value="{}" type="submit">Review: {}</button></form></section>"#,if stale{"Needs review (stale)"}else if enabled{"Enabled"}else{"Disabled"},if saved_mode==Some(ConversationMode::AgentDefault){"With Agent default, Send opens the exact history and question for separate approval when history is enabled. A stale preference blocks sending until explicitly reviewed."}else{"Choose no prior conversation for a question-only turn."},escape(&id),action,label));
    }
    #[cfg(unix)]
    profile_policy::write_section(&mut content,&state,&id,saved_mode);
    }
    if show_agents{
    write_agent_timing_settings(&mut content,&id,local_model_setup::agent_timing_status(&state.nero_home),
        local_model_setup::agent_mode_status(&state.nero_home).is_some(),saved_mode);
    }
    if show_memory&&content.is_empty(){content.push_str(r#"<section class="card"><h2>Conversation context</h2><p>Reviewed conversation history and profile context are unavailable for this selected configuration.</p></section>"#);}
    let Ok(mut flow)=state.native_model_setup.lock()else{return conflict();};
    if flow.selected_db.as_ref()!=Some(&scope.db)||Scope::current(&state).is_none_or(|s|s!=scope){return conflict();}
    flow.pending=Some(Pending{id,expires:Instant::now()+TTL,scope,phase:Phase::Intent,selected:None});
    drop(flow);
    frame_in(&state,&content,category)
}
fn write_agent_timing_settings(content:&mut String,id:&str,status:Option<AgentTimingMode>,eligible:bool,mode:Option<ConversationMode>){
    let label=match status{Some(AgentTimingMode::Standard)=>"Standard",Some(AgentTimingMode::ReadOnlySlow)=>"Read-only slower",Some(AgentTimingMode::ReviewRequired)=>"Needs review (stale)",None=>"Unavailable"};
    content.push_str(&format!(r#"<section class="card model-setup-card"><h2>Reviewed Agent response timing</h2><p>Saved preference: {}.</p><p>Standard: 5 seconds per model request. Read-only slower: up to 30 seconds per reviewed read-only model request and 80 seconds for the whole read-only turn. Write-capable Agent turns and mutations retain Standard 5-second request limits. This changes waiting limits only, not tools, provider routing, permissions, history, or automatic approval. The local service may relay requests. Changes require separate review, save and local server restart.</p>"#,escape(label)));
    let clear=eligible&&matches!(status,Some(AgentTimingMode::ReadOnlySlow|AgentTimingMode::ReviewRequired));
    let slow=eligible&&matches!(mode,Some(ConversationMode::AgentDefault|ConversationMode::OnDemand))&&matches!(status,Some(AgentTimingMode::Standard|AgentTimingMode::ReviewRequired));
    if status==Some(AgentTimingMode::ReviewRequired){content.push_str("<p>The current reviewed timing preference is stale. Reviewed read-only Agent timing is unavailable until explicitly reviewed or cleared. It will not silently fall back.</p>");}
    if clear||slow{
        content.push_str(&format!(r#"<form method="post" action="/native/settings/model/timing-review"><input type="hidden" name="timing_intent" value="{}">"#,escape(id)));
        if clear{content.push_str(r#"<button type="submit" name="timing_choice" value="standard">Review Standard (clear slower preference)</button>"#);}
        if slow{content.push_str(r#"<button type="submit" name="timing_choice" value="read_only_slow">Review Read-only slower</button>"#);}
        content.push_str("</form>");
    }else if status!=Some(AgentTimingMode::Standard)||!eligible{
        content.push_str("<p>No eligible timing review is available for this selected private configuration.</p>");
    }
    content.push_str("</section>");
}
fn write_conversation_settings(content:&mut String,id:&str,saved_label:&str,eligible:bool,saved_mode:Option<ConversationMode>){
    content.push_str(&format!(r#"<section class="card model-setup-card"><h2>Default conversation</h2><p>Saved preference: {}.</p><p>Agent default (recommended) uses the same ordinary composer with the selected local model. With history disabled it sends this exact question only; with valid reviewed history enabled, Send opens the exact prior visible conversation and question, and no model request occurs until separate approval. A separate approval is required for aggregate project counts. The endpoint may relay requests. Chat only sends the question and bounded prior visible text, without tools. Clear a retained Agent context preference separately before choosing Chat only. Neither choice takes effect until separately reviewed, saved, and the server restarted.</p>"#,escape(saved_label)));
    if eligible{
        content.push_str(&format!(r#"<form method="post" action="/native/settings/model/conversation-review"><input type="hidden" name="conversation_intent" value="{}"><button type="submit" name="conversation_choice" value="agent_default"{}>Review Agent default (recommended)</button><button type="submit" name="conversation_choice" value="chat_only"{}>Review Chat only</button></form>"#,escape(id),if saved_mode==Some(ConversationMode::AgentDefault){" disabled"}else{""},if saved_mode==Some(ConversationMode::ChatOnly){" disabled"}else{""}));
    }else{content.push_str("<p>Configure a compatible keyless local model before choosing this preference.</p>");}
    content.push_str("</section>");
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConversationReviewForm{conversation_intent:String,conversation_choice:String}
async fn review_conversation(State(state):State<HttpServerState>,Form(form):Form<ConversationReviewForm>)->Response{
    if !available(&state){return absent();}
    let _review=match crate::native_mode_admission::reserve_non_skill_dispatch(&state){Ok(lease)=>lease,Err(response)=>return response};
    if !token_ok(&form.conversation_intent){return conflict();}
    let choice=match form.conversation_choice.as_str(){"agent_default"=>ConversationChoice::AgentDefault,"chat_only"=>ConversationChoice::ChatOnly,_=>return conflict()};
    let Ok(mut flow)=state.native_model_setup.lock()else{return conflict();};
    if !flow.accepts(&form.conversation_intent,&state,false){return conflict();}
    let Some(pending)=flow.pending.take()else{return conflict();};
    let reviewed=match local_model_setup::review_conversation_default(&state.nero_home,choice){Ok(r)=>r,Err(err)=>return error(err)};
    if pending.expires<=Instant::now()||Scope::current(&state).is_none_or(|s|s!=pending.scope){return conflict();}
    let id=uuid::Uuid::new_v4().to_string();
    let (label,detail)=if choice==ConversationChoice::AgentDefault{("Agent default (recommended)","After restart, the main composer sends only the exact question and fixed instructions to this local destination when history is disabled. With valid reviewed history enabled, Send opens an exact prior-conversation and question review; no model request occurs before separate approval. Aggregate project counts require a separate approval. Stale history blocks sending until explicitly reviewed; Nero never silently omits requested history. No general file, command, memory or worker access.")}else{("Chat only","After restart, the main composer sends this message and bounded prior visible text to the configured model. No Agent tools. This explicit choice clears the reviewed Agent history preference.")};
    let content=format!(r#"<section class="card model-setup-card"><h2>Review exact conversation default</h2><p><strong>{}</strong></p><dl><dt>Model</dt><dd>{}</dd><dt>Default route</dt><dd>{}</dd><dt>Endpoint</dt><dd>{}</dd></dl><p>{} The local endpoint may relay requests. No message or tool is run by setup. Save only if you approve this exact profile and destination. Restart the local Nero server before the change is used.</p><form method="post" action="/native/settings/model/save"><input type="hidden" name="model_save_token" value="{}"><button type="submit">Save reviewed conversation default</button></form><p><a href="/native/settings/model?section=agents">Cancel</a></p></section>"#,label,escape(reviewed.model()),escape(&reviewed.route()),escape(&reviewed.endpoint()),detail,escape(&id));
    let expires=pending.expires.min(reviewed.expires());flow.pending=Some(Pending{id,expires,scope:pending.scope,phase:Phase::Save(reviewed),selected:pending.selected});drop(flow);frame_in(&state,&content,SettingsCategory::Agents)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewForm{model_intent:String,model_name:String,port:String}
async fn review(State(state):State<HttpServerState>,Form(form):Form<ReviewForm>)->Response{
    if !available(&state){return absent();}
    let _review=match crate::native_mode_admission::reserve_non_skill_dispatch(&state){Ok(lease)=>lease,Err(response)=>return response};
    if !token_ok(&form.model_intent){return conflict();}
    let Ok(mut flow)=state.native_model_setup.lock()else{return conflict();};
    if !flow.accepts(&form.model_intent,&state,false){return conflict();}
    let Some(pending)=flow.pending.take()else{return conflict();};
    let Some(port)=form.port.parse::<u16>().ok().filter(|p|*p>0&&form.port.len()<=5
        &&form.port.bytes().all(|b|b.is_ascii_digit()))else{return error(SetupError::Invalid);};
    let reviewed=match local_model_setup::review(&state.nero_home,&form.model_name,port){
        Ok(r)=>r,
        Err(err)=>return error(err),
    };
    if pending.expires<=Instant::now()||Scope::current(&state).is_none_or(|s|s!=pending.scope){return conflict();}
    let id=uuid::Uuid::new_v4().to_string();
    let content=format!(
        r#"<section class="card model-setup-card"><h2>Review exact change</h2><dl><dt>Model</dt><dd>{}</dd><dt>Default route</dt><dd>{}</dd><dt>Endpoint</dt><dd>{}</dd></dl><p>Changes the selected profile's default model and clears the reviewed history preference. Other config values are preserved; YAML comments and formatting may change. No key is used by this route. A local server restart is required before the new model can be used. Other running clients may also need a restart.</p><p class="muted">One-use review. No model request has been made.</p><form method="post" action="/native/settings/model/save"><input type="hidden" name="model_save_token" value="{}"><button type="submit">Save reviewed model</button></form><p><a href="/native/settings/model">Cancel and choose again</a></p></section>"#,
        escape(reviewed.model()),escape(&reviewed.route()),escape(&reviewed.endpoint()),escape(&id)
    );
    let expires=pending.expires.min(reviewed.expires());
    flow.pending=Some(Pending{id,expires,scope:pending.scope,phase:Phase::Save(reviewed),selected:pending.selected});
    drop(flow);
    frame(&state,&content)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentReviewForm{agent_intent:String,agent_action:String}
async fn review_agent(State(state):State<HttpServerState>,Form(form):Form<AgentReviewForm>)->Response{
    if !available(&state){return absent();}
    let _review=match crate::native_mode_admission::reserve_non_skill_dispatch(&state){Ok(lease)=>lease,Err(response)=>return response};
    if !matches!(local_model_setup::conversation_mode_status(&state.nero_home),Some(ConversationMode::LegacyChatOnly|ConversationMode::OnDemand)){return conflict();}
    if !token_ok(&form.agent_intent){return conflict();}
    let enabled=match form.agent_action.as_str(){"enable"=>true,"disable"=>false,_=>return conflict()};
    let Ok(mut flow)=state.native_model_setup.lock()else{return conflict();};
    if !flow.accepts(&form.agent_intent,&state,false){return conflict();}
    let Some(pending)=flow.pending.take()else{return conflict();};
    let reviewed=match local_model_setup::review_agent_mode(&state.nero_home,enabled){
        Ok(r)=>r,Err(err)=>return error(err),
    };
    if pending.expires<=Instant::now()||Scope::current(&state).is_none_or(|s|s!=pending.scope){return conflict();}
    let id=uuid::Uuid::new_v4().to_string();
    let action=if enabled{"Enable Agent mode"}else{"Disable Agent mode"};
    let content=format!(r#"<section class="card model-setup-card"><h2>Review exact change</h2><p><strong>{}</strong></p><dl><dt>Model</dt><dd>{}</dd><dt>Default route</dt><dd>{}</dd><dt>Endpoint</dt><dd>{}</dd></dl><p>Changes the saved Agent mode setting; disabling also clears its history preference. Other values are preserved; YAML comments and formatting may change. No model request or tool is run by setup. Restart the local Nero server before using the saved setting. After restart, Agent mode still requires explicit selection. Choose a question-only send without prior history or a separate reviewed context. When the history preference is enabled, each transfer of prior conversation history requires its own exact review. Aggregate project counts require separate approval before being sent to this local endpoint, which may relay requests. Successful reviewed turns are saved. Ordinary chat remains separate.</p><form method="post" action="/native/settings/model/save"><input type="hidden" name="model_save_token" value="{}"><button type="submit">Save reviewed Agent setting</button></form><p><a href="/native/settings/model?section=agents">Cancel</a></p></section>"#,action,escape(reviewed.model()),escape(&reviewed.route()),escape(&reviewed.endpoint()),escape(&id));
    let expires=pending.expires.min(reviewed.expires());
    flow.pending=Some(Pending{id,expires,scope:pending.scope,phase:Phase::Save(reviewed),selected:pending.selected});
    drop(flow);
    frame_in(&state,&content,SettingsCategory::Agents)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryReviewForm{history_intent:String,history_action:String}
async fn review_history(State(state):State<HttpServerState>,Form(form):Form<HistoryReviewForm>)->Response{
    if !available(&state){return absent();}
    let _review=match crate::native_mode_admission::reserve_non_skill_dispatch(&state){Ok(lease)=>lease,Err(response)=>return response};
    if !token_ok(&form.history_intent){return conflict();}
    let enabled=match form.history_action.as_str(){"enable"=>true,"disable"=>false,_=>return conflict()};
    let Ok(mut flow)=state.native_model_setup.lock()else{return conflict();};
    if !flow.accepts(&form.history_intent,&state,false){return conflict();}
    let Some(pending)=flow.pending.take()else{return conflict();};
    let reviewed=match local_model_setup::review_history_mode(&state.nero_home,enabled){Ok(r)=>r,Err(err)=>return error(err)};
    if pending.expires<=Instant::now()||Scope::current(&state).is_none_or(|s|s!=pending.scope){return conflict();}
    let id=uuid::Uuid::new_v4().to_string();
    let content=format!(r#"<section class="card model-setup-card"><h2>Review exact change</h2><p><strong>{}</strong></p><dl><dt>Model</dt><dd>{}</dd><dt>Default route</dt><dd>{}</dd><dt>Endpoint</dt><dd>{}</dd></dl><p>This changes only the history review preference for the exact local destination. The service may relay requests. It does not allow transfer: each question and prior visible history still require a separate owner review. No model request or tool has run. Restart the local Nero server before using this change.</p><form method="post" action="/native/settings/model/save"><input type="hidden" name="model_save_token" value="{}"><button type="submit">Save reviewed history setting</button></form><p><a href="/native/settings/model?section=memory">Cancel</a></p></section>"#,if enabled{"Enable reviewed conversation history"}else{"Disable reviewed conversation history"},escape(reviewed.model()),escape(&reviewed.route()),escape(&reviewed.endpoint()),escape(&id));
    let expires=pending.expires.min(reviewed.expires());
    flow.pending=Some(Pending{id,expires,scope:pending.scope,phase:Phase::Save(reviewed),selected:pending.selected});
    drop(flow);frame_in(&state,&content,SettingsCategory::Memory)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TimingReviewForm{timing_intent:String,timing_choice:String}
async fn review_timing(State(state):State<HttpServerState>,Form(form):Form<TimingReviewForm>)->Response{
    if !available(&state){return absent();}
    let _review=match crate::native_mode_admission::reserve_non_skill_dispatch(&state){Ok(lease)=>lease,Err(response)=>return response};
    if !token_ok(&form.timing_intent){return conflict();}
    let choice=match form.timing_choice.as_str(){"standard"=>AgentTimingChoice::Standard,"read_only_slow"=>AgentTimingChoice::ReadOnlySlow,_=>return conflict()};
    let Ok(mut flow)=state.native_model_setup.lock()else{return conflict();};
    if !flow.accepts(&form.timing_intent,&state,false){return conflict();}
    let Some(pending)=flow.pending.take()else{return conflict();};
    let reviewed=match local_model_setup::review_agent_timing(&state.nero_home,choice){Ok(r)=>r,Err(err)=>return error(err)};
    if pending.expires<=Instant::now()||Scope::current(&state).is_none_or(|s|s!=pending.scope)||!reviewed.still_current(&state.nero_home){return conflict();}
    let id=uuid::Uuid::new_v4().to_string();
    let detail=match choice{
        AgentTimingChoice::Standard=>"Clear the reviewed slower preference and restore Standard waits: 5 seconds per model request.",
        AgentTimingChoice::ReadOnlySlow=>"Permit up to 30 seconds per reviewed read-only model request and 80 seconds for the whole read-only turn. Write-capable turns and mutations retain Standard waits: 5 seconds per request.",
    };
    let content=format!(r#"<section class="card model-setup-card"><h2>Review exact Agent response timing</h2><dl><dt>Model</dt><dd>{}</dd><dt>Default route</dt><dd>{}</dd><dt>Endpoint</dt><dd>{}</dd></dl><p>{} This changes waiting limits only, not tools, routing, history, permissions or automatic approval. No model request or tool has run. The local service may relay requests. Save only if you approve this exact profile and destination. Restart the local Nero server before using the change.</p><form method="post" action="/native/settings/model/save"><input type="hidden" name="model_save_token" value="{}"><button type="submit">Save reviewed Agent timing</button></form><p><a href="/native/settings/model?section=agents">Cancel</a></p></section>"#,escape(reviewed.model()),escape(&reviewed.route()),escape(&reviewed.endpoint()),detail,escape(&id));
    let expires=pending.expires.min(reviewed.expires());
    flow.pending=Some(Pending{id:id.clone(),expires,scope:pending.scope,phase:Phase::Save(reviewed),selected:pending.selected});
    drop(flow);
    // Revalidate exact physical scope and typed candidate after rendering.
    let response=frame_in(&state,&content,SettingsCategory::Agents);
    let Ok(mut flow)=state.native_model_setup.lock()else{return conflict();};
    if !flow.accepts(&id,&state,true)||!flow.pending.as_ref().is_some_and(|p|matches!(&p.phase,Phase::Save(r) if r.timing_choice()==Some(choice)&&r.still_current(&state.nero_home))){
        if flow.pending.as_ref().is_some_and(|p|p.id==id){flow.pending=None;}
        return conflict();
    }
    response
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveForm{model_save_token:String}
async fn save(State(state):State<HttpServerState>,Form(form):Form<SaveForm>)->Response{
    if !available(&state){return absent();}
    if !token_ok(&form.model_save_token){return conflict();}
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if !crate::native_mode_admission::utc_idle(&state)||!crate::native_reviewed_agent_web::ordinary_allowed(&state)||!crate::native_reviewed_agent_web::no_pending_memory_receipt(&state){return conflict();}
    let Ok(mut flow)=state.native_model_setup.lock()else{return conflict();};
    if !flow.accepts(&form.model_save_token,&state,true){return conflict();}
    let Some(pending)=flow.pending.take()else{return conflict();};
    let Phase::Save(reviewed)=pending.phase else{return conflict();};
    // Lock only for the short local config write, never inference. Holding
    // IMMEDIATE prevents a native request from acquiring its cross-process
    // claim between the no-active-claim check and the config replacement.
    // A request which starts afterward must revalidate its loaded stamp.
    let Ok((mut conn,identity))=open_existing_http_db(&state.nero_home,true)else{return conflict();};
    if identity!=pending.scope.db{return conflict();}
    let Ok(tx)=conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)else{return conflict();};
    let claims=tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='nero_native_turn_claims')",[],|r|r.get::<_,bool>(0));
    let idle=match claims{
        Ok(false)=>true,
        Ok(true)=>matches!(tx.query_row("SELECT EXISTS(SELECT 1 FROM nero_native_turn_claims WHERE expires_at>?1)",[chrono::Utc::now().timestamp()],|r|r.get::<_,bool>(0)),Ok(false)),
        Err(_)=>false,
    };
    if !idle||!crate::native_mode_admission::non_skill_dispatch_idle(&state){return (StatusCode::CONFLICT,"Finish the active native model request before reviewing and saving model settings.").into_response();}
    // Scope confirmation inside the transaction; profile metadata check
    // does not read credentials or acquire a second SQLite write lock.
    if pending.expires<=Instant::now()||pending.selected.as_ref().is_some_and(|selected|!selected.current(&state,&identity))||profile_stamp(&state.nero_home).ok().is_none_or(|s|s!=pending.scope.profile)
        ||open_existing_http_db(&state.nero_home,false).ok().is_none_or(|(_,id)|id!=identity){
        return conflict();
    }
    // Fail closed for even an uncertain write (e.g. fsync failure after
    // atomic publication). Never advertise the old immutable model as live.
    state.model_restart_latch.store(true,std::sync::atomic::Ordering::Release);
    let agent_setting=reviewed.agent_enabled().is_some();
    let history_setting=reviewed.history_enabled().is_some();
    let conversation_setting=reviewed.conversation_choice().is_some();
    let timing_setting=reviewed.timing_choice().is_some();
    let result=local_model_setup::save(&state.nero_home,reviewed);
    drop(tx); // no DB mutations were made
    drop(conn);
    drop(flow);
    state.shutdown_native_utc();
    state.native_approvals.cancel_all();
    native_web::clear_panels(&state);
    match result{
        Ok(saved) if timing_setting&&saved.still_current(&state.nero_home)=>frame_in(&state,r#"<section class="card model-setup-card"><h2>Agent response timing saved</h2><p>No message has been sent. Restart the local Nero server using its existing launcher. Refreshing alone does not reload settings. Model sending remains disabled until restart. Waiting limits do not grant tool or mutation permissions.</p><p><a href="/native/settings/model?section=agents">Return to Settings</a></p></section>"#,SettingsCategory::Agents),
        Ok(saved) if conversation_setting&&saved.still_current(&state.nero_home)=>frame_in(&state,r#"<section class="card model-setup-card"><h2>Conversation default saved</h2><p>No message has been sent. Restart the local Nero server using its existing launcher. Refreshing alone does not reload settings. Model sending remains disabled until restart.</p><p><a href="/native/settings/model?section=agents">Return to Settings</a></p></section>"#,SettingsCategory::Agents),
        Ok(saved) if history_setting&&saved.still_current(&state.nero_home)=>frame_in(&state,r#"<section class="card model-setup-card"><h2>History preference saved</h2><p>No message has been sent. Restart the local Nero server using its existing launcher. Refreshing alone does not reload settings. Model sending remains disabled until restart. Each history transfer requires a separate owner review.</p><p><a href="/native/settings/model?section=memory">Return to Settings</a></p></section>"#,SettingsCategory::Memory),
        Ok(saved) if agent_setting&&saved.still_current(&state.nero_home)=>frame_in(&state,r#"<section class="card model-setup-card"><h2>Agent setting saved</h2><p>No message has been sent. Restart the local Nero server using its existing launcher, then reopen the browser. Refreshing alone does not reload settings. Native and legacy model sending remains disabled until restart. Other running clients may also need a restart.</p><p><a href="/native/settings/model?section=agents">Return to Settings</a></p></section>"#,SettingsCategory::Agents),
        Ok(saved) if saved.still_current(&state.nero_home)=>frame(&state,
            r#"<section class="card model-setup-card"><h2>Local model saved</h2><p>No message has been sent. Restart the local Nero server using its existing launcher, then reopen the browser page. Refreshing the browser alone will not reload settings. Until the server is restarted, native and legacy model sending stays disabled.</p><p>Other running clients may also need a restart.</p><p><a href="/native/settings">Return to Settings</a></p></section>"#),
        _=> (StatusCode::CONFLICT,"Model change did not complete normally. Inspect or review settings again; model sending requires a local server restart. No model request was made by this setup.").into_response(),
    }
}
