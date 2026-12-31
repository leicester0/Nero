//! Memory tool: add, replace, reviewed patch and remove operations on persistent memory

use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::{json, Value};

use nero_core::{tool_schema, JsonSchema, ToolError, ToolHandler, ToolSchema};

use std::sync::Arc;

// ---------------------------------------------------------------------------
// MemoryBackend trait (extends MemoryProvider for memory-specific ops)
// ---------------------------------------------------------------------------

/// Backend for persistent memory operations (MEMORY.md and USER.md).
#[async_trait]
pub trait MemoryBackend: Send + Sync {
    /// Add a memory entry.
    async fn add(&self, target: &str, content: &str) -> Result<String, ToolError>;
    /// Replace a memory entry.
    async fn replace(
        &self,
        target: &str,
        old_text: &str,
        new_content: &str,
    ) -> Result<String, ToolError>;
    /// Exact reviewed span splice; unsupported/direct-dispatch backends refuse.
    fn supports_reviewed_patch(&self)->bool{false}
    async fn patch(&self,_target:&str,_matched_entry:&str,_old_text:&str,_new_content:&str)->Result<String,ToolError>{
        Err(ToolError::ExecutionFailed("Reviewed memory patch unavailable".into()))
    }
    async fn batch(&self,_target:&str,_ops:&[nero_config::curated_memory::BatchEdit<'_>])->Result<String,ToolError>{
        Err(ToolError::ExecutionFailed("Reviewed memory batch unavailable".into()))
    }
    /// Remove a memory entry.
    async fn remove(&self, target: &str, old_text: &str) -> Result<String, ToolError>;
}

// ---------------------------------------------------------------------------
// MemoryHandler
// ---------------------------------------------------------------------------

/// Tool for managing persistent memory (MEMORY.md and USER.md).
pub struct MemoryHandler {
    backend: Arc<dyn MemoryBackend>,
}

impl MemoryHandler {
    pub fn new(backend: Arc<dyn MemoryBackend>) -> Self {
        Self { backend }
    }
}

#[async_trait]
impl ToolHandler for MemoryHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let fields=params.as_object().ok_or_else(||ToolError::InvalidParams("Memory arguments must be an object".into()))?;
        if fields.keys().any(|k|!matches!(k.as_str(),"action"|"target"|"content"|"old_text"|"matched_entry"|"operations")) {
            return Err(ToolError::InvalidParams("Unsupported memory argument".into()));
        }
        let action = params
            .get("action")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'action' parameter".into()))?;
        let target = params
            .get("target")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'target' parameter".into()))?;
        if target != "memory" && target != "user" {
            return Err(ToolError::InvalidParams(
                "Invalid 'target' parameter. Use 'memory' or 'user'.".into(),
            ));
        }

