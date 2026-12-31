//! Skills management tools: list, view, and manage skills

use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::{json, Value};

use nero_core::{tool_schema, JsonSchema, SkillProvider, ToolError, ToolHandler, ToolSchema};

use std::sync::Arc;

// ---------------------------------------------------------------------------
// SkillsListHandler
// ---------------------------------------------------------------------------

/// Tool for listing all available skills.
pub struct SkillsListHandler {
    provider: Arc<dyn SkillProvider>,
}

impl SkillsListHandler {
    pub fn new(provider: Arc<dyn SkillProvider>) -> Self {
        Self { provider }
    }
}

#[async_trait]
impl ToolHandler for SkillsListHandler {
    async fn execute(&self, _params: Value) -> Result<String, ToolError> {
        let skills = self
            .provider
            .list_skills()
            .await
            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;

        let result: Vec<Value> = skills
            .iter()
            .map(|s| {
                json!({
                    "name": s.name,
                    "category": s.category,
                    "description": s.description,
                })
            })
            .collect();

        Ok(serde_json::to_string_pretty(&result).unwrap_or_else(|_| "[]".to_string()))
    }

    fn schema(&self) -> ToolSchema {
        tool_schema(
            "skills_list",
            "List all available skills with their metadata.",
            JsonSchema::new("object"),
        )
    }
}

// ---------------------------------------------------------------------------
// SkillViewHandler
// ---------------------------------------------------------------------------

/// Tool for viewing a specific skill's content.
pub struct SkillViewHandler {
    provider: Arc<dyn SkillProvider>,
}

impl SkillViewHandler {
    pub fn new(provider: Arc<dyn SkillProvider>) -> Self {
        Self { provider }
    }
}

