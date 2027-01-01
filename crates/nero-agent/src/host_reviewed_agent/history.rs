//! Selected conversation replay for the shared native AgentLoop. The exact
//! visible prior pairs and destination require a fresh host owner decision.
//! No hidden system/tool rows or injected context are relayed.
use super::{refused, selected_skill::selected_profile, Scope, MAX_QUESTION};
use crate::session_scope::{snapshot_http_session, HttpSessionSnapshot};
use nero_core::{AgentError, LlmProvider, Message, ToolCall};
use std::{
    collections::HashSet,
    path::PathBuf,
    time::{Duration, Instant},
};

const MAX_PAIRS: usize = 25;
const MAX_BYTES: usize = 48 * 1024;
const MAX_MESSAGE_BYTES: usize = 20_000;

pub(super) fn visible_pairs(snapshot: &HttpSessionSnapshot) -> Result<Vec<Message>, AgentError> {
    let mut pairs = Vec::new();
    let mut question = None;
    let mut pending = HashSet::new();
    for row in &snapshot.messages {
        match row.role.as_str() {
            "system" if question.is_none() && pending.is_empty() => {}
            "user"
                if question.is_none()
                    && pending.is_empty()
                    && row.tool_calls.is_none()
                    && row.tool_call_id.is_none() =>
            {
                question = Some(
                    row.content
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .ok_or_else(refused)?,
                );
            }
            "assistant"
                if question.is_some() && pending.is_empty() && row.tool_call_id.is_none() =>
            {
                if let Some(raw) = row.tool_calls.as_deref() {
                    let calls: Vec<ToolCall> = serde_json::from_str(raw).map_err(|_| refused())?;
                    if !calls.is_empty() {
                        // A tool-only intermediate response is not visible
                        // conversational history. Mixed text and calls are
                        // ambiguous and cannot be silently truncated.
                        if row.content.as_deref().is_some_and(|s| !s.is_empty()) {
                            return Err(refused());
                        }
                        for call in calls {
                            if call.id.is_empty() || !pending.insert(call.id) {
                                return Err(refused());
                            }
                        }
                        continue;
                    }
                }
                let answer = row
                    .content
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(refused)?;
                pairs.push((question.take().ok_or_else(refused)?, answer));
            }
            "tool" if question.is_some() && row.tool_calls.is_none() => {
                if !row
                    .tool_call_id
                    .as_ref()
                    .is_some_and(|id| pending.remove(id))
                {
                    return Err(refused());
                }
            }
            _ => return Err(refused()),
        }
    }
    if question.is_some() || !pending.is_empty() {
        return Err(refused());
    }
    let mut selected = Vec::new();
    let mut bytes = 0usize;
    for (question, answer) in pairs.into_iter().rev().take(MAX_PAIRS) {
        let size = question.len().saturating_add(answer.len());
        if bytes.saturating_add(size) > MAX_BYTES {
            if selected.is_empty() {
                return Err(refused());
            }
            break;
        }
        if [question, answer].iter().any(|s| {
            s.len() > MAX_MESSAGE_BYTES
                || !nero_config::project_registry::safe_reviewed_conversation_text(s)
        }) {
            return Err(refused());
        }
        bytes += size;
        selected.push((question, answer));
    }
    selected.reverse();
    Ok(selected
        .into_iter()
        .flat_map(|(q, a)| [Message::user(q), Message::assistant(a)])
        .collect())
}
struct Selected {
    scope: Scope,
    profile_hash: [u8; 32],
    route: String,
    model: String,
    destination: String,
    history: Vec<Message>,
    question: String,
    expires: Instant,
}
impl Selected {
    fn current(&self) -> bool {
        self.expires > Instant::now()
            && self.scope.current()
            && selected_profile(&self.scope.home).is_ok_and(|p| {
                p.hash == self.profile_hash
                    && p.route == self.route
                    && p.model == self.model
                    && p.destination == self.destination
            })
            && self.scope.current()
            && self.expires > Instant::now()
    }
}
/// Opaque exact review, not a provider grant until separate host approval.
/// Display all selected pairs literally; saved answers may echo previously
/// reviewed private context. Older omitted pairs and hidden rows are never sent.
pub struct HistoryReview(Selected);
impl HistoryReview {
    pub fn prepare(home: PathBuf, session: String, question: String) -> Result<Self, AgentError> {
        if question.trim().is_empty() || question.len() > MAX_QUESTION || question.contains('\0') {
            return Err(refused());
        }
        let scope = Scope::new(home, session)?;
        let profile = selected_profile(&scope.home)?;
        let snapshot = snapshot_http_session(&scope.home, &scope.session)?;
        if snapshot.identity != scope.identity || snapshot.revision != scope.revision {
            return Err(refused());
        }
        let history = visible_pairs(&snapshot)?;
        let selected = Selected {
            scope,
            profile_hash: profile.hash,
            route: profile.route,
            model: profile.model,
            destination: profile.destination,
            history,
            question,
            expires: Instant::now() + Duration::from_secs(120),
        };
        if !selected.current() {
            return Err(refused());
        }
        Ok(Self(selected))
    }
    pub fn history(&self) -> &[Message] {
        &self.0.history
    }
    pub fn question(&self) -> &str {
        &self.0.question
    }
    pub fn route(&self) -> &str {
        &self.0.route
    }
    pub fn destination(&self) -> &str {
        &self.0.destination
    }
    pub fn revision(&self) -> [u8; 32] {
        self.0.scope.revision
    }
    /// Compare the actual physical conversation captured during prepare,
    /// not only its content hash, to the original owner-visible snapshot.
    pub fn matches_snapshot(&self,snapshot:&HttpSessionSnapshot)->bool{
        self.0.scope.identity==snapshot.identity&&self.0.scope.revision==snapshot.revision
    }
    pub fn still_current(&self) -> bool {
        self.0.current()
    }
    pub fn approve(self) -> Result<ApprovedHistory, AgentError> {
        if !self.0.current() {
            return Err(refused());
        }
        Ok(ApprovedHistory(self.0))
    }
}
pub struct ApprovedHistory(Selected);
impl ApprovedHistory {
    pub(super) fn question(&self) -> &str {
        &self.0.question
    }
    pub(super) fn current(&self) -> bool {
        self.0.current()
    }
    pub(super) fn messages(&self) -> &[Message] {
        &self.0.history
    }
    pub(super) fn matches(&self, scope: &Scope, model: &str, provider: &dyn LlmProvider) -> bool {
        self.0.scope.home == scope.home
            && self.0.scope.session == scope.session
            && self.0.scope.identity == scope.identity
            && self.0.scope.revision == scope.revision
            && model == self.0.model
            && provider
                .reviewed_local_destination()
                .is_some_and(|(route, endpoint)| {
                    route == self.0.route
                        && endpoint == format!("{}/chat/completions", self.0.destination)
                })
            && self.current()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::session_scope::{append_http_agent_result, create_http_session, initialize_http_db};
    use std::os::unix::fs::PermissionsExt;
    fn fixture() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap().join("profile");
        std::fs::create_dir(&home).unwrap();
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
        initialize_http_db(&home).unwrap();
        create_http_session(&home, "owned", "Owned", None).unwrap();
        (tmp, home)
    }
    #[test]
    fn replay_bounded_to_complete_latest_pairs_not_truncated_text() {
        let (_tmp, home) = fixture();
        for i in 0..27 {
            let q = format!("Question {i}");
            let a = format!("Answer {i}");
            let snapshot = snapshot_http_session(&home, "owned").unwrap();
            append_http_agent_result(
                &home,
                "owned",
                &snapshot,
                &q,
                &[Message::user(&q), Message::assistant(&a)],
                "fixture",
            )
            .unwrap();
        }
        let snapshot = snapshot_http_session(&home, "owned").unwrap();
        let history = visible_pairs(&snapshot).unwrap();
        assert_eq!(history.len(), 50);
        assert_eq!(history[0], Message::user("Question 2"));
        assert_eq!(history[49], Message::assistant("Answer 26"));
    }
    #[test]
    fn replay_refuses_incomplete_ambiguous_unsafe_visible_turns() {
        let (_tmp, home) = fixture();
        let base = snapshot_http_session(&home, "owned").unwrap();
        append_http_agent_result(
            &home,
            "owned",
            &base,
            "Question",
            &[Message::user("Question"), Message::assistant("Answer")],
            "fixture",
        )
        .unwrap();
        let mut snapshot = snapshot_http_session(&home, "owned").unwrap();
        snapshot.messages.pop();
        assert!(visible_pairs(&snapshot).is_err());
        let mut snapshot = snapshot_http_session(&home, "owned").unwrap();
        snapshot.messages[1].content = Some("Text with \u{061c} hidden control".into());
        assert!(visible_pairs(&snapshot).is_err());
        snapshot.messages[1].content = Some("Reference https://example.invalid/ordinary".into());
        assert!(visible_pairs(&snapshot).is_ok());
        snapshot.messages[1].content =
            Some("postgres://fixture:syntheticSecret@localhost/example".into());
        assert!(visible_pairs(&snapshot).is_err());
        snapshot.messages[1].content = Some("Ordinary but mixed tool text".into());
        snapshot.messages[1].tool_calls =
            Some(r#"[{"id":"tool-1","function":{"name":"fixture","arguments":"{}"}}]"#.into());
        assert!(visible_pairs(&snapshot).is_err());
    }
}
