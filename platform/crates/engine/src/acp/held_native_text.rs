//! Held native text-only ACP transport. Consumes already-owned pipe ends;
//! does not discover or authenticate a peer, spawn, grant authority, or
//! open any filesystem/network/profile. A future qualified supervisor must
//! supply exact owner-bound pipes and independently join/verify the child.
//! No active Driver or route calls this module.
use super::{Msg,Stream,end_of,error_of};
use crate::{End,Event};
use serde::{Deserialize,Deserializer};
use serde_json::{Value,json};
use std::{collections::VecDeque,time::Duration};
use tokio::{io::{AsyncBufReadExt,AsyncRead,AsyncWrite,AsyncWriteExt,BufReader},sync::oneshot,time::{Instant,timeout_at}};

const REFUSAL:&str="Experimental Nero native ACP transport unavailable.";
type Result<T>=std::result::Result<T,&'static str>;
const FRAME_LIMIT:usize=64*1024;
const OVERALL:Duration=Duration::from_secs(20);
// Only the reviewed fixture's literal location is supported by this seam.
// This is not a filesystem proof and is never taken from the pipe peer.
const WORKSPACE:&str="/tmp/nero-acp-fixture-workspace";
const NATIVE_VERSION:&str="0.1.1";
const FAILURE:&str="Selected prompt completion not confirmed.";
const MAX_TURNS:usize=4;
const MAX_PROMPT:usize=8*1024;
const MAX_REPLY:usize=16*1024;

