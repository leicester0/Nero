//! In-memory, host-owned control plane for one exact approval request.
//! Native text sends are intentionally not connected to this broker. A future
//! trusted agent worker must explicitly acquire a callback for an owned HTTP
//! session and execute on a blocking worker, never a UI or async event thread.
use crate::approval_policy::{ApprovalCallback, ApprovalGrant, ApprovalRequest};
use crate::session_scope::{snapshot_http_session, ScopeError, SessionDbIdentity};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Condvar, Mutex,
};
use std::time::{Duration, Instant};

const REVIEW_TTL: Duration = Duration::from_secs(60);
// Preserve the nonce tombstone across view cancellation and all decisions.
// Do not evict old identities and accidentally permit replay. Exhaustion
// requires a new trusted host instance; this broker is not yet runtime-wired.
const MAX_ADMITTED_NONCES: usize = 4096;

#[derive(Clone)]
struct Scope {
    home: PathBuf,
    session: String,
    identity: SessionDbIdentity,
    revision: [u8; 32],
}
impl Scope {
    fn capture(home: PathBuf, session: String) -> Result<Self, ScopeError> {
        let snapshot = snapshot_http_session(&home, &session)?;
        Ok(Self {
            home,
            session,
            identity: snapshot.identity,
            revision: snapshot.revision,
        })
    }
    fn current(&self) -> bool {
        snapshot_http_session(&self.home, &self.session).is_ok_and(|snapshot| {
            snapshot.identity == self.identity && snapshot.revision == self.revision
        })
    }
    fn belongs(&self, home: &Path, session: &str) -> bool {
        self.home == home && self.session == session
    }
}

/// Safe presentation only. Never expose raw model-controlled call IDs, tool
/// names, args, paths, tokens or grants. The review ID refers to the exact
/// request retained in host memory. Only narrowly understood argument-free
/// read operations can be approved until richer redaction/scope review exists.
#[derive(Clone)]
pub struct ApprovalReview {
    pub id: String,
    pub tool: &'static str,
    pub scope: &'static str,
    pub may_approve: bool,
}
fn projection(request: &ApprovalRequest) -> ApprovalReview {
    let (tool, scope, may_approve) = match (request.tool_name.as_str(), &request.arguments) {
        ("project_summary", args) if args.as_object().is_some_and(|v| v.is_empty()) => (
            "Projects", "Read aggregate registered project counts only and send the counts to the selected model for this turn. No names, paths or file contents.", true),
        ("skills_list", args) if args.as_object().is_some_and(|v| v.is_empty()) => {
            ("Skills", "List available skills (no arguments).", true)
        }
        ("todo", args) if args == &serde_json::json!({"action":"list"}) => {
            ("Tasks", "List tasks only.", true)
        }
        ("process", args) if args == &serde_json::json!({"action":"list"}) => {
            ("Processes", "List processes only.", true)
        }
        ("cronjob", args) if args == &serde_json::json!({"action":"list"}) => {
            ("Schedules", "List schedules only.", true)
        }
        ("terminal", _) => (
            "Terminal",
            "Command and arguments withheld; terminal approval is unavailable here.",
            false,
        ),
        ("browser", _) => (
            "Browser",
            "Browser target and arguments withheld; approval is unavailable here.",
            false,
        ),
        ("skill_manage", _) => (
            "Skills",
            "Skill modification scope withheld; approval is unavailable here.",
            false,
        ),
        _ => (
            "Unreviewable request",
            "Raw arguments are withheld. This operation cannot be safely approved here.",
            false,
        ),
    };
    ApprovalReview {
        id: uuid::Uuid::new_v4().to_string(),
        tool,
        scope,
        may_approve,
    }
}

