//! Held ACP v1 newline JSON-RPC runner. This is NOT connected to the existing
//! placeholder handler, CLI, native surfaces or an external client.
//! A trusted backend must own exact selected scope/claim and durable commit.
//! Runner exposes only a completed literal text turn, not tool permission,
//! auth, context discovery, ambient config, session reload or streaming.

use serde::{Deserialize,Deserializer};
use serde_json::{json,Value};
use std::{collections::HashSet,path::Path,sync::{Arc,Mutex},time::Duration};
use tokio::{io::{AsyncBufReadExt,AsyncRead,AsyncWrite,AsyncWriteExt,BufReader},task::{AbortHandle,JoinError,JoinSet},sync::Notify,time::Instant};

const MAX_FRAME:usize=64*1024;
const MAX_PROMPT:usize=8*1024;
const MAX_REPLY:usize=16*1024;
const MAX_SESSIONS:usize=16;
const MAX_IDS:usize=1024;
const MAX_FRAMES:usize=4096;
const WORKER_LIMIT:Duration=Duration::from_secs(80);
const CANCEL_GRACE:Duration=Duration::from_secs(2);
const WRITE_LIMIT:Duration=Duration::from_secs(3);

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum HeldBackendError { Unavailable, Conflict }
/// Committed is a trusted backend assertion, not a model/client field.
/// An actual backend must obtain its durable receipt first. Cancellation
/// may be reported only when backend knows the turn did not commit.
pub enum HeldPromptOutcome {
    /// Capture the actual durable publication receipt/time immediately after
    /// commit, not when a delayed reply is eventually delivered. If the
    /// exact time is uncertain, return Conflict, not a success claim.
    Committed{answer:String,published_at:Instant},
    CancelledBeforeCommit,
}
/// Exact monotonic deadline and sticky revocation shared with the owned
/// worker. No reliance on the decoder/writer being polled in time.
#[derive(Clone)]
pub struct HeldPromptControl(Arc<PromptControl>);
struct PromptControl{
    started:Instant,
    deadline:Instant,
    cancelled_at:Mutex<Option<Instant>>,
    changed:Notify,
}
impl HeldPromptControl{
    fn new(started:Instant,limit:Duration)->Self{
        Self(Arc::new(PromptControl{started,deadline:started+limit,cancelled_at:Mutex::new(None),changed:Notify::new()}))
    }
    pub fn deadline(&self)->Instant{self.0.deadline}
    fn may_publish_with_clock(&self,now:impl FnOnce()->Instant)->bool{
        self.0.cancelled_at.lock().is_ok_and(|cancelled|cancelled.is_none()&&now()<self.0.deadline)
    }
    /// Actual backend MUST invoke inside its final trusted publication
    /// guard, immediately before commit after all other checks; also prior
    /// to model dispatch. A false result prohibits any new side effect.
    pub fn may_publish(&self)->bool{
        self.may_publish_with_clock(Instant::now)
    }
    /// Serialize only the actual bounded synchronous commit with cancellation.
    /// The backend must complete all source/DB checks BEFORE entering this
    /// closure; never hold this lock during IO except the final SQLite commit.
    /// If commit crosses the deadline, the runner rejects the receipt as
    /// uncertain. No cancellation can retroactively undo a published commit.
    pub fn with_publication<T>(&self,commit:impl FnOnce()->T)->Option<T>{
        let cancelled=self.0.cancelled_at.lock().ok()?;
        if cancelled.is_some()||Instant::now()>=self.0.deadline{return None;}
        let result=commit();drop(cancelled);Some(result)
    }
    pub fn is_cancelled(&self)->bool{!self.may_publish()}
    fn request_cancel(&self){
        if let Ok(mut cancelled)=self.0.cancelled_at.lock(){
            if cancelled.is_none(){*cancelled=Some(Instant::now());}
        }
        self.0.changed.notify_one();
    }
    fn cancellation_time(&self)->Option<Instant>{
        self.0.cancelled_at.lock().map_or(Some(Instant::now()),|v|*v)
    }
    /// Conservatively refuse success if the trusted backend's durable
    /// publication time is not known to precede cancellation AND deadline.
    /// This cannot undo a publication which already happened.
    fn accepts_publication(&self,published_at:Instant)->bool{
        self.0.cancelled_at.lock().is_ok_and(|cancelled|published_at>=self.0.started
            &&published_at<self.0.deadline&&published_at<=Instant::now()
            &&cancelled.is_none_or(|at|published_at<at))
    }
}
/// Trusted owner-local backend. No generic agent invocation. Implementations
/// must own exact profile/session/transport/claim and commit guards, using
/// control.deadline and control.may_publish at dispatch and immediately before
/// actual publication under their own serialized trusted commit guard.
/// Return known committed receipt/time or definite precommit cancellation,
/// never assume an interrupted or uncertain publication did not commit.
/// Futures must not spawn detached work or block indefinitely; a runner
/// watchdog independently revokes/aborts even when stdout is backpressured.
/// The synthetic tests are not a real model engine.
#[async_trait::async_trait]
pub trait HeldChatBackend:Send+Sync+'static {
    async fn create_session(&self,selected_workspace:&str)->Result<String,HeldBackendError>;
    async fn prompt(&self,session:&str,text:String,control:HeldPromptControl)
        ->Result<HeldPromptOutcome,HeldBackendError>;
}

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum HeldRunError { InvalidWorkspace,Input,FrameLimit,Write }
impl std::fmt::Display for HeldRunError{
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{
        f.write_str(match self{
            Self::InvalidWorkspace=>"Selected ACP workspace is unavailable.",
            Self::Input=>"ACP input unavailable.",
            Self::FrameLimit=>"ACP input limit reached.",
            Self::Write=>"ACP output unavailable.",
        })
    }
}
impl std::error::Error for HeldRunError{}