#[async_trait]
impl ToolHandler for SkillViewHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let name = params
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'name' parameter".into()))?;

        let fields=params.as_object().ok_or_else(||ToolError::InvalidParams("Skill view arguments must be an object".into()))?;
        if fields.keys().any(|k|!matches!(k.as_str(),"name"|"file_path"|"list_files"|"review_absent"|"review_quarantine"|"compatibility_summary"|"review_description")) || (fields.contains_key("file_path")&&fields.contains_key("list_files")) || (fields.contains_key("review_absent")&&(!fields.contains_key("file_path")||fields.get("review_absent").and_then(Value::as_bool)!=Some(true))) || (fields.contains_key("review_quarantine")&&(!fields.contains_key("file_path")||fields.contains_key("review_absent")||fields.get("review_quarantine").and_then(Value::as_bool)!=Some(true))){
            return Err(ToolError::InvalidParams("Use one explicit skill supporting text selection".into()));
        }
        if let Some(view)=fields.get("review_description"){
            if fields.len()!=2 || view.as_bool()!=Some(true){return Err(ToolError::InvalidParams("Use one explicit reviewed description selection".into()));}
            let report=self.provider.review_skill_description(name).await.map_err(|_|ToolError::ExecutionFailed("Reviewed skill description unavailable".into()))?;
            return Ok(report.to_string());
        }
        if let Some(summary)=fields.get("compatibility_summary"){
            if fields.len()!=2 || summary.as_bool()!=Some(true){return Err(ToolError::InvalidParams("Use one explicit compatibility summary selection".into()));}
            let report=self.provider.skill_compatibility_summary(name).await.map_err(|_|ToolError::ExecutionFailed("Reviewed skill compatibility summary refused".into()))?;
            return Ok(report.to_string());
        }
        if let Some(path)=fields.get("file_path"){
            let path=path.as_str().ok_or_else(||ToolError::InvalidParams("file_path must be a safe relative text path".into()))?;
            if fields.contains_key("review_absent"){
                let token=self.provider.review_absent_supporting_text(name,path).await.map_err(|_|ToolError::ExecutionFailed("Reviewed absent supporting text proposal refused".into()))?;
                return Ok(json!({"file_path":path,"absent":true,"review_token":token,"expires_in_seconds":120}).to_string());
            }
            if fields.contains_key("review_quarantine"){
                let revision=self.provider.review_supporting_quarantine(name,path).await.map_err(|_|ToolError::ExecutionFailed("Reviewed supporting quarantine proposal refused".into()))?;
                return Ok(json!({"file_path":path,"quarantine_revision":revision,"message":"Identity-bound proposal only; no file has moved."}).to_string());
            }
            let text=self.provider.read_supporting_text(name,path).await.map_err(|_|ToolError::ExecutionFailed("Reviewed supporting text access refused".into()))?;
            return Ok(json!({"file_path":text.path,"content":text.content,"revision":text.revision}).to_string());
        }
        if let Some(list)=fields.get("list_files"){
            if list.as_bool()!=Some(true){return Err(ToolError::InvalidParams("list_files must be true".into()));}
            let names=self.provider.list_supporting_text(name).await.map_err(|_|ToolError::ExecutionFailed("Reviewed supporting text listing refused".into()))?;
            return Ok(json!({"linked_files":names}).to_string());
        }
        match self.provider.get_skill_with_revision(name).await {
            Ok(Some((skill,Some(revision)))) => Ok(json!({"name":skill.name,"category":skill.category,"content":skill.content,"revision":revision}).to_string()),
            Ok(Some((skill,None))) => Ok(skill.content.clone()),
            Ok(None) => Err(ToolError::NotFound(format!("Skill '{}' not found", name))),
            Err(e) => Err(ToolError::ExecutionFailed(e.to_string())),
        }
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert(
            "name".into(),
            json!({
                "type": "string",
                "description": "Name of the skill to view"
            }),
        );

        props.insert("file_path".into(),json!({"type":"string","description":"Explicit reviewed relative text path under references/ or templates/"}));
        props.insert("review_description".into(),json!({"type":"boolean","description":"Explicit reviewed current single-line description and whole-skill revision; no body or other metadata returned"}));
        props.insert("compatibility_summary".into(),json!({"type":"boolean","description":"Reviewed metadata-only portability summary: artifact counts/requirement types, no content, installation or runtime checks"}));
        props.insert("review_quarantine".into(),json!({"type":"boolean","description":"With file_path only: review exact existing text identity for reversible quarantine; proposal only"}));
        props.insert("review_absent".into(),json!({"type":"boolean","description":"With file_path only, review currently absent safe text path in an existing private directory; one-use creation token, expires in 120 seconds"}));
        props.insert("list_files".into(),json!({"type":"boolean","description":"Explicit reviewed list of private supporting text names"}));
        tool_schema(
            "skill_view",
            "View skill content; revision included when exact patch is available. Explicit reviewed supporting text list/read or absent-path proposal.",
            JsonSchema::object(props, vec!["name".into()]),
        )
    }
}

// ---------------------------------------------------------------------------
// SkillManageHandler
// ---------------------------------------------------------------------------

/// Tool for creating, updating, and deleting skills.
pub struct SkillManageHandler {
    provider: Arc<dyn SkillProvider>,
}

impl SkillManageHandler {
    pub fn new(provider: Arc<dyn SkillProvider>) -> Self {
        Self { provider }
    }
}