// Bound first, then reject duplicate keys throughout the message. The
// actual Msg parser remains the projection path after strict validation;
// never pass permissive/lossy/ambiguous peer data into Stream or End.
struct UniqueJson(Value);
impl<'de> Deserialize<'de> for UniqueJson{
    fn deserialize<D:Deserializer<'de>>(d:D)->std::result::Result<Self,D::Error>{
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor{
            type Value=UniqueJson;
            fn expecting(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{f.write_str("unambiguous JSON")}
            fn visit_bool<E:serde::de::Error>(self,v:bool)->std::result::Result<Self::Value,E>{Ok(UniqueJson(Value::Bool(v)))}
            fn visit_i64<E:serde::de::Error>(self,v:i64)->std::result::Result<Self::Value,E>{Ok(UniqueJson(Value::Number(v.into())))}
            fn visit_u64<E:serde::de::Error>(self,v:u64)->std::result::Result<Self::Value,E>{Ok(UniqueJson(Value::Number(v.into())))}
            fn visit_f64<E:serde::de::Error>(self,v:f64)->std::result::Result<Self::Value,E>{
                serde_json::Number::from_f64(v).map(|n|UniqueJson(Value::Number(n))).ok_or_else(||E::custom("invalid number"))
            }
            fn visit_str<E:serde::de::Error>(self,v:&str)->std::result::Result<Self::Value,E>{Ok(UniqueJson(Value::String(v.into())))}
            fn visit_string<E:serde::de::Error>(self,v:String)->std::result::Result<Self::Value,E>{Ok(UniqueJson(Value::String(v)))}
            fn visit_none<E:serde::de::Error>(self)->std::result::Result<Self::Value,E>{Ok(UniqueJson(Value::Null))}
            fn visit_unit<E:serde::de::Error>(self)->std::result::Result<Self::Value,E>{Ok(UniqueJson(Value::Null))}
            fn visit_seq<A:serde::de::SeqAccess<'de>>(self,mut a:A)->std::result::Result<Self::Value,A::Error>{
                let mut out=Vec::new();while let Some(UniqueJson(v))=a.next_element::<UniqueJson>()?{out.push(v);}
                Ok(UniqueJson(Value::Array(out)))
            }
            fn visit_map<A:serde::de::MapAccess<'de>>(self,mut a:A)->std::result::Result<Self::Value,A::Error>{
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
fn strict_msg(bytes:&[u8])->Result<Msg>{
    if bytes.is_empty()||bytes.len()>FRAME_LIMIT{return Err(REFUSAL)}
    let text=std::str::from_utf8(bytes).map_err(|_|REFUSAL)?;
    let UniqueJson(value)=serde_json::from_str(text).map_err(|_|REFUSAL)?;
    let obj=value.as_object().ok_or(REFUSAL)?;
    if obj.get("jsonrpc").and_then(Value::as_str)!=Some("2.0"){return Err(REFUSAL)}
    let parsed=Msg::parse(text).ok_or(REFUSAL)?;
    match &parsed{
        Msg::Response{id,value:response}=>{
            if obj.len()!=3||obj.get("id").and_then(Value::as_u64)!=Some(*id)||*id==0
                ||obj.contains_key("result")==obj.contains_key("error")
                ||response!=&value{return Err(REFUSAL)}
        },
        Msg::Notification{method,params}=>{
            if obj.len()!=3||obj.get("method").and_then(Value::as_str)!=Some("session/update")
                ||method!="session/update"||obj.get("params")!=Some(params){return Err(REFUSAL)}
        },
        // No permissions, server-requested file/terminal/tool/auth actions.
        // No reply, automatic approval, external action or raw peer log.
        Msg::Request{..}=>return Err(REFUSAL),
    }
    Ok(parsed)
}

struct Frames<R>{reader:BufReader<R>,pending:Vec<u8>}
impl<R:AsyncRead+Unpin> Frames<R>{
    fn new(reader:R)->Self{Self{reader:BufReader::new(reader),pending:Vec::new()}}
    async fn next(&mut self,deadline:Instant)->Result<Option<Msg>>{
        loop{
            if Instant::now()>=deadline{return Err(REFUSAL)}
            let chunk=timeout_at(deadline,self.reader.fill_buf()).await.map_err(|_|REFUSAL)?.map_err(|_|REFUSAL)?;
            if chunk.is_empty(){
                return if self.pending.is_empty(){Ok(None)}else{Err(REFUSAL)}
            }
            let newline=chunk.iter().position(|b|*b==b'\n');
            let body=newline.unwrap_or(chunk.len());
            if self.pending.len().saturating_add(body)>FRAME_LIMIT{return Err(REFUSAL)}
            self.pending.extend_from_slice(chunk.get(..body).ok_or(REFUSAL)?);
            self.reader.consume(body+usize::from(newline.is_some()));
            if newline.is_some(){
                let bytes=std::mem::take(&mut self.pending);
                return strict_msg(&bytes).map(Some);
            }
            // Cancel-safe: only fill_buf awaits; partial lines live in self.
            // A cancellation delay cannot discard early or partial output.
        }
    }
    fn has_buffered(&self)->bool{!self.pending.is_empty()||!self.reader.buffer().is_empty()}
    async fn require(&mut self,deadline:Instant)->Result<Msg>{self.next(deadline).await?.ok_or(REFUSAL)}
}
async fn send<W:AsyncWrite+Unpin>(writer:&mut W,value:Value,deadline:Instant)->Result<()>{
    if Instant::now()>=deadline{return Err(REFUSAL)}
    let mut bytes=serde_json::to_vec(&value).map_err(|_|REFUSAL)?;
    if bytes.len()>FRAME_LIMIT{return Err(REFUSAL)}
    bytes.push(b'\n');
    timeout_at(deadline,async{writer.write_all(&bytes).await?;writer.flush().await}).await.map_err(|_|REFUSAL)?.map_err(|_|REFUSAL)
}
fn request(id:u64,method:&str,params:Value)->Value{json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})}
fn prompt(id:u64,session:&str,text:&str)->Value{request(id,"session/prompt",json!({"sessionId":session,"prompt":[{"type":"text","text":text}]}))}
fn response(msg:Msg,want:u64)->Result<Value>{
    match msg{Msg::Response{id,value} if id==want=>Ok(value),_=>Err(REFUSAL)}
}
fn initialize_reply(msg:Msg)->Result<()>{
    let v=response(msg,1)?;
    let exact=json!({"protocolVersion":1,"agentInfo":{"name":"nero","version":NATIVE_VERSION},
        "agentCapabilities":{"loadSession":false,"promptCapabilities":{"image":false,"audio":false,"embeddedContext":false}},
        "authMethods":[]});
    if v.get("result")!=Some(&exact){return Err(REFUSAL)}
    Ok(())
}
fn session_reply(msg:Msg)->Result<String>{
    let v=response(msg,2)?;
    let result=v.get("result").and_then(Value::as_object).ok_or(REFUSAL)?;
    let session=result.get("sessionId").and_then(Value::as_str).ok_or(REFUSAL)?;
    let id=uuid::Uuid::parse_str(session).map_err(|_|REFUSAL)?;
    if result.len()!=1||id.get_version_num()!=4||id.get_variant()!=uuid::Variant::RFC4122||id.to_string()!=session{return Err(REFUSAL)}
    Ok(session.to_owned())
}
fn bounded_text(s:&str,limit:usize)->bool{
    !s.trim().is_empty()&&s.len()<=limit&&!s.chars().any(|c|c.is_control()&&!matches!(c,'\n'|'\r'|'\t'))
}