/// Reject duplicate JSON keys throughout the bounded frame; the first key
/// may not be hidden by a conflicting later name, id, params or content.
struct UniqueJson(Value);
impl<'de> Deserialize<'de> for UniqueJson {
    fn deserialize<D:Deserializer<'de>>(d:D)->Result<Self,D::Error>{
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value=UniqueJson;
            fn expecting(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{f.write_str("unambiguous JSON")}
            fn visit_bool<E:serde::de::Error>(self,v:bool)->Result<Self::Value,E>{Ok(UniqueJson(Value::Bool(v)))}
            fn visit_i64<E:serde::de::Error>(self,v:i64)->Result<Self::Value,E>{Ok(UniqueJson(Value::Number(v.into())))}
            fn visit_u64<E:serde::de::Error>(self,v:u64)->Result<Self::Value,E>{Ok(UniqueJson(Value::Number(v.into())))}
            fn visit_f64<E:serde::de::Error>(self,v:f64)->Result<Self::Value,E>{serde_json::Number::from_f64(v).map(|n|UniqueJson(Value::Number(n))).ok_or_else(||E::custom("invalid number"))}
            fn visit_str<E:serde::de::Error>(self,v:&str)->Result<Self::Value,E>{Ok(UniqueJson(Value::String(v.into())))}
            fn visit_string<E:serde::de::Error>(self,v:String)->Result<Self::Value,E>{Ok(UniqueJson(Value::String(v)))}
            fn visit_none<E:serde::de::Error>(self)->Result<Self::Value,E>{Ok(UniqueJson(Value::Null))}
            fn visit_unit<E:serde::de::Error>(self)->Result<Self::Value,E>{Ok(UniqueJson(Value::Null))}
            fn visit_seq<A:serde::de::SeqAccess<'de>>(self,mut a:A)->Result<Self::Value,A::Error>{
                let mut out=Vec::new();while let Some(UniqueJson(v))=a.next_element::<UniqueJson>()?{out.push(v);}
                Ok(UniqueJson(Value::Array(out)))
            }
            fn visit_map<A:serde::de::MapAccess<'de>>(self,mut a:A)->Result<Self::Value,A::Error>{
                let mut out=serde_json::Map::new();
                while let Some((k,UniqueJson(v)))=a.next_entry::<String,UniqueJson>()?{
                    if out.insert(k,v).is_some(){return Err(serde::de::Error::custom("duplicate key"));}
                }
                Ok(UniqueJson(Value::Object(out)))
            }
        }
        d.deserialize_any(Visitor)
    }
}
fn bounded_text(s:&str,limit:usize)->bool{
    !s.trim().is_empty()&&s.len()<=limit&&!s.chars().any(|c|c.is_control()&&!matches!(c,'\n'|'\r'|'\t'))
}
fn valid_id(id:&Value)->bool{
    id.as_i64().is_some()||id.as_u64().is_some()
        ||id.as_str().is_some_and(|s|!s.is_empty()&&s.len()<=128&&!s.chars().any(char::is_control))
}
fn valid_session(id:&str)->bool{
    !id.is_empty()&&id.len()<=128&&id.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'-'|b'_'))
}
struct Request { id:Option<Value>, method:String, params:Option<Value> }
fn decode(frame:&[u8])->Result<Request,(Value,i32,&'static str)>{
    let UniqueJson(value)=serde_json::from_slice(frame).map_err(|_|(Value::Null,-32700,"Invalid JSON frame."))?;
    let Some(object)=value.as_object()else{return Err((Value::Null,-32600,"Invalid request."));};
    let id=object.get("id");
    let response_id=id.filter(|v|valid_id(v)).cloned().unwrap_or(Value::Null);
    if object.get("jsonrpc").and_then(Value::as_str)!=Some("2.0")
        ||id.is_some_and(|id|!valid_id(id))
        ||!object.keys().all(|k|matches!(k.as_str(),"jsonrpc"|"id"|"method"|"params")){
        return Err((response_id,-32600,"Invalid request."));
    }
    let Some(method)=object.get("method").and_then(Value::as_str).filter(|s|!s.is_empty()&&s.len()<=128&&!s.chars().any(char::is_control))else{
        return Err((response_id,-32600,"Invalid request."));
    };
    Ok(Request{id:id.cloned(),method:method.into(),params:object.get("params").cloned()})
}
fn success(id:Value,result:Value)->Value{json!({"jsonrpc":"2.0","id":id,"result":result})}
fn error(id:Value,code:i32,message:&'static str)->Value{json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})}
fn initialized(id:Value)->Value{
    success(id,json!({"protocolVersion":1,"agentInfo":{"name":"nero","version":env!("CARGO_PKG_VERSION")},
        "agentCapabilities":{"loadSession":false,"promptCapabilities":{"image":false,"audio":false,"embeddedContext":false}},"authMethods":[]}))
}
fn valid_initialize(params:Option<&Value>)->bool{
    params.and_then(Value::as_object).is_some_and(|p|p.get("protocolVersion").and_then(Value::as_u64)==Some(1)
        &&p.keys().all(|k|matches!(k.as_str(),"protocolVersion"|"clientCapabilities"|"clientInfo"|"_meta"))
        &&["clientCapabilities","clientInfo","_meta"].iter().all(|k|p.get(*k).is_none_or(Value::is_object)))
}
fn new_workspace<'a>(params:Option<&'a Value>,selected:&str)->Option<&'a str>{
    let p=params?.as_object()?;
    if !p.keys().all(|k|matches!(k.as_str(),"cwd"|"mcpServers"|"_meta"))
        ||p.get("_meta").is_some_and(|v|!v.is_object())
        ||!p.get("mcpServers")?.as_array()?.is_empty(){return None;}
    p.get("cwd")?.as_str().filter(|cwd|*cwd==selected)
}
fn session_only(params:Option<&Value>)->Option<&str>{
    let p=params?.as_object()?;
    if !p.keys().all(|k|matches!(k.as_str(),"sessionId"|"_meta"))
        ||p.get("_meta").is_some_and(|v|!v.is_object()){return None;}
    p.get("sessionId")?.as_str().filter(|s|valid_session(s))
}
fn prompt_params(params:Option<&Value>)->Option<(&str,String)>{
    let p=params?.as_object()?;
    if !p.keys().all(|k|matches!(k.as_str(),"sessionId"|"prompt"|"_meta"))
        ||p.get("_meta").is_some_and(|v|!v.is_object()){return None;}
    let session=p.get("sessionId")?.as_str().filter(|s|valid_session(s))?;
    let blocks=p.get("prompt")?.as_array()?;
    if blocks.is_empty()||blocks.len()>16{return None;}
    let mut text=String::new();
    for block in blocks{
        let block=block.as_object()?;
        if block.len()!=2||block.get("type")?.as_str()!=Some("text"){return None;}
        let part=block.get("text")?.as_str()?;
        if !bounded_text(part,MAX_PROMPT)||text.len().saturating_add(part.len()).saturating_add(usize::from(!text.is_empty()))>MAX_PROMPT{return None;}
        if !text.is_empty(){text.push('\n');}
        text.push_str(part);
    }
    bounded_text(&text,MAX_PROMPT).then_some((session,text))
}