#[async_trait]
impl ToolHandler for SkillManageHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let action = params
            .get("action")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'action' parameter".into()))?;

        match action {
            "review_bundle_import" | "import_bundle" => {
                let fields=params.as_object().ok_or_else(||ToolError::InvalidParams("Text bundle arguments must be an object".into()))?;
                let commit=action=="import_bundle";
                if fields.keys().any(|k|!matches!(k.as_str(),"action"|"name"|"content"|"references"|"review_token")) ||
                    fields.contains_key("review_token")!=commit{
                    return Err(ToolError::InvalidParams("Only supplied skill text, explicit reference text and reviewed token; no source paths".into()));
                }
                let name=params.get("name").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Missing exact frontmatter name".into()))?;
                let raw=params.get("content").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Missing supplied SKILL.md text".into()))?;
                let rows=params.get("references").and_then(Value::as_array).ok_or_else(||ToolError::InvalidParams("Explicit references required".into()))?;
                if !(1..=8).contains(&rows.len()) || raw.len()>64*1024{return Err(ToolError::InvalidParams("Bundle exceeds supplied text limits".into()));}
                let mut refs=Vec::with_capacity(rows.len());let mut total=0usize;
                for row in rows{
                    let row=row.as_object().ok_or_else(||ToolError::InvalidParams("Reference must be an object".into()))?;
                    if row.len()!=2{return Err(ToolError::InvalidParams("Reference requires file_path and file_content only".into()));}
                    let path=row.get("file_path").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Missing reference path".into()))?;
                    let text=row.get("file_content").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Missing reference text".into()))?;
                    total=total.checked_add(text.len()).ok_or_else(||ToolError::InvalidParams("Bundle exceeds text limits".into()))?;
                    if total>64*1024 || path.len()>256{return Err(ToolError::InvalidParams("Bundle exceeds text limits".into()));}
                    refs.push((path.to_owned(),text.to_owned()));
                }
                if commit{
                    let token=params.get("review_token").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Review supplied bundle first".into()))?;
                    self.provider.import_skill_bundle(name,raw,&refs,token).await.map_err(|_|ToolError::ExecutionFailed("Reviewed text bundle refused or incomplete; check selected profile before retry".into()))?;
                    Ok(json!({"success":true,"message":"Reviewed supplied text bundle imported atomically. No executable files, dependencies, runtime verification or activation."}).to_string())
                }else{
                    let summary=self.provider.review_skill_bundle_import(name,raw,&refs).await.map_err(|_|ToolError::ExecutionFailed("Reviewed text bundle proposal refused".into()))?;
                    Ok(summary.to_string())
                }
            }
            "review_import" | "import_text" => {
                let fields=params.as_object().ok_or_else(||ToolError::InvalidParams("Text import arguments must be an object".into()))?;
                let commit=action=="import_text";
                if fields.keys().any(|k|!matches!(k.as_str(),"action"|"name"|"content"|"review_token")) ||
                    fields.contains_key("review_token")!=commit{
                    return Err(ToolError::InvalidParams("Only supplied text and exact reviewed import token are supported; no paths or supporting files".into()));
                }
                let name=params.get("name").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Missing exact frontmatter name".into()))?;
                let raw=params.get("content").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Missing supplied complete SKILL.md text".into()))?;
                if commit{
                    let token=params.get("review_token").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Review candidate first".into()))?;
                    self.provider.import_text_skill(name,raw,token).await.map_err(|_|ToolError::ExecutionFailed("Reviewed text import refused or incomplete; check selected profile before retry".into()))?;
                    Ok(json!({"success":true,"message":"Reviewed text-only skill imported. Supporting files, dependencies, and runtime compatibility were not imported or verified."}).to_string())
                }else{
                    let summary=self.provider.review_text_skill_import(name,raw).await.map_err(|_|ToolError::ExecutionFailed("Reviewed text import proposal refused".into()))?;
                    Ok(summary.to_string())
                }
            }
            "create" => {
                let name = params.get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'name' parameter".into()))?;
                let content = params.get("content")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'content' parameter".into()))?;
                let category = params.get("category").and_then(|v| v.as_str());

                self.provider.create_skill(name, content, category)
                    .await
                    .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
                Ok(format!("Skill '{}' created successfully", name))
            }
            "patch_description" | "preview_description_patch" => {
                let fields=params.as_object().ok_or_else(||ToolError::InvalidParams("Description patch arguments must be an object".into()))?;
                if fields.keys().any(|k|!matches!(k.as_str(),"action"|"name"|"expected_revision"|"old_description"|"new_description")){
                    return Err(ToolError::InvalidParams("Only one reviewed existing description edit is supported".into()));
                }
                let name=params.get("name").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Missing skill name".into()))?;
                let revision=params.get("expected_revision").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Review exact skill description and revision first".into()))?;
                let old=params.get("old_description").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Missing old description".into()))?;
                let new=params.get("new_description").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Missing new description".into()))?;
                if action=="preview_description_patch"{
                    let report=self.provider.preview_skill_description_patch(name,revision,old,new).await
                        .map_err(|_|ToolError::ExecutionFailed("Reviewed description preview refused".into()))?;
                    return Ok(report.to_string());
                }
                self.provider.patch_skill_description(name,revision,old,new).await.map_err(|_|ToolError::ExecutionFailed("Reviewed description patch refused".into()))?;
                Ok(json!({"success":true,"message":"Reviewed skill description updated; body and other metadata unchanged."}).to_string())
            }
            "patch" => {
                let fields=params.as_object().ok_or_else(||ToolError::InvalidParams("Patch arguments must be an object".into()))?;
                if fields.keys().any(|k|!matches!(k.as_str(),"action"|"name"|"expected_revision"|"old_string"|"new_string")){
                    return Err(ToolError::InvalidParams("Only a single exact SKILL.md body patch is supported; no supporting file, replace_all, or batch".into()));
                }
                let name=params.get("name").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Missing skill name".into()))?;
                let revision=params.get("expected_revision").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("View skill and provide its exact reviewed revision".into()))?;
                let old=params.get("old_string").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Missing old_string".into()))?;
                let new=params.get("new_string").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Missing new_string".into()))?;
                self.provider.patch_skill(name,revision,old,new).await.map_err(|_|ToolError::ExecutionFailed("Reviewed patch refused; check current revision, unique anchor, selected policy and private storage".into()))?;
                Ok(json!({"success":true,"message":"Reviewed exact skill body patch applied; view again for new revision."}).to_string())
            }
            "create_file" => {
                let fields=params.as_object().ok_or_else(||ToolError::InvalidParams("Supporting creation arguments must be an object".into()))?;
                if fields.keys().any(|k|!matches!(k.as_str(),"action"|"name"|"file_path"|"review_token"|"file_content")){
                    return Err(ToolError::InvalidParams("Only one reviewed absent supporting text creation is supported".into()));
                }
                let name=params.get("name").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Missing skill name".into()))?;
                let path=params.get("file_path").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Missing supporting text path".into()))?;
                let token=params.get("review_token").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Review exact absent path before creation".into()))?;
                let content=params.get("file_content").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Missing supporting text content".into()))?;
                self.provider.create_supporting_text(name,path,token,content).await.map_err(|_|ToolError::ExecutionFailed("Reviewed supporting text creation refused".into()))?;
                Ok(json!({"success":true,"message":"Reviewed supporting text created; view again for its exact revision."}).to_string())
            }
            "quarantine_file" => {
                let fields=params.as_object().ok_or_else(||ToolError::InvalidParams("Supporting quarantine arguments must be an object".into()))?;
                if fields.keys().any(|k|!matches!(k.as_str(),"action"|"name"|"file_path"|"expected_revision")){
                    return Err(ToolError::InvalidParams("Only one exact reviewed supporting text quarantine is supported".into()));
                }
                let name=params.get("name").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Missing skill name".into()))?;
                let path=params.get("file_path").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Missing supporting text path".into()))?;
                let revision=params.get("expected_revision").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Review current exact supporting text revision before quarantine".into()))?;
                let receipt=self.provider.quarantine_supporting_text(name,path,revision).await.map_err(|_|ToolError::ExecutionFailed("Reviewed supporting text quarantine unavailable or incomplete; check owner recovery records and view again before retry".into()))?;
                Ok(json!({"success":true,"recovery_id":receipt,"message":"Reviewed supporting text quarantined; original bytes retained in owner-private recovery storage. No permanent deletion."}).to_string())
            }
            "write_file" => {
                let fields=params.as_object().ok_or_else(||ToolError::InvalidParams("Supporting write arguments must be an object".into()))?;
                if fields.keys().any(|k|!matches!(k.as_str(),"action"|"name"|"file_path"|"expected_revision"|"file_content")){
                    return Err(ToolError::InvalidParams("Only one reviewed existing supporting text replacement is supported".into()));
                }
                let name=params.get("name").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Missing skill name".into()))?;
                let path=params.get("file_path").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Missing supporting text path".into()))?;
                let rev=params.get("expected_revision").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Read and review current exact supporting text revision".into()))?;
                let content=params.get("file_content").and_then(Value::as_str).ok_or_else(||ToolError::InvalidParams("Missing supporting text content".into()))?;
                self.provider.replace_supporting_text(name,path,rev,content).await.map_err(|_|ToolError::ExecutionFailed("Reviewed supporting text replacement refused".into()))?;
                Ok(json!({"success":true,"message":"Reviewed supporting text replaced; view again for new revision."}).to_string())
            }
            "update" => {
                let name = params.get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'name' parameter".into()))?;
                let content = params.get("content")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'content' parameter".into()))?;

                self.provider.update_skill(name, content)
                    .await
                    .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
                Ok(format!("Skill '{}' updated successfully", name))
            }
            "delete" => {
                let name = params.get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'name' parameter".into()))?;

                self.provider.delete_skill(name)
                    .await
                    .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
                Ok(format!("Skill '{}' deleted successfully", name))
            }
            "auto_create" => {
                let name = params.get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'name' parameter".into()))?;
                let summary = params.get("summary")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Auto-generated from completed task.");
                let steps = params.get("steps")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let mut content = format!("# {}\n\n## Summary\n{}\n\n## Steps\n", name, summary);
                for (idx, s) in steps.iter().enumerate() {
                    content.push_str(&format!("{}. {}\n", idx + 1, s));
                }
                self.provider.create_skill(name, &content, Some("auto-generated"))
                    .await
                    .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
                Ok(format!("Skill '{}' auto-created", name))
            }
            "self_improve" => {
                let name = params.get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'name' parameter".into()))?;
                let feedback = params.get("feedback")
                    .and_then(|v| v.as_str())
                    .unwrap_or("No feedback provided.");
                let existing = self.provider.get_skill(name)
                    .await
                    .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?
                    .ok_or_else(|| ToolError::NotFound(format!("Skill '{}' not found", name)))?;
                let improved = format!("{}\n\n## Improvement Feedback\n{}\n", existing.content, feedback);
                self.provider.update_skill(name, &improved)
                    .await
                    .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
                Ok(format!("Skill '{}' improved", name))
            }
            "sync" => Ok("Skill sync request accepted (provider-specific hub sync path).".to_string()),
            "install_builtins" => {
                let builtins = [
                    "planning","debugging","refactoring","testing","docs","git","review","web-research",
                    "terminal","file-edit","security","performance","api-design","db-migrations",
                    "incident-response","release","prompting","agent-orchestration","mcp","gateway",
                    "voice-mode","cron","memory","session-search","tool-authoring","skill-authoring"
                ];
                let mut created = 0usize;
                for name in builtins {
                    let exists = self.provider.get_skill(name)
                        .await
                        .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?
                        .is_some();
                    if !exists {
                        let content = format!("# {}\n\n1. Understand\n2. Execute\n3. Verify\n", name);
                        self.provider.create_skill(name, &content, Some("builtin"))
                            .await
                            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
                        created += 1;
                    }
                }
                Ok(format!("Installed {} built-in skills", created))
            }
            other => Err(ToolError::InvalidParams(format!("Unknown action: '{}'. Use review_bundle_import/import_bundle/review_import/import_text/create/update/patch/patch_description/preview_description_patch/write_file/create_file/quarantine_file/delete/auto_create/self_improve/sync/install_builtins.", other))),
        }
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert("action".into(), json!({
            "type": "string",
            "description": "Action to perform",
            "enum": ["review_bundle_import", "import_bundle", "review_import", "import_text", "create", "update", "patch", "patch_description", "preview_description_patch", "write_file", "create_file", "quarantine_file", "delete", "auto_create", "self_improve", "sync", "install_builtins"]
        }));
        props.insert(
            "name".into(),
            json!({
                "type": "string",
                "description": "Name of the skill"
            }),
        );
        props.insert(
            "content".into(),
            json!({
                "type": "string",
                "description": "Skill content (for create/update)"
            }),
        );
        props.insert(
            "category".into(),
            json!({
                "type": "string",
                "description": "Skill category (for create)"
            }),
        );
        props.insert("file_path".into(),json!({"type":"string","description":"Reviewed relative references/templates text file; write_file, create_file or quarantine_file"}));
        props.insert("file_content".into(),json!({"type":"string","description":"Complete reviewed supporting text for replacement or creation"}));
        props.insert("references".into(),json!({"type":"array","minItems":1,"maxItems":8,"description":"Explicit supplied direct lowercase references/*.md or *.txt text files cited in SKILL.md; no source paths, scripts or nested directories","items":{"type":"object","properties":{"file_path":{"type":"string"},"file_content":{"type":"string"}},"required":["file_path","file_content"],"additionalProperties":false}}));
        props.insert("review_token".into(),json!({"type":"string","description":"Fresh one-use token from reviewed skill_view create_file proposal or skill_manage review_import/review_bundle_import"}));
        props.insert("expected_revision".into(),json!({"type":"string","description":"Exact revision from skill_view for patch/write_file; quarantine_file requires quarantine_revision from review_quarantine"}));
        props.insert("old_description".into(),json!({"type":"string","description":"Exact current reviewed description; patch_description or preview_description_patch only"}));
        props.insert("new_description".into(),json!({"type":"string","description":"New safe description, 1–60 characters; patch_description or preview_description_patch only"}));
        props.insert("old_string".into(),json!({"type":"string","description":"Unique exact existing body text; required for patch"}));
        props.insert("new_string".into(),json!({"type":"string","description":"Replacement body text; required for patch, may be empty"}));
        props.insert(
            "summary".into(),
            json!({
                "type": "string",
                "description": "Task summary used by auto_create"
            }),
        );
        props.insert(
            "steps".into(),
            json!({
                "type": "array",
                "items": {"type": "string"},
                "description": "Step list for auto_create"
            }),
        );
        props.insert(
            "feedback".into(),
            json!({
                "type": "string",
                "description": "Feedback used by self_improve"
            }),
        );

        tool_schema(
            "skill_manage",
            "Review/import supplied pure skill text, create, update, delete, or host-reviewed exact body patch and supporting text changes.",
            JsonSchema::object(props, vec!["action".into(), "name".into()]),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nero_core::{AgentError, Skill, SkillMeta};

    struct MockSkillProvider;
    #[async_trait]
    impl SkillProvider for MockSkillProvider {
        async fn create_skill(
            &self,
            name: &str,
            content: &str,
            category: Option<&str>,
        ) -> Result<Skill, AgentError> {
            Ok(Skill {
                name: name.into(),
                content: content.into(),
                category: category.map(String::from),
                description: None,
            })
        }
        async fn get_skill(&self, name: &str) -> Result<Option<Skill>, AgentError> {
            Ok(Some(Skill {
                name: name.into(),
                content: "skill content".into(),
                category: None,
                description: None,
            }))
        }
        async fn list_skills(&self) -> Result<Vec<SkillMeta>, AgentError> {
            Ok(vec![SkillMeta {
                name: "test".into(),
                category: None,
                description: None,
            }])
        }
        async fn update_skill(&self, name: &str, content: &str) -> Result<Skill, AgentError> {
            Ok(Skill {
                name: name.into(),
                content: content.into(),
                category: None,
                description: None,
            })
        }
        async fn delete_skill(&self, _name: &str) -> Result<(), AgentError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn test_skills_list() {
        let handler = SkillsListHandler::new(Arc::new(MockSkillProvider));
        let result = handler.execute(json!({})).await.unwrap();
        assert!(result.contains("test"));
    }

    #[tokio::test]
    async fn test_skill_view() {
        let handler = SkillViewHandler::new(Arc::new(MockSkillProvider));
        let result = handler.execute(json!({"name": "test"})).await.unwrap();
        assert_eq!(result, "skill content");
    }

    #[tokio::test]
    async fn test_skill_manage_create() {
        let handler = SkillManageHandler::new(Arc::new(MockSkillProvider));
        let result = handler
            .execute(json!({"action": "create", "name": "new_skill", "content": "hello"}))
            .await
            .unwrap();
        assert!(result.contains("created"));
    }
}