/// Separate trusted local content review. Never serialized or included in
/// the generic approval UI; raw model args cannot synthesize this receipt.
#[derive(Clone)]
pub struct ScopedReadReview {
    pub id: String,
    pub tool: &'static str,
    pub name: String,
    pub revision: String,
    pub body: String,
    pub destination: String,
}
/// Separate owner-only write review. No existing read or generic approval
/// can authorize this mutation. The candidate is literal model-proposed text.
#[derive(Clone)]
pub struct ScopedMemoryWriteReview{
    pub id:String,
    pub target:nero_config::curated_memory::Target,
    pub revision:String,
    pub entry:String,
    pub question:String,
    pub destination:String,
}
/// Separate exact portable skill CREATE review. Not serializable; no read,
/// memory or generic decision can authorize this mutation.
#[derive(Clone)]
pub struct ScopedSkillCreateReview{
    pub id:String,
    pub name:String,
    pub revision:String,
    pub document:String,
    pub question:String,
    pub destination:String,
}
/// One separately reviewed literal replacement of an existing portable skill.
#[derive(Clone)]
pub struct ScopedSkillPatchReview{
    pub id:String,pub name:String,pub baseline_revision:String,pub candidate_revision:String,
    pub before:String,pub after:String,pub old_literal:String,pub new_literal:String,
    pub question:String,pub destination:String,
}
#[derive(Clone)]
pub(crate) enum ScopedReview{
    Read(ScopedReadReview),
    Memory(ScopedMemoryWriteReview),
    SkillCreate(ScopedSkillCreateReview),
    SkillPatch(ScopedSkillPatchReview),
}
impl ScopedReview{
    fn id(&self)->&str{match self{Self::Read(r)=>&r.id,Self::Memory(r)=>&r.id,Self::SkillCreate(r)=>&r.id,Self::SkillPatch(r)=>&r.id}}
    fn set_id(&mut self,id:String){match self{Self::Read(r)=>r.id=id,Self::Memory(r)=>r.id=id,Self::SkillCreate(r)=>r.id=id,Self::SkillPatch(r)=>r.id=id}}
    fn kind(&self)->u8{match self{Self::Read(_)=>1,Self::Memory(_)=>2,Self::SkillCreate(_)=>3,Self::SkillPatch(_)=>4}}
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ReviewDecision {
    Approve,
    Deny,
}
struct Pending {
    scope: Scope,
    request: ApprovalRequest,
    review: ApprovalReview,
    scoped: Option<ScopedReview>,
    deadline: Instant,
    decision: Option<ReviewDecision>,
}
#[derive(Default)]
struct State {
    generation: u64,
    pending: Option<Pending>,
    admitted: HashSet<uuid::Uuid>,
}

pub struct ApprovalBroker {
    state: Mutex<State>,
    changed: Condvar,
    ttl: Duration,
    turn_deadline:Option<Instant>,
}
impl Default for ApprovalBroker {
    fn default() -> Self {
        Self {
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
            ttl: REVIEW_TTL,
            turn_deadline:None,
        }
    }
}
impl ApprovalBroker {
    /// Trusted held native worker only. This can shorten, never lengthen,
    /// one separate approval's existing sixty-second deadline.
    pub fn bounded_by_turn(turn_deadline:Instant)->Self{
        Self{turn_deadline:Some(turn_deadline),..Self::default()}
    }
    /// Cancels queued or decided-but-not-yet-consumed work, including any
    /// previously issued callback. Call on view/profile switch or owner close.
    pub fn cancel_all(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.generation = state.generation.wrapping_add(1);
            state.pending = None;
            self.changed.notify_all();
        }
    }

    /// Trusted host entry point only. One callback admits at most one approval
    /// request: repeated model calls or reused callbacks cannot mint grants.
    /// No pending request or grant can be manufactured from an HTTP form.
    pub fn callback(
        self: &Arc<Self>,
        home: PathBuf,
        session: String,
    ) -> Result<ApprovalCallback, ScopeError> {
        let scope = Scope::capture(home, session)?;
        let generation = self
            .state
            .lock()
            .map_err(|_| ScopeError::Unavailable)?
            .generation;
        let used = AtomicBool::new(false);
        let broker = self.clone();
        Ok(Arc::new(move |request| {
            if used.swap(true, Ordering::AcqRel) {
                return None;
            }
            broker.await_decision(scope.clone(), generation, request, None)
        }))
    }

