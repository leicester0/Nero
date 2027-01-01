//! Owner-local exact Agent context policy in the existing Settings page.
//! GET shows metadata only; explicit review displays literal frozen source.
//! No provider call, skill body, tool or new runtime permission.
use super::*;
use nero_agent::host_reviewed_agent::{ProfileContextPolicyReview,ProfilePolicySaveOutcome};
use nero_config::profile_context_policy::{profile_context_policy_status,ProfileContextPolicyStatus};
use std::fmt::Write;

pub(super) fn write_section(out:&mut String,state:&HttpServerState,id:&str,mode:Option<ConversationMode>){
    let status=profile_context_policy_status(&state.nero_home);
    let label=match status{
        Some(ProfileContextPolicyStatus::Absent)=>"Not enabled",
        Some(ProfileContextPolicyStatus::EnabledCheckSources)=>"Enabled; exact sources checked on Send",
        Some(ProfileContextPolicyStatus::ReviewRequired)=>"Needs review",
        None=>"Unavailable",
    };
    let _=write!(out,r#"<section class="card model-setup-card"><h2>Agent context / memory</h2><p>Saved preference: {}.</p><p>Review the exact selected profile identity, personality, persistent Memory and User notes, and candidate skill names (metadata only; body and eligibility are not verified). Unchanged reviewed data can then accompany normal Agent Send at the reviewed local model. Changes require another explicit review; no hidden history or new tools, skill bodies, memory writes, or background model requests. History and aggregate counts still need separate approval. The endpoint may relay requests and the saved answer may echo reviewed data. Save and restart required; reviewed slower timing may also need renewed review.</p>"#,escape(label));
    if mode==Some(ConversationMode::AgentDefault)&&status.is_some(){
        let _=write!(out,r#"<form action="/native/settings/model/profile-context-review" method="post"><input type="hidden" name="profile_context_intent" value="{}"><button name="action" value="enable" type="submit">{}</button>"#,escape(id),if status==Some(ProfileContextPolicyStatus::Absent){"Review profile context"}else{"Review current profile context again"});
        if status!=Some(ProfileContextPolicyStatus::Absent){out.push_str(r#"<button name="action" value="clear" type="submit">Review clearing profile context</button>"#);}
        out.push_str("</form>");
    }else{out.push_str("<p>Select a reviewed Agent default before reviewing or clearing profile context.</p>");}
    out.push_str("</section>");
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReviewForm{profile_context_intent:String,action:String}
pub(super) async fn review(State(state):State<HttpServerState>,Form(form):Form<ReviewForm>)->Response{
    if !available(&state){return absent();}
    let _review=match crate::native_mode_admission::reserve_non_skill_dispatch(&state){Ok(lease)=>lease,Err(response)=>return response};
    if !token_ok(&form.profile_context_intent)||!crate::native_mode_admission::utc_idle(&state)
        ||!crate::native_reviewed_agent_web::ordinary_allowed(&state)||!crate::native_reviewed_agent_web::no_pending_memory_receipt(&state)
        ||local_model_setup::conversation_mode_status(&state.nero_home)!=Some(ConversationMode::AgentDefault){return conflict();}
    let enable=match form.action.as_str(){"enable"=>true,"clear"=>false,_=>return conflict()};
    let Ok(mut flow)=state.native_model_setup.lock()else{return conflict();};
    if !flow.accepts(&form.profile_context_intent,&state,false){return conflict();}
    let Some(pending)=flow.pending.take()else{return conflict();};
    if pending.selected.is_some(){return conflict();}
    let reviewed=match if enable{ProfileContextPolicyReview::prepare_enable(state.nero_home.clone())}else{ProfileContextPolicyReview::prepare_clear(state.nero_home.clone())}{
        Ok(r)=>r,Err(_)=>return conflict(),
    };
    if pending.expires<=Instant::now()||Scope::current(&state).is_none_or(|s|s!=pending.scope)||!reviewed.still_current(){return conflict();}
    let id=uuid::Uuid::new_v4().to_string();
    let mut content=format!(r#"<section class="card model-setup-card"><h2>{}</h2><dl><dt>Model route</dt><dd>{}</dd><dt>Destination</dt><dd>{}</dd></dl>"#,
        if enable{"Review exact Agent profile context"}else{"Review clearing Agent profile context"},escape(reviewed.route()),escape(reviewed.destination()));
    if let Some(prompt)=reviewed.prompt(){
        let _=write!(content,r#"<p>Approval saves a policy for this exact unchanged profile material. Future normal Agent Send may include it with your question; a changed source requires review again. The local model may relay the data and echo it in a saved answer. No skill body, command, file, memory write, automatic history or other tool permission is granted. History and aggregate counts still require separate approval.</p><h3>Complete reviewed profile context</h3><div class="agent-skill-literal" tabindex="0" aria-label="Exact profile context">{}</div>"#,escape(prompt));
    }else{content.push_str("<p>Clear the stored profile context permission. Future normal Send will not automatically include that material. The source notes, identity and skills remain unchanged. This does not change history, model or tool permissions.</p>");}
    let _=write!(content,r#"<p>Nothing has been sent. A restart is required after save. The reviewed slower timing setting may require another explicit review.</p><form method="post" action="/native/settings/model/profile-context-save"><input type="hidden" name="profile_context_save_token" value="{}"><button type="submit">Save reviewed profile context preference</button></form><p><a href="/native/settings/model?section=memory">Cancel</a></p></section>"#,escape(&id));
    flow.pending=Some(Pending{id:id.clone(),expires:pending.expires,scope:pending.scope,phase:Phase::ProfileContextSave(reviewed),selected:None});
    drop(flow);
    let response=frame_in(&state,&content,SettingsCategory::Memory);
    let Ok(mut flow)=state.native_model_setup.lock()else{return conflict();};
    if !accepts(&flow,&state,&id){
        if flow.pending.as_ref().is_some_and(|p|p.id==id){flow.pending=None;}
        return conflict();
    }
    response
}
fn accepts(flow:&Flow,state:&HttpServerState,id:&str)->bool{
    flow.pending.as_ref().is_some_and(|p|p.id==id&&p.expires>Instant::now()&&flow.selected_db.as_ref()==Some(&p.scope.db)
        &&p.selected.is_none()&&Scope::current(state).is_some_and(|s|s==p.scope)
        &&matches!(&p.phase,Phase::ProfileContextSave(r) if r.still_current())&&p.expires>Instant::now())
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SaveForm{profile_context_save_token:String}
pub(super) async fn save(State(state):State<HttpServerState>,Form(form):Form<SaveForm>)->Response{
    if !available(&state){return absent();}
    if !token_ok(&form.profile_context_save_token){return conflict();}
    let _admission=match crate::native_mode_admission::lock(&state){Ok(g)=>g,Err(response)=>return response};
    if !crate::native_mode_admission::utc_idle(&state)||!crate::native_reviewed_agent_web::ordinary_allowed(&state)
        ||!crate::native_reviewed_agent_web::no_pending_memory_receipt(&state){return conflict();}
    let Ok(mut flow)=state.native_model_setup.lock()else{return conflict();};
    if !accepts(&flow,&state,&form.profile_context_save_token){return conflict();}
    let Some(pending)=flow.pending.take()else{return conflict();};
    let Phase::ProfileContextSave(reviewed)=pending.phase else{return conflict();};
    let Ok((mut conn,identity))=open_existing_http_db(&state.nero_home,true)else{return conflict();};
    if identity!=pending.scope.db{return conflict();}
    let Ok(tx)=conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)else{return conflict();};
    let idle=match tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='nero_native_turn_claims')",[],|r|r.get::<_,bool>(0)){
        Ok(false)=>true,Ok(true)=>matches!(tx.query_row("SELECT EXISTS(SELECT 1 FROM nero_native_turn_claims WHERE expires_at>?1)",[chrono::Utc::now().timestamp()],|r|r.get::<_,bool>(0)),Ok(false)),Err(_)=>false};
    if !idle||!crate::native_mode_admission::non_skill_dispatch_idle(&state){return conflict();}
    // Final config guard is non-DB; the writer reservation already excludes
    // cooperative cross-process claims. Check physical identity, loaded
    // config stamp and exact expiry again after file staging/fsync.
    let current=||before_owner_expiry(pending.expires,||identity.physical_still_current(&state.nero_home)
        &&profile_stamp(&state.nero_home).is_ok_and(|p|p==pending.scope.profile)
        &&!state.native_skill_receipts.blocked()&&crate::native_mode_admission::non_skill_dispatch_idle(&state),Instant::now);
    if !current()||!reviewed.still_current(){return conflict();}
    state.model_restart_latch.store(true,std::sync::atomic::Ordering::Release);
    let outcome=reviewed.save(current);
    drop(tx);drop(conn);drop(flow);
    state.shutdown_native_utc();state.native_approvals.cancel_all();native_web::clear_panels(&state);
    match outcome{
        ProfilePolicySaveOutcome::SavedCurrent=>frame_in(&state,r#"<section class="card model-setup-card"><h2>Agent context preference saved</h2><p>No model request occurred. Restart the local Nero server before sending; refresh alone does not reload settings. Previously reviewed slower timing may need separate review.</p><p><a href="/native/settings/model?section=memory">Return to Settings</a></p></section>"#,SettingsCategory::Memory),
        ProfilePolicySaveOutcome::SavedNeedsReview=> (StatusCode::CONFLICT,"Profile policy saved, but the current sources need another review. Restart and inspect Settings before sending. No model request occurred.").into_response(),
        ProfilePolicySaveOutcome::PublicationUncertain=> (StatusCode::CONFLICT,"Profile policy publication is uncertain. Inspect Settings and restart before sending. Do not retry blindly. No model request occurred.").into_response(),
        ProfilePolicySaveOutcome::Refused=> (StatusCode::CONFLICT,"Profile policy change was refused. Restart and review Settings before sending. No model request occurred.").into_response(),
    }
}

// The displayed Settings token can expire while identity/config checks run.
// The source recapture is already complete when this final owner guard runs.
fn before_owner_expiry(expires:Instant,checks:impl FnOnce()->bool,now:impl Fn()->Instant)->bool{
    expires>now()&&checks()&&expires>now()
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn profile_policy_final_owner_expiry_checked_after_identity_checks(){
        use std::cell::Cell;
        let deadline=Instant::now()+std::time::Duration::from_secs(1);
        let clock=Cell::new(deadline-std::time::Duration::from_millis(1));
        assert!(!before_owner_expiry(deadline,||{clock.set(deadline);true},||clock.get()));
    }
}
