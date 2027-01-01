//! Narrow experimental read-only platform lane, not an agent runtime.
//! Only Linux, an explicitly marked owner-private quiescent snapshot, and
//! one fixed IPv4 loopback address. No App, Hub, migrations, account login,
//! background jobs, model/tool clients, or legacy router are constructed.

// Canonical pinned platform storage contract shared by the held roster and
// full server. This migration source directory stays in one place; neither
// the roster nor its binary depends on the full server or runs migrations on
// selected data. Existing persisted database filename remains compatible.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("../server/migrations");
pub const DB: &str = "openrustbot.sqlite";

#[cfg(not(target_os = "linux"))]
pub async fn run(_profile: std::path::PathBuf) -> anyhow::Result<()> {
    anyhow::bail!("Experimental roster is unavailable on this platform.")
}

#[cfg(target_os = "linux")]
mod linux {
    use axum::{
        extract::{ConnectInfo, State},
        http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
        response::{IntoResponse, Response},
        routing::get,
        Json, Router,
    };
    use hmac::{Hmac, Mac};
    use rustix::fs::{Mode, OFlags, open, openat};
    use serde::Serialize;
    use sha2::Sha256;
    use sqlx::{ConnectOptions, Connection, SqliteConnection, sqlite::SqliteConnectOptions};
    use std::{
        fs::{File, Metadata},
        io::{Read, Seek, SeekFrom, Write},
        net::{Ipv4Addr, SocketAddr, SocketAddrV4},
        os::{fd::AsRawFd, unix::fs::{MetadataExt, PermissionsExt}},
        path::{Component, Path, PathBuf},
        sync::Arc,
        time::Duration,
    };

    const PORT: u16 = 17421;
    const HOST: &str = "127.0.0.1:17421";
    const ORIGIN: &str = "http://127.0.0.1:17421";
    const MARKER: &str = "nero-platform-synthetic-roster-v1";
    const ROUTE: &str = "/platform/roster";
    const AUTH_DOMAIN: &[u8] = b"nero-platform-synthetic-roster-v1";
    const MAX_DB: u64 = 32 * 1024 * 1024;
    const MAX_ROWS: usize = 100;
    const SYNTHETIC_OWNER: &str = "fixture-owner";
    const REFUSAL: &str = "Experimental roster unavailable.";
    type Result<T> = anyhow::Result<T>;

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct Stamp {
        dev: u64, ino: u64, uid: u32, mode: u32, links: u64,
        len: u64, mtime: i64, mtime_ns: i64, ctime: i64, ctime_ns: i64,
    }
    impl Stamp {
        fn from(m: &Metadata) -> Self {
            Self { dev:m.dev(), ino:m.ino(), uid:m.uid(), mode:m.mode(), links:m.nlink(),
                len:m.len(), mtime:m.mtime(), mtime_ns:m.mtime_nsec(),
                ctime:m.ctime(), ctime_ns:m.ctime_nsec() }
        }
    }