/// Persistent incremental state survives being preempted by worker result.
/// fill_buf is cancel-safe; consume and append occur together without
/// yielding. Never allocate an unbounded line or discard a partial frame.
struct Frames<R>{ reader:BufReader<R>,pending:Vec<u8> }
impl<R:AsyncRead+Unpin> Frames<R>{
    fn new(reader:R)->Self{Self{reader:BufReader::with_capacity(4096,reader),pending:Vec::new()}}
    async fn next(&mut self)->Result<Option<Vec<u8>>,HeldRunError>{
        loop{
            let data=self.reader.fill_buf().await.map_err(|_|HeldRunError::Input)?;
            if data.is_empty(){return if self.pending.is_empty(){Ok(None)}else{Err(HeldRunError::Input)};}
            let newline=data.iter().position(|b|*b==b'\n');
            let take=newline.unwrap_or(data.len());
            if self.pending.len().saturating_add(take)>MAX_FRAME{return Err(HeldRunError::FrameLimit);}
            self.pending.extend_from_slice(&data[..take]);
            self.reader.consume(take+usize::from(newline.is_some()));
            if newline.is_some(){
                let mut frame=std::mem::take(&mut self.pending);
                if frame.last()==Some(&b'\r'){frame.pop();}
                return Ok(Some(frame));
            }
        }
    }
}

async fn write_frame<W:AsyncWrite+Unpin>(writer:&mut W,value:Value)->Result<(),HeldRunError>{
    let mut bytes=serde_json::to_vec(&value).map_err(|_|HeldRunError::Write)?;
    if bytes.len()>MAX_FRAME{return Err(HeldRunError::Write);}
    bytes.push(b'\n');
    tokio::time::timeout(WRITE_LIMIT,async{
        writer.write_all(&bytes).await?;writer.flush().await
    }).await.map_err(|_|HeldRunError::Write)?.map_err(|_|HeldRunError::Write)
}

type WorkerResult=Result<HeldPromptOutcome,HeldBackendError>;
struct Active{id:Value,session:String,control:HeldPromptControl,client_cancel:bool}
impl Drop for Active{
    fn drop(&mut self){self.control.request_cancel();}
}
enum Event{Frame(Result<Option<Vec<u8>>,HeldRunError>),Joined(Option<Result<WorkerResult,JoinError>>)}
/// Independently owned watchdog, not polled by the writer event loop.
/// Wake/revoke at exact deadline or an earlier client/exit cancellation,
/// then abort uncooperative async work after a fixed grace. The JoinSet
/// owns and joins worker and watchdog; arbitrary synchronous unbounded
/// backend work is explicitly unsupported by the trusted contract.
async fn watchdog(control:HeldPromptControl,abort:AbortHandle,grace:Duration){
    if control.cancellation_time().is_none(){
        tokio::select!{
            _=tokio::time::sleep_until(control.deadline())=>control.request_cancel(),
            _=control.0.changed.notified()=>(),
        }
    }
    control.request_cancel();
    let cancelled=control.cancellation_time().unwrap_or_else(Instant::now).min(control.deadline());
    tokio::time::sleep_until(cancelled+grace).await;
    abort.abort();
}
async fn publish_result<W:AsyncWrite+Unpin>(writer:&mut W,worker:Active,result:Option<Result<WorkerResult,JoinError>>)->Result<(),HeldRunError>{
    match result{
        Some(Ok(Ok(HeldPromptOutcome::Committed{answer,published_at})))
            if bounded_text(&answer,MAX_REPLY)&&worker.control.accepts_publication(published_at)=>{
            write_frame(writer,json!({"jsonrpc":"2.0","method":"session/update","params":{
                "sessionId":worker.session.as_str(),"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":answer}}}})).await?;
            write_frame(writer,success(worker.id.clone(),json!({"stopReason":"end_turn"}))).await
        },
        Some(Ok(Ok(HeldPromptOutcome::CancelledBeforeCommit))) if worker.client_cancel&&worker.control.is_cancelled()=>
            write_frame(writer,success(worker.id.clone(),json!({"stopReason":"cancelled"}))).await,
        _=>write_frame(writer,error(worker.id.clone(),-32000,"Selected prompt completion not confirmed.")).await,
    }
}
async fn stop_workers(workers:&mut JoinSet<WorkerResult>,watchdogs:&mut JoinSet<()>,active:&mut Option<Active>,grace:Duration){
    if let Some(a)=active.as_ref(){a.control.request_cancel();}
    if !workers.is_empty(){
        let _=tokio::time::timeout(grace,workers.join_next()).await;
        workers.shutdown().await;
    }
    watchdogs.shutdown().await;
    *active=None;
}
#[derive(Clone,Copy)]
struct WorkerLimits{whole:Duration,grace:Duration}
impl Default for WorkerLimits{
    fn default()->Self{Self{whole:WORKER_LIMIT,grace:CANCEL_GRACE}}
}