    /// Only the trusted scoped runtime may construct this callback. It
    /// consumes one exact receipt, matching the retained request. Generic
    /// review/decide never exposes or grants a scoped content review.
    pub(crate) fn scoped_callback(
        self: &Arc<Self>, home: PathBuf, session: String,
        request: &ApprovalRequest, mut projection: ScopedReview,
    ) -> Result<impl FnOnce()->Option<ApprovalGrant>, ScopeError> {
        let scope=Scope::capture(home,session)?;
        let generation=self.state.lock().map_err(|_|ScopeError::Unavailable)?.generation;
        let broker=self.clone();
        let request=request.clone();
        projection.set_id(uuid::Uuid::new_v4().to_string());
        Ok(move||broker.await_decision(scope,generation,&request,Some(projection)))
    }
    fn await_decision(
        &self,
        scope: Scope,
        generation: u64,
        request: &ApprovalRequest,
        scoped: Option<ScopedReview>,
    ) -> Option<ApprovalGrant> {
        if request.session_id != scope.session || !scope.current() {
            return None;
        }
        let review = if let Some(ref scoped)=scoped {
            ApprovalReview{id:scoped.id().to_string(),tool:"Scoped content",scope:"Separate exact content review required.",may_approve:true}
        }else{projection(request)};
        let id = review.id.clone();
        let now=Instant::now();
        let deadline = now.checked_add(self.ttl)?;
        let deadline=self.turn_deadline.map_or(deadline,|d|d.min(deadline));
        if deadline<=now{return None;}
        let mut state = self.state.lock().ok()?;
        if state.generation != generation
            || state.pending.is_some()
            || state.admitted.len() >= MAX_ADMITTED_NONCES
            || !state.admitted.insert(request.nonce())
        {
            return None;
        }
        state.pending = Some(Pending {
            scope,
            request: request.clone(),
            review,
            scoped,
            deadline,
            decision: None,
        });
        loop {
            if state.generation != generation {
                return None;
            }
            let pending = state.pending.as_ref().filter(|p| p.review.id == id)?;
            let remaining = pending.deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() || pending.decision.is_some() {
                let pending = state.pending.take()?;
                // Re-check the exact stored profile/session identity, revision,
                // expiry, scope and request after host decision, never use form
                // content to construct the grant.
                return (pending.decision == Some(ReviewDecision::Approve)
                    && !remaining.is_zero()
                    && pending.review.may_approve
                    && pending.scope.current()
                    && pending.request == *request
                    && Instant::now() < pending.deadline)
                    .then(|| ApprovalGrant::for_request(&pending.request));
            }
            let (next, _) = self.changed.wait_timeout(state, remaining).ok()?;
            state = next;
        }
    }

    pub fn review(&self, home: &Path, session: &str) -> Option<ApprovalReview> {
        let state = self.state.lock().ok()?;
        let p = state.pending.as_ref()?;
        (p.scoped.is_none() && p.scope.belongs(home, session)
            && p.decision.is_none()
            && Instant::now() < p.deadline
            && p.scope.current())
        .then(|| p.review.clone())
    }