fn text_update(msg:Msg,session:&str)->Result<Event>{
    let Msg::Notification{method,params}=msg else{return Err(REFUSAL)};
    let text=params.pointer("/update/content/text").and_then(Value::as_str).ok_or(REFUSAL)?;
    if !bounded_text(text,MAX_REPLY)||method!="session/update"||params!=json!({
        "sessionId":session,"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text}}
    }){return Err(REFUSAL)}
    let mut stream=Stream::default();
    let mut out=VecDeque::new();
    stream.update(params.get("update").ok_or(REFUSAL)?,&mut out);
    let event=out.pop_front().ok_or(REFUSAL)?;
    if event!=Event::Text(text.to_owned())||!out.is_empty()||stream.end_text().is_some(){return Err(REFUSAL)}
    Ok(event)
}

pub(crate) struct NativeTextTurn{
    pub(crate) question:String,
    // Sender belongs to the future trusted supervisor. None means no
    // explicit cancel request for this turn; dropping sender is not consent.
    pub(crate) cancel:Option<oneshot::Receiver<()>>,
}

// One complete transport exchange only. Never emits partial events to a
// chat, a model, or a database. These are untrusted peer observations, not
// authenticated or durable receipts, even after clean EOF.
pub(crate) struct NativeTextObservation{
    pub(crate) turns:Vec<Vec<Event>>,
}

async fn next_or_cancel<R:AsyncRead+Unpin>(frames:&mut Frames<R>,cancel:&mut Option<oneshot::Receiver<()>>,deadline:Instant)->Result<Option<Msg>>{
    if let Some(receiver)=cancel.as_mut(){
        tokio::select!{
            biased;
            message=frames.require(deadline)=>message.map(Some),
            cancellation=receiver=>{cancellation.map_err(|_|REFUSAL)?;Ok(None)},
        }
    }else{frames.require(deadline).await.map(Some)}
}

fn terminal(msg:Msg,id:u64,answer:Option<Event>,cancelled:bool)->Result<Vec<Event>>{
    let v=response(msg,id)?;
    if cancelled{
        if answer.is_some()||v.get("result")!=Some(&json!({"stopReason":"cancelled"})){return Err(REFUSAL)}
        let end=end_of(error_of(&v),Some("cancelled"),true);
        if end!=End::Stopped{return Err(REFUSAL)}
        return Ok(vec![Event::Ended(end)])
    }
    if v.get("error")==Some(&json!({"code":-32000,"message":FAILURE})){
        if answer.is_some(){return Err(REFUSAL)}
        let end=end_of(error_of(&v),None,false);
        if end!=End::Failed(FAILURE.into()){return Err(REFUSAL)}
        return Ok(vec![Event::Ended(end)])
    }
    if v.get("result")!=Some(&json!({"stopReason":"end_turn"})){return Err(REFUSAL)}
    let end=end_of(error_of(&v),Some("end_turn"),false);
    if end!=End::Done{return Err(REFUSAL)}
    Ok(vec![answer.ok_or(REFUSAL)?,Event::Ended(end)])
}

