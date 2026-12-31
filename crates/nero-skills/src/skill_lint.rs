//! Advisory source-only quality checks. Never executes examples or opens any
//! linked file. Fixed finding identifiers and counts only; no content echoes.
use serde_yaml::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;
use regex::Regex;

// Fixed pinned upstream default for this subset, not a claim about live
// prompt clipping/configuration.
const DESCRIPTION_BUDGET:usize=60;
const BODY_BUDGET:usize=24_000;
const SHELL_UTILITIES:[&str;9]=["grep","rg","cat","head","tail","sed","awk","find","ls"];
const MARKETING:[&str;8]=["powerful","comprehensive","seamless","advanced","cutting-edge","state-of-the-art","revolutionary","robust"];

type Findings=BTreeMap<(&'static str,&'static str),usize>;
fn add(findings:&mut Findings,rule:&'static str,severity:&'static str){
    *findings.entry((rule,severity)).or_default()+=1;
}
fn strip_code_blocks(body:&str)->String{
    static RE:OnceLock<Regex>=OnceLock::new();
    RE.get_or_init(||Regex::new(r"(?s)```.*?```").expect("fixed regex")).replace_all(body,"").into_owned()
}
fn word(c:char)->bool{c.is_alphanumeric()||c=='_'}
fn boundary_hit(text:&str,needle:&str)->bool{
    text.match_indices(needle).any(|(i,hit)|{
        !text[..i].chars().next_back().is_some_and(word) &&
            !text[i+hit.len()..].chars().next().is_some_and(word)
    })
}
fn body_rules(body:&str,findings:&mut Findings){
    if body.chars().count()>BODY_BUDGET{add(findings,"oversized-body","warning");}
    let prose=strip_code_blocks(body);
    for util in SHELL_UTILITIES{
        if prose.contains(&format!("`{util}`")){add(findings,"shell-utility-reference","warning");}
    }
    static HEADING:OnceLock<Regex>=OnceLock::new();
    if !HEADING.get_or_init(||Regex::new(r"(?m)^#+\s+When to (?:Use|use)").expect("fixed regex")).is_match(body){
        add(findings,"missing-section","warning");
    }
    // Upstream Python lookbehind is not supported by Rust regex. Scan the
    // fixed candidates then enforce the preceding literal word/slash gate
    // and following word boundary directly.
    static REFS:OnceLock<Regex>=OnceLock::new();
    let refs=REFS.get_or_init(||Regex::new(r"#\d{3,6}\b|\b(?:PR|issue)\s*#?\d{3,6}\b").expect("fixed regex"))
        .find_iter(&prose)
        .filter(|m|{
            if m.as_str().starts_with('#') && prose[..m.start()].chars().next_back().is_some_and(|c|word(c)||c=='/'){return false;}
            !prose[m.end()..].chars().next().is_some_and(word)
        }).count();
    if refs>=4 && refs.saturating_mul(2000)>=prose.chars().count().max(1){
        add(findings,"incident-log-shape","warning");
    }
}

