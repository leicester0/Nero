//! Dedicated owner-reviewed local model setup. The listener config and agent
//! service are immutable, so saving never reloads or restarts the process.
//! Same native direct-loopback/origin guard wraps these routes. No model call,
//! key input, ambient fallback or arbitrary host/profile path is accepted.
use crate::{
    native_chat::{profile_stamp,ProfileStamp},
    native_web,
    native_workspace::escape,
    HttpServerState,
};
use axum::{
    extract::{Form,State},
    http::StatusCode,
    response::{IntoResponse,Response},
    routing::{get,post},
    Router,
};
use nero_agent::session_scope::{open_existing_http_db,SessionDbIdentity};
use nero_config::local_model_setup::{self,LocalModelReview,SetupError};
use serde::Deserialize;
use std::time::{Duration,Instant};

const TTL:Duration=Duration::from_secs(120);
#[derive(PartialEq,Eq)]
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
}
struct Pending {
    id:String,
    expires:Instant,
    scope:Scope,
    phase:Phase,
}
#[derive(Default)]
pub(crate) struct Flow{
    selected_db:Option<SessionDbIdentity>,
    pending:Option<Pending>,
}
impl Flow{
    pub(crate) fn for_listener(home:&std::path::Path)->Self{
        Self{selected_db:open_existing_http_db(home,false).ok().map(|(_,identity)|identity),..Self::default()}
    }
    fn accepts(&self,id:&str,state:&HttpServerState,save:bool)->bool{
        self.selected_db.is_some()&&self.pending.as_ref().is_some_and(|p|
            p.id==id&&p.expires>Instant::now()&&self.selected_db.as_ref()==Some(&p.scope.db)
                &&matches!((&p.phase,save),(Phase::Intent,false)|(Phase::Save(_),true))
                &&Scope::current(state).is_some_and(|scope|scope==p.scope))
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
    if let Ok(mut flow)=state.native_model_setup.lock(){flow.pending=None;}
}
pub(crate) fn router()->Router<HttpServerState>{
    Router::new()
        .route("/native/settings/model",get(page))
        .route("/native/settings/model/review",post(review))
        .route("/native/settings/model/agent-review",post(review_agent))
        .route("/native/settings/model/history-review",post(review_history))
        .route("/native/settings/model/save",post(save))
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
    match native_web::model_setup_frame(state,content){
        Ok(html)=>html.into_response(),
        Err(status)=>(status,"Selected profile settings unavailable.").into_response(),
    }
}
async fn page(State(state):State<HttpServerState>)->Response{
    if !available(&state){return absent();}
    // Dedicated view navigation clears old independent review state, but
    // does not authorize another model request or terminate the local server.
    crate::native_reviewed_agent_web::leave_view(&state);
    crate::native_utc_web::leave_view(&state);
    native_web::clear_panels(&state);
    let Some(scope)=Scope::current(&state)else{return conflict();};
    let id=uuid::Uuid::new_v4().to_string();
    let mut content=format!(
        r#"<section class="card model-setup-card"><h2>Local model</h2><p>Configure an installed Ollama model for this profile. Setup does not connect to the endpoint or send a message.</p><p class="muted">Use the exact on-device model name. Known cloud tags are refused; Nero cannot verify whether a loopback service relays requests elsewhere.</p><form action="/native/settings/model/review" method="post" class="model-setup-form"><input type="hidden" name="model_intent" value="{}"><label for="local-model-name">Ollama model name</label><input id="local-model-name" name="model_name" maxlength="{}" placeholder="e.g. qwen3.5:0.8b" required><label for="local-model-port">Local port</label><input id="local-model-port" name="port" inputmode="numeric" pattern="[0-9]{{1,5}}" maxlength="5" value="{}" required><button type="submit">Review local model</button></form></section>"#,
        escape(&id),local_model_setup::MAX_MODEL_CHARS,local_model_setup::DEFAULT_OLLAMA_PORT
    );
    if let Some(enabled)=local_model_setup::agent_mode_status(&state.nero_home){
        let (action,label)=if enabled{("disable","Disable Agent mode")}else{("enable","Enable Agent mode")};
        content.push_str(&format!(r#"<section class="card model-setup-card"><h2>Agent mode</h2><p>Saved setting: {}. Optional, limited reviewed project summary. A question-only request omits prior conversation history; an enabled conversation history preference allows exact per-turn review. Only aggregate project counts may be sent after exact owner approval. Successful turns are saved. The configured local endpoint may relay requests elsewhere. No general tool, file, or worker access is enabled.</p><form method="post" action="/native/settings/model/agent-review"><input type="hidden" name="agent_intent" value="{}"><button name="agent_action" value="{}" type="submit">Review: {}</button></form></section>"#,if enabled{"Enabled"}else{"Disabled"},escape(&id),action,label));
    }else{content.push_str(r#"<section class="card model-setup-card"><h2>Agent mode</h2><p>Unavailable for this saved configuration. Agent mode requires a supported keyless local model, single-response transport, and no proxy or smart routing. Configure a compatible local model first.</p></section>"#);}
    if let Some(enabled)=local_model_setup::history_mode_status(&state.nero_home){
        let (action,label)=if enabled{("disable","Disable reviewed conversation history")}else{("enable","Enable reviewed conversation history")};
        content.push_str(&format!(r#"<section class="card model-setup-card"><h2>Conversation history</h2><p>Saved preference: {}. Agent chat can continue prior visible conversation using an exact review before every send. This applies only to the configured local model and endpoint; it does not authorize sending history or tools. Choose no prior conversation for a question-only turn.</p><form method="post" action="/native/settings/model/history-review"><input type="hidden" name="history_intent" value="{}"><button name="history_action" value="{}" type="submit">Review: {}</button></form></section>"#,if enabled{"Enabled"}else{"Disabled"},escape(&id),action,label));
    }
    let Ok(mut flow)=state.native_model_setup.lock()else{return conflict();};
    if flow.selected_db.as_ref()!=Some(&scope.db)||Scope::current(&state).is_none_or(|s|s!=scope){return conflict();}
    flow.pending=Some(Pending{id,expires:Instant::now()+TTL,scope,phase:Phase::Intent});
    drop(flow);
    frame(&state,&content)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewForm{model_intent:String,model_name:String,port:String}
async fn review(State(state):State<HttpServerState>,Form(form):Form<ReviewForm>)->Response{
    if !available(&state){return absent();}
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
    flow.pending=Some(Pending{id,expires,scope:pending.scope,phase:Phase::Save(reviewed)});
    drop(flow);
    frame(&state,&content)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentReviewForm{agent_intent:String,agent_action:String}
async fn review_agent(State(state):State<HttpServerState>,Form(form):Form<AgentReviewForm>)->Response{
    if !available(&state){return absent();}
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
    let content=format!(r#"<section class="card model-setup-card"><h2>Review exact change</h2><p><strong>{}</strong></p><dl><dt>Model</dt><dd>{}</dd><dt>Default route</dt><dd>{}</dd><dt>Endpoint</dt><dd>{}</dd></dl><p>Changes the saved Agent mode setting; disabling also clears its history preference. Other values are preserved; YAML comments and formatting may change. No model request or tool is run by setup. Restart the local Nero server before using the saved setting. After restart, Agent mode still requires explicit selection. Choose a question-only send without prior history or a separate reviewed context. When the history preference is enabled, each transfer of prior conversation history requires its own exact review. Aggregate project counts require separate approval before being sent to this local endpoint, which may relay requests. Successful reviewed turns are saved. Ordinary chat remains separate.</p><form method="post" action="/native/settings/model/save"><input type="hidden" name="model_save_token" value="{}"><button type="submit">Save reviewed Agent setting</button></form><p><a href="/native/settings/model">Cancel</a></p></section>"#,action,escape(reviewed.model()),escape(&reviewed.route()),escape(&reviewed.endpoint()),escape(&id));
    let expires=pending.expires.min(reviewed.expires());
    flow.pending=Some(Pending{id,expires,scope:pending.scope,phase:Phase::Save(reviewed)});
    drop(flow);
    frame(&state,&content)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryReviewForm{history_intent:String,history_action:String}
async fn review_history(State(state):State<HttpServerState>,Form(form):Form<HistoryReviewForm>)->Response{
    if !available(&state){return absent();}
    if !token_ok(&form.history_intent){return conflict();}
    let enabled=match form.history_action.as_str(){"enable"=>true,"disable"=>false,_=>return conflict()};
    let Ok(mut flow)=state.native_model_setup.lock()else{return conflict();};
    if !flow.accepts(&form.history_intent,&state,false){return conflict();}
    let Some(pending)=flow.pending.take()else{return conflict();};
    let reviewed=match local_model_setup::review_history_mode(&state.nero_home,enabled){Ok(r)=>r,Err(err)=>return error(err)};
    if pending.expires<=Instant::now()||Scope::current(&state).is_none_or(|s|s!=pending.scope){return conflict();}
    let id=uuid::Uuid::new_v4().to_string();
    let content=format!(r#"<section class="card model-setup-card"><h2>Review exact change</h2><p><strong>{}</strong></p><dl><dt>Model</dt><dd>{}</dd><dt>Default route</dt><dd>{}</dd><dt>Endpoint</dt><dd>{}</dd></dl><p>This changes only the history review preference for the exact local destination. The service may relay requests. It does not allow transfer: each question and prior visible history still require a separate owner review. No model request or tool has run. Restart the local Nero server before using this change.</p><form method="post" action="/native/settings/model/save"><input type="hidden" name="model_save_token" value="{}"><button type="submit">Save reviewed history setting</button></form><p><a href="/native/settings/model">Cancel</a></p></section>"#,if enabled{"Enable reviewed conversation history"}else{"Disable reviewed conversation history"},escape(reviewed.model()),escape(&reviewed.route()),escape(&reviewed.endpoint()),escape(&id));
    let expires=pending.expires.min(reviewed.expires());
    flow.pending=Some(Pending{id,expires,scope:pending.scope,phase:Phase::Save(reviewed)});
    drop(flow);frame(&state,&content)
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
    if !idle{return (StatusCode::CONFLICT,"Finish the active native model request before reviewing and saving model settings.").into_response();}
    // Scope confirmation inside the transaction; profile metadata check
    // does not read credentials or acquire a second SQLite write lock.
    if pending.expires<=Instant::now()||profile_stamp(&state.nero_home).ok().is_none_or(|s|s!=pending.scope.profile)
        ||open_existing_http_db(&state.nero_home,false).ok().is_none_or(|(_,id)|id!=identity){
        return conflict();
    }
    // Fail closed for even an uncertain write (e.g. fsync failure after
    // atomic publication). Never advertise the old immutable model as live.
    state.model_restart_latch.store(true,std::sync::atomic::Ordering::Release);
    let agent_setting=reviewed.agent_enabled().is_some();
    let history_setting=reviewed.history_enabled().is_some();
    let result=local_model_setup::save(&state.nero_home,reviewed);
    drop(tx); // no DB mutations were made
    drop(conn);
    drop(flow);
    state.shutdown_native_utc();
    state.native_approvals.cancel_all();
    native_web::clear_panels(&state);
    match result{
        Ok(saved) if history_setting&&saved.still_current(&state.nero_home)=>frame(&state,r#"<section class="card model-setup-card"><h2>History preference saved</h2><p>No message has been sent. Restart the local Nero server using its existing launcher. Refreshing alone does not reload settings. Model sending remains disabled until restart. Each history transfer requires a separate owner review.</p><p><a href="/native/settings">Return to Settings</a></p></section>"#),
        Ok(saved) if agent_setting&&saved.still_current(&state.nero_home)=>frame(&state,r#"<section class="card model-setup-card"><h2>Agent setting saved</h2><p>No message has been sent. Restart the local Nero server using its existing launcher, then reopen the browser. Refreshing alone does not reload settings. Native and legacy model sending remains disabled until restart. Other running clients may also need a restart.</p><p><a href="/native/settings">Return to Settings</a></p></section>"#),
        Ok(saved) if saved.still_current(&state.nero_home)=>frame(&state,
            r#"<section class="card model-setup-card"><h2>Local model saved</h2><p>No message has been sent. Restart the local Nero server using its existing launcher, then reopen the browser page. Refreshing the browser alone will not reload settings. Until the server is restarted, native and legacy model sending stays disabled.</p><p>Other running clients may also need a restart.</p><p><a href="/native/settings">Return to Settings</a></p></section>"#),
        _=> (StatusCode::CONFLICT,"Model change did not complete normally. Inspect or review settings again; model sending requires a local server restart. No model request was made by this setup.").into_response(),
    }
}
