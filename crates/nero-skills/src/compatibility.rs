//! Local portability preflight. This is deliberately not runtime detection.
use crate::support_path::{safe_path,MAX_TEXT,MAX_FILES};
use serde_yaml::Value;
use std::collections::BTreeSet;

#[derive(Debug,Default)]
pub(crate) struct CompatibilityCounts{
    pub reference_text_candidates:usize,
    pub template_text_candidates:usize,
    pub executable_or_script_artifacts:usize,
    pub dependency_manifests:usize,
    pub unsupported_assets:usize,
    pub other_unsupported_files:usize,
    pub unreviewed_entries:usize,
}
impl CompatibilityCounts{
    pub fn report(&self)->serde_json::Value{
        serde_json::json!({
            "reference_text_candidates":self.reference_text_candidates,
            "template_text_candidates":self.template_text_candidates,
            "executable_or_script_artifacts":self.executable_or_script_artifacts,
            "dependency_manifests":self.dependency_manifests,
            "unsupported_assets":self.unsupported_assets,
            "other_unsupported_files":self.other_unsupported_files,
            "unreviewed_entries":self.unreviewed_entries,
        })
    }
    pub fn needs_review(&self)->bool{
        self.reference_text_candidates+self.template_text_candidates>MAX_FILES ||
        self.executable_or_script_artifacts+self.dependency_manifests+self.unsupported_assets+
            self.other_unsupported_files+self.unreviewed_entries>0
    }
}
#[derive(Debug,PartialEq,Eq)]
pub(crate) enum ArtifactKind{TextReference,TextTemplate,Script,DependencyManifest,Asset,Other}

pub(crate) fn artifact_kind(path:&str,executable:bool,bytes:u64)->ArtifactKind{
    let name=path.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
    let extension=name.rsplit_once('.').map(|(_,v)|v).unwrap_or("");
    if executable || path.starts_with("scripts/") ||
        matches!(extension,"py"|"pyw"|"sh"|"bash"|"zsh"|"fish"|"js"|"mjs"|"cjs"|"ts"|"rb"|"pl"|"ps1"|"lua"|"wasm"|"exe"|"bat"|"cmd"|"so"|"dll"|"dylib") {
        return ArtifactKind::Script;
    }
    if matches!(name.as_str(),"requirements.txt"|"requirements-dev.txt"|"pyproject.toml"|"setup.cfg"|"pipfile"|"pipfile.lock"|"uv.lock"|"poetry.lock"|"package.json"|"package-lock.json"|"pnpm-lock.yaml"|"yarn.lock"|"cargo.toml"|"cargo.lock"|"gemfile"|"gemfile.lock"|"go.mod"|"go.sum"|"composer.json"|"composer.lock"|"dockerfile"|"compose.yaml"|"docker-compose.yml"|"makefile"){
        return ArtifactKind::DependencyManifest;
    }
    if path.starts_with("assets/"){return ArtifactKind::Asset;}
    if safe_path(path) && bytes<=MAX_TEXT as u64{
        return if path.starts_with("references/"){ArtifactKind::TextReference}else{ArtifactKind::TextTemplate};
    }
    ArtifactKind::Other
}

// Only fixed key labels are returned. Never return arbitrary YAML keys,
// values, environment names, credentials, commands, URLs or plugin IDs.
fn known_field(key:&str)->Option<&'static str>{
    Some(match key{
        "deps"=>"deps","dependencies"=>"dependencies","prerequisites"=>"prerequisites",
        "required_environment_variables"=>"required_environment_variables",
        "required_credential_files"=>"required_credential_files",
        "required_commands"=>"required_commands",
        "requires"=>"requires","platforms"=>"platforms","compatibility"=>"compatibility",
        "session_platforms"=>"session_platforms","tools"=>"tools","allowed-tools"=>"allowed-tools",
        "allowed_tools"=>"allowed_tools","hooks"=>"hooks","plugins"=>"plugins",
        "environment"=>"environment","env"=>"env",
        _=>return None,
    })
}