fn collect_findings(raw:&str)->Option<Findings>{
    // The same fixed reviewed LF-only header bound as compatibility report.
    let (header,body)=raw.strip_prefix("---\n")?.split_once("\n---\n")?;
    if header.len()>16*1024 || header.contains('\r') || raw.len()>crate::patch::MAX_SKILL_BYTES{return None;}
    let parsed:Value=serde_yaml::from_str(header).ok()?;
    let map=parsed.as_mapping()?;
    let key=|name:&str|map.get(Value::String(name.to_owned()));
    let mut findings=Findings::new();
    let name=key("name").and_then(Value::as_str).unwrap_or("").trim();
    if !name.is_empty() && (!name.as_bytes().first().is_some_and(|b|b.is_ascii_lowercase()||b.is_ascii_digit()) ||
        !name.bytes().all(|b|b.is_ascii_lowercase()||b.is_ascii_digit()||matches!(b,b'-'|b'_'))){
        add(&mut findings,"name-format","error");
    }
    let description=key("description").and_then(Value::as_str).unwrap_or("").trim().trim_matches(['\'','"']);
    if description.chars().count()>DESCRIPTION_BUDGET{add(&mut findings,"description-length","warning");}
    let lower=description.to_lowercase();
    if MARKETING.iter().any(|w|boundary_hit(&lower,w)){add(&mut findings,"description-marketing","warning");}
    for field in ["version","author","license"]{
        if key(field).is_none(){add(&mut findings,"missing-metadata","warning");}
    }
    // No upstream-specific author spelling or legacy metadata namespace.
    // Native imported top-level tags are permitted without advisory noise.
    if let Some(platforms)=key("platforms"){
        if !platforms.is_null(){
            let valid=|v:&Value|v.as_str().is_some_and(|s|matches!(s.to_ascii_lowercase().as_str(),"linux"|"macos"|"windows"|"darwin"));
            let invalid=if let Some(items)=platforms.as_sequence(){items.iter().any(|v|!valid(v))}else{!valid(platforms)};
            if invalid{add(&mut findings,"platforms-value","warning");}
        }
    }
    body_rules(body,&mut findings);
    Some(findings)
}

pub(crate) fn lint_report(raw:&str)->Option<serde_json::Value>{
    let findings=collect_findings(raw)?;
    let total:usize=findings.values().sum();
    let rows:Vec<_>=findings.into_iter().map(|((rule,severity),count)|serde_json::json!({"rule":rule,"severity":severity,"count":count})).collect();
    Some(serde_json::json!({
        "scope":"advisory_source_only",
        "finding_count":total,
        "description_budget_chars":DESCRIPTION_BUDGET,
        "body_budget_chars":BODY_BUDGET,
        "findings":rows,
        "limitations":"No safety verdict, attached file review, execution, compatibility guarantee or automatic edits.",
    }))
}

/// Compare only the fixed rule counts. Do not return source, snippets, dynamic
/// labels, filenames, revisions or a safety/compatibility verdict.
pub(crate) fn description_lint_delta(before:&str,after:&str)->Option<serde_json::Value>{
    let old=collect_findings(before)?;
    let new=collect_findings(after)?;
    let keys:std::collections::BTreeSet<_>=old.keys().chain(new.keys()).collect();
    let rows:Vec<_>=keys.into_iter().map(|key|{
        let (rule,severity)=*key;
        let a=old.get(key).copied().unwrap_or_default();
        let b=new.get(key).copied().unwrap_or_default();
        serde_json::json!({"rule":rule,"severity":severity,"before":a,"after":b})
    }).collect();
    Some(serde_json::json!({
        "scope":"advisory_description_patch_preview",
        "proposal_only":true,
        "before_finding_count":old.values().sum::<usize>(),
        "after_finding_count":new.values().sum::<usize>(),
        "findings":rows,
        "limitations":"Source-only count comparison; no edit, authorization, attached-file review, execution, safety verdict or compatibility guarantee."
    }))
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn skill_lint_pinned_source_fixture(){
        let fixture:serde_json::Value=serde_json::from_str(include_str!("../tests/fixtures/skill_lint_upstream.json")).unwrap();
        let rows=fixture["cases"].as_array().unwrap();
        assert!(rows.len()>=40);
        for row in rows{
            let report=lint_report(row["raw"].as_str().unwrap()).unwrap();
            assert_eq!(report["findings"],row["findings"],"{}",row["id"]);
        }
    }
    #[test]
    fn skill_lint_returns_fixed_labels_never_raw_content(){
        let raw="---\nname: fixture\ndescription: powerful private sentinel\n---\n# Private body sentinel\nUse `cat` on /private/path.";
        let report=lint_report(raw).unwrap();
        assert_eq!(report["scope"],"advisory_source_only");
        assert_eq!(report["finding_count"],6);
        let text=report.to_string();
        assert!(!text.contains("sentinel") && !text.contains("/private/path") && !text.contains("cat"));
        assert!(lint_report("malformed").is_none());
    }
}