/// Held single connection. Workspace string is an inert equality check,
/// supplied by the trusted owner host. Physical validation and durable
/// session/claim admission belong to the backend. No discovery or IO here.
pub struct HeldV1Runner<B:HeldChatBackend>{backend:Arc<B>,workspace:String,limits:WorkerLimits}
impl<B:HeldChatBackend> HeldV1Runner<B>{
    pub fn new(backend:Arc<B>,selected_workspace:String)->Result<Self,HeldRunError>{
        let path=Path::new(&selected_workspace);
        // Lexical canonical shape only; trusted backend checks selected
        // physical identity without discovering client-supplied directories.
        if selected_workspace.len()>4096||selected_workspace.chars().any(char::is_control)
            ||!path.is_absolute()||path.components().any(|c|matches!(c,std::path::Component::ParentDir|std::path::Component::CurDir))
            ||path.components().collect::<std::path::PathBuf>().as_os_str()!=path.as_os_str(){
            return Err(HeldRunError::InvalidWorkspace);
        }
        Ok(Self{backend,workspace:selected_workspace,limits:WorkerLimits::default()})
    }
    pub async fn run_on<R:AsyncRead+Unpin,W:AsyncWrite+Unpin>(&self,reader:R,mut writer:W)->Result<(),HeldRunError>{
        let mut frames=Frames::new(reader);
        let mut opened=false;
        let mut sessions=HashSet::new();
        let mut ids=HashSet::new();
        let mut frame_count=0;
        let mut workers=JoinSet::new();
        let mut watchdogs=JoinSet::new();
        let mut active:Option<Active>=None;
        let outcome=async{
            loop{
                let event=if active.is_some(){
                    // A flood cannot starve collection of an actual ready
                    // worker. Independent watchdog still revokes while any
                    // bounded write or decode is in progress.
                    tokio::select!{
                        biased;
                        done=workers.join_next()=>Event::Joined(done),
                        frame=frames.next()=>Event::Frame(frame),
                    }
                }else{Event::Frame(frames.next().await)};
                match event{
                    Event::Joined(done)=>{
                        let worker=active.take().ok_or(HeldRunError::Input)?;
                        watchdogs.shutdown().await;
                        publish_result(&mut writer,worker,done).await?;
                    },
                    Event::Frame(frame)=>{
                        let Some(frame)=frame?else{return Ok(());};
                        frame_count+=1;if frame_count>MAX_FRAMES{return Err(HeldRunError::FrameLimit);}
                        let req=match decode(&frame){
                            Ok(r)=>r,
                            Err((id,code,msg))=>{
                                // Invalid envelope carrying an existing ID
                                // must not produce a second original reply.
                                let id=if id.is_null(){id}else if ids.contains(&id.to_string()){Value::Null}else{
                                    if ids.len()>=MAX_IDS{return Err(HeldRunError::FrameLimit);}
                                    ids.insert(id.to_string());id
                                };
                                write_frame(&mut writer,error(id,code,msg)).await?;continue;
                            },
                        };
                        // Only session/cancel is a recognized notification.
                        // No response to notifications, no side effect unless
                        // exact active selected connection+session. ACP v1
                        // cancel has no prompt generation: client must order
                        // it for that session and await original terminal
                        // prompt response before reuse (no late old cancel).
                        let Some(id)=req.id else{
                            if opened&&req.method=="session/cancel"{
                                if let Some(session)=session_only(req.params.as_ref()){
                                    if let Some(a)=active.as_mut().filter(|a|a.session==session){a.client_cancel=true;a.control.request_cancel();}
                                }
                            }
                            continue;
                        };
                        let key=id.to_string();
                        if ids.contains(&key){
                            write_frame(&mut writer,error(Value::Null,-32600,"Repeated request ID.")).await?;continue;
                        }
                        if ids.len()>=MAX_IDS{return Err(HeldRunError::FrameLimit);}
                        ids.insert(key);
                        if req.method=="session/cancel"{
                            write_frame(&mut writer,error(id,-32600,"Cancellation is a notification.")).await?;continue;
                        }
                        if !opened{
                            if req.method=="initialize"&&valid_initialize(req.params.as_ref()){
                                opened=true;write_frame(&mut writer,initialized(id)).await?;
                            }else{
                                write_frame(&mut writer,error(id,-32602,"ACP v1 initialization required.")).await?;
                            }
                            continue;
                        }
                        if active.is_some()&&matches!(req.method.as_str(),"session/new"|"session/prompt"){
                            write_frame(&mut writer,error(id,-32000,"A prompt is already active.")).await?;continue;
                        }
                        match req.method.as_str(){
                            "initialize"=>write_frame(&mut writer,error(id,-32600,"ACP already initialized.")).await?,
                            "session/new"=>{
                                let Some(cwd)=new_workspace(req.params.as_ref(),&self.workspace)else{
                                    write_frame(&mut writer,error(id,-32602,"Selected workspace or MCP list not accepted.")).await?;continue;
                                };
                                if sessions.len()>=MAX_SESSIONS{
                                    write_frame(&mut writer,error(id,-32000,"Session limit reached.")).await?;continue;
                                }
                                match tokio::time::timeout(CANCEL_GRACE,self.backend.create_session(cwd)).await{
                                    Ok(Ok(session)) if valid_session(&session)&&sessions.insert(session.clone())=>
                                        write_frame(&mut writer,success(id,json!({"sessionId":session}))).await?,
                                    _=>write_frame(&mut writer,error(id,-32000,"Selected session unavailable.")).await?,
                                }
                            },
                            "session/prompt"=>{
                                let Some((session,text))=prompt_params(req.params.as_ref()).filter(|(s,_)|sessions.contains(*s))else{
                                    write_frame(&mut writer,error(id,-32602,"Selected text prompt not accepted.")).await?;continue;
                                };
                                let session=session.to_owned();let control=HeldPromptControl::new(Instant::now(),self.limits.whole);
                                let backend=self.backend.clone();let worker_session=session.clone();let worker_control=control.clone();
                                let abort=workers.spawn(async move{backend.prompt(&worker_session,text,worker_control).await});
                                watchdogs.spawn(watchdog(control.clone(),abort,self.limits.grace));
                                active=Some(Active{id,session,control,client_cancel:false});
                            },
                            _=>write_frame(&mut writer,error(id,-32601,"Unsupported ACP method.")).await?,
                        }
                    },
                }
            }
        }.await;
        stop_workers(&mut workers,&mut watchdogs,&mut active,self.limits.grace).await;
        outcome
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    use std::sync::atomic::{AtomicBool,AtomicUsize,Ordering};
    use tokio::{io::{duplex,split,ReadHalf,WriteHalf,DuplexStream},sync::Notify};
    const WORKSPACE:&str="/synthetic/selected/workspace";
    #[derive(Default)]
    struct Fixture{
        sessions:AtomicUsize,
        starts:AtomicUsize,
        active:AtomicUsize,
        cancelled:AtomicUsize,
        completed:AtomicUsize,
        release:Notify,
        observed_control:Mutex<Option<HeldPromptControl>>,
    }
    struct Running<'a>(&'a AtomicUsize);
    impl Drop for Running<'_>{fn drop(&mut self){self.0.fetch_sub(1,Ordering::AcqRel);}}
    #[async_trait::async_trait]
    impl HeldChatBackend for Fixture{
        async fn create_session(&self,cwd:&str)->Result<String,HeldBackendError>{
            assert_eq!(cwd,WORKSPACE);
            let n=self.sessions.fetch_add(1,Ordering::AcqRel);
            Ok(format!("synthetic-session-{n}"))
        }
        async fn prompt(&self,session:&str,text:String,control:HeldPromptControl)->Result<HeldPromptOutcome,HeldBackendError>{
            assert!(session.starts_with("synthetic-session-"));
            self.active.fetch_add(1,Ordering::AcqRel);let _guard=Running(&self.active);
            *self.observed_control.lock().unwrap()=Some(control.clone());
            self.starts.fetch_add(1,Ordering::AcqRel);
            if text=="watchdog stalled"{
                // Intentionally noncooperative yielding task: independent
                // watchdog must abort it even while runner output is held.
                std::future::pending::<()>().await;unreachable!();
            }
            if text=="commit then reply"{
                // Simulate already committed backend result whose delivery
                // is held. A late cancel cannot reverse a durable commit.
                assert!(control.may_publish());
                self.completed.fetch_add(1,Ordering::AcqRel);
                let published_at=Instant::now();
                self.release.notified().await;
                return Ok(HeldPromptOutcome::Committed{answer:"Synthetic already committed answer.".into(),published_at});
            }
            if text=="wait for cancellation"||text=="hold until released"{
                loop{
                    if control.is_cancelled(){
                        self.cancelled.fetch_add(1,Ordering::AcqRel);
                        return Ok(HeldPromptOutcome::CancelledBeforeCommit);
                    }
                    if text=="hold until released"{
                        tokio::select!{
                            _=self.release.notified()=>break,
                            _=tokio::time::sleep(Duration::from_millis(5))=>(),
                        }
                    }else{tokio::time::sleep(Duration::from_millis(5)).await;}
                }
            }
            if control.is_cancelled(){
                self.cancelled.fetch_add(1,Ordering::AcqRel);return Ok(HeldPromptOutcome::CancelledBeforeCommit);
            }
            // Scripted fixture only, not actual model/DB commit. Runner is
            // tested against trusted committed/cancelled outcome semantics;
            // real backend proof is a later integration gate.
            let answer=match text.as_str(){
                "synthetic question"=>"Synthetic committed answer one.",
                "hold until released"=>"Synthetic committed held answer.",
                "next synthetic question"=>"Synthetic committed answer two.",
                _=>return Err(HeldBackendError::Conflict),
            };
            if !control.may_publish(){self.cancelled.fetch_add(1,Ordering::AcqRel);return Ok(HeldPromptOutcome::CancelledBeforeCommit);}
            self.completed.fetch_add(1,Ordering::AcqRel);
            Ok(HeldPromptOutcome::Committed{answer:answer.into(),published_at:Instant::now()})
        }
    }
    type Reader=Frames<ReadHalf<DuplexStream>>;
    type Writer=WriteHalf<DuplexStream>;
    type RunnerTask=tokio::task::JoinHandle<Result<(),HeldRunError>>;
    fn fixture()->(Arc<Fixture>,Reader,Writer,RunnerTask){
        let backend=Arc::new(Fixture::default());
        let runner=HeldV1Runner::new(backend.clone(),WORKSPACE.into()).unwrap();
        let (client,server)=duplex(8192);let (read,write)=split(client);let (r,w)=split(server);
        let task=tokio::spawn(async move{runner.run_on(r,w).await});
        (backend,Frames::new(read),write,task)
    }
    async fn send(w:&mut Writer,v:Value){
        let mut bytes=serde_json::to_vec(&v).unwrap();bytes.push(b'\n');
        w.write_all(&bytes).await.unwrap();
    }
    async fn recv(r:&mut Reader)->Value{
        let frame=tokio::time::timeout(Duration::from_secs(3),r.next()).await.expect("output timeout").unwrap().expect("output EOF");
        // stdout exclusively newline-delimited JSON-RPC, no banner.
        let UniqueJson(value)=serde_json::from_slice(&frame).expect("protocol JSON");
        assert_eq!(value["jsonrpc"],"2.0");value
    }
    fn request(id:u64,method:&str,params:Value)->Value{json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})}
    fn initialize_frame(id:u64)->Value{request(id,"initialize",json!({"protocolVersion":1,"clientCapabilities":{},"clientInfo":{"name":"fixture","version":"1"}}))}
    fn new_frame(id:u64)->Value{request(id,"session/new",json!({"cwd":WORKSPACE,"mcpServers":[]}))}
    fn prompt(id:u64,session:&str,text:&str)->Value{request(id,"session/prompt",json!({"sessionId":session,"prompt":[{"type":"text","text":text}]}))}
    fn cancel(session:&str)->Value{json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session}})}
    async fn establish(r:&mut Reader,w:&mut Writer)->String{
        send(w,initialize_frame(1)).await;
        let reply=recv(r).await;
        assert_eq!(reply["id"],1);assert_eq!(reply["result"]["protocolVersion"],1);
        assert_eq!(reply["result"]["agentInfo"]["name"],"nero");
        assert_eq!(reply["result"]["agentCapabilities"]["loadSession"],false);
        assert_eq!(reply["result"]["agentCapabilities"]["promptCapabilities"],json!({"image":false,"audio":false,"embeddedContext":false}));
        assert_eq!(reply["result"]["authMethods"],json!([]));
        assert!(reply["result"].get("protocol_version").is_none());
        send(w,new_frame(2)).await;
        let new=recv(r).await;assert_eq!(new["id"],2);assert!(new["result"].get("session_id").is_none());
        new["result"]["sessionId"].as_str().unwrap().into()
    }
    async fn wait_starts(be:&Fixture,count:usize){
        tokio::time::timeout(Duration::from_secs(2),async{
            while be.starts.load(Ordering::Acquire)<count{tokio::time::sleep(Duration::from_millis(5)).await;}
        }).await.expect("worker never began");
    }
    async fn stop(mut w:Writer,task:RunnerTask)->Result<(),HeldRunError>{
        // Explicit half-close; dropping a generic split writer while the
        // read half is still owned does not necessarily deliver EOF.
        let _=w.shutdown().await;drop(w);
        tokio::time::timeout(Duration::from_secs(5),task).await.expect("runner did not join").unwrap()
    }
    async fn expect_committed(r:&mut Reader,id:u64,session:&str,text:&str){
        let update=recv(r).await;
        assert!(update.get("id").is_none());assert_eq!(update["method"],"session/update");
        assert_eq!(update["params"],json!({"sessionId":session,"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text}}}));
        let final_result=recv(r).await;assert_eq!(final_result["id"],id);
        assert_eq!(final_result["result"],json!({"stopReason":"end_turn"}));
    }

    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn held_v1_duplex_actual_worker_cancel_busy_foreign_and_committed_frames(){
        let (be,mut r,mut w,task)=fixture();let session=establish(&mut r,&mut w).await;
        assert_eq!(be.starts.load(Ordering::Acquire),0);
        send(&mut w,prompt(3,&session,"wait for cancellation")).await;wait_starts(&be,1).await;
        send(&mut w,cancel("foreign-session")).await;
        send(&mut w,prompt(4,&session,"next synthetic question")).await;
        let busy=recv(&mut r).await;assert_eq!(busy["id"],4);assert_eq!(busy["error"]["code"],-32000);
        // Repeated active prompt id never dispatches or produces a second
        // response carrying the original id.
        send(&mut w,prompt(3,&session,"next synthetic question")).await;
        let replay=recv(&mut r).await;assert!(replay["id"].is_null());assert_eq!(replay["error"]["code"],-32600);
        assert_eq!(be.starts.load(Ordering::Acquire),1);assert_eq!(be.cancelled.load(Ordering::Acquire),0);
        send(&mut w,request(5,"session/cancel",json!({"sessionId":session}))).await;
        let invalid=recv(&mut r).await;assert_eq!(invalid["id"],5);assert_eq!(invalid["error"]["code"],-32600);
        assert_eq!(be.cancelled.load(Ordering::Acquire),0);
        send(&mut w,cancel(&session)).await;
        let cancelled=recv(&mut r).await;
        assert_eq!(cancelled["id"],3);assert_eq!(cancelled["result"],json!({"stopReason":"cancelled"}));
        assert_eq!(be.active.load(Ordering::Acquire),0);assert_eq!(be.cancelled.load(Ordering::Acquire),1);
        assert_eq!(be.completed.load(Ordering::Acquire),0);
        send(&mut w,prompt(6,&session,"synthetic question")).await;
        expect_committed(&mut r,6,&session,"Synthetic committed answer one.").await;
        send(&mut w,cancel(&session)).await; // late cancel must not undo completed answer
        send(&mut w,prompt(7,&session,"next synthetic question")).await;
        expect_committed(&mut r,7,&session,"Synthetic committed answer two.").await;
        assert_eq!(be.starts.load(Ordering::Acquire),3);assert_eq!(be.completed.load(Ordering::Acquire),2);
        assert_eq!(be.cancelled.load(Ordering::Acquire),1);assert_eq!(be.active.load(Ordering::Acquire),0);
        assert!(stop(w,task).await.is_ok());
    }

    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn held_v1_late_cancel_does_not_relabel_committed_outcome(){
        let(be,mut r,mut w,task)=fixture();let session=establish(&mut r,&mut w).await;
        send(&mut w,prompt(3,&session,"commit then reply")).await;wait_starts(&be,1).await;
        tokio::time::timeout(Duration::from_secs(2),async{
            while be.completed.load(Ordering::Acquire)!=1{tokio::time::sleep(Duration::from_millis(5)).await;}
        }).await.unwrap();
        send(&mut w,cancel(&session)).await;
        // Ordered second request proves the runner read cancel before backend
        // reply. It remains busy, but must report the known committed turn.
        send(&mut w,prompt(4,&session,"next synthetic question")).await;
        assert_eq!(recv(&mut r).await["error"]["code"],-32000);
        be.release.notify_one();
        expect_committed(&mut r,3,&session,"Synthetic already committed answer.").await;
        assert_eq!(be.completed.load(Ordering::Acquire),1);assert_eq!(be.cancelled.load(Ordering::Acquire),0);
        assert!(stop(w,task).await.is_ok());
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn held_v1_partial_frame_survives_worker_completion_and_eof_joins(){
        let (be,mut r,mut w,task)=fixture();let session=establish(&mut r,&mut w).await;
        send(&mut w,prompt(3,&session,"hold until released")).await;wait_starts(&be,1).await;
        let request=serde_json::to_vec(&prompt(4,&session,"next synthetic question")).unwrap();
        let half=request.len()/2;w.write_all(&request[..half]).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;be.release.notify_one();
        expect_committed(&mut r,3,&session,"Synthetic committed held answer.").await;
        w.write_all(&request[half..]).await.unwrap();w.write_all(b"\n").await.unwrap();
        expect_committed(&mut r,4,&session,"Synthetic committed answer two.").await;
        send(&mut w,prompt(5,&session,"wait for cancellation")).await;wait_starts(&be,3).await;
        assert!(stop(w,task).await.is_ok());assert_eq!(be.cancelled.load(Ordering::Acquire),1);
        assert_eq!(be.active.load(Ordering::Acquire),0);assert_eq!(be.completed.load(Ordering::Acquire),2);
    }

    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn held_v1_wrong_version_frames_unsupported_authority_and_foreign_sessions(){
        let(be,mut r,mut w,task)=fixture();
        send(&mut w,request(90,"initialize",json!({"protocolVersion":99}))).await;
        assert_eq!(recv(&mut r).await["error"]["code"],-32602);
        let session=establish(&mut r,&mut w).await;
        for (id,method,params,code) in [
            (3,"session/new",json!({"cwd":"/foreign","mcpServers":[]}),-32602),
            (4,"session/new",json!({"cwd":WORKSPACE,"mcpServers":[{"name":"external"}]}),-32602),
            (5,"session/prompt",json!({"sessionId":"foreign-session","prompt":[{"type":"text","text":"synthetic question"}]}),-32602),
            (6,"session/prompt",json!({"sessionId":session,"prompt":[{"type":"resource","uri":"file:///unread"}]}),-32602),
            (7,"session/prompt",json!({"sessionId":session,"prompt":[{"type":"text","text":"synthetic question","approved":true}]}),-32602),
            (8,"session/load",json!({"sessionId":session}),-32601),
            (9,"tools.execute",json!({"name":"terminal"}),-32601),
            (10,"prompt",json!({"session_id":session,"text":"legacy"}),-32601),
            (11,"authenticate",json!({"methodId":"ambient"}),-32601),
        ]{
            send(&mut w,request(id,method,params)).await;
            let response=recv(&mut r).await;assert_eq!(response["id"],id);assert_eq!(response["error"]["code"],code);
        }
        w.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":12,\"method\":\"session/prompt\",\"params\":{\"sessionId\":\"synthetic-session-0\",\"prompt\":[],\"prompt\":[]}}\n").await.unwrap();
        assert_eq!(recv(&mut r).await["error"]["code"],-32700);
        w.write_all(b"\xff\n").await.unwrap();assert_eq!(recv(&mut r).await["error"]["code"],-32700);
        assert_eq!(be.sessions.load(Ordering::Acquire),1);assert_eq!(be.starts.load(Ordering::Acquire),0);
        send(&mut w,prompt(13,&session,"synthetic question")).await;
        expect_committed(&mut r,13,&session,"Synthetic committed answer one.").await;
        assert!(stop(w,task).await.is_ok());
    }

    #[test]
    fn held_v1_absolute_deadline_and_sticky_final_publication_guard(){
        let start=Instant::now();
        let control=HeldPromptControl::new(start,Duration::from_secs(1));
        let deadline=control.deadline();
        assert!(control.may_publish_with_clock(||deadline-Duration::from_nanos(1)));
        assert!(!control.may_publish_with_clock(||deadline));
        assert!(!control.may_publish_with_clock(||deadline+Duration::from_nanos(1)));
        assert!(!control.accepts_publication(deadline));
        let published_at=Instant::now();
        assert!(control.accepts_publication(published_at));
        control.request_cancel();
        let cancelled=control.cancellation_time().unwrap();
        assert!(!control.may_publish_with_clock(||start));
        assert!(!control.accepts_publication(cancelled));
        assert!(!control.accepts_publication(cancelled+Duration::from_nanos(1)));
        control.request_cancel();assert_eq!(control.cancellation_time(),Some(cancelled));
    }
    struct WriteGate{
        hold:AtomicBool,entered:AtomicBool,waker:Mutex<Option<std::task::Waker>>,
    }
    impl WriteGate{
        fn new()->Self{Self{hold:AtomicBool::new(false),entered:AtomicBool::new(false),waker:Mutex::new(None)}}
        fn open(&self){
            self.hold.store(false,Ordering::Release);
            if let Some(w)=self.waker.lock().unwrap().take(){w.wake();}
        }
    }
    struct GatedWriter<W>{inner:W,gate:Arc<WriteGate>}
    impl<W:AsyncWrite+Unpin> AsyncWrite for GatedWriter<W>{
        fn poll_write(mut self:std::pin::Pin<&mut Self>,cx:&mut std::task::Context<'_>,buf:&[u8])->std::task::Poll<io::Result<usize>>{
            if self.gate.hold.load(Ordering::Acquire){
                let mut waker=self.gate.waker.lock().unwrap();
                if self.gate.hold.load(Ordering::Acquire){
                    *waker=Some(cx.waker().clone());
                    self.gate.entered.store(true,Ordering::Release);
                    return std::task::Poll::Pending;
                }
            }
            std::pin::Pin::new(&mut self.inner).poll_write(cx,buf)
        }
        fn poll_flush(mut self:std::pin::Pin<&mut Self>,cx:&mut std::task::Context<'_>)->std::task::Poll<io::Result<()>>{
            std::pin::Pin::new(&mut self.inner).poll_flush(cx)
        }
        fn poll_shutdown(mut self:std::pin::Pin<&mut Self>,cx:&mut std::task::Context<'_>)->std::task::Poll<io::Result<()>>{
            std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
        }
    }
    use std::io;
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn held_v1_watchdog_revokes_and_joins_worker_during_output_backpressure(){
        let be=Arc::new(Fixture::default());
        let mut runner=HeldV1Runner::new(be.clone(),WORKSPACE.into()).unwrap();
        runner.limits=WorkerLimits{whole:Duration::from_secs(1),grace:Duration::from_millis(50)};
        let gate=Arc::new(WriteGate::new());
        let(client,server)=duplex(8192);let(read,mut w)=split(client);let(sr,sw)=split(server);
        let mut r=Frames::new(read);
        let blocked=gate.clone();
        let task=tokio::spawn(async move{runner.run_on(sr,GatedWriter{inner:sw,gate:blocked}).await});
        let session=establish(&mut r,&mut w).await;
        send(&mut w,prompt(3,&session,"watchdog stalled")).await;wait_starts(&be,1).await;
        let control=be.observed_control.lock().unwrap().as_ref().unwrap().clone();
        gate.hold.store(true,Ordering::Release);
        send(&mut w,prompt(4,&session,"next synthetic question")).await;
        tokio::time::timeout(Duration::from_millis(500),async{
            while !gate.entered.load(Ordering::Acquire){tokio::time::sleep(Duration::from_millis(5)).await;}
        }).await.expect("writer never became backpressured");
        assert!(control.may_publish());assert_eq!(be.active.load(Ordering::Acquire),1);
        // Exact watchdog is independently scheduled while writer is still
        // blocked; backend cannot publish after absolute deadline even if
        // the cancellation notification is not read promptly.
        tokio::time::timeout(Duration::from_secs(2),async{
            while be.active.load(Ordering::Acquire)!=0{tokio::time::sleep(Duration::from_millis(5)).await;}
        }).await.expect("independent watchdog failed to stop worker");
        assert!(gate.hold.load(Ordering::Acquire));
        assert!(control.cancellation_time().is_some());assert!(!control.may_publish());
        assert!(Instant::now()>=control.deadline());assert_eq!(be.completed.load(Ordering::Acquire),0);
        gate.open();
        let busy=recv(&mut r).await;assert_eq!(busy["id"],4);assert_eq!(busy["error"]["code"],-32000);
        let uncertain=recv(&mut r).await;assert_eq!(uncertain["id"],3);
        assert_eq!(uncertain["error"]["code"],-32000);assert!(uncertain.get("result").is_none());
        assert!(stop(w,task).await.is_ok());assert_eq!(be.active.load(Ordering::Acquire),0);
    }
    #[tokio::test(flavor="multi_thread",worker_threads=2)]
    async fn held_v1_oversize_frame_cancels_and_joins_owned_worker(){
        let(be,mut r,mut w,task)=fixture();let session=establish(&mut r,&mut w).await;
        send(&mut w,prompt(3,&session,"wait for cancellation")).await;wait_starts(&be,1).await;
        // Oversize closes while the actual owned synthetic worker is
        // waiting. Writer may get BrokenPipe as soon as reader closes.
        let _=w.write_all(&vec![b'x';MAX_FRAME+1]).await;
        assert_eq!(stop(w,task).await,Err(HeldRunError::FrameLimit));
        assert_eq!(be.cancelled.load(Ordering::Acquire),1);assert_eq!(be.active.load(Ordering::Acquire),0);
        assert_eq!(be.completed.load(Ordering::Acquire),0);
    }
}