pub(crate) fn requirement_fields(raw:&str)->Option<Vec<&'static str>>{
    // The native skill's reviewed LF-only format, with a separate small
    // metadata cap. Parse only the header, never the body as YAML.
    let header=raw.strip_prefix("---\n")?.split_once("\n---\n")?.0;
    if header.len()>16*1024 || header.contains('\r'){return None;}
    let parsed:Value=serde_yaml::from_str(header).ok()?;
    let map=parsed.as_mapping()?;
    let mut labels=BTreeSet::new();
    let mut pending=vec![(&parsed,0usize)];
    let mut visited=0;
    while let Some((node,depth))=pending.pop(){
        let Some(mapping)=node.as_mapping() else{continue;};
        for (key,value) in mapping{
            visited+=1;
            if visited>256{return None;}
            let Some(key)=key.as_str() else{labels.insert("unreviewed_metadata");continue;};
            if let Some(field)=known_field(key){labels.insert(field);}
            if depth==0 {
                if key=="metadata" {
                    labels.insert("unreviewed_metadata");
                    if value.is_mapping(){pending.push((value,depth+1));}
                } else if !matches!(key,"name"|"description"|"category"|"version"|"author"|"license"|"tags"|"related_skills") && known_field(key).is_none(){
                    labels.insert("unreviewed_metadata");
                }
            } else if depth<3 && value.is_mapping(){
                pending.push((value,depth+1));
            }
        }
    }
    // Require actual skill identity tag, not arbitrary YAML.
    map.get(Value::String("name".into()))?.as_str()?;
    Some(labels.into_iter().collect())
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn portability_upstream_source_metadata_subset(){
        let fixture:serde_json::Value=serde_json::from_str(include_str!("../tests/fixtures/skill_compatibility_upstream.json")).unwrap();
        let rows=fixture["cases"].as_array().unwrap();
        assert!(rows.len()>=8);
        let mut artifacts=0;
        for row in rows{
            let expected:Vec<&str>=row["expected_fields"].as_array().unwrap().iter().map(|x|x.as_str().unwrap()).collect();
            assert_eq!(requirement_fields(row["sanitized_header"].as_str().unwrap()).unwrap(),expected);
            for artifact in row["examples"].as_array().unwrap(){
                let got=artifact_kind(artifact["relative_example"].as_str().unwrap(),artifact["executable"].as_bool().unwrap(),artifact["bytes"].as_u64().unwrap());
                assert_eq!(format!("{got:?}"),artifact["expected"].as_str().unwrap(),"{artifact}");
                artifacts+=1;
            }
        }
        assert!(artifacts>=12);
    }
    #[test]
    fn portability_artifact_types_and_metadata_bounds(){
        assert_eq!(artifact_kind("references/guide.md",false,64),ArtifactKind::TextReference);
        assert_eq!(artifact_kind("templates/sample.json",false,64),ArtifactKind::TextTemplate);
        assert_eq!(artifact_kind("references/guide.md",true,64),ArtifactKind::Script);
        assert_eq!(artifact_kind("scripts/run.txt",false,1),ArtifactKind::Script);
        assert_eq!(artifact_kind("assets/example.svg",false,64),ArtifactKind::Asset);
        assert_eq!(artifact_kind("requirements.txt",false,64),ArtifactKind::DependencyManifest);
        assert_eq!(artifact_kind("templates/package.json",false,64),ArtifactKind::DependencyManifest);
        assert_eq!(artifact_kind("references/huge.md",false,MAX_TEXT as u64+1),ArtifactKind::Other);
        assert!(requirement_fields("---\nname: test\n---\nrequired_commands: ignored").unwrap().is_empty());
        assert!(requirement_fields("---\nname: [invalid]\n---\n").is_none());
        let raw="---\nname: demo\nrequired_environment_variables: [SYNTHETIC_TOKEN]\nmetadata:\n  legacy:\n    session_platforms: [cli]\nunknown_secret_key: private\n---\n";
        assert_eq!(requirement_fields(raw).unwrap(),["required_environment_variables","session_platforms","unreviewed_metadata"]);
        assert!(requirement_fields(&format!("---\nname: {}\n---\n","a".repeat(17000))).is_none());
    }
}
