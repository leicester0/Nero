//! Host-owned approval floor. Model arguments never confer authority.
//!
//! Each consequential invocation is reviewed using its final parsed arguments,
//! tool name, session, call ID and a fresh nonce. A trusted host callback may
//! return a grant for that request alone. No grant is persisted, shared with
//! the model, or inherited by delegated/background agents.
use nero_config::ApprovalConfig;
use serde_json::Value;
use std::sync::Arc;

#[derive(Clone, PartialEq, Eq)]
pub struct ApprovalRequest {
    pub session_id: String,
    pub call_id: String,
    pub tool_name: String,
    /// For the trusted review UI only: do not log this field.
    pub arguments: Value,
    nonce: uuid::Uuid,
}

impl ApprovalRequest {
    /// Host-private identity for replay prevention. Never serialize or expose
    /// this nonce to model arguments or review forms.
    pub(crate) fn nonce(&self) -> uuid::Uuid {
        self.nonce
    }

    pub(crate) fn new(
        session_id: String,
        call_id: String,
        tool_name: String,
        arguments: Value,
    ) -> Self {
        Self {
            session_id,
            call_id,
            tool_name,
            arguments,
            nonce: uuid::Uuid::new_v4(),
        }
    }
}

/// Deliberately no Serialize/Deserialize or Debug implementations: approval
/// grants are not model tokens, persisted state, or logging payloads.
pub struct ApprovalGrant {
    exact: ApprovalRequest,
}

impl ApprovalGrant {
    /// Construct only after the host independently approves the shown request.
    pub fn for_request(request: &ApprovalRequest) -> Self {
        Self {
            exact: request.clone(),
        }
    }
    pub(crate) fn matches(&self, request: &ApprovalRequest) -> bool {
        self.exact == *request
    }
}

pub type ApprovalCallback = Arc<dyn Fn(&ApprovalRequest) -> Option<ApprovalGrant> + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PolicyVerb {
    Allow,
    Ask,
    Deny,
}

fn mandatory_floor(tool: &str, params: &Value) -> PolicyVerb {
    // Arbitrary environment secrets must not be returned to a model.
    if tool == "env_passthrough" {
        return PolicyVerb::Deny;
    }
    // Preserve hard terminal denials independently of user approval.
    if tool == "terminal" {
        if let Some(command) = params.get("command").and_then(Value::as_str) {
            if nero_tools::approval::check_approval(command)
                == nero_tools::approval::ApprovalDecision::Denied
            {
                return PolicyVerb::Deny;
            }
        }
        return PolicyVerb::Ask;
    }
    let action = params.get("action").and_then(Value::as_str);
    // Explicit low-risk built-in operations only. Things which start an
    // external session, control a browser, send messages, execute code,
    // edit files, manage credentials, schedule actions, call custom/plugin
    // tools, or delete/replace persistent memory need trusted approval.
    match tool {
        // Only the original name-only skill body view is low-risk. A linked
        // file list/read requires its own exact trusted host review.
        "skill_view" if params.as_object().is_some_and(|p|p.len()==1&&p.get("name").and_then(Value::as_str).is_some()) => PolicyVerb::Allow,
        "skills_list" | "session_search" | "clarify" | "web_search" => {
            PolicyVerb::Allow
        }
        "todo" if matches!(action, Some("list" | "create" | "update")) => PolicyVerb::Allow,
        "memory" if action == Some("add") && params.get("operations").is_none() => {
            PolicyVerb::Allow
        }
        "cronjob" if action == Some("list") => PolicyVerb::Allow,
        "process" if matches!(action, Some("list" | "poll")) => PolicyVerb::Allow,
        _ => PolicyVerb::Ask,
    }
}