    pub(crate) fn scoped_review(&self,home:&Path,session:&str)->Option<ScopedReadReview>{
        let state=self.state.lock().ok()?;
        let p=state.pending.as_ref()?;
        if !p.scope.belongs(home,session)||p.decision.is_some()||Instant::now()>=p.deadline||!p.scope.current(){return None;}
        match p.scoped.as_ref()?{ScopedReview::Read(r)=>Some(r.clone()),_=>None}
    }
    pub(crate) fn memory_write_review(&self,home:&Path,session:&str)->Option<ScopedMemoryWriteReview>{
        let state=self.state.lock().ok()?;
        let p=state.pending.as_ref()?;
        if !p.scope.belongs(home,session)||p.decision.is_some()||Instant::now()>=p.deadline||!p.scope.current(){return None;}
        match p.scoped.as_ref()?{ScopedReview::Memory(r)=>Some(r.clone()),_=>None}
    }
    pub(crate) fn skill_create_review(&self,home:&Path,session:&str)->Option<ScopedSkillCreateReview>{
        let state=self.state.lock().ok()?;
        let p=state.pending.as_ref()?;
        if !p.scope.belongs(home,session)||p.decision.is_some()||Instant::now()>=p.deadline||!p.scope.current(){return None;}
        match p.scoped.as_ref()?{ScopedReview::SkillCreate(r)=>Some(r.clone()),_=>None}
    }
    pub(crate) fn skill_patch_review(&self,home:&Path,session:&str)->Option<ScopedSkillPatchReview>{
        let state=self.state.lock().ok()?;
        let p=state.pending.as_ref()?;
        if !p.scope.belongs(home,session)||p.decision.is_some()||Instant::now()>=p.deadline||!p.scope.current(){return None;}
        match p.scoped.as_ref()?{ScopedReview::SkillPatch(r)=>Some(r.clone()),_=>None}
    }
    pub(crate) fn decide_skill_patch(&self,home:&Path,session:&str,id:&str,decision:ReviewDecision)->bool{
        self.decide_inner(home,session,id,decision,4)
    }
    pub(crate) fn decide_skill_create(&self,home:&Path,session:&str,id:&str,decision:ReviewDecision)->bool{
        self.decide_inner(home,session,id,decision,3)
    }
    pub(crate) fn decide_memory_write(&self,home:&Path,session:&str,id:&str,decision:ReviewDecision)->bool{
        self.decide_inner(home,session,id,decision,2)
    }
    pub(crate) fn decide_scoped(&self,home:&Path,session:&str,id:&str,decision:ReviewDecision)->bool{
        self.decide_inner(home,session,id,decision,1)
    }
    /// Existing trusted local UI only. Opaque ID is bound to the exact pending
    /// request and scope, one decision, TTL. A false result grants nothing.
    pub fn decide(&self, home: &Path, session: &str, id: &str, decision: ReviewDecision) -> bool {
        self.decide_inner(home,session,id,decision,0)
    }
    fn decide_inner(&self,home:&Path,session:&str,id:&str,decision:ReviewDecision,kind:u8)->bool{
        if id.len() != 36 || uuid::Uuid::parse_str(id).is_err() {
            return false;
        }
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        let Some(p) = state.pending.as_mut() else {
            return false;
        };
        if p.scoped.as_ref().map_or(0,ScopedReview::kind)!=kind || p.review.id != id
            || !p.scope.belongs(home, session)
            || p.decision.is_some()
            || Instant::now() >= p.deadline
            || !p.scope.current()
            || (decision == ReviewDecision::Approve && !p.review.may_approve)
        {
            return false;
        }
        p.decision = Some(decision);
        self.changed.notify_all();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_scope::{create_http_session, initialize_http_db};
    fn fixture() -> tempfile::TempDir {
        let temp = tempfile::tempdir().unwrap();
        initialize_http_db(temp.path()).unwrap();
        for id in ["owned", "other"] {
            create_http_session(temp.path(), id, "Review", None).unwrap();
        }
        temp
    }
    fn request(tool: &str, args: serde_json::Value) -> ApprovalRequest {
        ApprovalRequest::new(
            "owned".into(),
            "secret-model-call".into(),
            tool.into(),
            args,
        )
    }
    fn begin(
        b: &Arc<ApprovalBroker>,
        home: &Path,
        request: ApprovalRequest,
    ) -> std::thread::JoinHandle<Option<ApprovalGrant>> {
        let cb = b.callback(home.to_path_buf(), "owned".into()).unwrap();
        std::thread::spawn(move || cb(&request))
    }
    fn wait(b: &ApprovalBroker, home: &Path) -> ApprovalReview {
        let until = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(review) = b.review(home, "owned") {
                return review;
            }
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    #[test]
    fn one_use_exact_grant_and_wrong_scope_rejected() {
        let temp = fixture();
        let b = Arc::new(ApprovalBroker::default());
        let req = request("todo", serde_json::json!({"action":"list"}));
        let worker = begin(&b, temp.path(), req.clone());
        let review = wait(&b, temp.path());
        assert!(review.may_approve);
        assert!(b.review(temp.path(), "other").is_none());
        assert!(!b.decide(temp.path(), "other", &review.id, ReviewDecision::Approve));
        assert!(!b.decide(
            temp.path(),
            "owned",
            &uuid::Uuid::new_v4().to_string(),
            ReviewDecision::Approve
        ));
        assert!(b.decide(temp.path(), "owned", &review.id, ReviewDecision::Approve));
        assert!(!b.decide(temp.path(), "owned", &review.id, ReviewDecision::Approve));
        let grant = worker.join().unwrap().unwrap();
        assert!(grant.matches(&req));
        assert!(!grant.matches(&request("todo", serde_json::json!({"action":"list"}))));
    }
    #[test]
    fn callback_cannot_be_reused_even_for_identical_request() {
        let temp = fixture();
        let b = Arc::new(ApprovalBroker::default());
        let req = request("skills_list", serde_json::json!({}));
        let cb = b
            .callback(temp.path().to_path_buf(), "owned".into())
            .unwrap();
        let again = cb.clone();
        let captured = req.clone();
        let worker = std::thread::spawn(move || cb(&captured));
        let review = wait(&b, temp.path());
        assert!(again(&req).is_none());
        assert!(b.decide(temp.path(), "owned", &review.id, ReviewDecision::Approve));
        assert!(worker.join().unwrap().unwrap().matches(&req));
        assert!(again(&req).is_none());
    }
    #[test]
    fn exact_nonce_cannot_be_readmitted_by_fresh_callback_after_cancel_or_decision() {
        let temp = fixture();
        let broker = Arc::new(ApprovalBroker::default());
        let req = request("skills_list", serde_json::json!({}));
        let worker = begin(&broker, temp.path(), req.clone());
        let review = wait(&broker, temp.path());
        assert!(broker.decide(temp.path(), "owned", &review.id, ReviewDecision::Approve));
        assert!(worker.join().unwrap().unwrap().matches(&req));
        broker.cancel_all();
        let fresh = broker
            .callback(temp.path().to_path_buf(), "owned".into())
            .unwrap();
        assert!(fresh(&req).is_none());
        assert!(broker.review(temp.path(), "owned").is_none());

        let next = request("skills_list", serde_json::json!({}));
        let worker = begin(&broker, temp.path(), next.clone());
        let review = wait(&broker, temp.path());
        assert!(broker.decide(temp.path(), "owned", &review.id, ReviewDecision::Deny));
        assert!(worker.join().unwrap().is_none());
        let fresh = broker
            .callback(temp.path().to_path_buf(), "owned".into())
            .unwrap();
        assert!(fresh(&next).is_none());
    }
    #[test]
    fn cancelled_waiting_nonce_and_exhaustion_are_fail_closed() {
        let temp = fixture();
        let broker = Arc::new(ApprovalBroker::default());
        let req = request("skills_list", serde_json::json!({}));
        let worker = begin(&broker, temp.path(), req.clone());
        let _ = wait(&broker, temp.path());
        broker.cancel_all();
        assert!(worker.join().unwrap().is_none());
        let callback = broker
            .callback(temp.path().to_path_buf(), "owned".into())
            .unwrap();
        assert!(callback(&req).is_none());
        {
            let mut state = broker.state.lock().unwrap();
            while state.admitted.len() < MAX_ADMITTED_NONCES {
                state.admitted.insert(uuid::Uuid::new_v4());
            }
        }
        let next = request("skills_list", serde_json::json!({}));
        let callback = broker
            .callback(temp.path().to_path_buf(), "owned".into())
            .unwrap();
        assert!(callback(&next).is_none());
        broker.cancel_all();
        let callback = broker
            .callback(temp.path().to_path_buf(), "owned".into())
            .unwrap();
        assert!(callback(&next).is_none());
        assert!(broker.review(temp.path(), "owned").is_none());
        assert_eq!(
            broker.state.lock().unwrap().admitted.len(),
            MAX_ADMITTED_NONCES
        );
    }
    #[test]
    fn secret_arguments_deny_only_and_no_grant_on_deny() {
        let temp = fixture();
        let b = Arc::new(ApprovalBroker::default());
        let worker = begin(
            &b,
            temp.path(),
            request(
                "terminal",
                serde_json::json!({"command":"secret","approve":true}),
            ),
        );
        let review = wait(&b, temp.path());
        assert!(!review.may_approve);
        assert!(!review.scope.contains("secret"));
        assert!(!b.decide(temp.path(), "owned", &review.id, ReviewDecision::Approve));
        assert!(b.decide(temp.path(), "owned", &review.id, ReviewDecision::Deny));
        assert!(worker.join().unwrap().is_none());
    }
    #[test]
    fn owner_cancel_revokes_waiting_and_preissued_callbacks() {
        let temp = fixture();
        let b = Arc::new(ApprovalBroker::default());
        let req = request("skills_list", serde_json::json!({}));
        let pre = b
            .callback(temp.path().to_path_buf(), "owned".into())
            .unwrap();
        let worker = begin(&b, temp.path(), req.clone());
        let review = wait(&b, temp.path());
        b.cancel_all();
        assert!(worker.join().unwrap().is_none());
        assert!(pre(&req).is_none());
        assert!(!b.decide(temp.path(), "owned", &review.id, ReviewDecision::Approve));
    }
    #[test]
    fn held_turn_deadline_shortens_only_exact_tool_approval(){
        let temp=fixture();
        let deadline=Instant::now()+Duration::from_millis(300);
        let b=Arc::new(ApprovalBroker::bounded_by_turn(deadline));
        let worker=begin(&b,temp.path(),request("skills_list",serde_json::json!({})));
        let review=wait(&b,temp.path());
        assert!(worker.join().unwrap().is_none());
        assert!(Instant::now()>=deadline);
        assert!(!b.decide(temp.path(),"owned",&review.id,ReviewDecision::Approve));
    }
    #[test]
    fn expiry_and_profile_revision_fail_closed() {
        let temp = fixture();
        let b = Arc::new(ApprovalBroker {
            ttl: Duration::from_millis(100),
            ..Default::default()
        });
        let worker = begin(
            &b,
            temp.path(),
            request("skills_list", serde_json::json!({})),
        );
        let review = wait(&b, temp.path());
        assert!(worker.join().unwrap().is_none());
        assert!(!b.decide(temp.path(), "owned", &review.id, ReviewDecision::Approve));
        let b = Arc::new(ApprovalBroker::default());
        let worker = begin(
            &b,
            temp.path(),
            request("skills_list", serde_json::json!({})),
        );
        let review = wait(&b, temp.path());
        let conn = crate::session_scope::open_existing_http_db(temp.path(), true)
            .unwrap()
            .0;
        conn.execute("UPDATE sessions SET title='Changed' WHERE id='owned'", [])
            .unwrap();
        assert!(b.review(temp.path(), "owned").is_none());
        assert!(!b.decide(temp.path(), "owned", &review.id, ReviewDecision::Approve));
        b.cancel_all();
        assert!(worker.join().unwrap().is_none());
    }
}