/// Held internal data-plane only. It owns its pipe halves, not the OS
/// process or a lease. A caller must provide already-reviewed literal
/// turns, actual pinned private transport and independent child join.
/// The module deliberately cannot establish those facts itself.
pub(crate) async fn run_native_text_on<R:AsyncRead+Unpin,W:AsyncWrite+Unpin>(reader:R,mut writer:W,turns:Vec<NativeTextTurn>)->Result<NativeTextObservation>{
    let deadline=Instant::now()+OVERALL;
    let mut frames=Frames::new(reader);
    let result=async{
        let mut turns=turns;
        if turns.is_empty()||turns.len()>MAX_TURNS||turns.iter().any(|t|!bounded_text(&t.question,MAX_PROMPT))
            ||turns.iter().take(turns.len().saturating_sub(1)).any(|t|t.cancel.is_some()){return Err(REFUSAL)}
        for turn in &mut turns{
            if let Some(receiver)=turn.cancel.as_mut(){
                if !matches!(receiver.try_recv(),Err(oneshot::error::TryRecvError::Empty)){return Err(REFUSAL)}
            }
        }
        send(&mut writer,request(1,"initialize",json!({
            "protocolVersion":1,"clientInfo":{"name":"nero-platform","version":env!("CARGO_PKG_VERSION")},
            "clientCapabilities":{"fs":{"readTextFile":false,"writeTextFile":false},"terminal":false}
        })),deadline).await?;
        initialize_reply(frames.require(deadline).await?)?;
        if frames.has_buffered(){return Err(REFUSAL)}
        send(&mut writer,request(2,"session/new",json!({"cwd":WORKSPACE,"mcpServers":[]})),deadline).await?;
        let session=session_reply(frames.require(deadline).await?)?;
        let mut observations=Vec::with_capacity(turns.len());
        for (index,mut turn) in turns.into_iter().enumerate(){
            if frames.has_buffered(){return Err(REFUSAL)}
            if let Some(receiver)=turn.cancel.as_mut(){
                if !matches!(receiver.try_recv(),Err(oneshot::error::TryRecvError::Empty)){return Err(REFUSAL)}
            }
            let id=3+index as u64;
            send(&mut writer,prompt(id,&session,&turn.question),deadline).await?;
            let mut answer=None;
            let observation=loop{
                match next_or_cancel(&mut frames,&mut turn.cancel,deadline).await?{
                    None=>{
                        // A partially read response may correspond to a
                        // committed turn; never fabricate a cancellation.
                        // Observed message wins simultaneous readiness,
                        // and bytes already buffered invalidate this edge.
                        // This cannot prove remote temporal causation.
                        if answer.is_some()||frames.has_buffered(){return Err(REFUSAL)}
                        send(&mut writer,json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session}}),deadline).await?;
                        break terminal(frames.require(deadline).await?,id,None,true)?
                    },
                    Some(msg @ Msg::Notification{..})=>{
                        if answer.is_some(){return Err(REFUSAL)}
                        answer=Some(text_update(msg,&session)?);
                    },
                    Some(msg @ Msg::Response{..})=>break terminal(msg,id,answer,false)?,
                    Some(Msg::Request{..})=>return Err(REFUSAL),
                }
            };
            observations.push(observation);
        }
        timeout_at(deadline,writer.shutdown()).await.map_err(|_|REFUSAL)?.map_err(|_|REFUSAL)?;
        if frames.next(deadline).await?.is_some()||Instant::now()>=deadline{return Err(REFUSAL)}
        Ok(NativeTextObservation{turns:observations})
    }.await;
    if result.is_err(){let _=timeout_at(deadline,writer.shutdown()).await;}
    result
}