/// Deny rules are never overridden by any allow/ask or grant. The configured
/// allow rule can never lower the mandatory floor. Invalid relevant policy
/// values fail closed rather than silently yielding Allow.
pub(crate) fn decide(
    policy: Option<&ApprovalConfig>,
    tool: &str,
    params: &Value,
) -> Result<PolicyVerb, ()> {
    let floor = mandatory_floor(tool, params);
    if floor == PolicyVerb::Deny {
        return Ok(PolicyVerb::Deny);
    }
    let Some(policy) = policy else {
        return Ok(floor);
    };
    let mut requested = floor;
    for name in ["*", tool] {
        if let Some(rule) = policy.tools.get(name) {
            match rule.trim().to_ascii_lowercase().as_str() {
                "deny" => return Ok(PolicyVerb::Deny),
                "ask" => requested = PolicyVerb::Ask,
                "allow" => {}
                _ => return Err(()),
            }
        }
    }
    if policy.require_approval {
        requested = PolicyVerb::Ask;
    }
    // Legacy whitelist patterns cannot bypass the mandatory floor.
    // The legacy dangerous-command regexes can only raise the floor;
    // malformed configuration must not reduce safety.
    if tool == "terminal" {
        if let Some(command) = params.get("command").and_then(Value::as_str) {
            for pattern in &policy.dangerous_commands {
                let regex = regex::Regex::new(pattern).map_err(|_| ())?;
                if regex.is_match(command) {
                    requested = PolicyVerb::Ask;
                }
            }
        }
    }
    Ok(requested)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn explicit_allow_cannot_override_floor_or_deny() {
        let mut policy = ApprovalConfig::default();
        policy.tools.insert("*".into(), "allow".into());
        assert_eq!(
            decide(Some(&policy), "browser_click", &json!({"approved":true})),
            Ok(PolicyVerb::Ask)
        );
        assert_eq!(
            decide(Some(&policy), "terminal", &json!({"command":"rm -rf /"})),
            Ok(PolicyVerb::Deny)
        );
        assert_eq!(
            decide(Some(&policy), "env_passthrough", &json!({})),
            Ok(PolicyVerb::Deny)
        );
        policy.tools.insert("browser_click".into(), "deny".into());
        assert_eq!(
            decide(Some(&policy), "browser_click", &json!({})),
            Ok(PolicyVerb::Deny)
        );
        assert_eq!(
            decide(Some(&policy), "skills_list", &json!({})),
            Ok(PolicyVerb::Allow)
        );
    }
    #[test]
    fn unknown_mutating_and_missing_actions_stay_gated() {
        for (tool, args) in [
            ("custom_plugin", json!({})),
            ("memory", json!({"action":"remove"})),
            (
                "memory",
                json!({"action":"add","operations":[{"action":"remove"}]}),
            ),
            ("memory", json!({"action":"replace"})),
            ("memory", json!({"action":"patch","target":"memory","matched_entry":"fixture","old_text":"fixture","content":"updated"})),
            ("memory",json!({"action":"preview_import","target":"memory","content":"first\n§\nsecond"})),
            ("memory",json!({"action":"batch","target":"memory","operations":[{"action":"add","content":"fixture"},{"action":"remove","matched_entry":"old"}]})),
            ("skill_manage", json!({"action":"create"})),
            ("credential_files", json!({})),
            ("read_file", json!({"path":"/sensitive"})),
            ("search_files", json!({"path":"."})),
            ("todo", json!({"action":"delete"})),
            ("process", json!({"action":"kill"})),
            ("cronjob", json!({"action":"run"})),
            ("delegate_task", json!({"task":"fixture"})),
        ] {
            assert_eq!(decide(None, tool, &args), Ok(PolicyVerb::Ask), "{tool}");
        }
    }
    #[test]
    fn reviewed_supporting_text_requires_host_grant_for_list_read_write() {
        let mut policy=ApprovalConfig::default();policy.tools.insert("*".into(),"allow".into());
        assert_eq!(decide(Some(&policy),"skill_view",&json!({"name":"allowed"})),Ok(PolicyVerb::Allow));
        for args in [json!({"name":"allowed","list_files":true}),json!({"name":"allowed","file_path":"references/a.md"}),json!({"name":"allowed","file_path":"references/new.md","review_absent":true}),json!({"name":"allowed","file_path":"references/new.md","review_quarantine":true}),json!({"name":"allowed","compatibility_summary":true}),json!({"name":"allowed","review_description":true})]{
            assert_eq!(decide(Some(&policy),"skill_view",&args),Ok(PolicyVerb::Ask));
        }
        assert_eq!(decide(Some(&policy),"skill_manage",&json!({"action":"write_file","name":"allowed","file_path":"references/a.md"})),Ok(PolicyVerb::Ask));
        assert_eq!(decide(Some(&policy),"skill_manage",&json!({"action":"create_file","name":"allowed","file_path":"references/new.md","review_token":"fixture"})),Ok(PolicyVerb::Ask));
        assert_eq!(decide(Some(&policy),"skill_manage",&json!({"action":"quarantine_file","name":"allowed","file_path":"references/new.md","expected_revision":"fixture"})),Ok(PolicyVerb::Ask));
        assert_eq!(decide(Some(&policy),"skill_manage",&json!({"action":"patch_description","name":"allowed","expected_revision":"fixture","old_description":"old","new_description":"new"})),Ok(PolicyVerb::Ask));
        assert_eq!(decide(Some(&policy),"skill_manage",&json!({"action":"preview_description_patch","name":"allowed","expected_revision":"fixture","old_description":"old","new_description":"new"})),Ok(PolicyVerb::Ask));
        for action in ["review_import","import_text","review_bundle_import","import_bundle"] {
            assert_eq!(decide(Some(&policy),"skill_manage",&json!({"action":action,"name":"candidate","content":"fixture"})),Ok(PolicyVerb::Ask));
        }
    }

    #[test]
    fn grants_are_bound_to_all_fields_and_fresh_nonce() {
        let original = ApprovalRequest::new(
            "s".into(),
            "id".into(),
            "browser_click".into(),
            json!({"selector":"#one"}),
        );
        let grant = ApprovalGrant::for_request(&original);
        assert!(grant.matches(&original));
        for changed in [
            ApprovalRequest::new(
                "s".into(),
                "id".into(),
                "browser_click".into(),
                json!({"selector":"#one"}),
            ),
            ApprovalRequest {
                session_id: "other".into(),
                ..original.clone()
            },
            ApprovalRequest {
                call_id: "other".into(),
                ..original.clone()
            },
            ApprovalRequest {
                tool_name: "browser_type".into(),
                ..original.clone()
            },
            ApprovalRequest {
                arguments: json!({"selector":"#two"}),
                ..original.clone()
            },
        ] {
            assert!(!grant.matches(&changed));
        }
    }
}
