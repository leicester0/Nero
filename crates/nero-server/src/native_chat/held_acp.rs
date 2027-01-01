//! Held trusted-host adapter. No CLI, listener, external engine registration
//! or default mode change. The caller must deliberately select a private
//! profile and a workspace and disclose question-only local ChatOnly behavior.
//! No history replay, filesystem content, context, credentials, tools or model
//! authority beyond the already reviewed keyless local destination. A prompt
//! may have reached the model even if cancellation/commit is unconfirmed.
use super::*;
use nero_acp::held_v1::{HeldBackendError,HeldChatBackend,HeldPromptControl,HeldPromptOutcome,HeldV1Runner};
use nero_agent::session_scope::{append_claimed_http_agent_result_with_commit_gate,create_http_session_guarded};
use nero_config::local_model_setup::{conversation_mode_status,ConversationMode};
use nero_core::Message;
use std::os::unix::fs::MetadataExt;

const MAX_SESSIONS:usize=16;
const MAX_REPLY:usize=16*1024;
fn unavailable()->HeldBackendError{HeldBackendError::Unavailable}
fn conflict()->HeldBackendError{HeldBackendError::Conflict}

#[derive(PartialEq,Eq)]
struct WorkspaceIdentity(Vec<(u64,u64)>);
fn workspace_identity(path:&Path)->Option<WorkspaceIdentity>{
    if !path.is_absolute()||path.components().collect::<PathBuf>().as_os_str()!=path.as_os_str()
        ||path.components().any(|part|matches!(part,std::path::Component::ParentDir|std::path::Component::CurDir)){return None;}
    let mut identities=Vec::new();
    for directory in path.ancestors(){
        let meta=std::fs::symlink_metadata(directory).ok()?;
        if !meta.file_type().is_dir()||meta.file_type().is_symlink(){return None;}
        if directory==path&&(meta.uid()!=unsafe{libc::geteuid()}||meta.mode()&0o022!=0){return None;}
        identities.push((meta.dev(),meta.ino()));
    }
    Some(WorkspaceIdentity(identities))
}
fn selected_local(config:&GatewayConfig)->Option<TextProvider<'_>>{
    if config.native_reviewed_agent||config.native_conversation_default.as_ref().is_none_or(|p|
        p.choice!=nero_config::config::ConversationChoice::ChatOnly){return None;}
    let mut candidate=config.clone();candidate.native_reviewed_agent=true;
    let reviewed=nero_config::reviewed_local::reviewed_local_destination(&candidate)?;
    let selected=provider(config)?;
    if selected.stream||selected.key_spec.is_some()||selected.route!=reviewed.route
        ||selected.model!=reviewed.model||selected.url.as_str()!=reviewed.endpoint{return None;}
    Some(selected)
}

