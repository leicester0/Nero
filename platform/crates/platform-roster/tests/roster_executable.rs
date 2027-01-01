//! Actual local-only synthetic executable regression. Use an externally
//! confined, fresh network/PID namespace; fixed port must be free.
#![cfg(target_os = "linux")]
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use sqlx::{ConnectOptions, Connection, sqlite::{SqliteConnectOptions, SqliteJournalMode}};
use std::{
    fs, io::{Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const HOST:&str="127.0.0.1:17421";
const MARKER:&str="nero-platform-synthetic-roster-v1";
const ROUTE:&str="/platform/roster";
fn addr()->SocketAddr{HOST.parse().unwrap()}
fn digest(path:&Path)->Vec<u8>{Sha256::digest(fs::read(path).unwrap()).to_vec()}
fn tag(token:&str)->String{
    let mut mac=Hmac::<Sha256>::new_from_slice(b"nero-platform-synthetic-roster-v1").unwrap();
    mac.update(token.as_bytes());
    mac.finalize().into_bytes().iter().map(|b|format!("{b:02x}")).collect()
}
fn mode(path:&Path,n:u32){fs::set_permissions(path,fs::Permissions::from_mode(n)).unwrap()}
async fn writer(path:&Path)->sqlx::SqliteConnection{
    SqliteConnectOptions::new().filename(path.join(nero_platform_roster::DB))
        .create_if_missing(false).journal_mode(SqliteJournalMode::Delete)
        .connect().await.unwrap()
}
async fn fixture(path:&Path, token:&str){
    mode(path,0o700);
    let db=path.join(nero_platform_roster::DB);
    let mut conn=SqliteConnectOptions::new().filename(&db).create_if_missing(true)
        .journal_mode(SqliteJournalMode::Delete).connect().await.unwrap();
    nero_platform_roster::MIGRATOR.run(&mut conn).await.unwrap();
    sqlx::query("INSERT INTO people(id,name,created_at,role) VALUES ('fixture-owner','Synthetic owner',1,'owner'),('fixture-other','Other',2,'member')").execute(&mut conn).await.unwrap();
    sqlx::query("INSERT INTO bots(id,owner,name,engine,created_at) VALUES ('fixture-bot-1','fixture-owner','Synthetic bot 1','script',1),('foreign-bot','fixture-other','Foreign bot body','script',1)").execute(&mut conn).await.unwrap();
    sqlx::query("INSERT INTO tasks(id,owner,number,title,description,created_at,updated_at) VALUES ('fixture-task-1','fixture-owner',1,'Synthetic task 1','SYNTHETIC PRIVATE DESCRIPTION',1,1),('foreign-task','fixture-other',1,'Foreign task body','Foreign description',1,1)").execute(&mut conn).await.unwrap();
    conn.close().await.unwrap();
    mode(&db,0o600);
    let marker=path.join(MARKER);
    fs::write(&marker,format!("NERO_PLATFORM_SYNTHETIC_ROSTER_V1\nfixture-owner\n{}\n",tag(token))).unwrap();
    mode(&marker,0o600);
}
fn private_snapshot()->tempfile::TempDir{
    tempfile::Builder::new().prefix("nero-platform-synthetic-").tempdir_in("/tmp").unwrap()
}
struct Owned(Child);
impl Drop for Owned{
    fn drop(&mut self){let _=self.0.kill();let _=self.0.wait();}
}
fn spawn(path:&Path)->Owned{
    let child=Command::new(env!("CARGO_BIN_EXE_nero-platform-roster"))
        .env_clear().arg("--profile").arg(path)
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
        .spawn().unwrap();
    Owned(child)
}
fn request(method:&str,route:&str,headers:&[(&str,&str)])->std::io::Result<(u16,String)>{
    let mut sock=TcpStream::connect_timeout(&addr(),Duration::from_millis(100))?;
    sock.set_read_timeout(Some(Duration::from_secs(2)))?;
    sock.set_write_timeout(Some(Duration::from_secs(2)))?;
    write!(sock,"{method} {route} HTTP/1.1\r\nConnection: close\r\n")?;
    for (name,value) in headers{write!(sock,"{name}: {value}\r\n")?;}
    write!(sock,"\r\n")?;
    let mut data=String::new();
    (&mut sock).take(64*1024).read_to_string(&mut data)?;
    let (head,body)=data.split_once("\r\n\r\n").ok_or(std::io::ErrorKind::InvalidData)?;
    let code=head.lines().next().and_then(|s|s.split_whitespace().nth(1)).and_then(|x|x.parse().ok()).ok_or(std::io::ErrorKind::InvalidData)?;
    if code == 200 { assert!(head.to_ascii_lowercase().contains("cache-control: no-store")); }
    Ok((code,body.to_owned()))
}
fn wait_owned(child:&mut Owned,headers:&[(&str,&str)])->String{
    let deadline=Instant::now()+Duration::from_secs(20);
    loop{
        assert!(child.0.try_wait().unwrap().is_none(),"owned roster exited before readiness");
        if let Ok((code,body))=request("GET",ROUTE,headers){
            assert_eq!(code,200);
            return body;
        }
        assert!(Instant::now()<deadline,"owned roster readiness exceeded bound");
        thread::sleep(Duration::from_millis(50));
    }
}
fn refused_start(path:&Path){
    let mut child=spawn(path);
    let deadline=Instant::now()+Duration::from_secs(20);
    loop{
        if let Some(status)=child.0.try_wait().unwrap(){assert!(!status.success());break}
        assert!(TcpStream::connect_timeout(&addr(),Duration::from_millis(20)).is_err(),"unsafe fixture opened listener");
        assert!(Instant::now()<deadline,"unsafe fixture did not refuse");
        thread::sleep(Duration::from_millis(25));
    }
}
fn no_projection(method:&str,route:&str,headers:&[(&str,&str)],codes:&[u16]){
    let (code,body)=request(method,route,headers).unwrap();
    assert!(codes.contains(&code),"unexpected status {code}");
    assert!(!body.contains("Synthetic bot 1")&&!body.contains("Foreign")&&!body.contains("SYNTHETIC PRIVATE DESCRIPTION"));
}

#[tokio::test(flavor="multi_thread",worker_threads=2)]
async fn actual_stopped_copy_loopback_projection_and_refusals(){
    let interfaces=fs::read_to_string("/proc/net/dev").unwrap();
    let names:Vec<_>=interfaces.lines().skip(2).filter_map(|line|line.split_once(':').map(|(name,_)|name.trim())).collect();
    assert_eq!(names,vec!["lo"],"test requires the confined local-only network");
    assert_eq!(fs::read_to_string("/proc/net/route").unwrap().lines().count(),1,"test requires no egress route");
    // In the required independent network namespace, refuse to probe an
    // already occupied service. Do not run this suite on a user machine.
    let free=TcpListener::bind((Ipv4Addr::LOCALHOST,17421)).expect("fixed test port occupied");
    drop(free);
    let dir=private_snapshot();
    let token="e".repeat(64); // fixed synthetic bearer, never a real credential
    let bearer=format!("Bearer {token}");
    let good=[("Host",HOST),("Authorization",bearer.as_str())];
    fixture(dir.path(),&token).await;
    let db=dir.path().join(nero_platform_roster::DB);let marker=dir.path().join(MARKER);
    let db_hash=digest(&db);let marker_hash=digest(&marker);
    {
        let mut child=spawn(dir.path());
        let body=wait_owned(&mut child,&good);
        let parsed:serde_json::Value=serde_json::from_str(&body).unwrap();
        assert_eq!(parsed,serde_json::json!({"bots":[{"id":"fixture-bot-1","name":"Synthetic bot 1"}],
            "tasks":[{"id":"fixture-task-1","title":"Synthetic task 1","status":"todo"}]}));
        assert!(!body.contains(&token)&&!body.contains("Foreign")&&!body.contains("SYNTHETIC PRIVATE DESCRIPTION"));
        assert_eq!(request("GET",ROUTE,&[good[0],good[1],("Origin","http://127.0.0.1:17421")]).unwrap().0,200);
        no_projection("GET",ROUTE,&[good[0]],&[403]);
        no_projection("GET",ROUTE,&[good[0],("Authorization","Bearer wrong")],&[403]);
        no_projection("GET",ROUTE,&[good[0],good[1],good[1]],&[400,403]);
        no_projection("GET",ROUTE,&[("Host","synthetic.invalid"),good[1]],&[403]);
        no_projection("GET",ROUTE,&[good[0],good[1],("Origin","http://synthetic.invalid")],&[403]);
        no_projection("GET",ROUTE,&[good[0],good[1],("Origin","null")],&[403]);
        no_projection("GET",ROUTE,&[good[0],good[1],("Origin","http://127.0.0.1:17421"),("Origin","http://127.0.0.1:17421")],&[400,403]);
        no_projection("GET","/platform/roster?x=1",&good,&[403]);
        no_projection("POST",ROUTE,&good,&[405]);
        no_projection("HEAD",ROUTE,&good,&[405]);
        for path in ["/api/state","/mcp","/api/bots","/api/connections"]{no_projection("GET",path,&good,&[404]);}
        assert_eq!(digest(&db),db_hash);assert_eq!(digest(&marker),marker_hash);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(),2);
        // Same bytes, new physical inode. Old running snapshot must not
        // return its previously approved projection.
        let replacement=dir.path().join("replacement");
        fs::copy(&db,&replacement).unwrap();mode(&replacement,0o600);fs::rename(replacement,&db).unwrap();
        no_projection("GET",ROUTE,&good,&[409]);assert_eq!(digest(&db),db_hash);
    }
    {
        // Explicit fresh startup may read the exact replacement copy;
        // the old listener wasn't silently refreshed.
        let mut child=spawn(dir.path());let _=wait_owned(&mut child,&good);
    }
    {
        // Wrong shape despite authentic migration ledger.
        let mut w=writer(dir.path()).await;
        sqlx::query("CREATE TABLE unexpected_table (id TEXT)").execute(&mut w).await.unwrap();
        w.close().await.unwrap();
        refused_start(dir.path());
        let mut w=writer(dir.path()).await;
        sqlx::query("DROP TABLE unexpected_table").execute(&mut w).await.unwrap();
        w.close().await.unwrap();
        let mut child=spawn(dir.path());let _=wait_owned(&mut child,&good);
    }
    {
        // Freeform label alone must cause refusal after positive restoration.
        let mut w=writer(dir.path()).await;
        sqlx::query("UPDATE bots SET name='arbitrary label' WHERE owner='fixture-owner'").execute(&mut w).await.unwrap();
        w.close().await.unwrap();
        refused_start(dir.path());
        let mut w=writer(dir.path()).await;
        sqlx::query("UPDATE bots SET name='Synthetic bot 1' WHERE owner='fixture-owner'").execute(&mut w).await.unwrap();
        w.close().await.unwrap();
    }
    mode(&db,0o644);refused_start(dir.path());mode(&db,0o600);
    let sibling=tempfile::tempdir_in("/tmp").unwrap();
    let outside=sibling.path().join("synthetic-db");
    fs::hard_link(&db,&outside).unwrap();refused_start(dir.path());fs::remove_file(&outside).unwrap();
    fs::rename(&db,&outside).unwrap();
    std::os::unix::fs::symlink(&outside,&db).unwrap();refused_start(dir.path());
    fs::remove_file(&db).unwrap();fs::rename(&outside,&db).unwrap();
    fs::write(dir.path().join("extra-file"),"synthetic").unwrap();
    refused_start(dir.path());fs::remove_file(dir.path().join("extra-file")).unwrap();
    let saved_marker=fs::read(&marker).unwrap();
    fs::write(&marker,format!("NERO_PLATFORM_SYNTHETIC_ROSTER_V1\nforeign-owner\n{}\n",tag(&token))).unwrap();
    refused_start(dir.path());fs::write(&marker,saved_marker).unwrap();
    let mut child=spawn(dir.path());let _=wait_owned(&mut child,&good);
    drop(child);
    // No active server/application path, providers or externally visible
    // state. Only synthetic fixture files created by this test.
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(),2);
}
