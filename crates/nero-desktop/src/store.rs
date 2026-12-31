//! The desktop reads only the exact configured profile's HTTP conversations.
//! No tool outputs, system prompt, credentials, or unrestricted file listing.
use nero_server::native_workspace::{valid_session_id, Session, VisibleMessage};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use std::path::PathBuf;

#[derive(Clone)]
pub struct Store {
    home: PathBuf,
}
impl Store {
    pub fn new(home: PathBuf) -> Self {
        Self { home }
    }
    fn read_db(&self) -> Result<Connection, &'static str> {
        let conn = Connection::open_with_flags(
            self.home.join("sessions.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .map_err(|_| "Saved conversation store is unavailable.")?;
        conn.busy_timeout(std::time::Duration::from_millis(1000))
            .map_err(|_| "Saved conversation store is unavailable.")?;
        Ok(conn)
    }
    pub fn recent(&self) -> Result<Vec<Session>, &'static str> {
        let conn = self.read_db()?;
        let mut st=conn.prepare(
            "SELECT id,substr(COALESCE(title,'New chat'),1,200) FROM sessions WHERE platform='http' ORDER BY updated_at DESC LIMIT 100"
        ).map_err(|_|"Saved conversation store is unavailable.")?;
        let rows = st
            .query_map([], |r| {
                Ok(Session {
                    id: r.get(0)?,
                    title: r.get(1)?,
                })
            })
            .map_err(|_| "Saved conversation store is unavailable.")?;
        let rows: Result<Vec<_>, _> = rows.collect();
        Ok(rows
            .map_err(|_| "Saved conversation store is unavailable.")?
            .into_iter()
            .filter(|s| valid_session_id(&s.id))
            .collect())
    }
    pub fn load(&self, id: &str) -> Result<(Session, Vec<VisibleMessage>), &'static str> {
        if !valid_session_id(id) {
            return Err("Conversation ID was not accepted.");
        }
        let mut conn = self.read_db()?;
        let tx = conn
            .transaction()
            .map_err(|_| "Saved conversation store is unavailable.")?;
        let session=tx.query_row(
            "SELECT id,substr(COALESCE(title,'New chat'),1,200) FROM sessions WHERE id=?1 AND platform='http'",
            params![id],
            |r|Ok(Session{id:r.get(0)?,title:r.get(1)?}),
        ).optional().map_err(|_|"Saved conversation store is unavailable.")?.ok_or("Native conversation not found.")?;
        let mut st=tx.prepare("SELECT id,role,substr(COALESCE(content,''),1,20000) FROM messages WHERE session_id=?1 AND role IN ('user','assistant') ORDER BY id DESC LIMIT 50")
            .map_err(|_|"Saved conversation store is unavailable.")?;
        let rows = st
            .query_map(params![session.id], |r| {
                Ok(VisibleMessage {
                    id: r.get(0)?,
                    assistant: r.get::<_, String>(1)? == "assistant",
                    text: r.get(2)?,
                })
            })
            .map_err(|_| "Saved conversation store is unavailable.")?;
        let rows: Result<Vec<_>, _> = rows.collect();
        let mut rows = rows.map_err(|_| "Saved conversation store is unavailable.")?;
        rows.reverse();
        Ok((session, rows))
    }
    /// Only invoked by explicit New chat button. No agent or provider request.
    pub fn create_empty(&self) -> Result<String, &'static str> {
        let id = uuid::Uuid::new_v4().to_string();
        let persistence = nero_agent::session_persistence::SessionPersistence::new(&self.home);
        persistence
            .persist_session(
                &id,
                &[] as &[nero_core::Message],
                None,
                Some("http"),
                Some("New chat"),
                None,
            )
            .map_err(|_| "Could not create the native conversation.")?;
        Ok(id)
    }
}