#[cfg(test)]
mod tests{
    use super::*;
    use tokio::io::{duplex,split};
    const SESSION:&str="a0000000-0000-4000-8000-000000000001";
    async fn read_request<R:AsyncRead+Unpin>(r:&mut BufReader<R>)->Value{
        let mut line=String::new();assert!(r.read_line(&mut line).await.unwrap()>0);
        serde_json::from_str(&line).unwrap()
    }
    fn initialized()->Value{json!({"jsonrpc":"2.0","id":1,"result":{
        "protocolVersion":1,"agentInfo":{"name":"nero","version":NATIVE_VERSION},
        "agentCapabilities":{"loadSession":false,"promptCapabilities":{"image":false,"audio":false,"embeddedContext":false}},"authMethods":[]}})}
    fn update(session:&str,text:&str)->Value{json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":session,"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text}}}})}
    fn success(id:u64,reason:&str)->Value{json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":reason}})}
    async fn setup<R:AsyncRead+Unpin,W:AsyncWrite+Unpin>(r:&mut BufReader<R>,w:&mut W,d:Instant){
        assert_eq!(read_request(r).await,request(1,"initialize",json!({
            "protocolVersion":1,"clientInfo":{"name":"nero-platform","version":env!("CARGO_PKG_VERSION")},
            "clientCapabilities":{"fs":{"readTextFile":false,"writeTextFile":false},"terminal":false}})));
        send(w,initialized(),d).await.unwrap();
        assert_eq!(read_request(r).await,request(2,"session/new",json!({"cwd":WORKSPACE,"mcpServers":[]})));
        send(w,json!({"jsonrpc":"2.0","id":2,"result":{"sessionId":SESSION}}),d).await.unwrap();
    }
    fn turn(q:&str)->NativeTextTurn{NativeTextTurn{question:q.into(),cancel:None}}
    #[tokio::test]
    async fn real_native_text_transport_four_turns_and_explicit_cancel(){
        let (a,b)=duplex(8192);let(ar,aw)=split(a);let(br,mut bw)=split(b);
        let (tx,rx)=oneshot::channel();
        let peer=tokio::spawn(async move{
            let d=Instant::now()+OVERALL;
            let mut br=BufReader::new(br);
            setup(&mut br,&mut bw,d).await;
            for(id,q,reply) in [(3,"First fixture","Verified first fixture reply"),(4,"Second fixture","Verified second fixture reply")]{
                assert_eq!(read_request(&mut br).await,prompt(id,SESSION,q));
                send(&mut bw,update(SESSION,reply),d).await.unwrap();
                send(&mut bw,success(id,"end_turn"),d).await.unwrap();
            }
            assert_eq!(read_request(&mut br).await,prompt(5,SESSION,"Wrong model fixture"));
            send(&mut bw,json!({"jsonrpc":"2.0","id":5,"error":{"code":-32000,"message":FAILURE}}),d).await.unwrap();
            assert_eq!(read_request(&mut br).await,prompt(6,SESSION,"Cancel fixture"));
            tx.send(()).unwrap();
            assert_eq!(read_request(&mut br).await,json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":SESSION}}));
            send(&mut bw,success(6,"cancelled"),d).await.unwrap();
            let mut line=String::new();assert_eq!(br.read_line(&mut line).await.unwrap(),0);
            bw.shutdown().await.unwrap();
        });
        let got=run_native_text_on(ar,aw,vec![turn("First fixture"),turn("Second fixture"),turn("Wrong model fixture"),NativeTextTurn{question:"Cancel fixture".into(),cancel:Some(rx)}]).await.unwrap();
        assert_eq!(got.turns,vec![vec![Event::Text("Verified first fixture reply".into()),Event::Ended(End::Done)],
            vec![Event::Text("Verified second fixture reply".into()),Event::Ended(End::Done)],vec![Event::Ended(End::Failed(FAILURE.into()))],vec![Event::Ended(End::Stopped)]]);
        peer.await.unwrap();
    }
    #[tokio::test]
    async fn native_text_transport_refuses_wrong_session_request_or_extra_frame(){
        for mode in 0..3{
            let(a,b)=duplex(8192);let(ar,aw)=split(a);let(br,mut bw)=split(b);
            let peer=tokio::spawn(async move{
                let d=Instant::now()+OVERALL;let mut br=BufReader::new(br);
                setup(&mut br,&mut bw,d).await;
                assert_eq!(read_request(&mut br).await,prompt(3,SESSION,"Question"));
                match mode{
                    0=>send(&mut bw,update("foreign","untrusted"),d).await.unwrap(),
                    1=>send(&mut bw,request(9,"fs/read_text_file",json!({"path":"forbidden"})),d).await.unwrap(),
                    _=>{
                        send(&mut bw,update(SESSION,"answer"),d).await.unwrap();
                        send(&mut bw,success(3,"end_turn"),d).await.unwrap();
                        send(&mut bw,success(3,"end_turn"),d).await.unwrap();
                    }
                }
                let mut line=String::new();assert_eq!(br.read_line(&mut line).await.unwrap(),0);
                bw.shutdown().await.unwrap();
            });
            assert!(run_native_text_on(ar,aw,vec![turn("Question")]).await.is_err());
            peer.await.unwrap();
        }
    }
    #[tokio::test]
    async fn native_text_transport_rejects_unapproved_cancel_terminal(){
        let(a,b)=duplex(8192);let(ar,aw)=split(a);let(br,mut bw)=split(b);
        let peer=tokio::spawn(async move{
            let d=Instant::now()+OVERALL;let mut br=BufReader::new(br);
            setup(&mut br,&mut bw,d).await;
            assert_eq!(read_request(&mut br).await,prompt(3,SESSION,"Question"));
            send(&mut bw,success(3,"cancelled"),d).await.unwrap();
            let mut line=String::new();assert_eq!(br.read_line(&mut line).await.unwrap(),0);
            bw.shutdown().await.unwrap();
        });
        assert!(run_native_text_on(ar,aw,vec![turn("Question")]).await.is_err());
        peer.await.unwrap();
    }

    #[tokio::test]
    async fn native_text_refuses_coalesced_preprompt_cancelled_terminal(){
        let(a,b)=duplex(8192);let(ar,aw)=split(a);let(br,mut bw)=split(b);
        let(tx,rx)=oneshot::channel();
        let peer=tokio::spawn(async move{
            let d=Instant::now()+OVERALL;let mut br=BufReader::new(br);
            assert_eq!(read_request(&mut br).await,request(1,"initialize",json!({
                "protocolVersion":1,"clientInfo":{"name":"nero-platform","version":env!("CARGO_PKG_VERSION")},
                "clientCapabilities":{"fs":{"readTextFile":false,"writeTextFile":false},"terminal":false}})));
            send(&mut bw,initialized(),d).await.unwrap();
            assert_eq!(read_request(&mut br).await,request(2,"session/new",json!({"cwd":WORKSPACE,"mcpServers":[]})));
            let bytes=format!("{}\n{}\n",json!({"jsonrpc":"2.0","id":2,"result":{"sessionId":SESSION}}),success(3,"cancelled"));
            bw.write_all(bytes.as_bytes()).await.unwrap();
            // Retain sender until client refuses; no pre-prompt cancel.
            let mut line=String::new();assert_eq!(br.read_line(&mut line).await.unwrap(),0);
            drop(tx);
            bw.shutdown().await.unwrap();
        });
        assert!(run_native_text_on(ar,aw,vec![NativeTextTurn{question:"Question".into(),cancel:Some(rx)}]).await.is_err());
        peer.await.unwrap();
    }
    #[tokio::test]
    async fn native_text_refuses_partial_or_wrong_id_after_cancel(){
        for partial in [true,false]{
            let(a,b)=duplex(8192);let(ar,aw)=split(a);let(br,mut bw)=split(b);
            let(tx,rx)=oneshot::channel();
            let peer=tokio::spawn(async move{
                let d=Instant::now()+OVERALL;let mut br=BufReader::new(br);
                setup(&mut br,&mut bw,d).await;
                assert_eq!(read_request(&mut br).await,prompt(3,SESSION,"Question"));
                if partial{bw.write_all(b"{").await.unwrap();}
                tx.send(()).unwrap();
                if !partial{
                    assert_eq!(read_request(&mut br).await,json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":SESSION}}));
                    send(&mut bw,success(4,"cancelled"),d).await.unwrap();
                }
                let mut line=String::new();assert_eq!(br.read_line(&mut line).await.unwrap(),0);
                bw.shutdown().await.unwrap();
            });
            assert!(run_native_text_on(ar,aw,vec![NativeTextTurn{question:"Question".into(),cancel:Some(rx)}]).await.is_err());
            peer.await.unwrap();
        }
    }
    #[tokio::test]
    async fn native_text_refuses_presignaled_or_dropped_receiver_before_any_request(){
        for signaled in [true,false]{
            let(a,b)=duplex(8192);let(ar,aw)=split(a);let(br,mut bw)=split(b);
            let(tx,rx)=oneshot::channel();
            if signaled{tx.send(()).unwrap()}else{drop(tx)}
            assert!(run_native_text_on(ar,aw,vec![NativeTextTurn{question:"Question".into(),cancel:Some(rx)}]).await.is_err());
            let mut br=BufReader::new(br);let mut line=String::new();
            assert_eq!(br.read_line(&mut line).await.unwrap(),0);
            bw.shutdown().await.unwrap();
        }
    }
    #[tokio::test]
    async fn native_text_refuses_incomplete_eof_and_expired_deadline(){
        let(a,b)=duplex(8192);let(ar,aw)=split(a);let(br,mut bw)=split(b);
        let peer=tokio::spawn(async move{
            let d=Instant::now()+OVERALL;let mut br=BufReader::new(br);
            setup(&mut br,&mut bw,d).await;
            assert_eq!(read_request(&mut br).await,prompt(3,SESSION,"Question"));
            send(&mut bw,update(SESSION,"uncommitted"),d).await.unwrap();
            bw.shutdown().await.unwrap();
            let mut line=String::new();assert_eq!(br.read_line(&mut line).await.unwrap(),0);
        });
        assert!(run_native_text_on(ar,aw,vec![turn("Question")]).await.is_err());
        peer.await.unwrap();
        let(a,_b)=duplex(8);
        let mut frames=Frames::new(a);
        assert!(frames.require(Instant::now()).await.is_err());
    }
    #[test]
    fn native_text_transport_strict_duplicate_and_variant(){
        assert!(strict_msg(br#"{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn","stopReason":"cancelled"}}"#).is_err());
        let bad=json!({"jsonrpc":"2.0","id":2,"result":{"sessionId":"a0000000-0000-4000-0000-000000000001"}});
        assert!(session_reply(strict_msg(&serde_json::to_vec(&bad).unwrap()).unwrap()).is_err());
        assert!(strict_msg(&vec![b'x';FRAME_LIMIT+1]).is_err());
    }
}