/// One connection-owned host. Constructor is not registered in production;
/// the returned runner retains only its own newly created external sessions.
pub struct HeldLocalChat {
    home:PathBuf,
    config:GatewayConfig,
    stamp:ProfileStamp,
    config_proof:[u8;32],
    identity:SessionDbIdentity,
    workspace:PathBuf,
    workspace_proof:WorkspaceIdentity,
    sessions:Mutex<HashMap<String,[u8;32]>>,
}
impl HeldLocalChat {
    pub fn open(home:PathBuf,workspace:PathBuf)->Result<HeldV1Runner<Self>,HeldBackendError>{
        let workspace_proof=workspace_identity(&workspace).ok_or_else(unavailable)?;
        let workspace_text=workspace.to_str().ok_or_else(unavailable)?.to_owned();
        let (_,identity)=open_existing_http_db(&home,false).map_err(|_|unavailable())?;
        let stamp=profile_stamp(&home).map_err(|_|unavailable())?;
        // Read only selected private config, not .env bytes or ambient env.
        let raw=nero_config::private_file::read_private_state_file(&home.join("config.yaml"),2*1024*1024)
            .map_err(|_|unavailable())?.ok_or_else(unavailable)?;
        let config:GatewayConfig=serde_yaml::from_slice(&raw).map_err(|_|unavailable())?;
        nero_config::validate_config(&config).map_err(|_|unavailable())?;
        selected_local(&config).ok_or_else(unavailable)?;
        let config_proof=nero_config::private_file::selected_context_config_fingerprint(&home,&config).ok_or_else(unavailable)?;
        let host=Self{home,config,stamp,config_proof,identity,workspace,workspace_proof,sessions:Mutex::new(HashMap::new())};
        if !host.current_non_db(){return Err(conflict());}
        HeldV1Runner::new(Arc::new(host),workspace_text).map_err(|_|unavailable())
    }
    fn current_non_db(&self)->bool{
        self.identity.physical_still_current(&self.home)
            &&workspace_identity(&self.workspace).as_ref()==Some(&self.workspace_proof)
            &&profile_stamp(&self.home).is_ok_and(|s|s==self.stamp)
            &&conversation_mode_status(&self.home)==Some(ConversationMode::ChatOnly)
            &&nero_config::private_file::selected_context_config_fingerprint(&self.home,&self.config)==Some(self.config_proof)
            &&profile_stamp(&self.home).is_ok_and(|s|s==self.stamp)
            &&self.identity.physical_still_current(&self.home)
            &&workspace_identity(&self.workspace).as_ref()==Some(&self.workspace_proof)
    }
    fn snapshot(&self,session:&str)->Result<HttpSessionSnapshot,HeldBackendError>{
        let revision=self.sessions.lock().map_err(|_|conflict())?.get(session).copied().ok_or_else(conflict)?;
        let snap=snapshot_http_session(&self.home,session).map_err(|_|conflict())?;
        if snap.identity!=self.identity||snap.revision!=revision||!self.current_non_db(){return Err(conflict());}
        Ok(snap)
    }
}
async fn strict_text(provider:&TextProvider<'_>,question:&str)->Result<String,HeldBackendError>{
    let client=reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(8)).timeout(Duration::from_secs(40))
        .build().map_err(|_|unavailable())?;
    let mut body=json!({"model":provider.model,"messages":[{"role":"user","content":question}],
        "stream":false,"max_tokens":provider.max_tokens});
    if let Some(temp)=provider.temperature{body["temperature"]=json!(temp);}
    let response=client.post(provider.url.clone()).json(&body).send().await.map_err(|_|unavailable())?;
    if !response.status().is_success()||response.content_length().is_some_and(|n|n>MAX_RESPONSE_BYTES as u64)
        ||response.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v|v.to_str().ok())
            .and_then(|v|v.split(';').next()).map(str::trim)!=Some("application/json"){return Err(unavailable());}
    let mut data=Vec::new();let mut stream=response.bytes_stream();
    while let Some(chunk)=stream.next().await{
        let chunk=chunk.map_err(|_|unavailable())?;
        if data.len().saturating_add(chunk.len())>MAX_RESPONSE_BYTES{return Err(unavailable());}
        data.extend_from_slice(&chunk);
    }
    let UniqueJson(value)=serde_json::from_slice(&data).map_err(|_|unavailable())?;
    if value.get("model").and_then(Value::as_str)!=Some(provider.model.as_str())
        ||value.get("error").is_some_and(|v|!v.is_null()){return Err(unavailable());}
    let choice=value.get("choices").and_then(Value::as_array).filter(|a|a.len()==1).and_then(|a|a.first()).ok_or_else(unavailable)?;
    let message=choice.get("message").and_then(Value::as_object).ok_or_else(unavailable)?;
    if choice.get("index").and_then(Value::as_u64)!=Some(0)||choice.get("finish_reason").and_then(Value::as_str)!=Some("stop")
        ||message.get("role").and_then(Value::as_str)!=Some("assistant")
        ||!message.keys().all(|k|matches!(k.as_str(),"role"|"content"|"tool_calls"|"function_call"))
        ||message.get("function_call").is_some_and(|v|!v.is_null())
        ||message.get("tool_calls").is_some_and(|v|!v.is_null()&&!v.as_array().is_some_and(Vec::is_empty)){return Err(unavailable());}
    message.get("content").and_then(Value::as_str).filter(|s|valid_text(s,MAX_REPLY)).map(str::to_owned).ok_or_else(unavailable)
}
#[async_trait::async_trait]
impl HeldChatBackend for HeldLocalChat {
    async fn create_session(&self,selected_workspace:&str)->Result<String,HeldBackendError>{
        if self.workspace.to_str()!=Some(selected_workspace)||!self.current_non_db(){return Err(conflict());}
        let mut sessions=self.sessions.lock().map_err(|_|conflict())?;
        if sessions.len()>=MAX_SESSIONS{return Err(conflict());}
        let id=uuid::Uuid::new_v4().to_string();
        let configured=selected_local(&self.config).ok_or_else(unavailable)?;
        create_http_session_guarded(&self.home,&id,"Local ACP conversation",Some(&configured.route),&self.identity,&||self.current_non_db())
            .map_err(|_|conflict())?;
        let snap=snapshot_http_session(&self.home,&id).map_err(|_|conflict())?;
        if snap.identity!=self.identity||!snap.messages.is_empty()||!self.current_non_db(){return Err(conflict());}
        sessions.insert(id.clone(),snap.revision);Ok(id)
    }
    async fn prompt(&self,session:&str,text:String,control:HeldPromptControl)->Result<HeldPromptOutcome,HeldBackendError>{
        if !valid_text(&text,MAX_PROMPT_BYTES){return Err(unavailable());}
        if !control.may_publish(){return Ok(HeldPromptOutcome::CancelledBeforeCommit);}
        let snap=self.snapshot(session)?;
        let configured=selected_local(&self.config).ok_or_else(unavailable)?;
        // Tickets here are internal, never browser tokens or external IDs.
        let owner=Arc::new(self.config.clone());
        let ticket=Ticket{home:self.home.clone(),profile:self.stamp.clone(),identity:self.identity.clone(),revision:snap.revision,
            owner:Arc::downgrade(&owner),session:session.into(),expires:Instant::now()+Duration::from_secs(80)};
        let claim=Claim::acquire(&ticket).map_err(|_|conflict())?;
        let check=||self.current_non_db()&&control.may_publish();
        if self.snapshot(session)?.revision!=snap.revision||claim.still_owned().is_err()||!check(){return Err(conflict());}
        let answer=tokio::select!{biased;
            _=async{while control.may_publish(){tokio::time::sleep(Duration::from_millis(20)).await;}}=>return Ok(HeldPromptOutcome::CancelledBeforeCommit),
            result=strict_text(&configured,&text)=>result?,
        };
        if !control.may_publish(){return Ok(HeldPromptOutcome::CancelledBeforeCommit);}
        if claim.still_owned().is_err()||self.snapshot(session)?.revision!=snap.revision||!check(){return Err(conflict());}
        // Under the exact DB writer, stage only these two visible rows. The
        // gate serializes the final commit with sticky cancel, and rechecks
        // the absolute clock after every source/DB verification. A commit
        // that crosses the deadline is uncertain, not rolled back/retried.
        let publication=std::cell::Cell::new(None);
        let gate=|commit:&mut dyn FnMut()->Result<(),ScopeError>|{
            if !self.current_non_db(){return Err(ScopeError::Conflict);}
            control.with_publication(||{
                commit()?;
                publication.set(Some(tokio::time::Instant::now()));
                Ok(())
            }).ok_or(ScopeError::Conflict)?
        };
        let receipt=append_claimed_http_agent_result_with_commit_gate(&self.home,session,&snap,&text,
            &[Message::user(&text),Message::assistant(&answer)],&configured.route,&claim.claim_id,&check,&gate)
            .map_err(|_|conflict())?;
        let published_at=publication.get().ok_or_else(conflict)?;
        let latest=snapshot_http_session(&self.home,session).map_err(|_|conflict())?;
        if !receipt.matches_snapshot(session,&latest)||!self.current_non_db(){return Err(conflict());}
        self.sessions.lock().map_err(|_|conflict())?.insert(session.into(),latest.revision);
        drop(claim);
        Ok(HeldPromptOutcome::Committed{answer,published_at})
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    use axum::{extract::State,routing::post,Json,Router};
    use nero_agent::session_scope::{initialize_http_db,create_http_session};
    use nero_config::local_model_setup::{review_conversation_default,save,ConversationChoice};
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{AsyncBufReadExt,AsyncWriteExt,BufReader};
    #[derive(Clone,Default)]
    struct Model{requests:Arc<Mutex<Vec<Value>>>,arrived:Arc<tokio::sync::Notify>,release_cancel:Arc<tokio::sync::Notify>,release_stale:Arc<tokio::sync::Notify>}
    async fn model(State(state):State<Model>,Json(body):Json<Value>)->Json<Value>{
        let question=body["messages"][0]["content"].as_str().unwrap_or("").to_owned();
        state.requests.lock().unwrap().push(body);
        if question=="Cancel fixture"||question=="Stale fixture"{
            state.arrived.notify_one();
            if question=="Cancel fixture"{state.release_cancel.notified().await;}else{state.release_stale.notified().await;}
        }
        let name=if question=="Wrong model fixture"{"wrong"}else{"fixture-model"};
        Json(json!({"model":name,"choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"Verified fixture reply"}}]}))
    }
    async fn send(w:&mut (impl tokio::io::AsyncWrite+Unpin),id:u64,method:&str,params:Value){
        let mut bytes=serde_json::to_vec(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})).unwrap();
        bytes.push(b'\n');w.write_all(&bytes).await.unwrap();
    }
    async fn frame(r:&mut (impl tokio::io::AsyncBufRead+Unpin))->Value{
        let mut line=String::new();let n=tokio::time::timeout(Duration::from_secs(10),r.read_line(&mut line)).await.unwrap().unwrap();
        assert!(n>0);serde_json::from_str(&line).unwrap()
    }
    fn prompt(session:&str,text:&str)->Value{json!({"sessionId":session,"prompt":[{"type":"text","text":text}]})}
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn held_acp_actual_local_chat_protocol_claim_and_durable_receipt(){
        let temp=tempfile::tempdir().unwrap();let root=temp.path().canonicalize().unwrap();
        // This held adapter intentionally uses strict private state reads,
        // which require BOTH the selected profile and its parent to be 0700.
        // tempfile's default DirBuilder inherits umask (not guaranteed 0700).
        std::fs::set_permissions(&root,std::fs::Permissions::from_mode(0o700)).unwrap();
        let home=root.join("profile");let workspace=root.join("workspace");
        for path in [&home,&workspace]{std::fs::create_dir(path).unwrap();std::fs::set_permissions(path,std::fs::Permissions::from_mode(0o700)).unwrap();}
        initialize_http_db(&home).unwrap();create_http_session(&home,"foreign","Foreign",None).unwrap();
        let state=Model::default();let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port=listener.local_addr().unwrap().port();let app=Router::new().route("/v1/chat/completions",post(model)).with_state(state.clone());
        let server=tokio::spawn(async move{axum::serve(listener,app).await.unwrap();});
        let mut config=GatewayConfig::default();config.model=Some("fixture:fixture-model".into());
        config.llm_providers.insert("fixture".into(),nero_config::LlmProviderConfig{base_url:Some(format!("http://127.0.0.1:{port}/v1")),..Default::default()});
        nero_config::private_file::write_private_file(&home.join("config.yaml"),serde_yaml::to_string(&config).unwrap().as_bytes()).unwrap();
        assert!(HeldLocalChat::open(home.clone(),workspace.clone()).is_err()); // no legacy implicit mode
        save(&home,review_conversation_default(&home,ConversationChoice::ChatOnly).unwrap()).unwrap();
        assert_eq!(conversation_mode_status(&home),Some(ConversationMode::ChatOnly));
        let raw=nero_config::private_file::read_private_state_file(&home.join("config.yaml"),2*1024*1024)
            .expect("fixture private selected state").expect("fixture config exists");
        let loaded:GatewayConfig=serde_yaml::from_slice(&raw).expect("fixture selected config");
        assert!(selected_local(&loaded).is_some(),"fixture exact local destination");
        assert!(nero_config::private_file::selected_context_config_fingerprint(&home,&loaded).is_some(),"fixture exact config fingerprint");
        // Prove the production parent permission boundary remains enforced.
        std::fs::set_permissions(&root,std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(HeldLocalChat::open(home.clone(),workspace.clone()).is_err());
        std::fs::set_permissions(&root,std::fs::Permissions::from_mode(0o700)).unwrap();
        let runner=HeldLocalChat::open(home.clone(),workspace.clone()).unwrap_or_else(|_|panic!("selected ChatOnly fixture refused"));
        assert_eq!(state.requests.lock().unwrap().len(),0);
        let (client,host)=tokio::io::duplex(65536);let (hr,hw)=tokio::io::split(host);
        let task=tokio::spawn(async move{runner.run_on(hr,hw).await});
        let (r,mut w)=tokio::io::split(client);let mut r=BufReader::new(r);
        send(&mut w,1,"initialize",json!({"protocolVersion":1})).await;
        assert_eq!(frame(&mut r).await["result"]["protocolVersion"],1);
        send(&mut w,2,"session/new",json!({"cwd":workspace.to_str().unwrap(),"mcpServers":[]})).await;
        let id=frame(&mut r).await["result"]["sessionId"].as_str().unwrap().to_owned();
        assert_ne!(id,"foreign");assert_eq!(state.requests.lock().unwrap().len(),0);
        send(&mut w,3,"session/prompt",prompt("foreign","Foreign fixture")).await;
        assert!(frame(&mut r).await.get("error").is_some());
        send(&mut w,4,"session/prompt",prompt(&id,"First fixture")).await;
        let update=frame(&mut r).await;assert_eq!(update["method"],"session/update");
        assert_eq!(update["params"]["update"]["content"]["text"],"Verified fixture reply");
        assert_eq!(frame(&mut r).await["result"]["stopReason"],"end_turn");
        let first=snapshot_http_session(&home,&id).unwrap();assert_eq!(first.messages.len(),2);
        assert_eq!(first.messages[0].content.as_deref(),Some("First fixture"));
        assert_eq!(first.messages[1].content.as_deref(),Some("Verified fixture reply"));
        send(&mut w,5,"session/prompt",prompt(&id,"Second fixture")).await;
        assert_eq!(frame(&mut r).await["method"],"session/update");assert_eq!(frame(&mut r).await["result"]["stopReason"],"end_turn");
        let second=snapshot_http_session(&home,&id).unwrap();assert_eq!(second.messages.len(),4);
        assert_eq!(second.messages[0].id,first.messages[0].id);
        {let requests=state.requests.lock().unwrap();assert_eq!(requests.len(),2);
        assert_eq!(requests[1]["messages"],json!([{"role":"user","content":"Second fixture"}]));
        assert!(requests.iter().all(|b|b.get("tools").is_none()&&b.get("functions").is_none()&&b["stream"]==false));}
        send(&mut w,6,"session/prompt",prompt(&id,"Wrong model fixture")).await;
        assert!(frame(&mut r).await.get("error").is_some());assert_eq!(snapshot_http_session(&home,&id).unwrap().revision,second.revision);
        send(&mut w,7,"session/prompt",prompt(&id,"Cancel fixture")).await;
        tokio::time::timeout(Duration::from_secs(5),state.arrived.notified()).await.unwrap();
        let (conn,_)=open_existing_http_db(&home,false).unwrap();
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM nero_native_turn_claims",[],|r|r.get::<_,i64>(0)).unwrap(),1);drop(conn);
        w.write_all(format!("{}\n",json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":id}})).as_bytes()).await.unwrap();
        let cancelled=frame(&mut r).await;assert_eq!(cancelled["result"]["stopReason"],"cancelled");
        state.release_cancel.notify_one();
        assert_eq!(snapshot_http_session(&home,&id).unwrap().revision,second.revision);
        // Independent fixture gates prevent any cancelled request from
        // releasing the stale response. Exact config inode is deterministic.
        send(&mut w,8,"session/prompt",prompt(&id,"Stale fixture")).await;
        tokio::time::timeout(Duration::from_secs(5),state.arrived.notified()).await.unwrap();
        let raw=std::fs::read(home.join("config.yaml")).unwrap();
        // Same bytes, new physical identity: no silent profile reuse.
        let replacement=home.join("replacement");std::fs::write(&replacement,&raw).unwrap();
        std::fs::set_permissions(&replacement,std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::rename(&replacement,home.join("config.yaml")).unwrap();
        state.release_stale.notify_one();
        assert!(frame(&mut r).await.get("error").is_some());
        assert_eq!(snapshot_http_session(&home,&id).unwrap().revision,second.revision);
        send(&mut w,9,"session/prompt",prompt(&id,"Fresh fixture")).await;
        assert!(frame(&mut r).await.get("error").is_some());
        assert_eq!(state.requests.lock().unwrap().len(),5);
        assert!(snapshot_http_session(&home,"foreign").unwrap().messages.is_empty());
        let (conn,_)=open_existing_http_db(&home,false).unwrap();
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM nero_native_turn_claims",[],|r|r.get::<_,i64>(0)).unwrap(),0);drop(conn);
        w.shutdown().await.unwrap();assert!(tokio::time::timeout(Duration::from_secs(5),task).await.unwrap().unwrap().is_ok());
        server.abort();
    }
}