        if action=="preview_import"{
            if !self.backend.supports_reviewed_patch() || fields.len()!=3{
                return Err(ToolError::InvalidParams("Reviewed preview requires native approved surface, one target and supplied text only".into()));
            }
            let raw=fields.get("content").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Explicit supplied memory text required".into()))?;
            let target=nero_config::curated_memory::Target::parse(target).ok_or_else(||ToolError::InvalidParams("Invalid memory target".into()))?;
            let report=nero_config::curated_memory::preview_import(target,raw).map_err(|e|ToolError::ExecutionFailed(e.to_string()))?;
            return Ok(report.to_string());
        }
        if action=="batch" {
            use nero_config::curated_memory::BatchEdit;
            if !self.backend.supports_reviewed_patch() || fields.len()!=3{return Err(ToolError::InvalidParams("Reviewed batch requires one target and operations only on an approved native surface".into()));}
            let rows=fields.get("operations").and_then(Value::as_array).ok_or_else(||ToolError::InvalidParams("Explicit operations required".into()))?;
            if !(2..=16).contains(&rows.len()){return Err(ToolError::InvalidParams("Batch requires 2–16 operations".into()));}
            let mut ops=Vec::with_capacity(rows.len());
            for row in rows{
                let row=row.as_object().ok_or_else(||ToolError::InvalidParams("Each operation must be an object".into()))?;
                let get=|k:&str|row.get(k).and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Exact batch operation fields required".into()));
                let op=match get("action")?{
                    "add" if row.len()==2=>BatchEdit::Add(get("content")?),
                    "remove" if row.len()==2=>BatchEdit::Remove{matched_entry:get("matched_entry")?},
                    "patch" if row.len()==4=>BatchEdit::Patch{matched_entry:get("matched_entry")?,old:get("old_text")?,new:get("content")?},
                    _=>return Err(ToolError::InvalidParams("Unsupported batch operation; no nested targets, aliases or extra fields".into())),
                };
                ops.push(op);
            }
            return self.backend.batch(target,&ops).await;
        }
        if fields.contains_key("operations"){return Err(ToolError::InvalidParams("operations requires batch action".into()));}
        if action!="patch" && fields.contains_key("matched_entry"){
            return Err(ToolError::InvalidParams("matched_entry is only supported for reviewed patch".into()));
        }
        match action {
            "add" => {
                let content = params
                    .get("content")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| {
                        ToolError::InvalidParams("Missing 'content' parameter".into())
                    })?;
                self.backend.add(target, content).await
            }
            "replace" => {
                let old_text =
                    params
                        .get("old_text")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| {
                            ToolError::InvalidParams("Missing 'old_text' parameter".into())
                        })?;
                let content = params
                    .get("content")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| {
                        ToolError::InvalidParams("Missing 'content' parameter".into())
                    })?;
                self.backend.replace(target, old_text, content).await
            }
            "patch" => {
                if !self.backend.supports_reviewed_patch(){
                    return Err(ToolError::ExecutionFailed("Reviewed memory patch unavailable on this surface".into()));
                }
                let matched=params.get("matched_entry").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Exact full reviewed matched_entry required".into()))?;
                let old=params.get("old_text").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Exact old_text span required".into()))?;
                let content=params.get("content").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Non-empty replacement content required".into()))?;
                self.backend.patch(target,matched,old,content).await
            }
            "remove" => {
                let old_text =
                    params
                        .get("old_text")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| {
                            ToolError::InvalidParams("Missing 'old_text' parameter".into())
                        })?;
                self.backend.remove(target, old_text).await
            }
            other => Err(ToolError::InvalidParams(format!(
                "Unknown memory action: '{}'. Check tool schema.",
                other
            ))),
        }
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert(
            "action".into(),
            json!({
                "type": "string",
                "description": "Action to perform.",
                "enum": if self.backend.supports_reviewed_patch(){vec!["add","patch","replace","remove","batch","preview_import"]}else{vec!["add","replace","remove"]}
            }),
        );
        props.insert(
            "target".into(),
            json!({
                "type": "string",
                "description": "Which memory store to update.",
                "enum": ["memory", "user"]
            }),
        );
        props.insert(
            "content".into(),
            json!({
                "type": "string",
                "description": "Entry content (add/replace), non-empty exact span replacement (patch), or explicitly supplied portable memory text (preview_import, no writes)."
            }),
        );
        props.insert(
            "old_text".into(),
            json!({
                "type": "string",
                "description": "Exact whole entry preferred for replace/remove; patch requires exact once span in matched_entry."
            }),
        );

        if self.backend.supports_reviewed_patch(){
            props.insert("operations".into(),json!({"type":"array","minItems":2,"maxItems":16,"description":"One reviewed atomic batch: add {action,content}; remove {action,matched_entry}; patch {action,matched_entry,old_text,content}. No per-operation target. Final budget checked once.","items":{"type":"object"}}));
            props.insert("matched_entry".into(),json!({"type":"string","description":"Full exact reviewed current entry; required for patch so stale changes are refused."}));
        }

        tool_schema(
            "memory",
            "Save durable information to persistent memory across sessions. Use target='user' for user preferences and target='memory' for environment/workflow notes. Do not store temporary task progress.",
            JsonSchema::object(props, vec!["action".into(), "target".into()]),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockMemoryBackend;
    #[async_trait]
    impl MemoryBackend for MockMemoryBackend {
        async fn add(&self, target: &str, content: &str) -> Result<String, ToolError> {
            Ok(format!("Added: {} => {}", target, content))
        }
        async fn replace(
            &self,
            target: &str,
            old_text: &str,
            new_content: &str,
        ) -> Result<String, ToolError> {
            Ok(format!(
                "Replaced: {} => {} -> {}",
                target, old_text, new_content
            ))
        }
        async fn remove(&self, target: &str, old_text: &str) -> Result<String, ToolError> {
            Ok(format!("Removed: {} => {}", target, old_text))
        }
    }

    #[tokio::test]
    async fn test_memory_add() {
        let handler = MemoryHandler::new(Arc::new(MockMemoryBackend));
        let result = handler
            .execute(json!({"action": "add", "target": "memory", "content": "User prefers concise answers"}))
            .await
            .unwrap();
        assert!(result.contains("Added"));
    }

    #[tokio::test]
    async fn test_memory_replace() {
        let handler = MemoryHandler::new(Arc::new(MockMemoryBackend));
        let result = handler
            .execute(
                json!({"action":"replace","target":"user","old_text":"prefers concise","content":"Prefers concise Chinese answers"}),
            )
            .await
            .unwrap();
        assert!(result.contains("Replaced"));
    }

    #[tokio::test]
    async fn test_memory_schema() {
        let handler = MemoryHandler::new(Arc::new(MockMemoryBackend));
        assert_eq!(handler.schema().name, "memory");
    }
}