    struct Selected {
        root: File,
        marker: File,
        db: File,
        root_stamp: Stamp,
        marker_stamp: Stamp,
        db_stamp: Stamp,
    }
    fn root(path: &Path) -> Result<File> {
        anyhow::ensure!(path.is_absolute() && path.components().count() >= 2);
        let mut dir = open("/", OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())?;
        let mut rebuilt = PathBuf::from("/");
        for part in path.components().skip(1) {
            let Component::Normal(name) = part else { anyhow::bail!(REFUSAL) };
            rebuilt.push(name);
            dir = openat(&dir, name, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())?;
        }
        anyhow::ensure!(rebuilt.as_os_str() == path.as_os_str());
        let file = File::from(dir);
        let m = file.metadata()?;
        anyhow::ensure!(m.is_dir() && m.uid() == rustix::process::geteuid().as_raw() && m.mode() & 0o7777 == 0o700);
        Ok(file)
    }
    fn root_fd_path(r: &File) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", r.as_raw_fd()))
    }
    fn file(root: &File, name: &str, max: u64) -> Result<File> {
        let fd = openat(root, name, OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC, Mode::empty())?;
        let file = File::from(fd);
        let m = file.metadata()?;
        let parent = root.metadata()?;
        anyhow::ensure!(m.is_file() && m.uid() == parent.uid() && m.dev() == parent.dev()
            && m.mode() & 0o7777 == 0o600 && m.nlink() == 1 && m.len() > 0 && m.len() <= max);
        Ok(file)
    }
    fn select(path: &Path) -> Result<Selected> {
        // Separate ephemeral synthetic fixture only. Never accept an ordinary
        // profile, original server data folder, backup, or arbitrary owner path.
        anyhow::ensure!(path.parent()==Some(Path::new("/tmp")) &&
            path.file_name().and_then(|s|s.to_str()).is_some_and(|s|
                s.strip_prefix("nero-platform-synthetic-").is_some_and(|suffix|
                    !suffix.is_empty() && suffix.len()<=64 && suffix.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'-'))));
        let r = root(path)?;
        // Exactly two files, no engine data, credentials, live locks, journals
        // or symlinked sidecars. This is a stopped/copy snapshot, not live data.
        let mut names = std::fs::read_dir(root_fd_path(&r))?;
        let mut seen_marker = false;
        let mut seen_db = false;
        for entry in names.by_ref().take(3) {
            let name = entry?.file_name();
            if name == MARKER && !seen_marker { seen_marker = true; }
            else if name == crate::DB && !seen_db { seen_db = true; }
            else { anyhow::bail!(REFUSAL) }
        }
        anyhow::ensure!(seen_marker && seen_db && names.next().is_none());
        let marker = file(&r, MARKER, 256)?;
        let db = file(&r, crate::DB, MAX_DB)?;
        let root_stamp = Stamp::from(&r.metadata()?);
        let marker_stamp = Stamp::from(&marker.metadata()?);
        let db_stamp = Stamp::from(&db.metadata()?);
        Ok(Selected {root:r, marker, db, root_stamp, marker_stamp, db_stamp})
    }
    impl Selected {
        fn same(&self, other: &Self) -> bool {
            self.root_stamp == other.root_stamp && self.marker_stamp == other.marker_stamp && self.db_stamp == other.db_stamp
        }
    }

    fn synthetic_number(id:&str,prefix:&str)->Option<u16>{
        let suffix=id.strip_prefix(prefix)?;
        if suffix.is_empty() || suffix.len()>3 || !suffix.bytes().all(|b|b.is_ascii_digit()){return None}
        let number=suffix.parse::<u16>().ok()?;
        (number>0 && number<=100 && suffix==number.to_string()).then_some(number)
    }
    fn synthetic_label(id:&str,label:&str,prefix:&str,display:&str)->bool{
        synthetic_number(id,prefix).is_some_and(|n|label==format!("{display} {n}"))
    }
    fn lower_hex(s: &str) -> bool {
        s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }
    fn decode_hex(s: &str) -> Result<Vec<u8>> {
        anyhow::ensure!(lower_hex(s));
        (0..64).step_by(2).map(|i| {
            let pair = s.get(i..i+2).ok_or_else(|| anyhow::anyhow!(REFUSAL))?;
            Ok(u8::from_str_radix(pair,16)?)
        }).collect()
    }
    fn marker(selected: &Selected) -> Result<(String, Vec<u8>)> {
        // Marker contains one owner ID and a domain-separated digest of the separately
        // generated 256-bit synthetic bearer, never the bearer itself.
        let mut text = String::new();
        (&selected.marker).take(257).read_to_string(&mut text)?;
        let mut lines = text.split_terminator('\n');
        anyhow::ensure!(lines.next() == Some("NERO_PLATFORM_SYNTHETIC_ROSTER_V1") && text.ends_with('\n'));
        let owner = lines.next().ok_or_else(|| anyhow::anyhow!(REFUSAL))?;
        let digest = lines.next().ok_or_else(|| anyhow::anyhow!(REFUSAL))?;
        anyhow::ensure!(owner == SYNTHETIC_OWNER && lines.next().is_none());
        Ok((owner.to_owned(), decode_hex(digest)?))
    }

    #[derive(Serialize)]
    struct Bot { id:String, name:String }
    #[derive(Serialize)]
    struct Task { id:String, title:String, status:String }
    #[derive(Serialize)]
    struct Projection { bots:Vec<Bot>, tasks:Vec<Task> }
    struct Snapshot { profile:PathBuf, selected:Selected, expected_mac:Vec<u8>, projection:Projection }

    // Actual selected descriptor bytes only. A bounded privately-created
    // tempfile avoids reopening the selected database pathname through
    // SQLite's VFS. No dependency on memfd/unsafe SQLite deserialization.
    // TempDir and NamedTempFile own cleanup; no selected file is written.
    struct PrivateCopy { file: tempfile::NamedTempFile, _dir: tempfile::TempDir }
    fn copy_descriptor(selected:&Selected, path:&Path)->Result<PrivateCopy>{
        // tempfile directory defaults are 0777 masked by umask (often 0755).
        // Request the private mode atomically at creation, not a later chmod.
        let dir=tempfile::Builder::new().prefix("nero-platform-copy-")
            .permissions(std::fs::Permissions::from_mode(0o700)).tempdir_in("/tmp")?;
        let directory=root(dir.path())?;
        let mut file=tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o600)).tempfile_in(dir.path())?;
        let actual=file.as_file().metadata()?;
        let parent=directory.metadata()?;
        anyhow::ensure!(actual.is_file() && actual.uid()==parent.uid() && actual.dev()==parent.dev()
            && actual.nlink()==1 && actual.mode()&0o7777==0o600);
        let mut source=&selected.db;
        source.seek(SeekFrom::Start(0))?;
        let copied=std::io::copy(&mut source.take(MAX_DB+1),file.as_file_mut())?;
        anyhow::ensure!(copied==selected.db_stamp.len && copied<=MAX_DB);
        file.as_file_mut().flush()?;
        file.as_file().sync_all()?;
        anyhow::ensure!(selected.same(&select(path)?));
        Ok(PrivateCopy{file,_dir:dir})
    }
    // The pinned migrations contain legitimate FTS and triggers. Compare the
    // complete SQLite schema against the trusted in-memory exact MIGRATOR
    // instead of blessing their presence or trusting migration rows alone.
    // No selected SQL, data or migrations enter this temporary reference DB.
    async fn schema(conn:&mut SqliteConnection)->Result<Vec<(String,String,String,Option<String>,i64)>>{
        let rows:Vec<(String,String,String,Option<String>,i64)>=sqlx::query_as(
            "SELECT CASE WHEN length(CAST(type AS BLOB))<=32 THEN type END, CASE WHEN length(CAST(name AS BLOB))<=128 THEN name END, CASE WHEN length(CAST(tbl_name AS BLOB))<=128 THEN tbl_name END, CASE WHEN length(CAST(sql AS BLOB))<=16384 THEN sql ELSE NULL END, COALESCE(length(CAST(sql AS BLOB)),-1) FROM sqlite_schema ORDER BY type,name LIMIT 4097"
        ).fetch_all(conn).await?;
        anyhow::ensure!(rows.len()<=4096 && rows.iter().all(|(_,_,_,sql,n)|*n<=16384 && ((*n==-1)==sql.is_none())));
        Ok(rows)
    }
    async fn exact_schema(conn:&mut SqliteConnection)->Result<()>{
        let mut reference=SqliteConnectOptions::new().in_memory(true).disable_statement_logging().connect().await?;
        crate::MIGRATOR.run(&mut reference).await?;
        anyhow::ensure!(schema(&mut reference).await?==schema(conn).await?);
        reference.close().await?;
        Ok(())
    }

    async fn load(path: PathBuf) -> Result<Snapshot> {
        let selected = select(&path)?;
        let (owner, expected_mac) = marker(&selected)?;
        // Plain rollback-journal SQLite snapshot only, never SQLCipher/key access.
        // Reject live WAL format as well as any sidecars.
        let mut head = [0u8; 20];
        (&selected.db).read_exact(&mut head)?;
        anyhow::ensure!(head.get(..16) == Some(b"SQLite format 3\0".as_slice()) && head.get(18..20) == Some([1u8,1].as_slice()));
        let snapshot_copy=copy_descriptor(&selected,&path)?;
        let options = SqliteConnectOptions::new()
            .filename(snapshot_copy.file.path())
            .read_only(true).create_if_missing(false).immutable(true)
            .pragma("query_only", "ON").pragma("trusted_schema", "OFF")
            .busy_timeout(Duration::from_millis(100)).disable_statement_logging();
        let mut conn = options.connect().await?;
        // Read only SQLite schema until it matches the independently built
        // trusted reference. Do not query even the migration ledger before
        // proving it is the known ordinary table, not a forged view.
        exact_schema(&mut conn).await?;
        // Verify exact upstream migration history (no upgrade or migration).
        let migrations: Vec<(i64,bool,Vec<u8>)> = sqlx::query_as(
            "SELECT version,success,checksum FROM _sqlx_migrations ORDER BY version LIMIT 512"
        ).fetch_all(&mut conn).await?;
        anyhow::ensure!(migrations.len() == crate::MIGRATOR.iter().count());
        for ((version,applied,checksum), expected) in migrations.iter().zip(crate::MIGRATOR.iter()) {
            anyhow::ensure!(*version == expected.version && *applied && checksum.as_slice() == expected.checksum.as_ref());
        }
        // Do not accept a view or nonordinary table in place of pinned data.
        let tables:Vec<(String,String)> = sqlx::query_as(
            "SELECT name,type FROM sqlite_schema WHERE name IN ('people','bots','tasks') ORDER BY name"
        ).fetch_all(&mut conn).await?;
        anyhow::ensure!(tables.len()==3 && tables.iter().all(|(_,kind)|kind=="table"));
        let owners:Vec<String> = sqlx::query_scalar(
            "SELECT CASE WHEN length(CAST(id AS BLOB))<=80 THEN id ELSE NULL END FROM people WHERE role='owner' AND removed_at IS NULL AND guest=0 LIMIT 2"
        ).fetch_all(&mut conn).await?;
        anyhow::ensure!(owners.len()==1 && owners.first()==Some(&owner));
        let bots:Vec<(String,String)> = sqlx::query_as(
            "SELECT CASE WHEN length(CAST(id AS BLOB))<=80 THEN id ELSE NULL END, CASE WHEN length(CAST(name AS BLOB))<=128 THEN name ELSE NULL END FROM bots WHERE owner=? AND archived_at IS NULL ORDER BY id LIMIT 101"
        ).bind(&owner).fetch_all(&mut conn).await?;
        let tasks:Vec<(String,String,String)> = sqlx::query_as(
            "SELECT CASE WHEN length(CAST(id AS BLOB))<=80 THEN id ELSE NULL END, CASE WHEN length(CAST(title AS BLOB))<=128 THEN title ELSE NULL END, CASE WHEN length(CAST(status AS BLOB))<=16 THEN status ELSE NULL END FROM tasks WHERE owner=? ORDER BY id LIMIT 101"
        ).bind(&owner).fetch_all(&mut conn).await?;
        conn.close().await?;
        anyhow::ensure!(bots.len()<=MAX_ROWS && tasks.len()<=MAX_ROWS);
        anyhow::ensure!(bots.iter().all(|(id,name)|synthetic_label(id,name,"fixture-bot-","Synthetic bot")));
        anyhow::ensure!(tasks.iter().all(|(id,title,status)|synthetic_label(id,title,"fixture-task-","Synthetic task")&&matches!(status.as_str(),"todo"|"in_progress"|"in_review"|"blocked"|"done"|"wont_do")));
        // Unchanged physical path and metadata after projection. This is NOT
        // an adversarial same-UID snapshot guarantee; require stopped copy.
        anyhow::ensure!(selected.same(&select(&path)?));
        Ok(Snapshot {profile:path,selected,expected_mac,projection:Projection {
            bots:bots.into_iter().map(|(id,name)|Bot{id,name}).collect(),
            tasks:tasks.into_iter().map(|(id,title,status)|Task{id,title,status}).collect(),
        }})
    }
    fn exactly_one<'a>(headers:&'a HeaderMap, name:header::HeaderName)->Option<&'a HeaderValue> {
        let all=headers.get_all(name);
        let mut values=all.iter();
        let one=values.next()?;
        values.next().is_none().then_some(one)
    }
    fn admitted(peer:SocketAddr, uri:&Uri, headers:&HeaderMap, expected:&[u8])->bool {
        if peer.ip()!=std::net::IpAddr::V4(Ipv4Addr::LOCALHOST) || uri.path()!=ROUTE
            || uri.query().is_some() || uri.authority().is_some()
            || exactly_one(headers,header::HOST).and_then(|h|h.to_str().ok())!=Some(HOST) {return false}
        if headers.contains_key(header::ORIGIN)
            && exactly_one(headers,header::ORIGIN).and_then(|h|h.to_str().ok())!=Some(ORIGIN) {return false}
        let Some(token)=exactly_one(headers,header::AUTHORIZATION).and_then(|h|h.to_str().ok()).and_then(|h|h.strip_prefix("Bearer ")) else{return false};
        if !lower_hex(token){return false}
        let Ok(mut mac)=Hmac::<Sha256>::new_from_slice(AUTH_DOMAIN) else{return false};
        mac.update(token.as_bytes());
        mac.verify_slice(expected).is_ok()
    }
    async fn roster(State(snapshot):State<Arc<Snapshot>>, ConnectInfo(peer):ConnectInfo<SocketAddr>,
        method:Method, uri:Uri, headers:HeaderMap)->Response {
        if method != Method::GET {return StatusCode::METHOD_NOT_ALLOWED.into_response()}
        if !admitted(peer,&uri,&headers,&snapshot.expected_mac){return StatusCode::FORBIDDEN.into_response()}
        let result = select(&snapshot.profile);
        if !result.is_ok_and(|actual|snapshot.selected.same(&actual)){return StatusCode::CONFLICT.into_response()}
        // Immutable metadata only; no network, DB call, account or owner
        // side effect during rendering. Recheck again after serialization.
        let mut response=Json(&snapshot.projection).into_response();
        if !select(&snapshot.profile).is_ok_and(|actual|snapshot.selected.same(&actual)){
            return StatusCode::CONFLICT.into_response()
        }
        response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
    }
    pub async fn run(profile:PathBuf)->Result<()> {
        let snapshot=tokio::time::timeout(Duration::from_secs(15),load(profile)).await
            .map_err(|_|anyhow::anyhow!(REFUSAL))?.map_err(|_|anyhow::anyhow!(REFUSAL))?;
        let router=Router::new().route(ROUTE,get(roster)).with_state(Arc::new(snapshot));
        let listener=tokio::net::TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST,PORT)).await
            .map_err(|_|anyhow::anyhow!(REFUSAL))?;
        axum::serve(listener,router.into_make_service_with_connect_info::<SocketAddr>())
            .with_graceful_shutdown(async {let _=tokio::signal::ctrl_c().await;})
            .await.map_err(|_|anyhow::anyhow!(REFUSAL))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::unix::fs::PermissionsExt;
        fn tag(token:&str)->String {
            let mut h=Hmac::<Sha256>::new_from_slice(AUTH_DOMAIN).unwrap();
            h.update(token.as_bytes());
            h.finalize().into_bytes().iter().map(|b|format!("{b:02x}")).collect()
        }
        async fn fixture(path:&Path) -> String {
            std::fs::set_permissions(path,std::fs::Permissions::from_mode(0o700)).unwrap();
            let db=path.join(crate::DB);
            let mut conn=SqliteConnectOptions::new().filename(&db).create_if_missing(true).connect().await.unwrap();
            crate::MIGRATOR.run(&mut conn).await.unwrap();
            sqlx::query("INSERT INTO people(id,name,created_at,role) VALUES ('fixture-owner','Synthetic owner',1,'owner'),('fixture-other','Other',2,'member')").execute(&mut conn).await.unwrap();
            sqlx::query("INSERT INTO bots(id,owner,name,engine,created_at) VALUES ('fixture-bot-1','fixture-owner','Synthetic bot 1','script',1),('foreign-bot','fixture-other','Foreign', 'script',1)").execute(&mut conn).await.unwrap();
            sqlx::query("INSERT INTO tasks(id,owner,number,title,description,created_at,updated_at) VALUES ('fixture-task-1','fixture-owner',1,'Synthetic task 1','DO NOT PROJECT',1,1),('foreign-task','fixture-other',1,'Foreign task','Foreign body',1,1)").execute(&mut conn).await.unwrap();
            conn.close().await.unwrap();
            std::fs::set_permissions(db,std::fs::Permissions::from_mode(0o600)).unwrap();
            let token="e".repeat(64);
            let marker=path.join(MARKER);
            std::fs::write(&marker,format!("NERO_PLATFORM_SYNTHETIC_ROSTER_V1\nfixture-owner\n{}\n",tag(&token))).unwrap();
            std::fs::set_permissions(marker,std::fs::Permissions::from_mode(0o600)).unwrap();
            token
        }
        #[tokio::test]
        async fn exact_descriptor_copy_refuses_replacement_and_forged_schema_or_labels(){
            let dir=tempfile::Builder::new().prefix("nero-platform-synthetic-").tempdir_in("/tmp").unwrap();
            fixture(dir.path()).await;
            let selected=select(dir.path()).unwrap();
            let copy=copy_descriptor(&selected,dir.path()).unwrap();
            assert_eq!(copy._dir.path().metadata().unwrap().mode()&0o7777,0o700);
            assert_eq!(copy.file.as_file().metadata().unwrap().mode()&0o7777,0o600);
            assert_eq!(std::fs::read(copy.file.path()).unwrap(),std::fs::read(dir.path().join(crate::DB)).unwrap());
            drop(copy);
            let db=dir.path().join(crate::DB);
            let mut writer=SqliteConnectOptions::new().filename(&db).connect().await.unwrap();
            sqlx::query("CREATE TABLE unexpected_table (id TEXT)").execute(&mut writer).await.unwrap();
            writer.close().await.unwrap();
            assert!(load(dir.path().to_owned()).await.is_err());
            let mut writer=SqliteConnectOptions::new().filename(&db).connect().await.unwrap();
            sqlx::query("DROP TABLE unexpected_table").execute(&mut writer).await.unwrap();
            writer.close().await.unwrap();
            // Positive at the same fixture after removing the sole schema
            // change proves the next refusal is caused by the label alone.
            assert!(load(dir.path().to_owned()).await.is_ok());
            let mut writer=SqliteConnectOptions::new().filename(&db).connect().await.unwrap();
            sqlx::query("UPDATE bots SET name='secret-like label' WHERE owner='fixture-owner'").execute(&mut writer).await.unwrap();
            writer.close().await.unwrap();
            assert!(load(dir.path().to_owned()).await.is_err());
            let selected=select(dir.path()).unwrap();
            let replacement=dir.path().join("replacement");
            std::fs::copy(&db,&replacement).unwrap();
            std::fs::set_permissions(&replacement,std::fs::Permissions::from_mode(0o600)).unwrap();
            std::fs::rename(replacement,&db).unwrap();
            assert!(copy_descriptor(&selected,dir.path()).is_err());
        }
        #[tokio::test]
        async fn pinned_store_projection_is_selected_only_and_quiescent() {
            let dir=tempfile::Builder::new().prefix("nero-platform-synthetic-").tempdir_in("/tmp").unwrap();let token=fixture(dir.path()).await;
            let snapshot=load(dir.path().to_owned()).await.unwrap();
            let json=serde_json::to_string(&snapshot.projection).unwrap();
            assert!(json.contains("Synthetic bot")&&json.contains("Synthetic task"));
            assert!(!json.contains("Foreign")&&!json.contains("DO NOT PROJECT")&&!json.contains(&token));
            assert_eq!((snapshot.projection.bots.len(),snapshot.projection.tasks.len()),(1,1));
            let peer=SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST,1));
            let uri=ROUTE.parse::<Uri>().unwrap();let mut headers=HeaderMap::new();
            headers.insert(header::HOST,HeaderValue::from_static(HOST));
            headers.insert(header::AUTHORIZATION,HeaderValue::from_str(&format!("Bearer {token}")).unwrap());
            assert!(admitted(peer,&uri,&headers,&snapshot.expected_mac));
            headers.append(header::ORIGIN,HeaderValue::from_static(ORIGIN));
            headers.append(header::ORIGIN,HeaderValue::from_static(ORIGIN));
            assert!(!admitted(peer,&uri,&headers,&snapshot.expected_mac));
            std::fs::write(dir.path().join("foreign-file"),"sentinel").unwrap();
            assert!(select(dir.path()).is_err());
        }
    }
}

#[cfg(target_os = "linux")]
pub use linux::run;
