//! Agent mode inside the regular native conversation. Same owner host and
//! lifecycle as desktop. Only explicit same-origin form actions can select
//! mode, submit a question, decide review or exit; GET never dispatches.
use crate::{native_web,reviewed_agent_ui::AgentView,HttpServerState};
use axum::{extract::{Form,Path,State},http::StatusCode,response::{IntoResponse,Redirect,Response},routing::post,Router};
use nero_agent::approval_broker::ReviewDecision;
use nero_config::{config::ConversationChoice,local_model_setup::{conversation_mode_status,ConversationMode}};
use serde::Deserialize;

pub(crate) fn router()->Router<HttpServerState>{
    Router::new()
        .route("/native/chat/{session}/agent/default-send",post(default_send))
        .route("/native/chat/{session}/agent/default-context",post(default_context))
        .route("/native/chat/{session}/agent/prepare",post(prepare))
        .route("/native/chat/{session}/agent/start",post(start))
        .route("/native/chat/{session}/agent/compose",post(compose))
        .route("/native/chat/{session}/agent/find-local-skills",post(find_local_skills))
        .route("/native/chat/{session}/agent/select-local-skill",post(select_local_skill))
        .route("/native/chat/{session}/agent/clear-local-skills",post(clear_local_skills))
        .route("/native/chat/{session}/agent/skill-review",post(skill_review))
        .route("/native/chat/{session}/agent/skill-decision",post(skill_decision))
        .route("/native/chat/{session}/agent/project-context-review",post(project_context_review))
        .route("/native/chat/{session}/agent/project-context-decision",post(project_context_decision))
        .route("/native/chat/{session}/agent/memory-context-review",post(memory_context_review))
        .route("/native/chat/{session}/agent/memory-context-decision",post(memory_context_decision))
        .route("/native/chat/{session}/agent/history-review",post(history_review))
        .route("/native/chat/{session}/agent/history-decision",post(history_decision))
        .route("/native/chat/{session}/agent/scoped-decision",post(scoped_decision))
        .route("/native/chat/{session}/agent/scoped-tool-decision",post(scoped_tool_decision))
        .route("/native/chat/{session}/agent/selected-files-scope-decision",post(selected_files_scope_decision))
        .route("/native/chat/{session}/agent/selected-files-tool-decision",post(selected_files_tool_decision))
        .route("/native/chat/{session}/agent/scoped-memory-write-decision",post(scoped_memory_write_decision))
        .route("/native/chat/{session}/agent/skill-create-scope-decision",post(skill_create_scope_decision))
        .route("/native/chat/{session}/agent/skill-patch-scope-decision",post(skill_patch_scope_decision))
        .route("/native/chat/{session}/agent/scoped-skill-patch-decision",post(scoped_skill_patch_decision))
        .route("/native/chat/{session}/agent/skill-patch-receipt-ack",post(skill_patch_receipt_ack))
        .route("/native/chat/{session}/agent/scoped-skill-create-decision",post(scoped_skill_create_decision))
        .route("/native/chat/{session}/agent/skill-receipt-ack",post(skill_receipt_ack))
        .route("/native/chat/{session}/agent/memory-receipt-ack",post(memory_receipt_ack))
        .route("/native/chat/{session}/agent/decide",post(decide))
        .route("/native/chat/{session}/agent/exit",post(exit))
}
/// Compare live owner-private policy with immutable listener choice. A missing
/// config is allowed only for the existing no-explicit-choice, disabled-agent
/// legacy host. An unreadable/present config never becomes text fallback.
pub(crate) fn conversation_mode(state:&HttpServerState)->ConversationMode{
    let loaded=match state.config.native_conversation_default.as_ref().map(|p|p.choice){
        Some(ConversationChoice::AgentDefault) if state.config.native_reviewed_agent=>ConversationMode::AgentDefault,
        Some(ConversationChoice::ChatOnly) if !state.config.native_reviewed_agent=>ConversationMode::ChatOnly,
        None if state.config.native_reviewed_agent=>ConversationMode::OnDemand,
        None=>ConversationMode::LegacyChatOnly,
        _=>ConversationMode::ReviewRequired,
    };
    if crate::native_model_setup_web::restart_required(state)
        ||state.config.native_reviewed_profile_context.is_some()&&loaded!=ConversationMode::AgentDefault{
        return ConversationMode::ReviewRequired;
    }
    match conversation_mode_status(&state.nero_home){
        Some(current) if current==loaded=>current,
        None if loaded==ConversationMode::LegacyChatOnly&&std::fs::symlink_metadata(state.nero_home.join("config.yaml")).is_err_and(|e|e.kind()==std::io::ErrorKind::NotFound)=>loaded,
        _=>ConversationMode::ReviewRequired,
    }
}
pub(crate) fn text_mode_allowed(state:&HttpServerState)->bool{
    matches!(conversation_mode(state),ConversationMode::LegacyChatOnly|ConversationMode::OnDemand|ConversationMode::ChatOnly)
}
pub(crate) fn on_demand_available(state:&HttpServerState)->bool{conversation_mode(state)==ConversationMode::OnDemand&&available(state)}
fn context_review_available(state:&HttpServerState)->bool{
    matches!(conversation_mode(state),ConversationMode::OnDemand|ConversationMode::AgentDefault)&&available(state)
}
fn context_ready_allowed(mode:ConversationMode,agent:&mut crate::reviewed_agent_ui::ReviewedAgentUi,session:&str,id:&str)->bool{
    mode==ConversationMode::OnDemand||(mode==ConversationMode::AgentDefault&&agent.default_context_ready_current(session,id))
}
pub(crate) fn default_context_entry(state:&HttpServerState,session:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->Option<String>{
    if conversation_mode(state)!=ConversationMode::AgentDefault||!crate::native_mode_admission::agent_start_allowed(state)||!no_pending_memory_receipt(state){return None;}
    state.native_reviewed_agent.lock().ok()?.as_mut()?.default_context_entry(session,snapshot)
}
pub(crate) fn default_context_entry_current(state:&HttpServerState,session:&str,id:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->bool{
    conversation_mode(state)==ConversationMode::AgentDefault&&crate::native_mode_admission::agent_start_allowed(state)&&no_pending_memory_receipt(state)
        &&state.native_reviewed_agent.lock().is_ok_and(|slot|slot.as_ref().is_some_and(|a|a.default_context_entry_current(session,id,snapshot)))
}
pub(crate) fn default_composer(state:&HttpServerState,session:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->Option<crate::native_chat::reviewed_agent::DefaultAgentComposer>{
    if conversation_mode(state)!=ConversationMode::AgentDefault||!crate::native_mode_admission::agent_start_allowed(state)||!no_pending_memory_receipt(state){return None;}
    state.native_reviewed_agent.lock().ok()?.as_mut()?.web_default_composer(session,snapshot)
}
pub(crate) fn default_composer_current(state:&HttpServerState,session:&str,id:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->bool{
    conversation_mode(state)==ConversationMode::AgentDefault&&crate::native_mode_admission::agent_start_allowed(state)&&no_pending_memory_receipt(state)
        &&state.native_reviewed_agent.lock().is_ok_and(|slot|slot.as_ref().is_some_and(|a|a.web_default_composer_current(session,id,snapshot)))
}
pub(crate) fn available(state:&HttpServerState)->bool{
    !crate::native_model_setup_web::restart_required(state)&&state.native_reviewed_agent.lock().is_ok_and(|slot|
        slot.as_ref().is_some_and(|agent|agent.destination().is_some()))
}
pub(crate) fn leave_view(state:&HttpServerState){
    if let Ok(mut slot)=state.native_reviewed_agent.lock(){if let Some(agent)=slot.as_mut(){agent.leave_view();}}
}
pub(crate) fn ordinary_allowed(state:&HttpServerState)->bool{
    !state.native_skill_receipts.blocked()&&state.native_reviewed_agent.lock().is_ok_and(|mut slot|
        slot.as_mut().is_none_or(|agent|!agent.busy()&&!agent.has_mode()))
}
pub(crate) fn chat_view(state:&HttpServerState,session:&str)->Option<AgentView>{
    let restart=crate::native_model_setup_web::restart_required(state);
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return Some(AgentView::ClosingPrior);};
    let agent=slot.as_mut()?;
    if restart{agent.shutdown();}
    agent.view(session)
}
pub(crate) fn local_skill_projection(state:&HttpServerState,session:&str,id:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->Option<crate::reviewed_agent_ui::LocalSkillCandidates>{
    if crate::native_model_setup_web::restart_required(state){return None;}
    state.native_reviewed_agent.lock().ok()?.as_mut()?.local_skill_projection(session,id,Some(snapshot))
}
pub(crate) fn skill_review_matches(state:&HttpServerState,session:&str,id:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->bool{
    !crate::native_model_setup_web::restart_required(state)&&state.native_reviewed_agent.lock().is_ok_and(|mut slot|
        slot.as_mut().is_some_and(|agent|agent.skill_review_current(session,id,Some(snapshot))))
}
pub(crate) fn project_context_review_matches(state:&HttpServerState,session:&str,id:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->bool{
    !crate::native_model_setup_web::restart_required(state)&&state.native_reviewed_agent.lock().is_ok_and(|mut slot|
        slot.as_mut().is_some_and(|agent|agent.project_context_review_current(session,id,Some(snapshot))))
}
pub(crate) fn memory_context_review_matches(state:&HttpServerState,session:&str,id:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->bool{
    !crate::native_model_setup_web::restart_required(state)&&state.native_reviewed_agent.lock().is_ok_and(|mut slot|
        slot.as_mut().is_some_and(|agent|agent.memory_context_review_current(session,id,Some(snapshot))))
}
#[cfg(unix)]
pub(crate) fn profile_history_review_matches(state:&HttpServerState,session:&str,id:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->bool{
    conversation_mode(state)==ConversationMode::AgentDefault&&state.native_reviewed_agent.lock().is_ok_and(|mut slot|
        slot.as_mut().is_some_and(|agent|agent.profile_history_review_current(session,id,Some(snapshot))))
}
pub(crate) fn history_review_matches(state:&HttpServerState,session:&str,id:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->bool{
    !crate::native_model_setup_web::restart_required(state)&&state.native_reviewed_agent.lock().is_ok_and(|mut slot|
        slot.as_mut().is_some_and(|agent|agent.history_review_current(session,id,Some(snapshot))))
}
pub(crate) fn selected_files_scope_matches(state:&HttpServerState,session:&str,id:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->bool{
    conversation_mode(state)==ConversationMode::AgentDefault&&state.native_reviewed_agent.lock().is_ok_and(|mut slot|
        slot.as_mut().is_some_and(|agent|agent.selected_files_scope_review(session,id,Some(snapshot)).is_some()))
}
pub(crate) fn selected_files_tool_matches(state:&HttpServerState,session:&str,id:&str,review_id:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->bool{
    conversation_mode(state)==ConversationMode::AgentDefault&&state.native_reviewed_agent.lock().is_ok_and(|mut slot|
        slot.as_mut().is_some_and(|agent|agent.selected_files_tool_review_current(session,id,review_id,Some(snapshot))))
}
pub(crate) fn scoped_review_matches(state:&HttpServerState,session:&str,id:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->bool{
    !crate::native_model_setup_web::restart_required(state)&&state.native_reviewed_agent.lock().is_ok_and(|mut slot|
        slot.as_mut().is_some_and(|agent|agent.scoped_review_current(session,id,Some(snapshot))))
}
pub(crate) fn scoped_tool_review_matches(state:&HttpServerState,session:&str,id:&str,review_id:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->bool{
    !crate::native_model_setup_web::restart_required(state)&&state.native_reviewed_agent.lock().is_ok_and(|mut slot|
        slot.as_mut().is_some_and(|agent|agent.scoped_tool_review_current(session,id,review_id,Some(snapshot))))
}
pub(crate) fn scoped_memory_write_review_matches(state:&HttpServerState,session:&str,id:&str,review_id:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->bool{
    !crate::native_model_setup_web::restart_required(state)&&state.native_reviewed_agent.lock().is_ok_and(|mut slot|
        slot.as_mut().is_some_and(|agent|agent.scoped_memory_write_review_current(session,id,review_id,Some(snapshot))))
}
pub(crate) fn skill_create_scope_matches(state:&HttpServerState,session:&str,id:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->bool{
    conversation_mode(state)==ConversationMode::AgentDefault&&state.native_reviewed_agent.lock().is_ok_and(|mut slot|
        slot.as_mut().is_some_and(|agent|agent.skill_create_scope_review(session,id,Some(snapshot)).is_some()))
}
pub(crate) fn skill_create_review_matches(state:&HttpServerState,session:&str,id:&str,review_id:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->bool{
    conversation_mode(state)==ConversationMode::AgentDefault&&state.native_reviewed_agent.lock().is_ok_and(|mut slot|
        slot.as_mut().is_some_and(|agent|agent.scoped_skill_create_review_current(session,id,review_id,Some(snapshot))))
}
pub(crate) fn skill_receipt(state:&HttpServerState)->Option<crate::native_chat::reviewed_agent::ScopedSkillReceiptProjection>{
    // Poll/join even when the chat is no longer the original selected view.
    if let Ok(mut slot)=state.native_reviewed_agent.lock(){if let Some(agent)=slot.as_mut(){agent.busy();}}
    state.native_skill_receipts.projection(&state.nero_home)
}
pub(crate) fn skill_patch_scope_matches(state:&HttpServerState,session:&str,id:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->bool{
    conversation_mode(state)==ConversationMode::AgentDefault&&state.native_reviewed_agent.lock().is_ok_and(|mut slot|
        slot.as_mut().is_some_and(|agent|agent.skill_patch_scope_review(session,id,Some(snapshot)).is_some()))
}
pub(crate) fn skill_patch_review_matches(state:&HttpServerState,session:&str,id:&str,review_id:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->bool{
    conversation_mode(state)==ConversationMode::AgentDefault&&state.native_reviewed_agent.lock().is_ok_and(|mut slot|
        slot.as_mut().is_some_and(|agent|agent.scoped_skill_patch_review_current(session,id,review_id,Some(snapshot))))
}
pub(crate) fn skill_patch_receipt(state:&HttpServerState)->Option<crate::native_chat::reviewed_agent::ScopedSkillReceiptProjection>{
    if let Ok(mut slot)=state.native_reviewed_agent.lock(){if let Some(agent)=slot.as_mut(){agent.busy();}}
    state.native_skill_receipts.patch_projection(&state.nero_home)
}
pub(crate) fn memory_receipt(state:&HttpServerState)->Option<crate::native_chat::reviewed_agent::ScopedMemoryReceiptProjection>{
    state.native_reviewed_agent.lock().ok()?.as_mut()?.memory_receipt()
}
pub(crate) fn no_pending_memory_receipt(state:&HttpServerState)->bool{
    !state.native_skill_receipts.blocked()&&state.native_reviewed_agent.lock().is_ok_and(|mut slot|slot.as_mut().is_none_or(|agent|!agent.has_pending_memory_receipt()))
}
pub(crate) fn saved_matches(state:&HttpServerState,session:&str,id:&str,snapshot:&nero_agent::session_scope::HttpSessionSnapshot)->bool{
    !crate::native_model_setup_web::restart_required(state)&&state.native_reviewed_agent.lock().is_ok_and(|mut slot|
        slot.as_mut().is_some_and(|agent|agent.saved_matches(session,id,snapshot)))
}
fn conflict()->Response{(StatusCode::CONFLICT,"Agent request changed, is unavailable, or another turn is still active. Return to the selected conversation.").into_response()}
fn absent()->Response{(StatusCode::NOT_FOUND,"Reviewed Agent mode is not enabled for the selected local profile.").into_response()}
fn uuid_ok(id:&str)->bool{id.len()==36&&uuid::Uuid::parse_str(id).is_ok()}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PreviewForm{tabs:Option<String>,active:Option<i64>}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartForm{agent_id:String,question:String,tabs:Option<String>,active:Option<i64>}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionForm{agent_id:String,review_id:String,decision:String,tabs:Option<String>,active:Option<i64>}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExitForm{agent_id:String,tabs:Option<String>,active:Option<i64>}

/// One compact scriptless composer. Explicit button action and exact
/// mutually exclusive context are validated before any existing typed
/// handler consumes its Ready token. CSS is never an authorization boundary.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ComposeForm{
    agent_id:String,question:String,context:String,action:String,skill_id:Option<String>,roster_selection:Option<String>,memory_context:Option<String>,memory_write:Option<String>,create_skill:Option<String>,improve_skill:Option<String>,selected_file_a:Option<String>,selected_file_b:Option<String>,selected_file_c:Option<String>,tabs:Option<String>,active:Option<i64>,
}
async fn compose(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<ComposeForm>)->Response{
    if !context_review_available(&state)||conversation_mode(&state)==ConversationMode::AgentDefault&&form.action!="review"{return conflict();}
    let ComposeForm{agent_id,question,context,action,skill_id,roster_selection,memory_context,memory_write,create_skill,improve_skill,selected_file_a,selected_file_b,selected_file_c,tabs,active}=form;
    let memory_target=match memory_context.as_deref(){
        None|Some("none")=>None,
        Some("memory")=>Some(nero_config::curated_memory::Target::Memory),
        Some("user")=>Some(nero_config::curated_memory::Target::User),
        _=>return conflict(),
    };
    let write_target=match memory_write.as_deref(){
        None|Some("none")=>None,
        Some("memory")=>Some(nero_config::curated_memory::Target::Memory),
        Some("user")=>Some(nero_config::curated_memory::Target::User),
        _=>return conflict(),
    };
    let improve_skill=match improve_skill.as_deref(){None|Some("none")=>false,Some("selected")=>true,_=>return conflict()};
    if improve_skill&&(conversation_mode(&state)!=ConversationMode::AgentDefault||write_target.is_some()||create_skill.as_ref().is_some_and(|n|!n.is_empty())
        ||!(context.starts_with("scope:")||context.starts_with("scope-history:"))){return conflict();}
    let paths=[selected_file_a.unwrap_or_default(),selected_file_b.unwrap_or_default(),selected_file_c.unwrap_or_default()];
    let selected_files=if paths.iter().all(String::is_empty){None}else{
        if paths[0].is_empty()||paths[1].is_empty()||paths.iter().any(|p|p.len()>384)
            ||conversation_mode(&state)!=ConversationMode::AgentDefault||write_target.is_some()||improve_skill
            ||create_skill.as_ref().is_some_and(|n|!n.is_empty())
            ||!(context.starts_with("scope:")||context.starts_with("scope-history:")){return conflict();}
        Some(paths.into_iter().filter(|p|!p.is_empty()).collect::<Vec<_>>())
    };
    let create_skill=create_skill.filter(|name|!name.is_empty());
    if create_skill.is_some()&&(write_target.is_some()||conversation_mode(&state)!=ConversationMode::AgentDefault){return conflict();}
    if (memory_target.is_some()||write_target.is_some()||create_skill.is_some())&&!(context.starts_with("scope:")||context.starts_with("scope-history:")){return conflict();}
    if write_target.is_some()&&write_target==memory_target{return conflict();}
    let skill_id=skill_id.unwrap_or_default();
    if roster_selection.as_ref().is_some_and(|id|id.is_empty()||id!=&skill_id){return conflict();}
    if question.trim().is_empty()||question.len()>crate::native_chat::MAX_PROMPT_BYTES||context.len()>80{return conflict();}
    match (action.as_str(),context.as_str()){
        ("send","none") if skill_id.is_empty()=>{
            start(State(state),Path(session),Form(StartForm{agent_id,question,tabs,active})).await
        }
        ("review","skill") if !skill_id.is_empty()&&skill_id.len()<=256=>{
            skill_review(State(state),Path(session),Form(SkillReviewForm{agent_id,skill_id,question,roster_selection,tabs,active})).await
        }
        ("review","history") if skill_id.is_empty()=>{
            history_review(State(state),Path(session),Form(StartForm{agent_id,question,tabs,active})).await
        }
        ("review",target @ ("memory"|"user")) if skill_id.is_empty()=>{
            memory_context_review(State(state),Path(session),Form(MemoryContextReviewForm{agent_id,target:target.into(),question,tabs,active})).await
        }
        ("review",context) if !skill_id.is_empty()&&skill_id.len()<=256&&(context.starts_with("scope:")||context.starts_with("scope-history:"))=>{
            let (include_history,project_id)=if let Some(p)=context.strip_prefix("scope-history:"){(true,p)}else if let Some(p)=context.strip_prefix("scope:"){(false,p)}else{return conflict();};
            if project_id.is_empty()||project_id.len()>64||!project_id.as_bytes()[0].is_ascii_lowercase()
                ||!project_id.bytes().all(|b|b.is_ascii_lowercase()||b.is_ascii_digit()||b==b'-'){return conflict();}
            scoped_review(state,session,agent_id,project_id.into(),skill_id,question,include_history,memory_target,write_target,create_skill,improve_skill,selected_files,roster_selection,tabs,active).await
        }
        ("review",context) if skill_id.is_empty()&&context.starts_with("project:")=>{
            let project_id=&context["project:".len()..];
            if project_id.is_empty()||project_id.len()>64||!project_id.as_bytes()[0].is_ascii_lowercase()
                ||!project_id.bytes().all(|b|b.is_ascii_lowercase()||b.is_ascii_digit()||b==b'-'){return conflict();}
            project_context_review(State(state),Path(session),Form(ProjectContextReviewForm{agent_id,project_id:project_id.into(),question,tabs,active})).await
        }
        _=>conflict(),
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DefaultSendForm{default_ticket:String,text:String,tabs:Option<String>,active:Option<i64>}
async fn default_send(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<DefaultSendForm>)->Response{
    if conversation_mode(&state)!=ConversationMode::AgentDefault||!available(&state){return conflict();}
    if !uuid_ok(&form.default_ticket)||state.native_approvals.review(&state.nero_home,&session).is_some(){return conflict();}
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if conversation_mode(&state)!=ConversationMode::AgentDefault||!crate::native_mode_admission::agent_start_allowed(&state)||!no_pending_memory_receipt(&state){return conflict();}
    let Ok(snapshot)=nero_agent::session_scope::snapshot_http_session(&state.nero_home,&session)else{return conflict();};
    native_web::clear_panels(&state);
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    if slot.as_mut().is_some_and(|agent|agent.web_default_composer_current(&session,&form.default_ticket,&snapshot)&&agent.submit_web_default(&session,&form.default_ticket,form.text)){
        drop(slot);crate::native_model_setup_web::retire_sent_draft(&state,&session,&snapshot);
        Redirect::to(&href).into_response()
    }else if nero_config::profile_context_policy::profile_context_policy_status(&state.nero_home)
        .is_some_and(|p|p!=nero_config::profile_context_policy::ProfileContextPolicyStatus::Absent){
        (StatusCode::CONFLICT,"Reviewed profile context or selected conversation changed. Review Agent context in Settings and return to the conversation. No model request was started by this submission.").into_response()
    }else{conflict()}
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DefaultContextForm{context_ticket:String,tabs:Option<String>,active:Option<i64>}
async fn default_context(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<DefaultContextForm>)->Response{
    if conversation_mode(&state)!=ConversationMode::AgentDefault||!available(&state){return conflict();}
    if !uuid_ok(&form.context_ticket)||state.native_approvals.review(&state.nero_home,&session).is_some(){return conflict();}
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if conversation_mode(&state)!=ConversationMode::AgentDefault||!crate::native_mode_admission::agent_start_allowed(&state)||!no_pending_memory_receipt(&state){return conflict();}
    let Ok(snapshot)=nero_agent::session_scope::snapshot_http_session(&state.nero_home,&session)else{return conflict();};
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    if slot.as_mut().is_some_and(|a|a.open_default_context_entry(&session,&form.context_ticket,&snapshot)){drop(slot);native_web::clear_panels(&state);Redirect::to(&href).into_response()}else{conflict()}
}
async fn prepare(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<PreviewForm>)->Response{
    if !on_demand_available(&state){return absent();}
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    if state.native_approvals.review(&state.nero_home,&session).is_some(){return conflict();}
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    crate::native_utc_web::leave_view(&state);
    if !crate::native_mode_admission::agent_start_allowed(&state){return crate::native_mode_admission::conflict();}
    native_web::clear_panels(&state);
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    if slot.as_mut().is_some_and(|agent|agent.prepare(&session)){Redirect::to(&href).into_response()}else{conflict()}
}
/// Separate typed owner form actions. No question/body/model or arbitrary
/// profile path is accepted. The exact existing Ready/Saved token is retained.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FindSkillsForm{agent_id:String,tabs:Option<String>,active:Option<i64>}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SelectSkillForm{agent_id:String,skill_id:String,tabs:Option<String>,active:Option<i64>}
async fn find_local_skills(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<FindSkillsForm>)->Response{
    if !context_review_available(&state){return absent();}
    if !uuid_ok(&form.agent_id)||state.native_approvals.review(&state.nero_home,&session).is_some(){return conflict();}
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if !crate::native_mode_admission::agent_start_allowed(&state){return crate::native_mode_admission::conflict();}
    let mode=conversation_mode(&state);
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    if slot.as_mut().is_some_and(|a|context_ready_allowed(mode,a,&session,&form.agent_id)&&a.find_local_skills(&session,&form.agent_id)){Redirect::to(&href).into_response()}else{conflict()}
}
async fn select_local_skill(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<SelectSkillForm>)->Response{
    if !context_review_available(&state){return absent();}
    if !uuid_ok(&form.agent_id)||form.skill_id.is_empty()||form.skill_id.len()>256||state.native_approvals.review(&state.nero_home,&session).is_some(){return conflict();}
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if !crate::native_mode_admission::agent_start_allowed(&state){return crate::native_mode_admission::conflict();}
    let mode=conversation_mode(&state);
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    if slot.as_mut().is_some_and(|a|context_ready_allowed(mode,a,&session,&form.agent_id)&&a.select_local_skill(&session,&form.agent_id,&form.skill_id)){Redirect::to(&href).into_response()}else{conflict()}
}
async fn clear_local_skills(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<FindSkillsForm>)->Response{
    if !uuid_ok(&form.agent_id){return conflict();}
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    if slot.as_mut().is_some_and(|a|a.clear_local_skills_for(&session,&form.agent_id)){Redirect::to(&href).into_response()}else{conflict()}
}
async fn start(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<StartForm>)->Response{
    if !on_demand_available(&state){return absent();}
    if !uuid_ok(&form.agent_id)||state.native_approvals.review(&state.nero_home,&session).is_some(){return conflict();}
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if !crate::native_mode_admission::agent_start_allowed(&state){return crate::native_mode_admission::conflict();}
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    if slot.as_mut().is_some_and(|agent|agent.start(&session,&form.agent_id,form.question)){
        Redirect::to(&href).into_response()
    }else{conflict()}
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillReviewForm{agent_id:String,skill_id:String,question:String,roster_selection:Option<String>,tabs:Option<String>,active:Option<i64>}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillDecisionForm{agent_id:String,decision:String,tabs:Option<String>,active:Option<i64>}
async fn skill_review(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<SkillReviewForm>)->Response{
    if !context_review_available(&state){return absent();}
    if !uuid_ok(&form.agent_id)||state.native_approvals.review(&state.nero_home,&session).is_some(){return conflict();}
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if !crate::native_mode_admission::agent_start_allowed(&state){return crate::native_mode_admission::conflict();}
    let mode=conversation_mode(&state);
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    if slot.as_mut().is_some_and(|agent|context_ready_allowed(mode,agent,&session,&form.agent_id)&&form.roster_selection.as_ref().is_none_or(|id|id==&form.skill_id&&agent.selected_local_skill_current(&session,&form.agent_id,id))
        &&agent.review_skill(&session,&form.agent_id,&form.skill_id,form.question)){
        Redirect::to(&href).into_response()
    }else{conflict()}
}
async fn skill_decision(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<SkillDecisionForm>)->Response{
    if !available(&state){return absent();}
    if !uuid_ok(&form.agent_id){return conflict();}
    let decision=match form.decision.as_str(){"approve_skill_context"=>ReviewDecision::Approve,"deny_skill_context"=>ReviewDecision::Deny,_=>return conflict()};
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if decision==ReviewDecision::Approve&&(!crate::native_mode_admission::agent_start_allowed(&state)||state.native_approvals.review(&state.nero_home,&session).is_some()){
        return crate::native_mode_admission::conflict();
    }
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    if slot.as_mut().is_some_and(|agent|agent.decide_skill(&session,&form.agent_id,decision)){
        Redirect::to(&href).into_response()
    }else{conflict()}
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectContextReviewForm{agent_id:String,project_id:String,question:String,tabs:Option<String>,active:Option<i64>}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectContextDecisionForm{agent_id:String,decision:String,tabs:Option<String>,active:Option<i64>}
async fn project_context_review(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<ProjectContextReviewForm>)->Response{
    if !context_review_available(&state){return absent();}
    if !uuid_ok(&form.agent_id)||state.native_approvals.review(&state.nero_home,&session).is_some(){return conflict();}
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if !crate::native_mode_admission::agent_start_allowed(&state){return crate::native_mode_admission::conflict();}
    let mode=conversation_mode(&state);
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    if slot.as_mut().is_some_and(|agent|context_ready_allowed(mode,agent,&session,&form.agent_id)&&agent.review_project_context(&session,&form.agent_id,&form.project_id,form.question)){
        Redirect::to(&href).into_response()
    }else{conflict()}
}
async fn project_context_decision(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<ProjectContextDecisionForm>)->Response{
    if !available(&state){return absent();}
    if !uuid_ok(&form.agent_id){return conflict();}
    let decision=match form.decision.as_str(){"approve_project_context"=>ReviewDecision::Approve,"deny_project_context"=>ReviewDecision::Deny,_=>return conflict()};
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if decision==ReviewDecision::Approve&&(!crate::native_mode_admission::agent_start_allowed(&state)||state.native_approvals.review(&state.nero_home,&session).is_some()){
        return crate::native_mode_admission::conflict();
    }
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    if slot.as_mut().is_some_and(|agent|agent.decide_project_context(&session,&form.agent_id,decision)){
        Redirect::to(&href).into_response()
    }else{conflict()}
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryContextReviewForm{agent_id:String,target:String,question:String,tabs:Option<String>,active:Option<i64>}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryContextDecisionForm{agent_id:String,decision:String,tabs:Option<String>,active:Option<i64>}
async fn memory_context_review(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<MemoryContextReviewForm>)->Response{
    if !context_review_available(&state){return absent();}
    let Some(target)=nero_config::curated_memory::Target::parse(&form.target)else{return conflict();};
    if !uuid_ok(&form.agent_id)||state.native_approvals.review(&state.nero_home,&session).is_some(){return conflict();}
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if !crate::native_mode_admission::agent_start_allowed(&state){return crate::native_mode_admission::conflict();}
    let mode=conversation_mode(&state);
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    if slot.as_mut().is_some_and(|agent|context_ready_allowed(mode,agent,&session,&form.agent_id)&&agent.review_memory_context(&session,&form.agent_id,target,form.question)){
        Redirect::to(&href).into_response()
    }else{conflict()}
}
async fn memory_context_decision(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<MemoryContextDecisionForm>)->Response{
    if !available(&state){return absent();}
    if !uuid_ok(&form.agent_id){return conflict();}
    let decision=match form.decision.as_str(){"approve_memory_context"=>ReviewDecision::Approve,"deny_memory_context"=>ReviewDecision::Deny,_=>return conflict()};
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if decision==ReviewDecision::Approve&&(!crate::native_mode_admission::agent_start_allowed(&state)||state.native_approvals.review(&state.nero_home,&session).is_some()){
        return crate::native_mode_admission::conflict();
    }
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    if slot.as_mut().is_some_and(|agent|agent.decide_memory_context(&session,&form.agent_id,decision)){
        Redirect::to(&href).into_response()
    }else{conflict()}
}
async fn history_review(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<StartForm>)->Response{
    if !context_review_available(&state){return absent();}
    if !uuid_ok(&form.agent_id)||state.native_approvals.review(&state.nero_home,&session).is_some(){return conflict();}
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if !crate::native_mode_admission::agent_start_allowed(&state){return crate::native_mode_admission::conflict();}
    let mode=conversation_mode(&state);
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    if slot.as_mut().is_some_and(|agent|context_ready_allowed(mode,agent,&session,&form.agent_id)&&agent.review_history(&session,&form.agent_id,form.question)){
        Redirect::to(&href).into_response()
    }else{conflict()}
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryDecisionForm{agent_id:String,decision:String,tabs:Option<String>,active:Option<i64>}
async fn history_decision(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<HistoryDecisionForm>)->Response{
    if !available(&state){return absent();}
    if !uuid_ok(&form.agent_id){return conflict();}
    let (decision,profile)=match form.decision.as_str(){
        "approve_history"=>(ReviewDecision::Approve,false),"deny_history"=>(ReviewDecision::Deny,false),
        #[cfg(unix)] "approve_profile_history"=>(ReviewDecision::Approve,true),
        #[cfg(unix)] "deny_profile_history"=>(ReviewDecision::Deny,true),
        _=>return conflict(),
    };
    if profile&&conversation_mode(&state)!=ConversationMode::AgentDefault{return conflict();}

    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if decision==ReviewDecision::Approve&&(!crate::native_mode_admission::agent_start_allowed(&state)||state.native_approvals.review(&state.nero_home,&session).is_some()||!no_pending_memory_receipt(&state)){
        return crate::native_mode_admission::conflict();
    }
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    if slot.as_mut().is_some_and(|agent|{
        #[cfg(unix)]
        if profile{return agent.decide_profile_history(&session,&form.agent_id,decision);}
        agent.decide_history(&session,&form.agent_id,decision)
    }){
        Redirect::to(&href).into_response()
    }else{conflict()}
}
async fn scoped_review(state:HttpServerState,session:String,agent_id:String,project_id:String,skill_id:String,question:String,include_history:bool,memory_target:Option<nero_config::curated_memory::Target>,write_target:Option<nero_config::curated_memory::Target>,create_skill:Option<String>,improve_skill:bool,selected_files:Option<Vec<String>>,roster_selection:Option<String>,tabs:Option<String>,active:Option<i64>)->Response{
    if !context_review_available(&state){return absent();}
    if !uuid_ok(&agent_id)||state.native_approvals.review(&state.nero_home,&session).is_some(){return conflict();}
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,tabs,active)else{return conflict();};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if !crate::native_mode_admission::agent_start_allowed(&state){return crate::native_mode_admission::conflict();}
    let mode=conversation_mode(&state);
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    if slot.as_mut().is_some_and(|agent|context_ready_allowed(mode,agent,&session,&agent_id)&&roster_selection.as_ref().is_none_or(|id|id==&skill_id&&agent.selected_local_skill_current(&session,&agent_id,id))
        &&match (write_target,create_skill,improve_skill,selected_files){
            (None,None,false,Some(paths)) if mode==ConversationMode::AgentDefault=>agent.review_scoped_selected_files(&session,&agent_id,&project_id,vec![skill_id],question,include_history,memory_target,paths).is_some(),
            (None,None,true,None) if mode==ConversationMode::AgentDefault=>agent.review_scoped_with_skill_patch(&session,&agent_id,&project_id,vec![skill_id.clone()],question,include_history,memory_target,skill_id).is_some(),
            (None,Some(name),false,None) if mode==ConversationMode::AgentDefault=>agent.review_scoped_with_skill_create(&session,&agent_id,&project_id,vec![skill_id],question,include_history,memory_target,name).is_some(),
            (Some(target),None,false,None)=>agent.review_scoped_with_memory_add(&session,&agent_id,&project_id,vec![skill_id],question,include_history,memory_target,target),
            (None,None,false,None)=>agent.review_scoped(&session,&agent_id,&project_id,vec![skill_id],question,include_history,memory_target),
            _=>false,
        }){
        Redirect::to(&href).into_response()
    }else{conflict()}
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopedDecisionForm{agent_id:String,decision:String,tabs:Option<String>,active:Option<i64>}
async fn scoped_decision(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<ScopedDecisionForm>)->Response{
    if !available(&state){return absent();}
    if !uuid_ok(&form.agent_id){return conflict();}
    let decision=match form.decision.as_str(){"approve_scoped"=>ReviewDecision::Approve,"deny_scoped"=>ReviewDecision::Deny,_=>return conflict()};
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if decision==ReviewDecision::Approve&&(!crate::native_mode_admission::agent_start_allowed(&state)||state.native_approvals.review(&state.nero_home,&session).is_some()){
        return crate::native_mode_admission::conflict();
    }
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    if slot.as_mut().is_some_and(|agent|agent.decide_scoped(&session,&form.agent_id,decision)){
        Redirect::to(&href).into_response()
    }else{conflict()}
}
async fn selected_files_scope_decision(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<ScopedDecisionForm>)->Response{
    if !uuid_ok(&form.agent_id){return conflict();}
    let decision=match form.decision.as_str(){"approve_selected_files_scope"=>ReviewDecision::Approve,"deny_selected_files_scope"=>ReviewDecision::Deny,_=>return conflict()};
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if decision==ReviewDecision::Approve&&(conversation_mode(&state)!=ConversationMode::AgentDefault||!crate::native_mode_admission::agent_start_allowed(&state)||!no_pending_memory_receipt(&state)||state.native_approvals.review(&state.nero_home,&session).is_some()){return conflict();}
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    if slot.as_mut().is_some_and(|agent|agent.decide_selected_files_scope(&session,&form.agent_id,decision)){Redirect::to(&href).into_response()}else{conflict()}
}
async fn selected_files_tool_decision(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<DecisionForm>)->Response{
    if !uuid_ok(&form.agent_id)||!uuid_ok(&form.review_id){return conflict();}
    let decision=match form.decision.as_str(){"approve_selected_file_content"=>ReviewDecision::Approve,"deny_selected_file_content"=>ReviewDecision::Deny,_=>return conflict()};
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if decision==ReviewDecision::Approve&&(conversation_mode(&state)!=ConversationMode::AgentDefault||!crate::native_mode_admission::utc_idle(&state)
        ||!crate::native_mode_admission::non_skill_dispatch_idle(&state)||state.native_skill_receipts.blocked()){return conflict();}
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    if slot.as_mut().is_some_and(|agent|agent.decide_selected_files_tool(&session,&form.agent_id,&form.review_id,decision)){Redirect::to(&href).into_response()}else{conflict()}
}
async fn scoped_tool_decision(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<DecisionForm>)->Response{
    if !available(&state){return absent();}
    if !uuid_ok(&form.agent_id)||!uuid_ok(&form.review_id){return conflict();}
    let decision=match form.decision.as_str(){"approve_scoped_content"=>ReviewDecision::Approve,"deny_scoped_content"=>ReviewDecision::Deny,_=>return conflict()};
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if !crate::native_mode_admission::utc_idle(&state)||crate::native_model_setup_web::restart_required(&state)
        {return crate::native_mode_admission::conflict();}
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    if slot.as_mut().is_some_and(|agent|(!state.native_skill_receipts.blocked()||decision==ReviewDecision::Deny||agent.owns_active_skill_create(&session,&form.agent_id)||agent.owns_active_skill_patch(&session,&form.agent_id))&&agent.decide_scoped_tool(&session,&form.agent_id,&form.review_id,decision)){
        Redirect::to(&href).into_response()
    }else{conflict()}
}
async fn skill_create_scope_decision(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<ScopedDecisionForm>)->Response{
    if !uuid_ok(&form.agent_id){return conflict();}
    let decision=match form.decision.as_str(){"approve_skill_create_scope"=>ReviewDecision::Approve,"deny_skill_create_scope"=>ReviewDecision::Deny,_=>return conflict()};
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if decision==ReviewDecision::Approve&&(conversation_mode(&state)!=ConversationMode::AgentDefault||!crate::native_mode_admission::agent_start_allowed(&state)||!no_pending_memory_receipt(&state)||state.native_approvals.review(&state.nero_home,&session).is_some()){return conflict();}
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    if slot.as_mut().is_some_and(|agent|agent.decide_skill_create_scope(&session,&form.agent_id,decision)){Redirect::to(&href).into_response()}else{conflict()}
}
async fn scoped_skill_create_decision(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<DecisionForm>)->Response{
    if !uuid_ok(&form.agent_id)||!uuid_ok(&form.review_id){return conflict();}
    let decision=match form.decision.as_str(){"approve_skill_create"=>ReviewDecision::Approve,"deny_skill_create"=>ReviewDecision::Deny,_=>return conflict()};
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if decision==ReviewDecision::Approve&&(conversation_mode(&state)!=ConversationMode::AgentDefault||!crate::native_mode_admission::utc_idle(&state)||!crate::native_mode_admission::non_skill_dispatch_idle(&state)){return conflict();}
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    if slot.as_mut().is_some_and(|agent|agent.owns_active_skill_create(&session,&form.agent_id)&&agent.decide_scoped_skill_create(&session,&form.agent_id,&form.review_id,decision)){Redirect::to(&href).into_response()}else{conflict()}
}
async fn skill_patch_scope_decision(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<ScopedDecisionForm>)->Response{
    if !uuid_ok(&form.agent_id){return conflict();}
    let decision=match form.decision.as_str(){"approve_skill_patch_scope"=>ReviewDecision::Approve,"deny_skill_patch_scope"=>ReviewDecision::Deny,_=>return conflict()};
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if decision==ReviewDecision::Approve&&(conversation_mode(&state)!=ConversationMode::AgentDefault||!crate::native_mode_admission::agent_start_allowed(&state)||!no_pending_memory_receipt(&state)||state.native_approvals.review(&state.nero_home,&session).is_some()){return conflict();}
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    if slot.as_mut().is_some_and(|agent|agent.decide_skill_patch_scope(&session,&form.agent_id,decision)){Redirect::to(&href).into_response()}else{conflict()}
}
async fn scoped_skill_patch_decision(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<DecisionForm>)->Response{
    if !uuid_ok(&form.agent_id)||!uuid_ok(&form.review_id){return conflict();}
    let decision=match form.decision.as_str(){"approve_skill_patch"=>ReviewDecision::Approve,"deny_skill_patch"=>ReviewDecision::Deny,_=>return conflict()};
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if decision==ReviewDecision::Approve&&(conversation_mode(&state)!=ConversationMode::AgentDefault||!crate::native_mode_admission::utc_idle(&state)||!crate::native_mode_admission::non_skill_dispatch_idle(&state)){return conflict();}
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    if slot.as_mut().is_some_and(|agent|agent.owns_active_skill_patch(&session,&form.agent_id)&&agent.decide_scoped_skill_patch(&session,&form.agent_id,&form.review_id,decision)){Redirect::to(&href).into_response()}else{conflict()}
}
async fn scoped_memory_write_decision(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<DecisionForm>)->Response{
    if !available(&state){return absent();}
    if !uuid_ok(&form.agent_id)||!uuid_ok(&form.review_id){return conflict();}
    let decision=match form.decision.as_str(){"approve_memory_add"=>ReviewDecision::Approve,"deny_memory_add"=>ReviewDecision::Deny,_=>return conflict()};
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if !crate::native_mode_admission::utc_idle(&state)||crate::native_model_setup_web::restart_required(&state)
        ||decision==ReviewDecision::Approve&&state.native_skill_receipts.blocked(){return crate::native_mode_admission::conflict();}
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    if slot.as_mut().is_some_and(|agent|agent.decide_scoped_memory_write(&session,&form.agent_id,&form.review_id,decision)){Redirect::to(&href).into_response()}else{conflict()}
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReceiptAckForm{receipt_id:String,tabs:Option<String>,active:Option<i64>}
async fn skill_receipt_ack(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<ReceiptAckForm>)->Response{
    if !uuid_ok(&form.receipt_id){return conflict();}
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    let _=skill_receipt(&state);
    if state.native_skill_receipts.acknowledge(&state.nero_home,&form.receipt_id){Redirect::to(&href).into_response()}else{conflict()}
}
async fn skill_patch_receipt_ack(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<ReceiptAckForm>)->Response{
    if !uuid_ok(&form.receipt_id){return conflict();}
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    let _=skill_patch_receipt(&state);
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    let acknowledged=match slot.as_mut(){
        Some(agent)=>agent.acknowledge_skill_patch_receipt(&form.receipt_id),
        None=>state.native_skill_receipts.acknowledge_patch(&state.nero_home,&form.receipt_id),
    };
    if acknowledged{Redirect::to(&href).into_response()}else{conflict()}
}
async fn memory_receipt_ack(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<ReceiptAckForm>)->Response{
    if !uuid_ok(&form.receipt_id){return conflict();}
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    if slot.as_mut().is_some_and(|agent|agent.acknowledge_memory_receipt(&form.receipt_id)){Redirect::to(&href).into_response()}else{conflict()}
}
async fn decide(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<DecisionForm>)->Response{
    if !available(&state){return absent();}
    if !uuid_ok(&form.agent_id)||!uuid_ok(&form.review_id){return conflict();}
    let decision=match form.decision.as_str(){"approve_project_counts"=>ReviewDecision::Approve,"deny"=>ReviewDecision::Deny,_=>return conflict()};
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    if !crate::native_mode_admission::utc_idle(&state)||crate::native_model_setup_web::restart_required(&state)
        ||decision==ReviewDecision::Approve&&state.native_skill_receipts.blocked(){return crate::native_mode_admission::conflict();}
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    if slot.as_mut().is_some_and(|agent|agent.decide(&session,&form.agent_id,&form.review_id,decision)){
        Redirect::to(&href).into_response()
    }else{conflict()}
}
async fn exit(State(state):State<HttpServerState>,Path(session):Path<String>,Form(form):Form<ExitForm>)->Response{
    if !uuid_ok(&form.agent_id){return conflict();}
    let Ok(href)=native_web::reviewed_agent_href(&state,&session,form.tabs,form.active)else{return conflict();};
    let _admission=match crate::native_mode_admission::lock(&state){Ok(guard)=>guard,Err(response)=>return response};
    let Ok(mut slot)=state.native_reviewed_agent.lock()else{return conflict();};
    if slot.as_mut().is_some_and(|agent|agent.cancel(&session,&form.agent_id)){
        Redirect::to(&href).into_response()
    }else{conflict()}
}
